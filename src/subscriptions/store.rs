//! Where subscriptions live and how they sync — port of upstream
//! `src/electron/subscriptions/{runtime,editor,operations,reconciliation}.mts`.
//!
//! Local mode keeps the list in this app's own `rs-subscriptions.json`
//! (never upstream's `settings.json`, which is only read once, to seed a
//! missing file). Shared modes (Client, Host, iCloud) hold the shared
//! document in memory and cache it on disk, marked with the Hub it came
//! from (`subscriptionsCacheHub`); local records the shared list lacks are
//! kept aside (`subscriptionsOrphaned`) until the user adopts or discards
//! them. All work runs on a background thread, one operation at a time.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use tm_core::subscription::{self as model, Fx};
use tm_sync::client::HubEndpoint;
use tm_sync::client::subscriptions as hub_client;
use tm_sync::icloud::IcloudSyncRuntime;

/// This app's subscription file.
pub const RS_FILE: &str = "rs-subscriptions.json";

/// Where the shared list lives right now.
#[derive(Clone)]
pub enum Source {
    /// Local mode: the list is this device's own.
    Local,
    /// Host mode: the embedded Hub.
    Embedded(Arc<tm_hub::HubHandle>),
    /// Client mode: a remote Hub.
    Remote(HubEndpoint),
    /// iCloud mode.
    Icloud(IcloudSyncRuntime),
    /// A shared mode whose transport is not running (yet).
    Unavailable,
}

/// The current hub identity and transport (`currentHubIdentity`).
#[derive(Clone)]
pub struct Target {
    pub hub: String,
    pub shared: bool,
    pub source: Source,
}

/// A held shared document.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Doc {
    pub updated_at: String,
    pub revision_token: String,
    pub subscriptions: Vec<Value>,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Persisted {
    subscriptions: Vec<Value>,
    cache_hub: String,
    orphaned_hub: String,
    orphaned: Vec<Value>,
}

impl Persisted {
    fn from_json(v: &Value) -> Self {
        let fx = Fx::Codes;
        let orphaned = v.get("subscriptionsOrphaned");
        // A legacy bare array is an unmarked notice.
        let (orphaned_hub, records) = match orphaned {
            Some(Value::Array(_)) => (String::new(), orphaned),
            Some(o) => (o.get("hubUrl").and_then(Value::as_str).unwrap_or("").to_string(), o.get("records")),
            None => (String::new(), None),
        };
        Persisted {
            subscriptions: model::normalize_subscriptions(v.get("subscriptions"), fx),
            cache_hub: v.get("subscriptionsCacheHub").and_then(Value::as_str).unwrap_or("").to_string(),
            orphaned_hub,
            orphaned: model::normalize_subscriptions(records, fx),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "subscriptions": self.subscriptions,
            "subscriptionsCacheHub": self.cache_hub,
            "subscriptionsOrphaned": { "hubUrl": self.orphaned_hub, "records": self.orphaned }
        })
    }
}

struct Core {
    persisted: Persisted,
    held: Option<(String, Doc)>,
    local_revision: u64,
    path: Option<PathBuf>,
    /// Bumped on every change the UI must re-read.
    revision: u64,
}

/// What the UI reads (`snapshot()`).
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub hub: String,
    pub subscriptions: Vec<Value>,
    /// The version an edit is based on (`subscriptionsUpdatedAt`).
    pub updated_at: String,
    pub orphaned: Vec<Value>,
}

/// The shared runtime (`createDesktopSubscriptions`).
#[derive(Clone)]
pub struct Store {
    core: Arc<Mutex<Core>>,
    /// The operation lane (`queueSubscriptionOp`).
    lane: Arc<Mutex<()>>,
    /// `maybeAdoptSharedSubscriptionRevision`'s last attempt.
    last_attempt: Arc<Mutex<Option<(String, String, std::time::Instant)>>>,
}

