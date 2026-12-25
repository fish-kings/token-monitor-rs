//! iCloud mode (upstream `startIcloudCollector` in `main.js`): the local
//! device record goes to a file-backed [`IcloudSyncRuntime`] instead of an
//! HTTP Hub, and the runtime's reconciled stats feed the views.
//!
//! The container root is the real iCloud Drive
//! (`~/Library/Mobile Documents/com~apple~CloudDocs`) unless
//! `TOKEN_MONITOR_ICLOUD_ROOT` names another directory. Tests and dev runs
//! always set it; with an override the revision ledger lives inside that
//! directory too, so nothing outside it is written. `TOKEN_MONITOR_DEMO=1`
//! without an override uses a fresh temporary directory and seeds the demo
//! fleet into it (each demo device as its own writer).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use tm_sync::icloud::runtime::{Callback, ICLOUD_DEVICE_PUBLISH_INTERVAL_MS};
use tm_sync::icloud::{IcloudSyncRuntime, IcloudSyncStore, RuntimeOptions, RuntimeStatus, StoreOptions};

/// The container-root override.
pub const ICLOUD_ROOT_ENV: &str = "TOKEN_MONITOR_ICLOUD_ROOT";
/// `staleAfterMs` upstream passes to the store and runtime.
const STALE_AFTER_MS: u64 = 10 * 60 * 1000;

