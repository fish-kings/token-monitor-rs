//! `createIcloudSyncStore`: discovery, device publication, tombstones,
//! subscription snapshots and fixed-range pages over the iCloud container.
//!
//! Upstream serializes mutations on promise queues; here each lane is a mutex
//! and a gate counts accepted mutations so [`IcloudSyncStore::close`] can
//! refuse new ones and drain the accepted ones.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use serde_json::{Map, Value, json};

use super::documents::*;
use super::fsio::*;
use super::{
    CONTENT_FIXED_RANGES, DEFAULT_STALE_AFTER_MS, ICLOUD_SCHEMA_VERSION, MAX_DELETIONS_PER_WRITER,
    MAX_DEVICE_ID_LENGTH, MAX_FIXED_RANGE_FILE_BYTES, MAX_ICLOUD_DOCUMENT_BYTES, MAX_REVISION_LEDGER_BYTES,
    MAX_WRITER_ID_LENGTH, SUBSCRIPTION_SCHEMA_VERSION,
};
use crate::fixed_range::{
    FIXED_RANGE_PAGE_BYTES, admit_fixed_range_index, admit_fixed_range_page, decode_fixed_range_period,
    encode_fixed_range_snapshot, page_json, ranges_match_device_day,
};
use crate::interval::{json_number, stale_after_ms_for_sync_upload};
use crate::normalize::iso;

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// `createIcloudSyncStore(options)`.
#[derive(Clone)]
pub struct StoreOptions {
    /// Logical product platform (`darwin` is the only supported one).
    pub platform: String,
    pub home: PathBuf,
    /// The iCloud Drive root. `None` resolves to the real container under
    /// `home`; tests must always pass a temporary directory.
    pub cloud_docs_root: Option<PathBuf>,
    pub writer_id: String,
    pub revision_ledger_path: Option<PathBuf>,
    pub stale_after_ms: u64,
    pub now: Clock,
    pub fs: Arc<dyn FsApi>,
    /// Read upstream's `sync-v1` records (read-only).
    pub read_upstream: bool,
    pub normalize_subscription: SubscriptionNormalizer,
}

impl StoreOptions {
    pub fn new(home: impl Into<PathBuf>, writer_id: impl Into<String>) -> Self {
        Self {
            platform: host_platform().into(),
            home: home.into(),
            cloud_docs_root: None,
            writer_id: writer_id.into(),
            revision_ledger_path: None,
            stale_after_ms: DEFAULT_STALE_AFTER_MS,
            now: Arc::new(|| chrono::Utc::now().timestamp_millis()),
            fs: real_fs(),
            read_upstream: true,
            normalize_subscription: default_subscription_normalizer,
        }
    }
}

/// The rewrite's revision ledger path (`defaultRevisionLedgerPath` with an
/// `rs-` prefix so upstream's ledger is never touched).
pub fn default_revision_ledger_path(home: &Path, writer_id: &str) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join("Token Monitor")
        .join(format!("rs-icloud-revisions-{}.json", id_hash(writer_id)))
}

/// `store.status()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreStatus {
    pub supported: bool,
    pub available: bool,
    pub state: String,
    pub reason: String,
    pub root: String,
    pub sync_root: PathBuf,
    pub devices_root: PathBuf,
    pub subscriptions_root: PathBuf,
    pub deletions_root: PathBuf,
    pub revision_ledger_path: PathBuf,
    pub last_error_category: String,
}

/// A discovery error (`{category, filename?}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryError {
    pub category: String,
    pub filename: Option<String>,
}

impl DiscoveryError {
    fn new(category: &str) -> Self {
        Self { category: category.into(), filename: None }
    }
}

/// `discoverDevices()` result.
#[derive(Debug, Clone)]
pub struct DiscoveredDevices {
    pub records: Vec<Value>,
    pub documents: Vec<DeviceDocument>,
    pub status: StoreStatus,
    pub errors: Vec<DiscoveryError>,
}

/// `writeDevice()` result.
#[derive(Debug, Clone)]
pub struct WrittenDevice {
    pub document: DeviceDocument,
    pub skipped: bool,
    pub visible: bool,
}

/// `deleteDevice()` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedDevice {
    pub device_id: String,
    pub target_device_revision: u64,
}

/// `discoverSubscriptions()` / `writeSubscriptions()` result.
#[derive(Debug, Clone)]
pub struct DiscoveredSubscriptions {
    pub documents: Vec<SubscriptionDocument>,
    pub winner: Option<SubscriptionDocument>,
    pub revision_token: String,
    pub status: StoreStatus,
    pub errors: Vec<DiscoveryError>,
    /// Set by `writeSubscriptions`.
    pub written: Option<SubscriptionDocument>,
}

#[derive(Debug, Clone)]
struct DeviceEntry {
    ns: Namespace,
    filename: String,
    document: DeviceDocument,
}

struct State {
    devices: Vec<DeviceEntry>,
    deletions: Vec<(Namespace, String, DeletionDocument)>,
    subscriptions: Vec<(String, SubscriptionDocument)>,
    last_paths: PathLayout,
    last_error: Option<String>,
    path_status_override: Option<(PathBuf, String, String)>,
    ledger: RevisionLedger,
    ledger_loaded: bool,
    last_device_fingerprint: Option<String>,
    last_device_write_at: Option<i64>,
    publishing_subscription: bool,
}

struct Gate {
    accepting: bool,
    in_flight: usize,
}

/// The iCloud sync store.
pub struct IcloudSyncStore {
    options: StoreOptions,
    writer_id: String,
    revision_ledger_path: PathBuf,
    state: Mutex<State>,
    gate: Mutex<Gate>,
    gate_cv: Condvar,
    device_lane: Mutex<()>,
    subscription_lane: Mutex<()>,
    ledger_lane: Mutex<()>,
    recovery_lane: Mutex<()>,
}

struct MutationGuard<'a>(&'a IcloudSyncStore);