fn failure(code: &str) -> String {
    code.to_string()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

impl Store {
    /// Load `rs-subscriptions.json` from `dir`; a missing file is seeded
    /// (read-only) from upstream's `settings.json` local list.
    pub fn load(dir: Option<&Path>) -> Self {
        let path = dir.map(|d| d.join(RS_FILE));
        let read = |p: &Path| std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let persisted = match &path {
            Some(p) if p.exists() => read(p).map(|v| Persisted::from_json(&v)).unwrap_or_default(),
            Some(p) => p
                .parent()
                .and_then(|d| read(&d.join(crate::settings::UPSTREAM_FILE)))
                .map(|v| Persisted::from_json(&v))
                .unwrap_or_default(),
            None => Persisted::default(),
        };
        Self::with(persisted, path)
    }

    /// An in-memory store (demo mode, tests): never touches disk.
    pub fn memory(subscriptions: Vec<Value>) -> Self {
        Self::with(Persisted { subscriptions, ..Persisted::default() }, None)
    }

    fn with(persisted: Persisted, path: Option<PathBuf>) -> Self {
        Store {
            core: Arc::new(Mutex::new(Core { persisted, held: None, local_revision: 0, path, revision: 0 })),
            lane: Arc::new(Mutex::new(())),
            last_attempt: Arc::new(Mutex::new(None)),
        }
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lane(&self) -> MutexGuard<'_, ()> {
        self.lane.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes whenever the list, cache or notice changed.
    pub fn revision(&self) -> u64 {
        self.core().revision
    }

    fn save(core: &mut Core) -> bool {
        core.revision += 1;
        let Some(path) = core.path.clone() else { return true };
        let bytes = serde_json::to_vec_pretty(&core.persisted.to_json()).unwrap_or_default();
        write_atomic(&path, &bytes).is_ok()
    }

    fn held_for(core: &Core, hub: &str) -> Option<Doc> {
        core.held.as_ref().filter(|(h, _)| h == hub).map(|(_, d)| d.clone())
    }

    /// `snapshot()`
    pub fn snapshot(&self, target: &Target) -> Snapshot {
        let core = self.core();
        let hub = target.hub.clone();
        let doc = Self::held_for(&core, &hub);
        let subscriptions = if !target.shared {
            core.persisted.subscriptions.clone()
        } else if let Some(d) = &doc {
            d.subscriptions.clone()
        } else if core.persisted.cache_hub.is_empty() || core.persisted.cache_hub == hub {
            core.persisted.subscriptions.clone()
        } else {
            Vec::new()
        };
        let updated_at = if target.shared {
            doc.map(|d| if hub == "icloud" { d.revision_token } else { d.updated_at }).unwrap_or_default()
        } else if core.local_revision > 0 {
            format!("local:{}", core.local_revision)
        } else {
            String::new()
        };
        let orphaned = if target.shared && hub == core.persisted.orphaned_hub {
            core.persisted.orphaned.clone()
        } else {
            Vec::new()
        };
        Snapshot { hub, subscriptions, updated_at, orphaned }
    }

    /// `cacheSharedSubscriptions(doc, hub, missing)`
    fn cache_shared(&self, doc: Doc, hub: &str, current: &str, missing: Vec<Value>) -> bool {
        if hub != current {
            return false;
        }
        let mut core = self.core();
        let previous = Self::held_for(&core, hub);
        if previous.as_ref().is_some_and(|p| p.updated_at == doc.updated_at && p.revision_token == doc.revision_token)
            && core.persisted.cache_hub == hub
            && missing.is_empty()
        {
            return false;
        }
        core.held = Some((hub.to_string(), doc.clone()));
        // An unwritten Hub has not confirmed a deletion: keep its disk cache.
        if hub != "icloud" && doc.updated_at.is_empty() && core.persisted.cache_hub == hub {
            core.revision += 1;
            return true;
        }
        core.local_revision += 1;
        core.persisted.subscriptions = doc.subscriptions;
        core.persisted.cache_hub = hub.to_string();
        if !missing.is_empty() {
            core.persisted.orphaned_hub = hub.to_string();
            core.persisted.orphaned = missing;
        }
        if !Self::save(&mut core) {
            eprintln!("[sync] subscription state could not be written to disk");
        }
        true
    }

    fn icloud_doc(value: &Value) -> Option<Doc> {
        Some(Doc {
            updated_at: value.get("updatedAt").and_then(Value::as_str).unwrap_or("").to_string(),
            revision_token: value.get("revisionToken").and_then(Value::as_str).unwrap_or("").to_string(),
            subscriptions: value.get("subscriptions")?.as_array()?.clone(),
        })
    }

    fn hub_doc(doc: hub_client::HubDocument) -> Doc {
        Doc { updated_at: doc.updated_at, revision_token: String::new(), subscriptions: doc.subscriptions }
    }

    fn read_hub(source: &Source) -> Result<Doc, String> {
        match source {
            Source::Embedded(handle) => hub_client::hub_document(&handle.hub().get_subscriptions(), true)
                .map(Self::hub_doc)
                .ok_or_else(|| "Invalid Hub subscription list".into()),
            Source::Remote(endpoint) => {
                let transport = tm_sync::client::default_transport();
                hub_client::read_subscriptions(transport.as_ref(), endpoint).map(Self::hub_doc)
            }
            _ => Err("hub not configured".into()),
        }
    }

    /// The Hub's `write`: `Err((code, current winner))`.
    fn write_hub(source: &Source, list: &[Value], base: &str) -> Result<Doc, (String, Option<Doc>)> {
        match source {
            Source::Embedded(handle) => {
                match handle.hub().set_subscriptions(Some(&Value::Array(list.to_vec())), Some(&json!(base))) {
                    Ok(stored) => {
                        hub_client::hub_document(&stored, false).map(Self::hub_doc).ok_or(("write_failed".into(), None))
                    }
                    Err(tm_hub::HubError::Stale(current)) => {
                        Err(("stale_write".into(), hub_client::hub_document(&current, false).map(Self::hub_doc)))
                    }
                    Err(tm_hub::HubError::BadRequest(_)) => Err(("rejected".into(), None)),
                    Err(_) => Err(("write_failed".into(), None)),
                }
            }
            Source::Remote(endpoint) => {
                let transport = tm_sync::client::default_transport();
                hub_client::write_subscriptions(transport.as_ref(), endpoint, list, base).map(Self::hub_doc).map_err(
                    |e| {
                        let current = match &e {
                            hub_client::HubWriteError::Stale(Some(v)) => {
                                hub_client::hub_document(v, false).map(Self::hub_doc)
                            }
                            _ => None,
                        };
                        (e.code().to_string(), current)
                    },
                )
            }
            _ => Err(("unreachable".into(), None)),
        }
    }

    fn local_records(&self) -> Vec<Value> {
        let core = self.core();
        if core.persisted.cache_hub.is_empty() { core.persisted.subscriptions.clone() } else { Vec::new() }
    }

    /// `reconcileSubscriptions` + `refreshNow`.
    fn refresh_now(&self, target: &Target, current: &dyn Fn() -> String, seed: bool) -> Result<bool, String> {
        if !target.shared {
            let mut core = self.core();
            let had = core.held.take().is_some();
            return Ok(had);
        }
        let hub = target.hub.clone();
        {
            let mut core = self.core();
            if core.held.as_ref().is_some_and(|(h, _)| *h != hub) {
                core.held = None;
            }
        }
        let document = match &target.source {
            Source::Icloud(runtime) => {
                runtime.reconcile();
                if current() != hub {
                    return Ok(false);
                }
                match runtime.subscriptions().as_ref().and_then(Self::icloud_doc) {
                    Some(doc) => Some(doc),
                    None if !seed => None,
                    None => {
                        let local = self.local_records();
                        if local.is_empty() {
                            None
                        } else {
                            match runtime.save_subscriptions(&local, "") {
                                Ok(result) => result.winner.map(|w| {
                                    let mut doc = w.to_json();
                                    doc["revisionToken"] = json!(result.revision_token);
                                    Self::icloud_doc(&doc).unwrap_or_default()
                                }),
                                Err(e) if e.code == "stale_write" => {
                                    runtime.subscriptions().as_ref().and_then(Self::icloud_doc)
                                }
                                Err(e) => return Err(e.code),
                            }
                        }
                    }
                }
            }
            Source::Unavailable => return Ok(false),
            source => {
                let document = match Self::read_hub(source) {
                    Ok(d) => d,
                    Err(e) => {
                        eprintln!("[sync] subscriptions unavailable: {e}");
                        return Ok(false);
                    }
                };
                let local = self.local_records();
                if !document.updated_at.is_empty() || local.is_empty() {
                    Some(document)
                } else if !seed {
                    None
                } else {
                    match Self::write_hub(source, &local, "") {
                        Ok(d) => Some(d),
                        Err((code, current)) if code == "stale_write" => current,
                        Err((code, _)) => {
                            eprintln!("[sync] subscriptions unavailable: {code}");
                            return Ok(false);
                        }
                    }
                }
            }
        };
        let Some(document) = document else { return Ok(false) };
        if current() != hub {
            return Ok(false);
        }
        let local = self.local_records();
        let missing: Vec<Value> = if local.is_empty() {
            Vec::new()
        } else {
            local
                .into_iter()
                .filter(|entry| {
                    let id = entry.get("id");
                    id.is_some() && document.subscriptions.iter().find(|s| s.get("id") == id).is_none_or(|s| s != entry)
                })
                .collect()
        };
        Ok(self.cache_shared(document, &hub, &current(), missing))
    }

    /// `refresh({ seedFromLocal })`, queued.
    pub fn refresh(&self, target: &Target, current: &dyn Fn() -> String, seed: bool) -> bool {
        let _lane = self.lane();
        if current() != target.hub {
            return false;
        }
        self.refresh_now(target, current, seed).unwrap_or(false)
    }

    /// `receiveCloud(document)`: a discovered iCloud winner.
    pub fn receive_cloud(&self, document: &Value) -> bool {
        {
            let core = self.core();
            if core.persisted.cache_hub.is_empty() && !core.persisted.subscriptions.is_empty() {
                return false;
            }
        }
        match Self::icloud_doc(document) {
            Some(doc) => self.cache_shared(doc, "icloud", "icloud", Vec::new()),
            None => false,
        }
    }

    /// `maybeAdoptSharedSubscriptionRevision(stats)`: a stats frame names a
    /// newer list. Retries the same stamp at most once a minute.
    pub fn maybe_adopt_revision(&self, stats: &Value, target: &Target, current: &dyn Fn() -> String) -> bool {
        let Some(revision) = stats.get("subscriptionsUpdatedAt").and_then(Value::as_str) else { return false };
        if !target.shared {
            return false;
        }
        let version = Self::held_for(&self.core(), &target.hub).map(|d| d.updated_at).unwrap_or_default();
        if revision == version {
            return false;
        }
        {
            let mut last = self.last_attempt.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((hub, rev, at)) = last.as_ref()
                && *hub == target.hub
                && rev == revision
                && at.elapsed() < std::time::Duration::from_secs(60)
            {
                return false;
            }
            *last = Some((target.hub.clone(), revision.to_string(), std::time::Instant::now()));
        }
        let _lane = self.lane();
        self.refresh_now(target, current, false).unwrap_or(false)
    }

    /// `recordsForHub`: normalize once, never coerce a price.
    fn records_for_hub(records: &[Value]) -> Result<Vec<Value>, String> {
        if model::find_unsupported_currency(records).is_some() {
            return Err(failure("rejected"));
        }
        let normalized = model::normalize_subscriptions(Some(&Value::Array(records.to_vec())), Fx::Codes);
        if normalized.len() != records.len() {
            return Err(failure("write_failed"));
        }
        Ok(normalized)
    }

    /// `write(hub, edit)` for a normal edit or an adoption.
    fn write(
        &self,
        target: &Target,
        current: &dyn Fn() -> String,
        list: Option<(Vec<Value>, String)>,
        orphans: Option<Vec<Value>>,
    ) -> Result<bool, (String, bool)> {
        let hub = target.hub.clone();
        let cloud = match &target.source {
            Source::Icloud(r) => Some(r.clone()),
            _ if hub == "icloud" => return Err(("icloud_unavailable".into(), false)),
            _ => None,
        };
        let (list, version, adopting) = match (list, orphans) {
            (_, Some(orphans)) => {
                let adopting =
                    if cloud.is_some() { orphans } else { Self::records_for_hub(&orphans).map_err(|c| (c, false))? };
                let held = match &cloud {
                    Some(c) => c.subscriptions().as_ref().and_then(Self::icloud_doc),
                    None => Self::held_for(&self.core(), &hub),
                };
                let mut merged: Vec<Value> = held.as_ref().map(|h| h.subscriptions.clone()).unwrap_or_default();
                for orphan in &adopting {
                    match merged.iter_mut().find(|m| m.get("id") == orphan.get("id")) {
                        Some(slot) => *slot = orphan.clone(),
                        None => merged.push(orphan.clone()),
                    }
                }
                let version =
                    held.map(|h| if cloud.is_some() { h.revision_token } else { h.updated_at }).unwrap_or_default();
                (merged, version, Some(adopting))
            }
            (Some((list, version)), None) => (list, version, None),
            (None, None) => return Ok(false),
        };
        let confirm = |winner: &[Value], refreshed: bool| -> Result<(), (String, bool)> {
            if let Some(expected) = &adopting
                && expected.iter().any(|e| winner.iter().find(|w| w.get("id") == e.get("id")) != Some(e))
            {
                return Err(("stale_write".into(), refreshed));
            }
            Ok(())
        };
        match cloud {
            None => {
                // Never rebase an edit onto a document that arrived meanwhile.
                let held_version = Self::held_for(&self.core(), &hub).map(|d| d.updated_at).unwrap_or_default();
                if version != held_version {
                    return Err(("stale_write".into(), false));
                }
                let stored = match Self::write_hub(&target.source, &list, &version) {
                    Ok(stored) => stored,
                    Err((code, Some(winner))) if code == "stale_write" => {
                        let refreshed = self.cache_shared(winner, &hub, &current(), Vec::new());
                        return Err((code, refreshed));
                    }
                    Err((code, _)) => return Err((code, false)),
                };
                let winner = stored.subscriptions.clone();
                let refreshed = self.cache_shared(stored, &hub, &current(), Vec::new());
                if current() != hub {
                    return Err(("hub_changed".into(), refreshed));
                }
                confirm(&winner, refreshed)?;
                Ok(refreshed)
            }
            Some(runtime) => {
                let result = runtime.save_subscriptions(&list, &version).map_err(|e| (e.code, false))?;
                if current() != hub {
                    return Err(("hub_changed".into(), false));
                }
                let refreshed = result.winner.as_ref().is_some_and(|w| {
                    let mut doc = w.to_json();
                    doc["revisionToken"] = json!(result.revision_token);
                    Self::icloud_doc(&doc).is_some_and(|d| self.cache_shared(d, &hub, &current(), Vec::new()))
                });
                if adopting.is_none() {
                    return Ok(refreshed);
                }
                let Some(winner) = result.winner.filter(|_| result.errors.is_empty()) else {
                    return Err(("icloud_adoption_unconfirmed".into(), refreshed));
                };
                confirm(&winner.subscriptions, refreshed)?;
                Ok(refreshed)
            }
        }
    }

    /// `saveLocalSubscriptions(list, version)`
    fn save_local(&self, list: &[Value], version: &str) -> Result<(), String> {
        let mut core = self.core();
        let current = if core.local_revision > 0 { format!("local:{}", core.local_revision) } else { String::new() };
        if core.local_revision > 0 && version != current {
            return Err(failure("stale_write"));
        }
        core.persisted.subscriptions = model::normalize_subscriptions(Some(&Value::Array(list.to_vec())), Fx::Codes);
        core.persisted.cache_hub.clear();
        if !Self::save(&mut core) {
            return Err(failure("write_failed"));
        }
        core.local_revision += 1;
        Ok(())
    }

    /// `editor.save(list, base)` → the IPC failure code
    /// (`subscriptionWriteFailureCode`) on error.
    pub fn save_list(
        &self,
        target: &Target,
        current: &dyn Fn() -> String,
        list: Vec<Value>,
        base_hub: &str,
        base_version: &str,
    ) -> Result<(), String> {
        if base_hub != current() {
            return Err("hub_changed".into());
        }
        if !target.shared {
            return self.save_local(&list, base_version).map_err(|c| write_failure_code(&c, false));
        }
        let _lane = self.lane();
        if base_hub != current() {
            return Err("hub_changed".into());
        }
        self.write(target, current, Some((list, base_version.to_string())), None)
            .map(|_| ())
            .map_err(|(code, _)| write_failure_code(&code, target.hub == "icloud"))
    }

    /// `editor.decide(hub, 'adopt' | 'discard')`
    pub fn decide(&self, target: &Target, current: &dyn Fn() -> String, adopt: bool) -> Result<(), String> {
        let cloud = target.hub == "icloud";
        if target.hub != current() {
            return Err("hub_changed".into());
        }
        let pending = self.snapshot(target).orphaned;
        if pending.is_empty() {
            return Ok(());
        }
        let _lane = self.lane();
        if self.snapshot(target).orphaned != pending {
            return Err("stale_write".into());
        }
        if adopt {
            self.write(target, current, None, Some(pending.clone()))
                .map_err(|(code, _)| write_failure_code(&code, cloud))?;
            if self.snapshot(target).orphaned != pending {
                return Err("stale_write".into());
            }
        }
        let mut core = self.core();
        let previous = (core.persisted.orphaned_hub.clone(), core.persisted.orphaned.clone());
        core.persisted.orphaned_hub.clear();
        core.persisted.orphaned.clear();
        if !Self::save(&mut core) {
            (core.persisted.orphaned_hub, core.persisted.orphaned) = previous;
            return Err("write_failed".into());
        }
        Ok(())
    }

    /// `hasCloudDocument()`
    pub fn has_cloud_document(&self) -> bool {
        Self::held_for(&self.core(), "icloud").is_some()
    }
}

/// `subscriptionWriteFailureCode`: only a code reaches the UI.
pub fn write_failure_code(code: &str, cloud: bool) -> String {
    match code {
        "rejected" => "hub_rejected".into(),
        "stale_write" | "write_failed" | "hub_changed" | "hub_outdated" => code.into(),
        "icloud_unavailable" | "icloud_stopped" | "icloud_adoption_unconfirmed" => {
            if cloud {
                code.into()
            } else {
                "hub_unreachable".into()
            }
        }
        _ => if cloud { "icloud_write_failed" } else { "hub_unreachable" }.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str) -> Value {
        json!({"id": id, "provider": "codex", "amountMinor": 2000, "currency": "USD", "startDate": "2026-01-01"})
    }

    #[::core::prelude::v1::test]
    fn local_saves_are_versioned_and_reject_stale_bases() {
        let store = Store::memory(Vec::new());
        let target = Target { hub: String::new(), shared: false, source: Source::Local };
        let current = || String::new();
        store.save_list(&target, &current, vec![record("a")], "", "").unwrap();
        let snap = store.snapshot(&target);
        assert_eq!((snap.subscriptions.len(), snap.updated_at.as_str()), (1, "local:1"));
        assert_eq!(store.save_list(&target, &current, vec![], "", "").unwrap_err(), "stale_write");
        store.save_list(&target, &current, vec![], "", "local:1").unwrap();
        assert!(store.snapshot(&target).subscriptions.is_empty());
        assert_eq!(store.save_list(&target, &current, vec![], "x", "local:2").unwrap_err(), "hub_changed");
    }

    #[::core::prelude::v1::test]
    fn the_embedded_hub_seeds_from_local_records_and_keeps_orphans() {
        let dir = std::env::temp_dir().join(format!("tm-subs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = tm_hub::HubConfig {
            host: "127.0.0.1".into(),
            port: 0,
            data_path: dir.join("hub.json"),
            ..tm_hub::HubConfig::default()
        };
        let handle = Arc::new(tm_hub::Hub::start(config).unwrap());
        let store = Store::memory(vec![model::normalize_subscription(&record("a"), Fx::Codes).unwrap()]);
        let target =
            Target { hub: "http://127.0.0.1:1".into(), shared: true, source: Source::Embedded(handle.clone()) };
        let hub_id = target.hub.clone();
        let current = move || hub_id.clone();
        assert!(store.refresh(&target, &current, true));
        let snap = store.snapshot(&target);
        assert_eq!(snap.subscriptions.len(), 1);
        assert!(!snap.updated_at.is_empty());
        // An edit on the held version goes through; a stale base does not.
        store.save_list(&target, &current, vec![record("a"), record("b")], &target.hub, &snap.updated_at).unwrap();
        assert_eq!(store.snapshot(&target).subscriptions.len(), 2);
        assert_eq!(
            store.save_list(&target, &current, vec![], &target.hub, &snap.updated_at).unwrap_err(),
            "stale_write"
        );
        let _ = handle.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