/// `TOKEN_MONITOR_ICLOUD_ROOT`, when set.
pub fn container_override() -> Option<PathBuf> {
    std::env::var_os(ICLOUD_ROOT_ENV).map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// A container root that is not the real iCloud Drive keeps the ledger next
/// to it instead of in Application Support.
fn ledger_in(root: &Path, writer: &str) -> PathBuf {
    root.join(format!(".tm-rs-icloud-revisions-{}.json", tm_sync::icloud::id_hash(writer)))
}

fn store_options(root: Option<&Path>, writer_id: &str) -> StoreOptions {
    let mut options = StoreOptions::new(home(), writer_id);
    options.stale_after_ms = STALE_AFTER_MS;
    if let Some(root) = root {
        options.cloud_docs_root = Some(root.to_path_buf());
        options.revision_ledger_path = Some(ledger_in(root, writer_id));
    }
    options
}

/// What starting needs from the app.
pub struct StartRequest {
    pub device_id: String,
    pub writer_id: String,
    pub retired_device_ids: Vec<String>,
    pub history_enabled: Arc<AtomicBool>,
    /// Demo fleet records to seed into a temporary container.
    pub demo_seed: Option<Vec<Value>>,
    pub generation: u64,
}

/// A started runtime (and the temporary container it owns, in demo mode).
pub struct Started {
    pub runtime: IcloudSyncRuntime,
    pub writer_id: String,
    pub temp_root: Option<PathBuf>,
}

/// `startIcloudCollector`: create and start the runtime (blocking: the
/// first discovery may take up to `DISCOVERY_WAIT_MS`).
pub fn start(request: StartRequest, on_stats: Callback<Value>, on_status: Callback<RuntimeStatus>) -> Started {
    let temp_root = match (container_override(), &request.demo_seed) {
        (None, Some(_)) => {
            let dir =
                std::env::temp_dir().join(format!("tm-rs-demo-icloud-{}-{}", std::process::id(), request.generation));
            let _ = std::fs::create_dir_all(&dir);
            Some(dir)
        }
        _ => None,
    };
    let root = container_override().or_else(|| temp_root.clone());
    if let (Some(root), Some(records)) = (&root, &request.demo_seed) {
        seed_demo_fleet(root, records);
    }
    let writer_id = request.writer_id.clone();
    let store = Arc::new(IcloudSyncStore::new(store_options(root.as_deref(), &request.writer_id)));
    let mut options = RuntimeOptions::new(store);
    options.device_id = Some(request.device_id.clone());
    options.retired_device_ids = request.retired_device_ids;
    options.stale_after_ms = STALE_AFTER_MS;
    // The demo publishes at once so the first screenshot shows this Mac.
    options.device_publish_interval_ms =
        if request.demo_seed.is_some() { 0 } else { ICLOUD_DEVICE_PUBLISH_INTERVAL_MS };
    let history = request.history_enabled;
    options.history_enabled = Arc::new(move || history.load(Ordering::Relaxed));
    options.on_stats = Some(on_stats);
    options.on_status = Some(on_status);
    let runtime = IcloudSyncRuntime::new(options);
    runtime.start();
    Started { runtime, writer_id, temp_root }
}

/// Write each demo device as its own writer into the temporary container.
fn seed_demo_fleet(root: &Path, records: &[Value]) {
    for record in records {
        let Some(id) = record["deviceId"].as_str() else { continue };
        let mut options = store_options(Some(root), id);
        options.read_upstream = false;
        let store = IcloudSyncStore::new(options);
        let _ = store.write_device(record, &[]);
        store.close();
    }
}

/// Stop the runtime and remove a temporary container (blocking).
pub fn stop(started: Started) {
    started.runtime.stop();
    if let Some(root) = started.temp_root {
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loopback-free: two writers share a temporary container; each sees
    /// the other, and a tombstone hides a stale device. Never touches the
    /// real iCloud Drive (explicit root).
    #[::core::prelude::v1::test]
    fn two_writers_share_a_temporary_container() {
        let root = std::env::temp_dir().join(format!("tm-rs-icloud-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let now = chrono::Utc::now();
        let at = |minutes: i64| (now - chrono::Duration::minutes(minutes)).to_rfc3339();
        let record = |id: &str, updated: String| {
            serde_json::json!({ "deviceId": id, "hostname": id, "platform": "darwin-arm64", "updatedAt": updated,
                "today": { "totalTokens": 5 }, "month": { "totalTokens": 5 }, "allTime": { "totalTokens": 5 } })
        };
        let peer = IcloudSyncStore::new(store_options(Some(&root), "peer"));
        peer.write_device(&record("peer", at(0)), &[]).unwrap();
        peer.close();
        // Written an hour ago (the store stamps `receivedAt` with its clock).
        let mut old_options = store_options(Some(&root), "old");
        let past = (now - chrono::Duration::minutes(60)).timestamp_millis();
        old_options.now = Arc::new(move || past);
        let old = IcloudSyncStore::new(old_options);
        old.write_device(&record("old", at(60)), &[]).unwrap();
        old.close();

        let store = Arc::new(IcloudSyncStore::new(store_options(Some(&root), "me")));
        let mut options = RuntimeOptions::new(store);
        options.device_id = Some("me".into());
        options.stale_after_ms = STALE_AFTER_MS;
        let runtime = IcloudSyncRuntime::new(options);
        let status = runtime.start();
        assert!(status.supported);
        assert!(runtime.write_device(&record("me", at(0)), &[]).wait());
        let stats = runtime.reconcile().expect("stats");
        let ids: Vec<&str> =
            stats["devices"].as_array().unwrap().iter().filter_map(|d| d["deviceId"].as_str()).collect();
        assert!(ids.contains(&"me") && ids.contains(&"peer") && ids.contains(&"old"), "{ids:?}");
        let target = crate::sync::removal::Target::Icloud(runtime.clone());
        assert_eq!(target.delete("peer").unwrap_err(), "device_not_stale");
        assert_eq!(target.delete("old"), Ok(()));
        let stats = target.read_stats().expect("stats");
        let ids: Vec<&str> =
            stats["devices"].as_array().unwrap().iter().filter_map(|d| d["deviceId"].as_str()).collect();
        assert!(!ids.contains(&"old"), "{ids:?}");
        assert_eq!(runtime.status().state, "available");
        runtime.stop();
        assert_eq!(target.delete("peer").unwrap_err(), "icloud_stopped");
        let _ = std::fs::remove_dir_all(&root);
    }
}
