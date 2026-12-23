//! Ports of upstream `tests/electron/icloudSync.test.js` and
//! `icloudSyncRuntime.test.js`. Every test uses a temporary directory as the
//! iCloud Drive root and home; nothing touches the real container.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::runtime::{IcloudSyncRuntime, RuntimeOptions};
use super::store::{IcloudSyncStore, StoreOptions};
use super::*;

struct Root {
    path: PathBuf,
}

impl Root {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("token-monitor-icloud-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(path.join("CloudDocs")).unwrap();
        Self { path }
    }

    fn cloud(&self) -> PathBuf {
        self.path.join("CloudDocs")
    }

    fn rs_root(&self) -> PathBuf {
        self.cloud().join("Token Monitor").join("rs-sync-v1")
    }

    fn upstream_root(&self) -> PathBuf {
        self.cloud().join("Token Monitor").join("sync-v1")
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn options(root: &Root, writer: &str) -> StoreOptions {
    let cloud = root.cloud();
    assert!(cloud.starts_with(std::env::temp_dir()), "tests must never use the real iCloud container");
    StoreOptions { platform: "darwin".into(), cloud_docs_root: Some(cloud), ..StoreOptions::new(&root.path, writer) }
}

fn store_for(root: &Root, writer: &str) -> IcloudSyncStore {
    IcloudSyncStore::new(options(root, writer))
}

fn store_with(root: &Root, writer: &str, fs: Arc<dyn FsApi>) -> IcloudSyncStore {
    IcloudSyncStore::new(StoreOptions { fs, ..options(root, writer) })
}

fn fixed_clock(ms: i64) -> (Arc<AtomicI64>, Arc<dyn Fn() -> i64 + Send + Sync>) {
    let clock = Arc::new(AtomicI64::new(ms));
    let read = clock.clone();
    (clock, Arc::new(move || read.load(Ordering::SeqCst)))
}

fn ms(iso: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(iso).unwrap().timestamp_millis()
}

fn device(id: &str, tokens: u64) -> Value {
    let now = "2026-09-06T10:00:00.000Z";
    let period = json!({ "totalTokens": tokens, "clients": { "codex": tokens }, "models": { "gpt-test": tokens } });
    json!({
        "deviceId": id, "hostname": id, "platform": "darwin-arm64", "updatedAt": now, "receivedAt": now,
        "agentVersion": "test", "today": period, "month": period, "allTime": period, "historyAvailable": true,
        "history": { "daily": [{ "date": "2026-09-06", "tokens": tokens }], "monthly": [], "summary": {} },
        "secret": "must-not-enter-iCloud",
        "nested": { "cookie": "must-not-enter-iCloud", "safe": true }
    })
}

fn subscription(id: &str, provider: &str) -> Value {
    json!({ "id": id, "provider": provider, "planName": "Test", "amountMinor": 2000, "currency": "USD",
        "interval": "month", "intervalCount": 1, "startDate": "2026-01-01", "topUps": [], "autoRenew": true,
        "updatedAt": "2026-09-06T10:00:00.000Z" })
}

fn today_tokens(record: &Value) -> u64 {
    record["periods"]["today"]["totalTokens"].as_u64().unwrap()
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn ids(records: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = records.iter().map(|r| r["deviceId"].as_str().unwrap().to_string()).collect();
    out.sort();
    out
}

type Gate = Arc<(Mutex<bool>, Condvar)>;

/// A fault-injecting filesystem over [`RealFs`].
#[derive(Default)]
struct FaultFs {
    /// Fail a rename whose target's parent directory ends with this name.
    fail_rename_into: Mutex<Option<String>>,
    /// Fail a rename whose target file name ends with this suffix.
    fail_rename_suffix: Mutex<Option<String>>,
    /// Fail opening a file whose name ends with this suffix.
    fail_open_suffix: Mutex<Option<String>>,
    /// Hide `(directory suffix, file)` from listings.
    hide: Mutex<Option<(String, String)>>,
    /// Block the first temporary-file write until released.
    gate: Mutex<Option<Gate>>,
    blocked: AtomicBool,
}

fn eio() -> io::Error {
    io::Error::from_raw_os_error(5)
}

impl FsApi for FaultFs {
    fn lstat(&self, path: &Path) -> io::Result<PathKind> {
        RealFs.lstat(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<String>> {
        let mut names = RealFs.read_dir(path)?;
        if let Some((dir, file)) = self.hide.lock().unwrap().as_ref()
            && path.to_string_lossy().ends_with(dir.as_str())
        {
            names.retain(|n| n != file);
        }
        Ok(names)
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        RealFs.create_dir_all(path)
    }

    fn open_read(&self, path: &Path) -> io::Result<std::fs::File> {
        if let Some(suffix) = self.fail_open_suffix.lock().unwrap().as_ref()
            && path.to_string_lossy().ends_with(suffix.as_str())
        {
            return Err(eio());
        }
        RealFs.open_read(path)
    }

    fn write_new_synced(&self, path: &Path, body: &[u8]) -> io::Result<()> {
        let gate = self.gate.lock().unwrap().clone();
        if let Some(gate) = gate
            && !self.blocked.swap(true, Ordering::SeqCst)
        {
            let (released, cv) = &*gate;
            let mut open = released.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
        }
        RealFs.write_new_synced(path, body)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        if let Some(dir) = self.fail_rename_into.lock().unwrap().as_ref()
            && to.parent().is_some_and(|p| p.ends_with(dir.as_str()))
        {
            return Err(eio());
        }
        if let Some(suffix) = self.fail_rename_suffix.lock().unwrap().as_ref()
            && to.to_string_lossy().ends_with(suffix.as_str())
        {
            return Err(eio());
        }
        RealFs.rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        RealFs.remove_file(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        RealFs.sync_dir(path)
    }
}

// ----- store ---------------------------------------------------------------

#[test]
fn path_discovery_is_platform_gated_and_diagnostics_never_need_a_username() {
    let root = Root::new();
    let unsupported = path_state("win32", &root.path, Some(&root.cloud()), &RealFs);
    assert!(!unsupported.supported);
    assert!(!unsupported.available);
    assert_eq!(unsupported.status, "unsupported");
    let shown = safe_path_for_display(
        Path::new("/Users/alice/Library/Mobile Documents/com~apple~CloudDocs/Token Monitor/sync-v1"),
        Path::new("/Users/bob"),
    );
    assert!(shown.starts_with("[redacted]"));
    let layout = PathLayout::new("darwin", Path::new("/Users/bob"), None);
    assert_eq!(layout.display_root, "~/Library/Mobile Documents/com~apple~CloudDocs/Token Monitor/rs-sync-v1");
    assert!(layout.upstream.sync_root.ends_with("Token Monitor/sync-v1"));
}

#[test]
fn a_sync_root_creation_failure_reports_error_without_claiming_ready() {
    let root = Root::new();
    std::fs::create_dir_all(root.rs_root().parent().unwrap()).unwrap();
    std::fs::write(root.rs_root(), "not a directory").unwrap();
    let store = store_for(&root, "writer-a");
    let discovered = store.discover_devices();
    assert_eq!(discovered.status.state, "error");
    assert_eq!(discovered.status.reason, "root-create-failed");
    assert!(discovered.status.available);
    assert!(discovered.errors.iter().any(|e| e.category == "root-create-failed"));
}

#[test]
fn separate_writers_converge_and_atomic_writes_strip_credentials() {
    let root = Root::new();
    let first = store_for(&root, "writer-a");
    let second = store_for(&root, "writer-b");
    first.write_device(&device("mac-a", 10), &[]).unwrap();
    second.write_device(&device("mac-b", 20), &[]).unwrap();
    let discovered = first.discover_devices();
    assert_eq!(ids(&discovered.records), ["mac-a", "mac-b"]);
    assert_eq!(discovered.status.state, "available");
    let path = discovered.status.devices_root.join(device_filename_for_id("mac-a").unwrap());
    let stored = read_json(&path);
    assert!(stored["record"].get("secret").is_none());
    assert!(stored["record"].get("nested").is_none());
    assert_eq!(stored["record"]["today"]["totalTokens"], 10);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    // Only the rewrite's namespace is written.
    assert!(!root.upstream_root().exists());
}

#[test]
fn same_writer_device_mutations_serialize() {
    let root = Root::new();
    let store = Arc::new(store_for(&root, "writer-a"));
    let handles: Vec<_> = [10u64, 20]
        .into_iter()
        .map(|tokens| {
            let store = store.clone();
            std::thread::spawn(move || (tokens, store.write_device(&device("mac-a", tokens), &[]).unwrap()))
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let mut revisions: Vec<u64> = results.iter().map(|(_, w)| w.document.revision).collect();
    revisions.sort();
    assert_eq!(revisions, [1, 2]);
    let last = results.iter().find(|(_, w)| w.document.revision == 2).unwrap().0;
    let discovered = store.discover_devices();
    assert_eq!(today_tokens(&discovered.records[0]), last);
    assert_eq!(discovered.documents[0].revision, 2);
}

#[test]
fn store_close_rejects_new_mutations_and_drains_accepted_ones() {
    let root = Root::new();
    let fs = Arc::new(FaultFs::default());
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    *fs.gate.lock().unwrap() = Some(gate.clone());
    let store = Arc::new(store_with(&root, "writer-a", fs.clone()));
    let writer = {
        let store = store.clone();
        std::thread::spawn(move || store.write_device(&device("mac-a", 1), &[]))
    };
    while !fs.blocked.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1));
    }
    let closed = Arc::new(AtomicBool::new(false));
    let closer = {
        let (store, closed) = (store.clone(), closed.clone());
        std::thread::spawn(move || {
            store.close();
            closed.store(true, Ordering::SeqCst);
        })
    };
    while !store.is_closed() {
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(20));
    assert!(!closed.load(Ordering::SeqCst));
    assert_eq!(store.write_device(&device("mac-b", 1), &[]).unwrap_err().code, "icloud_stopped");
    assert_eq!(store.write_subscriptions(&[], "").unwrap_err().code, "icloud_stopped");
    assert_eq!(store.delete_device("mac-a", false).unwrap_err().code, "icloud_stopped");
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    assert!(writer.join().unwrap().is_ok());
    closer.join().unwrap();
    assert!(closed.load(Ordering::SeqCst));
}

#[test]
fn temporary_unknown_malformed_and_symlinked_files_cannot_erase_last_good_data() {
    let root = Root::new();
    let store = store_for(&root, "writer-a");
    store.write_device(&device("mac-a", 33), &[]).unwrap();
    let devices_root = store.status().devices_root;
    let known = devices_root.join(device_filename_for_id("mac-a").unwrap());
    std::fs::remove_file(&known).unwrap();
    assert_eq!(today_tokens(&store.discover_devices().records[0]), 33);
    store.write_device(&device("mac-a", 34), &[]).unwrap();
    std::fs::write(devices_root.join(".device-in-progress.tmp"), "{").unwrap();
    std::fs::write(devices_root.join("unknown.json"), "{}").unwrap();
    std::fs::write(&known, "{bad json").unwrap();
    let discovered = store.discover_devices();
    assert_eq!(today_tokens(&discovered.records[0]), 34);
    let name = device_filename_for_id("mac-a").unwrap();
    assert!(discovered.errors.iter().any(|e| e.filename.as_deref() == Some(name.as_str())));

    let outside = root.path.join("outside.json");
    std::fs::write(&outside, "{}").unwrap();
    std::fs::remove_file(&known).unwrap();
    std::os::unix::fs::symlink(&outside, &known).unwrap();
    let symlinked = store.discover_devices();
    assert_eq!(symlinked.records.len(), 1);
    assert!(symlinked.errors.iter().any(|e| e.category == "symlink-not-allowed"));
    assert_eq!(read_json_file(&RealFs, &known, 1024), Err(ReadFailure::SymlinkNotAllowed));
}

#[test]
fn device_deletion_is_explicit_recoverable_and_rejects_traversal_ids() {
    let root = Root::new();
    let store = store_for(&root, "writer-a");
    store.write_device(&device("mac-a", 2), &[]).unwrap();
    assert_eq!(store.write_device(&device("../outside", 1), &[]).unwrap_err().code, "invalid_device_id");
    assert_eq!(store.delete_device("../outside", false).unwrap_err().code, "invalid_device_id");
    store.delete_device("mac-a", false).unwrap();
    assert!(store.discover_devices().records.is_empty());
    let status = store.status();
    assert!(status.deletions_root.join(writer_filename_for_id("writer-a").unwrap()).is_file());
    assert!(status.devices_root.join(device_filename_for_id("mac-a").unwrap()).is_file());
    store.write_device(&device("mac-a", 3), &[]).unwrap();
    assert_eq!(today_tokens(&store.discover_devices().records[0]), 3);
}

#[test]
fn subscription_winner_is_deterministic_and_stale_bases_are_rejected() {
    let root = Root::new();
    let alpha = store_for(&root, "alpha");
    let beta = store_for(&root, "beta");
    let first = alpha.write_subscriptions(&[subscription("first", "codex")], "").unwrap();
    let beta_base = beta.discover_subscriptions();
    beta.write_subscriptions(&[subscription("second", "claude")], &beta_base.revision_token).unwrap();
    let current = alpha.discover_subscriptions();
    let winner = current.winner.unwrap();
    assert_eq!(winner.writer_id, "beta");
    assert_eq!(winner.revision.counter, 2);
    let stale = alpha.write_subscriptions(&[subscription("stale", "codex")], &first.revision_token);
    assert_eq!(stale.unwrap_err().code, "stale_write");
}

#[test]
fn revisions_stay_monotonic_across_restart_and_missing_files() {
    let root = Root::new();
    let first = store_for(&root, "writer-a");
    let first_device = first.write_device(&device("mac-a", 1), &[]).unwrap();
    std::fs::remove_file(first.status().devices_root.join(device_filename_for_id("mac-a").unwrap())).unwrap();
    let restarted = store_for(&root, "writer-a");
    let second_device = restarted.write_device(&device("mac-a", 2), &[]).unwrap();
    assert_eq!(first_device.document.revision, 1);
    assert_eq!(second_device.document.revision, 2);

    let first_sub = first.write_subscriptions(&[subscription("one", "codex")], "").unwrap();
    let sub_path = first.status().subscriptions_root.join(writer_filename_for_id("writer-a").unwrap());
    std::fs::remove_file(&sub_path).unwrap();
    let restarted_subs = store_for(&root, "writer-a");
    let err = restarted_subs.write_subscriptions(&[subscription("two", "codex")], "").unwrap_err();
    assert_eq!(err.code, "subscription_discovery_incomplete");
    assert_eq!(first_sub.written.unwrap().revision.counter, 1);
    assert!(!sub_path.exists());
}

#[test]
fn a_subscription_save_refuses_an_incomplete_discovery() {
    let root = Root::new();
    let first = store_for(&root, "mac-a");
    let remote = store_for(&root, "mac-z");
    let initial = first.write_subscriptions(&[subscription("original", "codex")], "").unwrap();
    let fs = Arc::new(FaultFs::default());
    let local = store_with(&root, "mac-b", fs.clone());
    local.discover_subscriptions();
    remote.write_subscriptions(&[subscription("remote", "codex")], &initial.revision_token).unwrap();
    *fs.fail_open_suffix.lock().unwrap() = writer_filename_for_id("mac-z");
    let err = local.write_subscriptions(&[subscription("local", "codex")], &initial.revision_token).unwrap_err();
    assert_eq!(err.code, "subscription_discovery_incomplete");
    assert!(!local.status().subscriptions_root.join(writer_filename_for_id("mac-b").unwrap()).exists());
    *fs.fail_open_suffix.lock().unwrap() = None;
    let err = local.write_subscriptions(&[subscription("local", "codex")], &initial.revision_token).unwrap_err();
    assert_eq!(err.code, "stale_write");
    assert_eq!(local.discover_subscriptions().winner.unwrap().subscriptions[0]["id"], "remote");
}

#[test]
fn a_missing_newer_own_subscription_snapshot_cannot_be_replaced() {
    let root = Root::new();
    let older = store_for(&root, "writer-b");
    let own = store_for(&root, "writer-a");
    let first = older.write_subscriptions(&[subscription("old", "codex")], "").unwrap();
    let latest = own.write_subscriptions(&[subscription("new", "codex")], &first.revision_token).unwrap();
    own.close();
    let own_file = writer_filename_for_id("writer-a").unwrap();
    let fs = Arc::new(FaultFs::default());
    *fs.hide.lock().unwrap() = Some(("subscriptions".into(), own_file.clone()));
    let restarted = store_with(&root, "writer-a", fs.clone());
    let incomplete = restarted.discover_subscriptions();
    assert!(incomplete.winner.is_none());
    assert!(!incomplete.errors.is_empty());
    let err = restarted.write_subscriptions(&[subscription("overwritten", "codex")], &first.revision_token);
    assert_eq!(err.unwrap_err().code, "subscription_discovery_incomplete");
    assert_eq!(read_json(&own.status().subscriptions_root.join(&own_file))["revision"]["counter"], 2);
    *fs.hide.lock().unwrap() = None;
    let recovered = restarted.discover_subscriptions();
    assert_eq!(recovered.revision_token, latest.revision_token);
    assert_eq!(recovered.winner.unwrap().subscriptions[0]["id"], "new");
}

#[test]
fn manual_deletion_rechecks_the_current_device_before_tombstoning() {
    let root = Root::new();
    let (clock, now) = fixed_clock(ms("2026-09-06T10:20:00.000Z"));
    let store = IcloudSyncStore::new(StoreOptions { now, stale_after_ms: 600_000, ..options(&root, "writer-a") });
    store.write_device(&device("remote", 1), &[]).unwrap();
    let mut active = device("remote", 2);
    active["updatedAt"] = json!("2026-09-06T10:19:00.000Z");
    active["receivedAt"] = active["updatedAt"].clone();
    store_for(&root, "writer-b").write_device(&active, &[]).unwrap();
    assert_eq!(store.delete_device("remote", true).unwrap_err().code, "device_not_stale");
    assert_eq!(today_tokens(&store.discover_devices().records[0]), 2);
    assert!(std::fs::read_dir(store.status().deletions_root).unwrap().next().is_none());
    clock.fetch_add(11 * 60 * 1000, Ordering::SeqCst);
    store.delete_device("remote", true).unwrap();
    assert!(store.discover_devices().records.is_empty());
}

#[test]
fn manual_deletion_refuses_an_older_stale_file_after_a_newer_revision() {
    let root = Root::new();
    let (_, now) = fixed_clock(ms("2026-09-06T10:20:00.000Z"));
    let store = IcloudSyncStore::new(StoreOptions { now, ..options(&root, "writer-a") });
    let old = store.write_device(&device("remote", 1), &[]).unwrap();
    let target = store.status().devices_root.join(device_filename_for_id("remote").unwrap());
    let old_body = std::fs::read_to_string(&target).unwrap();
    let mut active = device("remote", 2);
    active["updatedAt"] = json!("2026-09-06T10:19:00.000Z");
    active["receivedAt"] = active["updatedAt"].clone();
    store.write_device(&active, &[]).unwrap();
    assert_eq!(today_tokens(&store.discover_devices().records[0]), 2);
    std::fs::write(&target, old_body).unwrap();
    assert_eq!(store.delete_device("remote", true).unwrap_err().code, "device_not_stale");
    assert_eq!(store.discover_devices().documents[0].revision, old.document.revision + 1);
    assert!(std::fs::read_dir(store.status().deletions_root).unwrap().next().is_none());
}

#[test]
fn a_reserved_but_failed_subscription_counter_does_not_hide_the_last_snapshot() {
    let root = Root::new();
    let first = store_for(&root, "writer-a");
    let published = first.write_subscriptions(&[subscription("published", "codex")], "").unwrap();
    first.close();
    let fs = Arc::new(FaultFs::default());
    *fs.fail_rename_into.lock().unwrap() = Some("subscriptions".into());
    let failing = store_with(&root, "writer-a", fs);
    let err = failing.write_subscriptions(&[subscription("failed", "codex")], &published.revision_token);
    assert_eq!(err.unwrap_err().code, "EIO");
    failing.close();
    let restarted = store_for(&root, "writer-a");
    let discovered = restarted.discover_subscriptions();
    assert_eq!(discovered.revision_token, published.revision_token);
    assert!(discovered.errors.is_empty());
    let next = restarted.write_subscriptions(&[subscription("next", "codex")], &published.revision_token).unwrap();
    assert_eq!(next.written.unwrap().revision.counter, 3);
}

#[test]
fn a_crash_after_reserving_a_subscription_snapshot_publishes_it_on_restart() {
    let root = Root::new();
    let fs = Arc::new(FaultFs::default());
    let crashing = store_with(&root, "writer-a", fs.clone());
    // A directory fsync failure after the rename leaves the pending marker.
    let ledger_path = crashing.status().revision_ledger_path;
    crashing.write_subscriptions(&[subscription("one", "codex")], "").unwrap();
    let mut ledger = read_json(&ledger_path);
    let pending = json!({ "schemaVersion": 2, "kind": "subscriptions", "writerId": "writer-a",
        "revision": { "counter": 2, "writerId": "writer-a" }, "updatedAt": "2026-09-06T10:00:00.000Z",
        "subscriptions": [subscription("two", "codex")] });
    ledger["subscriptionCounter"] = json!(2);
    ledger["pendingSubscriptionCounter"] = json!(2);
    ledger["pendingSubscriptionDocument"] = pending;
    std::fs::write(&ledger_path, ledger.to_string()).unwrap();
    crashing.close();
    let restarted = store_for(&root, "writer-a");
    let discovered = restarted.discover_subscriptions();
    assert!(discovered.errors.is_empty(), "{:?}", discovered.errors);
    let winner = discovered.winner.unwrap();
    assert_eq!(winner.revision.counter, 2);
    assert_eq!(winner.subscriptions[0]["id"], "two");
    let ledger = read_json(&ledger_path);
    assert_eq!(ledger["pendingSubscriptionCounter"], 0);
    assert_eq!(ledger["publishedSubscriptionCounter"], 2);
}

#[test]
fn an_unavailable_own_deletion_snapshot_is_rebuilt_from_the_ledger() {
    let root = Root::new();
    let producer = store_for(&root, "producer");
    producer.write_device(&device("mac-x", 42), &[]).unwrap();
    producer.write_device(&device("mac-y", 42), &[]).unwrap();
    let first = store_for(&root, "deleter");
    first.delete_device("mac-x", false).unwrap();
    let deletion_path = first.status().deletions_root.join(writer_filename_for_id("deleter").unwrap());
    let snapshot = read_json(&deletion_path);
    first.close();
    std::fs::remove_file(&deletion_path).unwrap();
    let restarted = store_for(&root, "deleter");
    restarted.delete_device("mac-y", false).unwrap();
    let replacement = read_json(&deletion_path);
    assert!(replacement["revision"]["counter"].as_u64() > snapshot["revision"]["counter"].as_u64());
    let targets: Vec<&str> =
        replacement["deletions"].as_array().unwrap().iter().map(|e| e["targetDeviceId"].as_str().unwrap()).collect();
    assert_eq!(targets, ["mac-x", "mac-y"]);
    assert!(producer.discover_devices().records.is_empty());
}

#[test]
fn a_failed_deletion_write_preserves_its_target_in_the_ledger() {
    let root = Root::new();
    let producer = store_for(&root, "producer");
    producer.write_device(&device("mac-x", 1), &[]).unwrap();
    producer.write_device(&device("mac-y", 1), &[]).unwrap();
    let fs = Arc::new(FaultFs::default());
    *fs.fail_rename_into.lock().unwrap() = Some("deletions".into());
    let first = store_with(&root, "deleter", fs);
    assert_eq!(first.delete_device("mac-x", false).unwrap_err().code, "EIO");
    first.close();
    let restarted = store_for(&root, "deleter");
    restarted.delete_device("mac-y", false).unwrap();
    let path = restarted.status().deletions_root.join(writer_filename_for_id("deleter").unwrap());
    let targets: Vec<String> = read_json(&path)["deletions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["targetDeviceId"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(targets, ["mac-x", "mac-y"]);
    assert!(producer.discover_devices().records.is_empty());
}

#[test]
fn an_older_revision_ledger_refuses_to_overwrite_a_missing_deletion_snapshot() {
    let root = Root::new();
    let first = store_for(&root, "deleter");
    first.write_device(&device("mac-x", 1), &[]).unwrap();
    first.delete_device("mac-x", false).unwrap();
    let deletion_path = first.status().deletions_root.join(writer_filename_for_id("deleter").unwrap());
    first.close();
    let ledger_path = first.status().revision_ledger_path;
    let mut ledger = read_json(&ledger_path);
    ledger.as_object_mut().unwrap().shift_remove("deletions");
    std::fs::write(&ledger_path, ledger.to_string()).unwrap();
    std::fs::remove_file(&deletion_path).unwrap();
    let restarted = store_for(&root, "deleter");
    assert_eq!(restarted.delete_device("mac-y", false).unwrap_err().code, "deletion_snapshot_unavailable");
    assert!(!deletion_path.exists());
}

#[test]
fn malformed_deletion_documents_never_hide_a_valid_device() {
    let root = Root::new();
    let store = store_for(&root, "writer-a");
    store.write_device(&device("mac-a", 7), &[]).unwrap();
    let path = store.status().deletions_root.join(writer_filename_for_id("writer-b").unwrap());
    let doc = json!({ "schemaVersion": 1, "kind": "device-deletions", "writerId": "writer-b",
        "revision": { "counter": 1, "writerId": "writer-b" },
        "deletions": [{ "targetDeviceId": "mac-a", "targetDeviceRevision": -1 }] });
    std::fs::write(path, doc.to_string()).unwrap();
    let discovered = store.discover_devices();
    assert_eq!(ids(&discovered.records), ["mac-a"]);
}

#[test]
fn identical_semantic_snapshots_skip_writes_while_changes_and_heartbeat_advance() {
    let root = Root::new();
    let (clock, now) = fixed_clock(ms("2026-09-06T10:00:00.000Z"));
    let store = IcloudSyncStore::new(StoreOptions { now, stale_after_ms: 10_000, ..options(&root, "writer-a") });
    let initial = device("mac-a", 1);
    let first = store.write_device(&initial, &[]).unwrap();
    let target = store.status().devices_root.join(device_filename_for_id("mac-a").unwrap());
    let first_raw = read_json(&target);
    let stamp = |c: &AtomicI64| json!(crate::normalize::iso(c.load(Ordering::SeqCst)));

    clock.fetch_add(1_000, Ordering::SeqCst);
    let mut freshness = initial.clone();
    freshness["updatedAt"] = stamp(&clock);
    freshness["receivedAt"] = stamp(&clock);
    let skipped = store.write_device(&freshness, &[]).unwrap();
    assert_eq!(first.document.revision, 1);
    assert!(skipped.skipped);
    assert_eq!(skipped.document.device_id, "mac-a");
    assert_eq!(skipped.document.revision, 1);
    assert_eq!(today_tokens(&skipped.document.record), 1);
    assert_eq!(read_json(&target)["revision"], first_raw["revision"]);

    clock.fetch_add(100, Ordering::SeqCst);
    let mut meaningful = freshness.clone();
    meaningful["today"]["totalTokens"] = json!(2);
    meaningful["today"]["clients"] = json!({ "codex": 2 });
    let changed = store.write_device(&meaningful, &[]).unwrap();
    assert!(!changed.skipped);
    assert_eq!(changed.document.revision, 2);

    clock.fetch_add(5_001, Ordering::SeqCst);
    let mut heartbeat = meaningful.clone();
    heartbeat["updatedAt"] = stamp(&clock);
    heartbeat["receivedAt"] = stamp(&clock);
    let beat = store.write_device(&heartbeat, &[]).unwrap();
    assert!(!beat.skipped);
    assert_eq!(beat.document.revision, 3);
    assert_eq!(beat.document.record["updatedAt"], heartbeat["updatedAt"]);
}

#[test]
fn an_unchanged_device_is_republished_when_its_file_disappears_or_is_invalid() {
    let root = Root::new();
    let store = IcloudSyncStore::new(StoreOptions { stale_after_ms: 600_000, ..options(&root, "") });
    let snapshot = device("mac-a", 42);
    let mut published = store.write_device(&snapshot, &[]).unwrap();
    let target = store.paths().rs.devices_root.join(device_filename_for_id("mac-a").unwrap());
    for corrupt in [false, true] {
        if corrupt {
            std::fs::write(&target, "{}").unwrap();
        } else {
            std::fs::remove_file(&target).unwrap();
        }
        let replacement = store.write_device(&snapshot, &[]).unwrap();
        assert!(!replacement.skipped);
        assert!(replacement.document.revision > published.document.revision);
        assert_eq!(read_json(&target)["revision"], replacement.document.revision);
        published = replacement;
    }
}

#[test]
fn oversized_documents_are_rejected_and_keep_last_good_data() {
    let root = Root::new();
    let store = store_for(&root, "writer-a");
    store.write_device(&device("mac-a", 5), &[]).unwrap();
    let target = store.status().devices_root.join(device_filename_for_id("mac-a").unwrap());
    std::fs::write(&target, " ".repeat(MAX_ICLOUD_DOCUMENT_BYTES + 1)).unwrap();
    let discovered = store.discover_devices();
    assert_eq!(today_tokens(&discovered.records[0]), 5);
    assert!(discovered.errors.iter().any(|e| e.category == "document-too-large"));
    // Oversized writes are rejected before creating a temporary file.
    let dir = root.path.join("atomic");
    let error = atomic_write_json(&RealFs, &dir.join("big.json"), &json!("x".repeat(64)), 16).unwrap_err();
    assert_eq!(error.code, "document_too_large");
    assert!(!dir.exists());
}

#[test]
fn atomic_writes_are_private_and_leave_no_temporary_files() {
    let root = Root::new();
    let target = root.path.join("atomic").join("doc.json");
    atomic_write_json(&RealFs, &target, &json!({ "a": 1 }), 1024).unwrap();
    atomic_write_json(&RealFs, &target, &json!({ "a": 2 }), 1024).unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"a\":2}\n");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read_dir(target.parent().unwrap()).unwrap().count(), 1);
    let fs = FaultFs::default();
    *fs.fail_rename_suffix.lock().unwrap() = Some("doc.json".into());
    assert_eq!(atomic_write_json(&fs, &target, &json!({ "a": 3 }), 1024).unwrap_err().code, "EIO");
    assert_eq!(std::fs::read_dir(target.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn device_write_and_read_preserve_the_normalized_multi_account_signal() {
    let root = Root::new();
    let writer = store_for(&root, "multi-writer");
    let reader = store_for(&root, "multi-reader");
    let mut record = device("multi-device", 1);
    record["limits"] = json!({ "multiAccountProviders": ["deepseek", "unknown", "deepseek"], "providers": [] });
    writer.write_device(&record, &[]).unwrap();
    let discovered = reader.discover_devices();
    assert_eq!(discovered.records[0]["limits"]["multiAccountProviders"], json!(["deepseek"]));
}

fn ranged(tokens: u64, title: Option<&str>) -> Value {
    let mut record = device("mac-a", 1);
    let mut session = json!({ "client": "claude", "sessionId": "s", "totalTokens": tokens, "projectLabel": "Project" });
    if let Some(title) = title {
        session["title"] = json!(title);
    }
    record["periodWindows"] =
        json!({ "today": { "key": "2026-09-06", "endsAt": "2026-09-07T00:00:00.000Z" }, "timeZone": "UTC" });
    record["nativeRangeWindows"] = json!({ "yesterday": { "start": "2026-09-05", "end": "2026-09-05" } });
    record["nativeRanges"] = json!({ "yesterday": { "totalTokens": tokens, "sessions": { "claude:s": session } } });
    record
}

#[test]
fn selected_range_pages_are_bound_to_the_visible_device_revision() {
    let root = Root::new();
    let first = store_for(&root, "writer-a");
    let second = store_for(&root, "writer-b");
    let record = ranged(10, Some("local only"));
    let first_write = first.write_device(&record, &[]).unwrap();
    second.discover_devices();
    let window = record["nativeRangeWindows"]["yesterday"].clone();
    let rev1 = first_write.document.revision.to_string();
    assert_eq!(Value::Object(second.fixed_range_revisions()), json!({ "mac-a": rev1 }));
    let initial = second.read_fixed_range("mac-a", "yesterday", &window, &rev1).unwrap();
    assert_eq!(initial["totalTokens"], 10);
    assert_eq!(initial["sessions"]["claude:s"]["title"], "");
    assert_eq!(initial["projects"]["project"]["tokens"], 10);

    let mut next = record.clone();
    next["nativeRanges"] = json!({ "yesterday": { "totalTokens": 20, "sessions": {} } });
    let second_write = first.write_device(&next, &[]).unwrap();
    let rev2 = second_write.document.revision.to_string();
    assert!(second_write.document.revision > first_write.document.revision);
    assert_eq!(second.read_fixed_range("mac-a", "yesterday", &window, &rev1).unwrap()["totalTokens"], 10);
    second.discover_devices();
    assert!(second.read_fixed_range("mac-a", "yesterday", &window, &rev1).is_none());
    assert_eq!(second.read_fixed_range("mac-a", "yesterday", &window, &rev2).unwrap()["totalTokens"], 20);
    second.delete_device("mac-a", false).unwrap();
    assert!(second.read_fixed_range("mac-a", "yesterday", &window, &rev2).is_none());
    assert!(second.fixed_range_revisions().is_empty());
}

#[test]
fn an_interrupted_range_publication_leaves_the_previous_revision_readable() {
    let root = Root::new();
    let fs = Arc::new(FaultFs::default());
    let first = store_with(&root, "writer-a", fs.clone());
    let second = store_for(&root, "writer-b");
    let ranges_dir = root.rs_root().join("fixed-ranges");
    let range_files = || {
        let mut names: Vec<String> = std::fs::read_dir(&ranges_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let indexes = || range_files().into_iter().filter(|n| n.ends_with("-index.json")).collect::<Vec<_>>();
    *fs.fail_rename_suffix.lock().unwrap() = Some("-index.json".into());
    let partial = first.write_device(&ranged(5, None), &[]).unwrap();
    assert!(!partial.document.fixed_ranges);
    assert!(indexes().is_empty());
    let orphan = range_files()[0].clone();
    assert!(orphan.contains("-sha256-"));
    *fs.fail_rename_suffix.lock().unwrap() = None;

    let record = ranged(10, None);
    let written = first.write_device(&record, &[]).unwrap();
    let revision = written.document.revision.to_string();
    let window = record["nativeRangeWindows"]["yesterday"].clone();
    second.discover_devices();
    let published = range_files();
    let published_indexes = indexes();
    assert!(!published.contains(&orphan));
    *fs.fail_rename_into.lock().unwrap() = Some("devices".into());
    assert!(first.write_device(&ranged(20, None), &[]).is_err());
    assert_eq!(indexes(), published_indexes);
    assert!(published.iter().all(|f| range_files().contains(f)));
    let failed_page = range_files().into_iter().find(|f| !published.contains(f)).unwrap();
    assert!(failed_page.contains("-sha256-"));
    assert_eq!(Value::Object(second.fixed_range_revisions()), json!({ "mac-a": revision }));
    let retained = second.read_fixed_range("mac-a", "yesterday", &window, &revision).unwrap();
    assert_eq!(retained["totalTokens"], 10);
    assert_eq!(retained["sessions"]["claude:s"]["totalTokens"], 10);
    assert_eq!(retained["projects"]["project"]["tokens"], 10);
    *fs.fail_rename_into.lock().unwrap() = None;
    let retried = first.write_device(&ranged(30, None), &[]).unwrap();
    assert!(!range_files().contains(&failed_page));
    second.discover_devices();
    let rev = retried.document.revision.to_string();
    assert_eq!(second.read_fixed_range("mac-a", "yesterday", &window, &rev).unwrap()["totalTokens"], 30);
}

// ----- namespacing ---------------------------------------------------------

fn write_upstream_device(root: &Root, id: &str, tokens: u64, revision: u64, updated_at: &str) {
    let mut record = device(id, tokens);
    record["updatedAt"] = json!(updated_at);
    record["receivedAt"] = json!(updated_at);
    let dir = root.upstream_root().join("devices");
    std::fs::create_dir_all(&dir).unwrap();
    let doc = json!({ "schemaVersion": 1, "kind": "device", "deviceId": id, "revision": revision,
        "updatedAt": updated_at, "record": record });
    std::fs::write(dir.join(device_filename_for_id(id).unwrap()), doc.to_string()).unwrap();
}

#[test]
fn upstream_records_are_read_but_never_written() {
    let root = Root::new();
    write_upstream_device(&root, "upstream-mac", 9, 4, "2026-09-06T10:00:00.000Z");
    let store = store_for(&root, "writer-a");
    store.write_device(&device("rs-mac", 3), &[]).unwrap();
    let discovered = store.discover_devices();
    assert_eq!(ids(&discovered.records), ["rs-mac", "upstream-mac"]);
    let upstream_files = |sub: &str| std::fs::read_dir(root.upstream_root().join(sub)).map_or(0, |d| d.count());

    // An upstream tombstone hides only the upstream record.
    let deletions = root.upstream_root().join("deletions");
    std::fs::create_dir_all(&deletions).unwrap();
    let tomb = json!({ "schemaVersion": 1, "kind": "device-deletions", "writerId": "peer",
        "revision": { "counter": 1, "writerId": "peer" }, "updatedAt": "",
        "deletions": [{ "targetDeviceId": "upstream-mac", "targetDeviceRevision": 4 },
                      { "targetDeviceId": "rs-mac", "targetDeviceRevision": 99 }] });
    std::fs::write(deletions.join(writer_filename_for_id("peer").unwrap()), tomb.to_string()).unwrap();
    assert_eq!(ids(&store.discover_devices().records), ["rs-mac"]);
    std::fs::remove_file(deletions.join(writer_filename_for_id("peer").unwrap())).unwrap();
    let fresh = store_for(&root, "writer-a");
    assert_eq!(fresh.discover_devices().records.len(), 2);

    // Deleting an upstream device tombstones it in the rewrite's own snapshot.
    fresh.delete_device("upstream-mac", false).unwrap();
    assert_eq!(ids(&fresh.discover_devices().records), ["rs-mac"]);
    let own = read_json(&fresh.status().deletions_root.join(writer_filename_for_id("writer-a").unwrap()));
    assert!(own["deletions"].as_array().unwrap().iter().any(|e| e["targetDeviceId"] == "upstream-mac"
        && e["namespace"] == "sync-v1"
        && e["targetDeviceRevision"] == 4));
    assert_eq!(upstream_files("devices"), 1);
    assert_eq!(upstream_files("deletions"), 0);
    assert!(!root.upstream_root().join("subscriptions").exists());
    assert!(!root.upstream_root().join("fixed-ranges").exists());
    // A newer upstream publication reappears.
    write_upstream_device(&root, "upstream-mac", 11, 5, "2026-09-06T11:00:00.000Z");
    assert_eq!(ids(&fresh.discover_devices().records), ["rs-mac", "upstream-mac"]);
}

#[test]
fn the_same_device_in_both_namespaces_shows_the_newer_record() {
    let root = Root::new();
    write_upstream_device(&root, "mac-a", 9, 7, "2026-09-06T09:00:00.000Z");
    let store = store_for(&root, "writer-a");
    store.write_device(&device("mac-a", 3), &[]).unwrap();
    let discovered = store.discover_devices();
    assert_eq!(discovered.records.len(), 1);
    assert_eq!(today_tokens(&discovered.records[0]), 3);
    write_upstream_device(&root, "mac-a", 9, 8, "2026-09-06T12:00:00.000Z");
    assert_eq!(today_tokens(&store.discover_devices().records[0]), 9);
}

#[test]
fn the_revision_ledger_uses_an_rs_prefixed_name() {
    let root = Root::new();
    let store = store_for(&root, "writer-a");
    store.write_device(&device("mac-a", 1), &[]).unwrap();
    let ledger = store.status().revision_ledger_path;
    let name = ledger.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("rs-icloud-revisions-"), "{name}");
    assert!(ledger.starts_with(&root.path));
    assert_eq!(read_json(&ledger)["devices"]["mac-a"], 1);
}

// ----- runtime -------------------------------------------------------------

fn live_record(id: &str, tokens: u64) -> Value {
    let now = chrono::Local::now();
    let stamp = crate::normalize::iso(chrono::Utc::now().timestamp_millis());
    let period = json!({ "totalTokens": tokens, "clients": { "codex": tokens } });
    json!({ "deviceId": id, "hostname": id, "platform": "darwin-arm64", "updatedAt": stamp, "receivedAt": stamp,
        "today": period, "month": period, "allTime": period, "historyAvailable": true,
        "history": { "daily": [{ "date": now.format("%Y-%m-%d").to_string(), "tokens": tokens }], "monthly": [], "summary": {} } })
}

fn wait_for(label: &str, predicate: impl Fn() -> bool) {
    for _ in 0..3000 {
        if predicate() {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("timed out waiting for {label}");
}

fn runtime_options(store: Arc<IcloudSyncStore>) -> RuntimeOptions {
    RuntimeOptions { debounce_ms: 5, reconcile_ms: 0, watch_poll_ms: 10, ..RuntimeOptions::new(store) }
}

fn total(stats: &Option<Value>) -> u64 {
    stats.as_ref().and_then(|s| s.pointer("/periods/today/totalTokens")).and_then(Value::as_u64).unwrap_or(0)
}

#[test]
fn runtime_watches_debounces_aggregates_and_keeps_state_visible() {
    let root = Root::new();
    let store = Arc::new(store_for(&root, "mac-a"));
    let published = Arc::new(Mutex::new(Vec::new()));
    let sink = published.clone();
    let runtime = IcloudSyncRuntime::new(RuntimeOptions {
        on_stats: Some(Arc::new(move |s: &Value| sink.lock().unwrap().push(s.clone()))),
        ..runtime_options(store.clone())
    });
    let status = runtime.start();
    assert_eq!(status.state, "available");
    assert!(runtime.write_device(&live_record("mac-a", 10), &[]).wait());
    assert_eq!(total(&runtime.stats()), 10);
    wait_for("watcher", || runtime.status().watcher == "active");
    store_for(&root, "mac-b").write_device(&live_record("mac-b", 5), &[]).unwrap();
    wait_for("watched remote device", || total(&runtime.stats()) == 15);
    assert_eq!(runtime.devices().len(), 2);
    assert_eq!(runtime.status().device_count, 2);
    assert!(!published.lock().unwrap().is_empty());
    runtime.stop();
    runtime.stop();
    assert_eq!(runtime.status().state, "stopped");
    assert!(store.is_closed());
    assert!(!runtime.write_device(&live_record("mac-a", 11), &[]).wait());
    assert_eq!(runtime.devices().len(), 2, "last-good records survive stop");
}

#[test]
fn runtime_stats_carry_the_built_in_history_fields() {
    let root = Root::new();
    let store = Arc::new(store_for(&root, "mac-a"));
    store_for(&root, "mac-b").write_device(&live_record("mac-b", 7), &[]).unwrap();
    let enabled = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let flag = enabled.clone();
    let runtime = IcloudSyncRuntime::new(RuntimeOptions {
        history_enabled: Arc::new(move || flag.load(std::sync::atomic::Ordering::SeqCst)),
        ..runtime_options(store)
    });
    runtime.start();
    let stats = runtime.stats().unwrap();
    assert_eq!(stats["historyPreview"]["daily"][0]["tokens"], 7);
    assert_eq!(stats["historyRevision"].as_str().map(str::len), Some(16));
    assert_eq!(runtime.history()["summary"]["totalTokens"], 0, "no monthly rows");
    assert_eq!(runtime.history()["daily"][0]["tokens"], 7);
    let device_revision = stats["deviceHistoryRevision"].clone();
    enabled.store(false, std::sync::atomic::Ordering::SeqCst);
    runtime.reconcile();
    let stats = runtime.stats().unwrap();
    assert_eq!(stats["historyPreview"]["daily"], json!([]));
    assert_eq!(stats["deviceHistoryRevision"], device_revision, "the device revision covers every record");
    runtime.stop();
}

#[test]
fn runtime_publishes_the_latest_queued_snapshot_while_local_stats_stay_live() {
    let root = Root::new();
    let store = Arc::new(store_for(&root, "mac-a"));
    let runtime = IcloudSyncRuntime::new(RuntimeOptions {
        device_publish_interval_ms: ICLOUD_DEVICE_PUBLISH_INTERVAL_MS_FOR_TEST,
        ..runtime_options(store.clone())
    });
    runtime.start();
    assert!(runtime.write_device(&live_record("mac-a", 1), &[]).wait());
    let superseded = runtime.write_device(&live_record("mac-a", 2), &[]);
    assert_eq!(total(&runtime.stats()), 2, "the local overlay is live before publication");
    let latest = runtime.write_device(&live_record("mac-a", 3), &[]);
    assert_eq!(total(&runtime.stats()), 3);
    assert!(!superseded.wait());
    assert!(latest.wait());
    let discovered = store_for(&root, "reader").discover_devices();
    assert_eq!(today_tokens(&discovered.records[0]), 3);
    assert_eq!(discovered.documents[0].revision, 2);
    runtime.stop();
}

const ICLOUD_DEVICE_PUBLISH_INTERVAL_MS_FOR_TEST: u64 = 150;

#[test]
fn a_cached_tombstone_hides_the_local_overlay_until_a_newer_revision_publishes() {
    let root = Root::new();
    let store = Arc::new(store_for(&root, "mac-a"));
    let runtime = IcloudSyncRuntime::new(runtime_options(store.clone()));
    runtime.start();
    assert!(runtime.write_device(&live_record("mac-a", 4), &[]).wait());
    store_for(&root, "peer").delete_device("mac-a", false).unwrap();
    runtime.reconcile();
    assert_eq!(total(&runtime.stats()), 0);
    assert!(runtime.write_device(&live_record("mac-a", 6), &[]).wait());
    assert_eq!(total(&runtime.stats()), 6);
    runtime.stop();
}

#[test]
fn runtime_retains_the_last_good_aggregate_when_icloud_disappears() {
    let root = Root::new();
    let store = Arc::new(store_for(&root, "mac-a"));
    store_for(&root, "mac-b").write_device(&live_record("mac-b", 7), &[]).unwrap();
    let runtime = IcloudSyncRuntime::new(runtime_options(store.clone()));
    runtime.start();
    assert_eq!(total(&runtime.stats()), 7);
    // Rename (atomic) rather than delete: the runtime may be listing it.
    std::fs::rename(root.cloud(), root.path.join("gone")).unwrap();
    runtime.reconcile();
    assert_eq!(total(&runtime.stats()), 7);
    assert_eq!(runtime.status().availability, "unavailable");
    runtime.stop();
}

#[test]
fn an_unavailable_root_does_not_hide_a_collected_record_after_a_failed_write() {
    let root = Root::new();
    std::fs::remove_dir_all(root.cloud()).unwrap();
    let errors = Arc::new(Mutex::new(Vec::new()));
    let sink = errors.clone();
    let runtime = IcloudSyncRuntime::new(RuntimeOptions {
        on_error: Some(Arc::new(move |e: &IcloudError| sink.lock().unwrap().push(e.code.clone()))),
        ..runtime_options(Arc::new(store_for(&root, "mac-a")))
    });
    runtime.start();
    assert!(!runtime.write_device(&live_record("mac-a", 8), &[]).wait());
    assert_eq!(total(&runtime.stats()), 8);
    assert_eq!(errors.lock().unwrap().as_slice(), ["icloud-drive-not-found"]);
    runtime.stop();
}

#[test]
fn a_successful_reconciliation_clears_the_current_error() {
    let root = Root::new();
    let store = Arc::new(store_for(&root, "mac-a"));
    let runtime = IcloudSyncRuntime::new(runtime_options(store.clone()));
    runtime.start();
    let bad = store.status().devices_root.join(device_filename_for_id("broken").unwrap());
    std::fs::write(&bad, "{").unwrap();
    runtime.reconcile();
    assert_eq!(runtime.status().last_error_category, "invalid-json");
    std::fs::remove_file(&bad).unwrap();
    runtime.reconcile();
    assert_eq!(runtime.status().last_error_category, "");
    runtime.stop();
}

#[test]
fn runtime_manual_deletion_refuses_a_live_device_while_internal_cleanup_works() {
    let root = Root::new();
    let store = Arc::new(IcloudSyncStore::new(StoreOptions { stale_after_ms: 600_000, ..options(&root, "mac-a") }));
    store_for(&root, "mac-b").write_device(&live_record("mac-b", 2), &[]).unwrap();
    let runtime = IcloudSyncRuntime::new(runtime_options(store.clone()));
    runtime.start();
    assert_eq!(runtime.delete_device("mac-b").unwrap_err().code, "device_not_stale");
    assert_eq!(runtime.status().last_error_category, "device_not_stale");
    // Internal identity cleanup (retired ids) is unconditional.
    assert!(runtime.write_device(&live_record("mac-a", 1), &["mac-b".into()]).wait());
    runtime.reconcile();
    assert_eq!(ids(&runtime.devices()), ["mac-a"]);
    runtime.stop();
    assert_eq!(runtime.delete_device("mac-b").unwrap_err().code, "icloud_stopped");
}

#[test]
fn an_explicit_empty_subscription_snapshot_publishes_an_authoritative_clear() {
    let root = Root::new();
    let store = Arc::new(store_for(&root, "mac-a"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let runtime = IcloudSyncRuntime::new(RuntimeOptions {
        on_subscriptions: Some(Arc::new(move |d: &Value| sink.lock().unwrap().push(d.clone()))),
        ..runtime_options(store)
    });
    runtime.start();
    assert!(runtime.subscriptions().is_none(), "an absent file is not an empty list");
    let saved = runtime.save_subscriptions(&[subscription("one", "codex")], "").unwrap();
    runtime.save_subscriptions(&[], &saved.revision_token).unwrap();
    let current = runtime.subscriptions().unwrap();
    assert_eq!(current["subscriptions"], json!([]));
    assert_eq!(current["revisionToken"], "2:mac-a");
    assert_eq!(seen.lock().unwrap().last().unwrap()["subscriptions"], json!([]));
    let stale = runtime.save_subscriptions(&[subscription("x", "codex")], &saved.revision_token);
    assert_eq!(stale.unwrap_err().code, "stale_write");
    runtime.stop();
}

#[test]
fn identity_handoff_hides_the_former_record_until_cleanup() {
    let root = Root::new();
    let store = Arc::new(store_for(&root, "writer"));
    store.write_device(&live_record("old-id", 5), &[]).unwrap();
    let runtime = IcloudSyncRuntime::new(RuntimeOptions {
        device_id: Some("new-id".into()),
        retired_device_ids: vec!["old-id".into()],
        ..runtime_options(store.clone())
    });
    runtime.start();
    assert_eq!(ids(&runtime.devices()), ["old-id"]);
    assert!(runtime.write_device(&live_record("new-id", 6), &["old-id".into()]).wait());
    assert_eq!(ids(&runtime.devices()), ["new-id"]);
    assert_eq!(total(&runtime.stats()), 6, "no double counting across the handoff");
    runtime.stop();
    let reader = store_for(&root, "reader");
    assert_eq!(ids(&reader.discover_devices().records), ["new-id"]);
}

#[test]
fn merge_by_device_id_prefers_the_local_record() {
    let merged = super::runtime::merge_by_device_id(
        &[json!({ "deviceId": "a", "v": 1 }), json!({ "id": "b" }), json!("junk")],
        Some(&json!({ "deviceId": "a", "v": 2 })),
        true,
    );
    assert_eq!(merged, vec![json!({ "deviceId": "a", "v": 2 }), json!({ "id": "b" })]);
}

#[test]
fn native_watch_events_wake_the_runtime_without_waiting_for_a_poll() {
    let root = Root::new();
    let store = Arc::new(store_for(&root, "mac-a"));
    // A poll interval far beyond the wait below: only a native change event
    // (`fs.watch`) can deliver the remote device in time.
    let runtime = IcloudSyncRuntime::new(RuntimeOptions { watch_poll_ms: 600_000, ..runtime_options(store.clone()) });
    runtime.start();
    assert!(runtime.write_device(&live_record("mac-a", 10), &[]).wait());
    wait_for("watcher", || runtime.status().watcher == "active");
    std::thread::sleep(Duration::from_millis(300));
    store_for(&root, "mac-b").write_device(&live_record("mac-b", 5), &[]).unwrap();
    wait_for("natively watched remote device", || total(&runtime.stats()) == 15);
    runtime.stop();
}