impl Drop for MutationGuard<'_> {
    fn drop(&mut self) {
        let mut gate = lock(&self.0.gate);
        gate.in_flight -= 1;
        self.0.gate_cv.notify_all();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn err(code: &str, message: &str) -> IcloudError {
    IcloudError::new(code, message)
}

fn dirs(paths: &PathLayout, ns: Namespace) -> &NamespaceDirs {
    match ns {
        Namespace::Rs => &paths.rs,
        Namespace::Upstream => &paths.upstream,
    }
}

fn parse_ms(value: Option<&Value>) -> Option<i64> {
    let ms = crate::normalize::timestamp_ms(value);
    (ms != 0).then_some(ms)
}

fn stem(filename: &str) -> &str {
    filename.strip_suffix(".json").unwrap_or(filename)
}

fn range_file(dirs: &NamespaceDirs, filename: &str, revision: u64, part: &str) -> PathBuf {
    dirs.fixed_ranges_root.join(format!("{}-{revision}-{part}.json", stem(filename)))
}

fn content_range_file(dirs: &NamespaceDirs, filename: &str, hash: &str) -> PathBuf {
    dirs.fixed_ranges_root.join(format!("{}-sha256-{hash}.json", stem(filename)))
}

struct RangeIndex {
    ranges: Map<String, Value>,
    page_hashes: Option<Vec<String>>,
}

impl IcloudSyncStore {
    /// `createIcloudSyncStore(options)`.
    pub fn new(options: StoreOptions) -> Self {
        let writer_id = Some(clean_id_str(&options.writer_id, MAX_WRITER_ID_LENGTH))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown-writer".into());
        let revision_ledger_path = options
            .revision_ledger_path
            .clone()
            .unwrap_or_else(|| default_revision_ledger_path(&options.home, &writer_id));
        let last_paths = PathLayout::new(&options.platform, &options.home, options.cloud_docs_root.as_deref());
        let options = StoreOptions {
            stale_after_ms: if options.stale_after_ms > 0 { options.stale_after_ms } else { DEFAULT_STALE_AFTER_MS },
            ..options
        };
        Self {
            options,
            writer_id,
            revision_ledger_path,
            state: Mutex::new(State {
                devices: Vec::new(),
                deletions: Vec::new(),
                subscriptions: Vec::new(),
                last_paths,
                last_error: None,
                path_status_override: None,
                ledger: RevisionLedger::default(),
                ledger_loaded: false,
                last_device_fingerprint: None,
                last_device_write_at: None,
                publishing_subscription: false,
            }),
            gate: Mutex::new(Gate { accepting: true, in_flight: 0 }),
            gate_cv: Condvar::new(),
            device_lane: Mutex::new(()),
            subscription_lane: Mutex::new(()),
            ledger_lane: Mutex::new(()),
            recovery_lane: Mutex::new(()),
        }
    }

    /// This store's writer id.
    pub fn writer_id(&self) -> &str {
        &self.writer_id
    }

    fn fs(&self) -> &dyn FsApi {
        self.options.fs.as_ref()
    }

    fn now(&self) -> i64 {
        (self.options.now)()
    }

    fn enter(&self) -> Result<MutationGuard<'_>, IcloudError> {
        let mut gate = lock(&self.gate);
        if !gate.accepting {
            return Err(err("icloud_stopped", "iCloud sync store is closed"));
        }
        gate.in_flight += 1;
        Ok(MutationGuard(self))
    }

    fn wait_for_idle(&self) {
        let mut gate = lock(&self.gate);
        while gate.in_flight > 0 {
            gate = self.gate_cv.wait(gate).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// `whenIdle()`: wait for every accepted mutation.
    pub fn when_idle(&self) {
        self.wait_for_idle();
    }

    /// `close()`: refuse new mutations and drain the accepted ones.
    pub fn close(&self) {
        lock(&self.gate).accepting = false;
        self.wait_for_idle();
    }

    /// Whether `close()` was called.
    pub fn is_closed(&self) -> bool {
        !lock(&self.gate).accepting
    }

    fn refresh_paths(&self) -> PathLayout {
        let current =
            path_state(&self.options.platform, &self.options.home, self.options.cloud_docs_root.as_deref(), self.fs());
        let mut state = lock(&self.state);
        if !current.available {
            state.path_status_override = None;
        }
        let next = match &state.path_status_override {
            Some((root, status, reason)) if *root == current.rs.sync_root => {
                PathLayout { status: status.clone(), reason: reason.clone(), ..current }
            }
            _ => current,
        };
        state.last_paths = next.clone();
        next
    }

    /// `paths()`: the last probed layout.
    pub fn paths(&self) -> PathLayout {
        lock(&self.state).last_paths.clone()
    }

    fn available_paths(&self) -> (PathLayout, Option<IcloudError>) {
        let current = self.refresh_paths();
        if !current.supported || !current.available {
            return (current, None);
        }
        match ensure_sync_directories(&current, self.fs()) {
            Ok(ensured) => {
                lock(&self.state).last_paths = ensured.clone();
                (ensured, None)
            }
            Err(error) => {
                let failed = PathLayout { status: "error".into(), reason: "root-create-failed".into(), ..current };
                let mut state = lock(&self.state);
                state.last_error = Some("root-create-failed".into());
                state.path_status_override =
                    Some((failed.rs.sync_root.clone(), "error".into(), "root-create-failed".into()));
                state.last_paths = failed.clone();
                (failed, Some(IcloudError::io(&error)))
            }
        }
    }

    fn unavailable_error(paths: &PathLayout) -> IcloudError {
        let code = if paths.reason.is_empty() { "icloud_unavailable" } else { paths.reason.as_str() };
        err(code, "iCloud Drive is unavailable")
    }

    /// `status()`.
    pub fn status(&self) -> StoreStatus {
        let state = lock(&self.state);
        let p = &state.last_paths;
        StoreStatus {
            supported: p.supported,
            available: p.available,
            state: p.status.clone(),
            reason: p.reason.clone(),
            root: p.display_root.clone(),
            sync_root: p.rs.sync_root.clone(),
            devices_root: p.rs.devices_root.clone(),
            subscriptions_root: p.rs.subscriptions_root.clone(),
            deletions_root: p.rs.deletions_root.clone(),
            revision_ledger_path: self.revision_ledger_path.clone(),
            last_error_category: state.last_error.clone().unwrap_or_default(),
        }
    }

    /// `clearError()`.
    pub fn clear_error(&self) {
        lock(&self.state).last_error = None;
    }

    fn set_error(&self, category: &str) {
        lock(&self.state).last_error = Some(category.into());
    }

    fn deletion_targets(state: &State) -> Vec<DeletionTarget> {
        merge_deletions(state.deletions.iter().flat_map(|(_, _, d)| d.deletions.iter()))
    }

    fn target_revision(targets: &[DeletionTarget], ns: Namespace, device_id: &str) -> Option<u64> {
        targets.iter().find(|t| t.namespace == ns && t.device_id == device_id).map(|t| t.revision)
    }

    /// `visibleDeviceEntries`, merged across namespaces.
    fn visible_entries(state: &State) -> Vec<DeviceEntry> {
        let targets = Self::deletion_targets(state);
        let mut out: Vec<DeviceEntry> = Vec::new();
        for entry in &state.devices {
            let doc = &entry.document;
            if Self::target_revision(&targets, entry.ns, &doc.device_id).is_some_and(|t| doc.revision <= t) {
                continue;
            }
            match out.iter_mut().find(|e| e.document.device_id == doc.device_id) {
                Some(existing) => {
                    let stamp = |e: &DeviceEntry| parse_ms(e.document.record.get("updatedAt")).unwrap_or(0);
                    let newer = stamp(entry).cmp(&stamp(existing)).then(existing.ns.cmp(&entry.ns));
                    if newer == std::cmp::Ordering::Greater {
                        *existing = entry.clone();
                    }
                }
                None => out.push(entry.clone()),
            }
        }
        out
    }

    fn cached_device(state: &State, ns: Namespace, filename: &str) -> Option<DeviceDocument> {
        state.devices.iter().find(|e| e.ns == ns && e.filename == filename).map(|e| e.document.clone())
    }

    fn cache_device(state: &mut State, ns: Namespace, filename: &str, document: DeviceDocument) {
        match state.devices.iter_mut().find(|e| e.ns == ns && e.filename == filename) {
            Some(entry) => entry.document = document,
            None => state.devices.push(DeviceEntry { ns, filename: filename.into(), document }),
        }
    }

    fn cache_deletion(state: &mut State, ns: Namespace, filename: &str, document: DeletionDocument) {
        match state.deletions.iter_mut().find(|(n, f, _)| *n == ns && f == filename) {
            Some(entry) => entry.2 = document,
            None => state.deletions.push((ns, filename.into(), document)),
        }
    }

    fn discovered(&self, errors: Vec<DiscoveryError>) -> DiscoveredDevices {
        let visible = Self::visible_entries(&lock(&self.state));
        DiscoveredDevices {
            records: visible.iter().map(|e| e.document.record.clone()).collect(),
            documents: visible.into_iter().map(|e| e.document).collect(),
            status: self.status(),
            errors,
        }
    }

    fn namespaces(&self) -> Vec<Namespace> {
        if self.options.read_upstream { vec![Namespace::Rs, Namespace::Upstream] } else { vec![Namespace::Rs] }
    }

    fn read_device_file(&self, paths: &PathLayout, ns: Namespace, filename: &str) -> Result<DeviceDocument, String> {
        let target = dirs(paths, ns).devices_root.join(filename);
        match read_json_file(self.fs(), &target, MAX_ICLOUD_DOCUMENT_BYTES) {
            Ok(value) => {
                valid_device_document(&value, filename, self.now()).ok_or_else(|| "invalid-device-document".into())
            }
            Err(failure) => Err(failure.reason().into()),
        }
    }

    /// `discoverDevices()`.
    pub fn discover_devices(&self) -> DiscoveredDevices {
        let (paths, error) = self.available_paths();
        if error.is_some() || !paths.available {
            let reason = if paths.reason.is_empty() { "root-unavailable" } else { paths.reason.as_str() };
            let errors = if error.is_some() { vec![DiscoveryError::new(reason)] } else { Vec::new() };
            return self.discovered(errors);
        }
        let mut errors = Vec::new();
        for ns in self.namespaces() {
            let d = dirs(&paths, ns);
            // Upstream's namespace is optional: its absence is not an error.
            let tolerate = |reason: &str| ns == Namespace::Upstream && reason == "directory-unavailable";
            let devices = list_files(self.fs(), &d.devices_root, is_known_device_filename);
            let deletions = list_files(self.fs(), &d.deletions_root, is_known_writer_filename);
            for listing in [&devices, &deletions] {
                if let Err(reason) = listing
                    && !tolerate(reason)
                {
                    errors.push(DiscoveryError::new(reason));
                }
            }
            for filename in devices.unwrap_or_default() {
                match self.read_device_file(&paths, ns, &filename) {
                    Ok(document) => {
                        let mut state = lock(&self.state);
                        let prior = Self::cached_device(&state, ns, &filename);
                        if prior.is_none_or(|p| document.revision > p.revision) {
                            Self::cache_device(&mut state, ns, &filename, document);
                        }
                    }
                    Err(category) => errors.push(DiscoveryError { category, filename: Some(filename) }),
                }
            }
            for filename in deletions.unwrap_or_default() {
                let result = read_json_file(self.fs(), &d.deletions_root.join(&filename), MAX_ICLOUD_DOCUMENT_BYTES);
                let document = match &result {
                    Ok(value) => valid_deletion_document(value, &filename, ns),
                    Err(_) => None,
                };
                let Some(document) = document else {
                    let category = result.err().map_or("invalid-device-deletion-document", ReadFailure::reason);
                    errors.push(DiscoveryError { category: category.into(), filename: Some(filename) });
                    continue;
                };
                let mut state = lock(&self.state);
                let prior =
                    state.deletions.iter().find(|(n, f, _)| *n == ns && *f == filename).map(|e| e.2.revision.clone());
                if prior.is_none_or(|p| compare_revision(Some(&document.revision), Some(&p)).is_gt()) {
                    Self::cache_deletion(&mut state, ns, &filename, document);
                }
            }
        }
        self.discovered(errors)
    }

    /// `getLastGoodDevices()`.
    pub fn last_good_devices(&self) -> Vec<Value> {
        Self::visible_entries(&lock(&self.state)).into_iter().map(|e| e.document.record).collect()
    }

    fn ledger_error(failure: ReadFailure) -> IcloudError {
        let code = if failure == ReadFailure::DocumentTooLarge {
            "revision-ledger-too-large"
        } else {
            "revision-ledger-invalid"
        };
        err(code, &format!("iCloud revision ledger unavailable: {}", failure.reason()))
    }

    fn read_ledger_file(&self) -> Result<Option<RevisionLedger>, IcloudError> {
        match read_json_file(self.fs(), &self.revision_ledger_path, MAX_REVISION_LEDGER_BYTES) {
            Err(ReadFailure::Missing) => Ok(None),
            Err(failure) => Err(Self::ledger_error(failure)),
            Ok(value) => valid_revision_ledger(&value, self.options.normalize_subscription)
                .map(Some)
                .ok_or_else(|| err("revision-ledger-invalid", "Invalid iCloud revision ledger")),
        }
    }

    fn load_revision_ledger(&self) -> Result<RevisionLedger, IcloudError> {
        {
            let state = lock(&self.state);
            if state.ledger_loaded {
                return Ok(state.ledger.clone());
            }
        }
        let ledger = self.read_ledger_file()?.unwrap_or_default();
        let mut state = lock(&self.state);
        state.ledger = ledger.clone();
        state.ledger_loaded = true;
        Ok(ledger)
    }

    fn refresh_revision_ledger(&self) -> Result<RevisionLedger, IcloudError> {
        let current = self.load_revision_ledger()?;
        let Some(disk) = self.read_ledger_file()? else { return Ok(current) };
        let mut devices = current.devices.clone();
        for (id, revision) in &disk.devices {
            let next = devices.get(id).and_then(Value::as_u64).unwrap_or(0).max(revision.as_u64().unwrap_or(0));
            devices.insert(id.clone(), json!(next));
        }
        Ok(RevisionLedger {
            devices,
            subscription_counter: current.subscription_counter.max(disk.subscription_counter),
            published_subscription_counter: current
                .published_subscription_counter
                .max(disk.published_subscription_counter),
            // Zero is a completed/failed reservation, not a missing counter.
            pending_subscription_counter: disk.pending_subscription_counter,
            pending_subscription_document: disk.pending_subscription_document,
            deletion_counter: current.deletion_counter.max(disk.deletion_counter),
            deletions: merge_deletions(current.deletions.iter().chain(disk.deletions.iter())),
        })
    }

    fn allocate_revision<T>(
        &self,
        update: impl FnOnce(RevisionLedger) -> Result<(T, RevisionLedger), IcloudError>,
    ) -> Result<T, IcloudError> {
        let _lane = lock(&self.ledger_lane);
        let current = self.refresh_revision_ledger()?;
        let (revision, next) = update(current)?;
        atomic_write_json(self.fs(), &self.revision_ledger_path, &next.to_json(), MAX_REVISION_LEDGER_BYTES)?;
        lock(&self.state).ledger = next;
        Ok(revision)
    }

    fn next_device_revision(&self, device_id: &str, observed: u64) -> Result<u64, IcloudError> {
        self.allocate_revision(|mut ledger| {
            let revision = ledger.device_revision(device_id).max(observed) + 1;
            ledger.devices.insert(device_id.into(), json!(revision));
            Ok((revision, ledger))
        })
    }

    fn device_heartbeat_ms(&self, wire: &Value) -> u64 {
        let effective = stale_after_ms_for_sync_upload(
            json_number(wire.get("syncUploadIntervalMs")),
            self.options.stale_after_ms as f64,
        );
        if effective > 0 { (effective / 2).max(1_000) } else { 0 }
    }

    /// `isDeviceVisible(deviceId, revision?)` for the rewrite's own records.
    pub fn is_device_visible(&self, device_id: &str, revision: Option<u64>) -> bool {
        let state = lock(&self.state);
        let targets = Self::deletion_targets(&state);
        let Some(target) = Self::target_revision(&targets, Namespace::Rs, device_id) else { return true };
        let observed = revision.unwrap_or_else(|| {
            device_filename_for_id(device_id)
                .and_then(|f| Self::cached_device(&state, Namespace::Rs, &f))
                .map_or(0, |d| d.revision)
        });
        observed > target
    }

    fn read_revision_range_part(
        &self,
        d: &NamespaceDirs,
        filename: &str,
        document: &DeviceDocument,
        part: &str,
        max_bytes: usize,
    ) -> Option<Value> {
        let file = read_json_file(self.fs(), &range_file(d, filename, document.revision, part), max_bytes).ok()?;
        (file.get("deviceId") == Some(&json!(document.device_id))
            && file.get("revision") == Some(&json!(document.revision)))
        .then_some(file)
    }

    fn read_range_index(&self, d: &NamespaceDirs, filename: &str, document: &DeviceDocument) -> Option<RangeIndex> {
        let index = self.read_revision_range_part(d, filename, document, "index", MAX_ICLOUD_DOCUMENT_BYTES)?;
        let total = index.get("totalPages").and_then(Value::as_i64).unwrap_or(-1);
        let ranges = admit_fixed_range_index(index.get("ranges")?, total)?;
        if !document.content_fixed_ranges {
            return Some(RangeIndex { ranges, page_hashes: None });
        }
        let hashes = index.get("pageHashes")?.as_array()?;
        if hashes.len() as i64 != total {
            return None;
        }
        let page_hashes: Option<Vec<String>> =
            hashes.iter().map(|h| h.as_str().filter(|h| is_hash(h)).map(String::from)).collect();
        Some(RangeIndex { ranges, page_hashes: Some(page_hashes?) })
    }

    fn read_content_range_page(&self, target: &Path, device_id: &str, hash: &str) -> Option<Value> {
        let file = read_json_file(self.fs(), target, MAX_FIXED_RANGE_FILE_BYTES).ok()?;
        if file.get("deviceId") != Some(&json!(device_id)) {
            return None;
        }
        let rows = file.get("rows").filter(|r| r.is_array())?;
        (fixed_range_page_hash(rows) == hash).then(|| rows.clone())
    }

    fn prune_fixed_ranges(
        &self,
        paths: &PathLayout,
        filename: &str,
        previous: Option<&DeviceDocument>,
        revision: u64,
        page_hashes: &[String],
    ) {
        let d = &paths.rs;
        let prefix = format!("{}-", stem(filename));
        let files = list_files(self.fs(), &d.fixed_ranges_root, |n| n.starts_with(&prefix)).unwrap_or_default();
        let previous_index =
            previous.filter(|p| p.content_fixed_ranges).and_then(|p| self.read_range_index(d, filename, p));
        let revision_of = |part: &str, index_only: bool| -> Option<u64> {
            let body = part.strip_suffix(".json")?;
            let (rev, kind) = body.split_once('-')?;
            let ok =
                if index_only { kind == "index" } else { kind == "index" || kind.bytes().all(|b| b.is_ascii_digit()) };
            (ok && !rev.is_empty() && rev.bytes().all(|b| b.is_ascii_digit()) && !kind.is_empty())
                .then(|| rev.parse().ok())
                .flatten()
        };
        let has_newer_index = files.iter().any(|n| revision_of(&n[prefix.len()..], true).is_some_and(|r| r > revision));
        let can_prune_pages =
            previous.is_some_and(|p| !p.content_fixed_ranges || previous_index.is_some()) && !has_newer_index;
        let retained: HashSet<&String> = page_hashes
            .iter()
            .chain(previous_index.as_ref().and_then(|i| i.page_hashes.as_ref()).into_iter().flatten())
            .collect();
        for name in &files {
            let part = &name[prefix.len()..];
            let prior = revision_of(part, false);
            let hash = part.strip_prefix("sha256-").and_then(|r| r.strip_suffix(".json")).filter(|h| is_hash(h));
            let obsolete_revision = prior.is_some_and(|p| p < revision && Some(p) != previous.map(|p| p.revision));
            let obsolete_page = can_prune_pages && hash.is_some_and(|h| !retained.contains(&h.to_string()));
            if obsolete_revision || obsolete_page {
                let _ = self.fs().remove_file(&d.fixed_ranges_root.join(name));
            }
        }
    }

    /// `fixedRangeRevisions()`: visible devices with range detail.
    pub fn fixed_range_revisions(&self) -> Map<String, Value> {
        Self::visible_entries(&lock(&self.state))
            .into_iter()
            .filter(|e| e.document.fixed_ranges)
            .map(|e| (e.document.device_id.clone(), json!(e.document.revision.to_string())))
            .collect()
    }

    /// `readFixedRange(deviceId, name, window, revision)`.
    pub fn read_fixed_range(&self, device_id: &str, name: &str, window: &Value, revision: &str) -> Option<Value> {
        let lookup =
            || Self::visible_entries(&lock(&self.state)).into_iter().find(|e| e.document.device_id == device_id);
        let entry = lookup()?;
        let document = &entry.document;
        if !document.fixed_ranges || document.revision.to_string() != revision {
            return None;
        }
        let (paths, error) = self.available_paths();
        if error.is_some() || !paths.available {
            return None;
        }
        let d = dirs(&paths, entry.ns);
        let index = self.read_range_index(d, &entry.filename, document)?;
        let range = index.ranges.get(name)?;
        let today = document.record.pointer("/periodWindows/today/key").and_then(Value::as_str).unwrap_or("");
        if range.get("start") != window.get("start")
            || range.get("end") != window.get("end")
            || !ranges_match_device_day(&index.ranges, today)
        {
            return None;
        }
        let first = range.get("firstPage").and_then(Value::as_u64)? as usize;
        let count = range.get("pageCount").and_then(Value::as_u64)? as usize;
        let projects_enabled = document.record.get("projectsEnabled") != Some(&Value::Bool(false));
        let mut pages = Vec::new();
        for page in first..first + count {
            let stored = match index.page_hashes.as_ref().and_then(|h| h.get(page)) {
                Some(hash) => {
                    self.read_content_range_page(&content_range_file(d, &entry.filename, hash), device_id, hash)
                }
                None => self
                    .read_revision_range_part(
                        d,
                        &entry.filename,
                        document,
                        &page.to_string(),
                        MAX_FIXED_RANGE_FILE_BYTES,
                    )
                    .and_then(|v| v.get("rows").cloned()),
            };
            pages.push(admit_fixed_range_page(&stored?, false, projects_enabled)?);
        }
        let still = lookup()?;
        if still.document.revision.to_string() != revision || still.ns != entry.ns {
            return None;
        }
        decode_fixed_range_period(&index.ranges, &pages, name)
    }

    fn write_fixed_ranges(
        &self,
        paths: &PathLayout,
        (filename, device_id, revision): (&str, &str, u64),
        (ranges, pages, page_hashes): (&Map<String, Value>, &[Value], &[String]),
    ) -> Result<(), IcloudError> {
        let d = &paths.rs;
        self.fs().create_dir_all(&d.fixed_ranges_root).map_err(|e| IcloudError::io(&e))?;
        for (rows, hash) in pages.iter().zip(page_hashes) {
            let target = content_range_file(d, filename, hash);
            if self.read_content_range_page(&target, device_id, hash).is_some() {
                continue;
            }
            atomic_write_json(
                self.fs(),
                &target,
                &json!({ "deviceId": device_id, "rows": rows }),
                MAX_FIXED_RANGE_FILE_BYTES,
            )?;
        }
        let index = json!({ "deviceId": device_id, "revision": revision, "ranges": ranges,
            "totalPages": page_hashes.len(), "pageHashes": page_hashes });
        atomic_write_json(self.fs(), &range_file(d, filename, revision, "index"), &index, MAX_ICLOUD_DOCUMENT_BYTES)
    }

    fn write_device_now(&self, record: &Value) -> Result<WrittenDevice, IcloudError> {
        let now = self.now();
        let wire = to_wire_record(record, now).ok_or_else(|| err("invalid_record", "Invalid iCloud device record"))?;
        let device_id = clean_id(wire.get("deviceId"), MAX_DEVICE_ID_LENGTH);
        let filename =
            device_filename_for_id(&device_id).ok_or_else(|| err("invalid_device_id", "Invalid device id"))?;
        let (paths, error) = self.available_paths();
        if error.is_some() || !paths.available {
            return Err(Self::unavailable_error(&paths));
        }
        let target = paths.rs.devices_root.join(&filename);
        let (prior, last_fingerprint, last_write_at, deletion_target) = {
            let state = lock(&self.state);
            let targets = Self::deletion_targets(&state);
            (
                Self::cached_device(&state, Namespace::Rs, &filename),
                state.last_device_fingerprint.clone(),
                state.last_device_write_at,
                Self::target_revision(&targets, Namespace::Rs, &device_id),
            )
        };
        let existing = read_json_file(self.fs(), &target, MAX_ICLOUD_DOCUMENT_BYTES)
            .ok()
            .and_then(|v| valid_device_document(&v, &filename, now));
        let previous = match (&prior, &existing) {
            (Some(p), e) if p.revision > e.as_ref().map_or(0, |e| e.revision) => Some(p.clone()),
            _ => existing.clone(),
        };
        let published_revision = previous.as_ref().map_or(0, |p| p.revision);
        let observed = published_revision.max(deletion_target.unwrap_or(0));
        let today = wire.pointer("/periodWindows/today/key").and_then(Value::as_str).unwrap_or("").to_string();
        let encoded = record
            .get("nativeRanges")
            .filter(|v| crate::delta::truthy(v))
            .and_then(|_| encode_fixed_range_snapshot(record, FIXED_RANGE_PAGE_BYTES, false).ok())
            .filter(|c| {
                admit_fixed_range_index(&Value::Object(c.ranges.clone()), c.pages.len() as i64).is_some()
                    && ranges_match_device_day(&c.ranges, &today)
            });
        let pages: Vec<Value> =
            encoded.as_ref().map(|e| e.pages.iter().map(|p| page_json(p)).collect()).unwrap_or_default();
        let page_hashes: Vec<String> = pages.iter().map(fixed_range_page_hash).collect();
        let fingerprint = match &encoded {
            Some(e) => {
                let mut with = wire.clone();
                with["fixedRanges"] = Value::Object(e.ranges.clone());
                with["pageHashes"] = json!(page_hashes);
                semantic_device_fingerprint(&with)
            }
            None => semantic_device_fingerprint(&wire),
        };
        let elapsed = last_write_at.map_or(u64::MAX, |at| (now - at).max(0) as u64);
        if last_fingerprint.as_deref() == Some(fingerprint.as_str())
            && existing.is_some()
            && self.device_heartbeat_ms(&wire) > elapsed
            && deletion_target.is_none_or(|t| published_revision > t)
            && let Some(previous) = previous.clone()
        {
            let visible = self.is_device_visible(&device_id, Some(published_revision));
            return Ok(WrittenDevice { document: previous, skipped: true, visible });
        }

        let revision = self.next_device_revision(&device_id, observed)?;
        let index_path = range_file(&paths.rs, &filename, revision, "index");
        // Shared pages may still be referenced by an older publication; only
        // roll back this revision's index. Later pruning reclaims orphans.
        let discard_index = || {
            let _ = self.fs().remove_file(&index_path);
        };
        let mut fixed_ranges = false;
        if let Some(e) = &encoded {
            match self.write_fixed_ranges(&paths, (&filename, &device_id, revision), (&e.ranges, &pages, &page_hashes))
            {
                Ok(()) => fixed_ranges = true,
                Err(error) if error.atomic_write_renamed => discard_index(),
                Err(_) => {}
            }
        }
        let updated_at =
            wire.get("updatedAt").filter(|v| crate::delta::truthy(v)).map_or_else(|| iso(now), crate::delta::js_string);
        let mut document = json!({ "schemaVersion": ICLOUD_SCHEMA_VERSION, "kind": "device", "deviceId": device_id,
            "revision": revision, "updatedAt": updated_at });
        if fixed_ranges {
            document["fixedRanges"] = json!(CONTENT_FIXED_RANGES);
        }
        document["record"] = wire;
        if let Err(error) = atomic_write_json(self.fs(), &target, &document, MAX_ICLOUD_DOCUMENT_BYTES) {
            if !error.atomic_write_renamed && fixed_ranges {
                discard_index();
            }
            let category =
                if error.code == "document_too_large" { "document-too-large" } else { "device-write-failed" };
            self.set_error(category);
            return Err(error);
        }
        let normalized = valid_device_document(&document, &filename, now)
            .ok_or_else(|| err("invalid_record", "Invalid iCloud device record"))?;
        {
            let mut state = lock(&self.state);
            Self::cache_device(&mut state, Namespace::Rs, &filename, normalized.clone());
            state.last_device_fingerprint = if encoded.is_some() && !fixed_ranges { None } else { Some(fingerprint) };
            state.last_device_write_at = Some(self.now());
        }
        if encoded.is_some() || previous.as_ref().is_some_and(|p| p.fixed_ranges) {
            let retained: &[String] = if fixed_ranges { &page_hashes } else { &[] };
            self.prune_fixed_ranges(&paths, &filename, previous.as_ref(), revision, retained);
        }
        let visible = self.is_device_visible(&device_id, Some(revision));
        Ok(WrittenDevice { document: normalized, skipped: false, visible })
    }

    /// `writeDevice(record, {retiredDeviceIds})`: publish this device, then
    /// tombstone former identities once the replacement is visible.
    pub fn write_device(&self, record: &Value, retired_device_ids: &[String]) -> Result<WrittenDevice, IcloudError> {
        let _guard = self.enter()?;
        let _lane = lock(&self.device_lane);
        let written = self.write_device_now(record)?;
        if written.visible {
            let mut seen = HashSet::new();
            for id in retired_device_ids {
                if !id.is_empty() && *id != written.document.device_id && seen.insert(id) {
                    self.delete_device_now(id, false)?;
                }
            }
        }
        Ok(written)
    }

    /// `deleteDevice(deviceId, {onlyIfStale})`: write a tombstone into this
    /// writer's deletion snapshot. Cloud device files are never erased.
    pub fn delete_device(&self, device_id: &str, only_if_stale: bool) -> Result<DeletedDevice, IcloudError> {
        let _guard = self.enter()?;
        let _lane = lock(&self.device_lane);
        self.delete_device_now(device_id, only_if_stale)
    }

    fn delete_device_now(&self, device_id: &str, only_if_stale: bool) -> Result<DeletedDevice, IcloudError> {
        let id = clean_id_str(device_id, MAX_DEVICE_ID_LENGTH);
        let filename = device_filename_for_id(&id).ok_or_else(|| err("invalid_device_id", "Invalid device id"))?;
        let (paths, error) = self.available_paths();
        if error.is_some() || !paths.available {
            return Err(Self::unavailable_error(&paths));
        }
        // Refresh first so a cached device temporarily absent from the
        // directory still gets a precise tombstone.
        let discovered = self.discover_devices();
        let not_stale = || err("device_not_stale", "Device is not confirmed stale");
        if only_if_stale && !discovered.errors.is_empty() {
            return Err(err("device_not_stale", "Device discovery is incomplete"));
        }
        let mut present: Vec<(Namespace, Option<DeviceDocument>, u64)> = Vec::new();
        for ns in self.namespaces() {
            let existing = self.read_device_file(&paths, ns, &filename).ok();
            let cached = Self::cached_device(&lock(&self.state), ns, &filename).map_or(0, |d| d.revision);
            present.push((ns, existing, cached));
        }
        if only_if_stale {
            let candidates: Vec<_> = present.iter().filter(|(_, e, c)| e.is_some() || *c > 0).collect();
            if candidates.is_empty() {
                return Err(not_stale());
            }
            for (_, existing, cached) in candidates {
                let Some(doc) = existing else { return Err(not_stale()) };
                let record = &doc.record;
                let stamp =
                    record.get("receivedAt").filter(|v| crate::delta::truthy(v)).or_else(|| record.get("updatedAt"));
                let stale_after = stale_after_ms_for_sync_upload(
                    json_number(record.get("syncUploadIntervalMs")),
                    self.options.stale_after_ms as f64,
                );
                let age = parse_ms(stamp).map(|ms| self.now() - ms);
                if doc.revision < *cached || stale_after == 0 || age.is_none_or(|a| a <= stale_after as i64) {
                    return Err(not_stale());
                }
            }
        }
        let ledger = self.refresh_revision_ledger()?;
        let mut new_targets = Vec::new();
        let mut rs_target = ledger.device_revision(&id);
        for (ns, existing, cached) in &present {
            let revision = (*cached).max(existing.as_ref().map_or(0, |d| d.revision));
            match ns {
                Namespace::Rs => rs_target = rs_target.max(revision),
                Namespace::Upstream if existing.is_some() || *cached > 0 => {
                    new_targets.push(DeletionTarget {
                        device_id: id.clone(),
                        revision,
                        namespace: Namespace::Upstream,
                    });
                }
                Namespace::Upstream => {}
            }
        }
        new_targets.push(DeletionTarget { device_id: id.clone(), revision: rs_target, namespace: Namespace::Rs });

        let deletion_filename = writer_filename_for_id(&self.writer_id).unwrap_or_default();
        let prior = lock(&self.state)
            .deletions
            .iter()
            .find(|(n, f, _)| *n == Namespace::Rs && *f == deletion_filename)
            .map(|e| e.2.clone());
        let own_path = paths.rs.deletions_root.join(&deletion_filename);
        let own = read_json_file(self.fs(), &own_path, MAX_ICLOUD_DOCUMENT_BYTES)
            .ok()
            .and_then(|v| valid_deletion_document(&v, &deletion_filename, Namespace::Rs));
        // The writer file is a complete snapshot: never replace an
        // unavailable one with an incomplete one.
        if ledger.deletion_counter > 0 && prior.is_none() && own.is_none() && ledger.deletions.is_empty() {
            return Err(err("deletion_snapshot_unavailable", "The previous iCloud deletion snapshot is unavailable"));
        }
        let refreshed = self.refresh_revision_ledger()?;
        let deletions = merge_deletions(
            ledger
                .deletions
                .iter()
                .chain(prior.iter().flat_map(|d| d.deletions.iter()))
                .chain(own.iter().flat_map(|d| d.deletions.iter()))
                .chain(new_targets.iter())
                .chain(refreshed.deletions.iter()),
        );
        if deletions.len() > MAX_DELETIONS_PER_WRITER {
            return Err(err("deletion-ledger-full", "Too many iCloud device deletion markers"));
        }
        let observed =
            prior.as_ref().map_or(0, |d| d.revision.counter).max(own.as_ref().map_or(0, |d| d.revision.counter));
        let ledger_deletions = deletions.clone();
        let counter = self.allocate_revision(|mut current| {
            let counter = current.deletion_counter.max(observed) + 1;
            current.deletion_counter = counter;
            current.deletions = ledger_deletions;
            Ok((counter, current))
        })?;
        let document = DeletionDocument {
            writer_id: self.writer_id.clone(),
            revision: WriterRevision { counter, writer_id: self.writer_id.clone() },
            updated_at: iso(self.now()),
            deletions,
        };
        if let Err(error) = atomic_write_json(self.fs(), &own_path, &document.to_json(), MAX_ICLOUD_DOCUMENT_BYTES) {
            self.set_error("device-delete-failed");
            return Err(error);
        }
        Self::cache_deletion(&mut lock(&self.state), Namespace::Rs, &deletion_filename, document);
        Ok(DeletedDevice { device_id: id, target_device_revision: rs_target })
    }

    // ----- subscriptions -------------------------------------------------

    fn mark_published_subscription(&self, counter: u64) -> Result<(), IcloudError> {
        self.allocate_revision(|mut ledger| {
            ledger.published_subscription_counter = ledger.published_subscription_counter.max(counter);
            if ledger.pending_subscription_counter == counter {
                ledger.pending_subscription_counter = 0;
                ledger.pending_subscription_document = None;
            }
            Ok(((), ledger))
        })
    }

    fn clear_pending_subscription(&self, counter: u64) -> Result<(), IcloudError> {
        self.allocate_revision(|mut ledger| {
            if ledger.pending_subscription_counter == counter {
                ledger.pending_subscription_counter = 0;
                ledger.pending_subscription_document = None;
            }
            Ok(((), ledger))
        })
    }

    fn cache_subscription(&self, filename: &str, document: SubscriptionDocument) {
        let mut state = lock(&self.state);
        match state.subscriptions.iter_mut().find(|(f, _)| f == filename) {
            Some(entry) => entry.1 = document,
            None => state.subscriptions.push((filename.into(), document)),
        }
    }

    fn cached_subscription(&self, filename: &str) -> Option<SubscriptionDocument> {
        lock(&self.state).subscriptions.iter().find(|(f, _)| f == filename).map(|e| e.1.clone())
    }

    fn snapshot_unavailable(message: &str) -> IcloudError {
        err("subscription-snapshot-unavailable", message)
    }

    fn recover_pending_subscription(&self, paths: &PathLayout) -> Result<(), IcloudError> {
        let ledger = self.load_revision_ledger()?;
        let Some(pending) = ledger.pending_subscription_document else { return Ok(()) };
        if !paths.available || lock(&self.state).publishing_subscription {
            return Ok(());
        }
        let Ok(_guard) = self.enter() else { return Ok(()) };
        let _lane = lock(&self.recovery_lane);
        // Another recovery may have finished while this one waited.
        if self.load_revision_ledger()?.pending_subscription_document.as_ref() != Some(&pending) {
            return Ok(());
        }
        self.publish_pending_subscription(&pending, paths)
    }

    fn publish_pending_subscription(&self, pending: &Value, paths: &PathLayout) -> Result<(), IcloudError> {
        if pending.get("writerId").and_then(Value::as_str) != Some(self.writer_id.as_str()) {
            return Err(err(
                "subscription-writer-changed",
                "iCloud writer identity does not match the pending snapshot",
            ));
        }
        let filename = writer_filename_for_id(&self.writer_id).unwrap_or_default();
        let target = paths.rs.subscriptions_root.join(&filename);
        let normalize = self.options.normalize_subscription;
        let result = read_json_file(self.fs(), &target, MAX_ICLOUD_DOCUMENT_BYTES);
        let visible = result.as_ref().ok().and_then(|v| valid_subscription_document(v, &filename, normalize));
        let candidate = valid_subscription_document(pending, &filename, normalize)
            .ok_or_else(|| Self::snapshot_unavailable("The pending iCloud subscription snapshot is invalid"))?;
        let visible_found = visible.is_some();
        let order = match &visible {
            Some(v) => compare_subscription_documents(Some(v), Some(&candidate)),
            None => std::cmp::Ordering::Less,
        };
        if let Some(visible) = visible.filter(|_| order.is_ge()) {
            if order.is_eq()
                && stable_serialize(&Value::Array(visible.subscriptions.clone()))
                    != stable_serialize(&Value::Array(candidate.subscriptions.clone()))
            {
                return Err(Self::snapshot_unavailable(
                    "The pending iCloud subscription snapshot differs from the visible copy",
                ));
            }
            self.cache_subscription(&filename, visible);
            return self.mark_published_subscription(candidate.revision.counter);
        }
        if !visible_found && result.err() != Some(ReadFailure::Missing) {
            return Err(Self::snapshot_unavailable("The pending iCloud subscription snapshot cannot be verified"));
        }
        if self
            .cached_subscription(&filename)
            .is_some_and(|c| compare_subscription_documents(Some(&c), Some(&candidate)).is_gt())
        {
            return Err(Self::snapshot_unavailable("A newer iCloud subscription snapshot was already observed"));
        }
        // Re-publish only the exact candidate persisted before the interrupted write.
        atomic_write_json(self.fs(), &target, pending, MAX_ICLOUD_DOCUMENT_BYTES)?;
        let counter = candidate.revision.counter;
        self.cache_subscription(&filename, candidate);
        self.mark_published_subscription(counter)
    }

    fn subscription_result(&self, errors: Vec<DiscoveryError>, winner: bool) -> DiscoveredSubscriptions {
        let documents: Vec<SubscriptionDocument> =
            lock(&self.state).subscriptions.iter().map(|e| e.1.clone()).collect();
        let winner = if winner {
            documents.iter().max_by(|a, b| compare_subscription_documents(Some(a), Some(b))).cloned()
        } else {
            None
        };
        DiscoveredSubscriptions {
            revision_token: revision_token(winner.as_ref().map(|w| &w.revision)),
            documents,
            winner,
            status: self.status(),
            errors,
            written: None,
        }
    }

    /// `discoverSubscriptions()`.
    pub fn discover_subscriptions(&self) -> DiscoveredSubscriptions {
        let (paths, error) = self.available_paths();
        if error.is_some() || !paths.available {
            let reason = if paths.reason.is_empty() { "root-unavailable" } else { paths.reason.as_str() };
            let errors = if error.is_some() { vec![DiscoveryError::new(reason)] } else { Vec::new() };
            return self.subscription_result(errors, true);
        }
        if let Err(error) = self.recover_pending_subscription(&paths) {
            return self.subscription_result(vec![DiscoveryError::new(&error.code)], false);
        }
        let normalize = self.options.normalize_subscription;
        let listing = list_files(self.fs(), &paths.rs.subscriptions_root, is_known_writer_filename);
        let mut errors = match &listing {
            Ok(_) => Vec::new(),
            Err(reason) => vec![DiscoveryError::new(reason)],
        };
        for filename in listing.unwrap_or_default() {
            let result =
                read_json_file(self.fs(), &paths.rs.subscriptions_root.join(&filename), MAX_ICLOUD_DOCUMENT_BYTES);
            let document = result.as_ref().ok().and_then(|v| valid_subscription_document(v, &filename, normalize));
            let Some(document) = document else {
                let category = result.err().map_or("invalid-subscription-document", ReadFailure::reason);
                errors.push(DiscoveryError { category: category.into(), filename: Some(filename) });
                continue;
            };
            if self
                .cached_subscription(&filename)
                .is_none_or(|prior| compare_subscription_documents(Some(&document), Some(&prior)).is_gt())
            {
                self.cache_subscription(&filename, document);
            }
        }
        let result = self.subscription_result(errors, true);
        // A pending counter means the file may have landed before its success
        // marker; stay conservative until this writer's snapshot is visible.
        let Ok(ledger) = self.load_revision_ledger() else {
            return DiscoveredSubscriptions { winner: None, revision_token: String::new(), ..result };
        };
        let own_counter = ledger.published_subscription_counter.max(ledger.pending_subscription_counter);
        let own_marker = SubscriptionDocument {
            schema_version: SUBSCRIPTION_SCHEMA_VERSION,
            writer_id: self.writer_id.clone(),
            revision: WriterRevision { counter: own_counter, writer_id: self.writer_id.clone() },
            updated_at: String::new(),
            subscriptions: Vec::new(),
        };
        if own_counter > 0
            && !result.documents.iter().any(|d| d.writer_id == self.writer_id && d.revision.counter >= own_counter)
            && compare_subscription_documents(result.winner.as_ref(), Some(&own_marker)).is_lt()
        {
            let mut errors = result.errors.clone();
            errors.push(DiscoveryError::new("subscription-snapshot-unavailable"));
            return DiscoveredSubscriptions { winner: None, revision_token: String::new(), errors, ..result };
        }
        result
    }

    /// `writeSubscriptions(subscriptions, {baseRevision})`.
    pub fn write_subscriptions(
        &self,
        subscriptions: &[Value],
        base_revision: &str,
    ) -> Result<DiscoveredSubscriptions, IcloudError> {
        let _guard = self.enter()?;
        let _lane = lock(&self.subscription_lane);
        self.write_subscriptions_now(subscriptions, base_revision)
    }

    fn write_subscriptions_now(
        &self,
        subscriptions: &[Value],
        base_revision: &str,
    ) -> Result<DiscoveredSubscriptions, IcloudError> {
        let normalize = self.options.normalize_subscription;
        let mut normalized: Vec<Value> = Vec::new();
        for entry in subscriptions {
            let Some(n) = normalize(entry) else { break };
            if normalized.iter().any(|s| s.get("id") == n.get("id")) {
                break;
            }
            normalized.push(n);
        }
        if normalized.len() != subscriptions.len() {
            return Err(err("invalid_subscriptions", "Invalid iCloud subscriptions"));
        }
        let (paths, error) = self.available_paths();
        if error.is_some() || !paths.available {
            return Err(Self::unavailable_error(&paths));
        }
        let current = self.discover_subscriptions();
        if !current.errors.is_empty() {
            return Err(err(
                "subscription_discovery_incomplete",
                "The iCloud subscription snapshots could not be fully read",
            ));
        }
        // A non-empty base proves the caller edited a known snapshot.
        if (current.winner.is_some() && base_revision != current.revision_token)
            || (!base_revision.is_empty() && current.winner.is_none())
        {
            return Err(err("stale_write", "The iCloud subscription list changed on another device"));
        }
        let max_counter = current.documents.iter().map(|d| d.revision.counter).max().unwrap_or(0);
        lock(&self.state).publishing_subscription = true;
        let outcome = self.publish_subscriptions(&paths, max_counter, normalized);
        lock(&self.state).publishing_subscription = false;
        let written = outcome?;
        let mut refreshed = self.discover_subscriptions();
        refreshed.written = Some(written);
        Ok(refreshed)
    }

    fn publish_subscriptions(
        &self,
        paths: &PathLayout,
        observed: u64,
        subscriptions: Vec<Value>,
    ) -> Result<SubscriptionDocument, IcloudError> {
        let writer_id = self.writer_id.clone();
        let updated_at = iso(self.now());
        let document = self.allocate_revision(|mut ledger| {
            let counter = ledger.subscription_counter.max(observed) + 1;
            let document = SubscriptionDocument {
                schema_version: SUBSCRIPTION_SCHEMA_VERSION,
                writer_id: writer_id.clone(),
                revision: WriterRevision { counter, writer_id },
                updated_at,
                subscriptions,
            };
            // Never persist a candidate that recovery cannot publish.
            bounded_json_body(&document.to_json(), MAX_ICLOUD_DOCUMENT_BYTES)?;
            ledger.subscription_counter = counter;
            ledger.pending_subscription_counter = counter;
            ledger.pending_subscription_document = Some(document.to_json());
            Ok((document, ledger))
        })?;
        let counter = document.revision.counter;
        let filename = writer_filename_for_id(&self.writer_id).unwrap_or_default();
        let target = paths.rs.subscriptions_root.join(&filename);
        if let Err(error) = atomic_write_json(self.fs(), &target, &document.to_json(), MAX_ICLOUD_DOCUMENT_BYTES) {
            if !error.atomic_write_renamed {
                let _ = self.clear_pending_subscription(counter);
            }
            let category =
                if error.code == "document_too_large" { "document-too-large" } else { "subscription-write-failed" };
            self.set_error(category);
            return Err(error);
        }
        self.cache_subscription(&filename, document.clone());
        self.mark_published_subscription(counter)?;
        Ok(document)
    }
}
