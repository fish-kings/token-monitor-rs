//! Shared sync content and session-title consent against one Hub.
//!
//! Ports upstream `src/electron/syncContentRuntime.js`
//! (`createSyncContentRuntime`, `normalizeSyncContentState`,
//! `destinationBinding`, `sameDestination`, `destinationLabel`). Upstream
//! serializes work on a promise lane; here every operation takes `&mut self`
//! (the owner keeps the runtime behind one mutex), so destination checks
//! after each request still guard against a Hub change made by the host
//! between calls. Upload "abort signals" are an epoch: an upload prepared
//! under an older epoch must not send titles.
//!
//! Secrets: contexts (URL + shared secret) are kept in memory and in the
//! cleanup journal store ([`CleanupStore`], backed by the rewrite's
//! credential store); the persisted preference state holds random ids only.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::content::{normalize_shared_sync_value, valid_title_owner};

/// `KINDS`.
pub const KINDS: [&str; 2] = ["modelAliases", "customPricing"];

fn empty_selection() -> Value {
    json!({ "sessionTitles": false, "modelAliases": false, "customPricing": false })
}

/// `destinationBinding(context)`: `{mode, url, secret, deviceId}` for a
/// client/host destination with a plain http(s) URL.
pub fn destination_binding(context: &Value) -> Option<Value> {
    let url = context.get("url").and_then(Value::as_str).filter(|u| !u.is_empty())?;
    let mode = context.get("mode").and_then(Value::as_str).filter(|m| *m == "client" || *m == "host")?;
    let mut parsed = reqwest::Url::parse(url).ok()?;
    if !["http", "https"].contains(&parsed.scheme()) || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    parsed.set_fragment(None);
    let href = parsed.as_str().trim_end_matches('/').to_string();
    let text = |k: &str| context.get(k).map(crate::delta::js_string).unwrap_or_default();
    Some(json!({ "mode": mode, "url": href, "secret": text("secret"), "deviceId": text("deviceId") }))
}

/// `sameDestination(left, right)`.
pub fn same_destination(left: &Value, right: &Value) -> bool {
    destination_binding(left) == destination_binding(right)
}

/// `destinationLabel(context)`: the URL's host (with port).
pub fn destination_label(context: &Value) -> String {
    let Some(url) = context.get("url").and_then(Value::as_str).and_then(|u| reqwest::Url::parse(u).ok()) else {
        return String::new();
    };
    match (url.host_str(), url.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        _ => String::new(),
    }
}

/// `normalizeSyncContentState(value)`.
pub fn normalize_sync_content_state(value: Option<&Value>) -> Value {
    let v = value.cloned().unwrap_or(Value::Null);
    let mut enabled = empty_selection();
    for k in ["sessionTitles", "modelAliases", "customPricing"] {
        enabled[k] = json!(v.get("enabled").and_then(|e| e.get(k)) == Some(&Value::Bool(true)));
    }
    let mut out = json!({ "identity": v.get("identity").and_then(Value::as_str).unwrap_or(""), "enabled": enabled });
    if let Some(c) = v.get("committedTitleAdmission").filter(|c| valid_title_owner(Some(c))) {
        out["committedTitleAdmission"] = c.clone();
    }
    if let Some(o) = v.get("titleOwner").filter(|o| valid_title_owner(Some(o))) {
        out["titleOwner"] = o.clone();
    }
    let pending: Vec<Value> = v
        .get("pendingTitleCleanup")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| r.get("identity").is_some_and(Value::is_string) && r.get("deviceId").is_some_and(Value::is_string))
        .map(|r| {
            let mut row = json!({ "identity": r["identity"], "deviceId": r["deviceId"],
                "destination": r.get("destination").and_then(Value::as_str).unwrap_or("") });
            if valid_title_owner(r.get("owner")) {
                row["owner"] = r["owner"].clone();
            }
            row
        })
        .collect();
    out["pendingTitleCleanup"] = Value::Array(pending);
    out
}

/// A runtime error code (`syncError(code)`), with the Hub's current
/// document for `conflict`.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncError {
    pub code: String,
    pub document: Option<Value>,
}

fn err(code: &str) -> SyncError {
    SyncError { code: code.into(), document: None }
}

type Res<T> = Result<T, SyncError>;

/// What the runtime needs from the app.
pub trait SyncContentHost {
    /// `{mode, url, secret, deviceId}` of the configured Hub.
    fn context(&self) -> Value;
    /// Persisted preference state (random ids only).
    fn state(&self) -> anyhow::Result<Value>;
    fn save_state(&self, state: &Value) -> anyhow::Result<()>;
    fn local_value(&self, kind: &str) -> Value;
    fn apply_local_value(&self, kind: &str, value: Value) -> anyhow::Result<()>;
    /// One Hub request: `(status, body)`, or `None` when unreachable.
    fn request(&self, context: &Value, path: &str, method: &str, body: Option<&Value>) -> Option<(u16, Value)>;
    fn on_status(&self, _status: &Value) {}
    fn now_ms(&self) -> i64;
}

/// Cleanup journals and identity resolution (the credential queue).
pub trait CleanupStore {
    fn load(&self) -> anyhow::Result<Vec<(String, Value)>>;
    fn save(&self, context: &Value) -> anyhow::Result<()>;
    fn remove(&self, identity: &str) -> anyhow::Result<()>;
    fn resolve_identity(&self, context: &Value) -> anyhow::Result<String>;
}

impl<C: super::content_credentials::HubCredentials> CleanupStore
    for super::content_credentials::SyncContentCredentialQueue<C>
{
    fn load(&self) -> anyhow::Result<Vec<(String, Value)>> {
        self.read()
    }

    fn save(&self, context: &Value) -> anyhow::Result<()> {
        super::content_credentials::SyncContentCredentialQueue::save(self, context)
    }

    fn remove(&self, identity: &str) -> anyhow::Result<()> {
        super::content_credentials::SyncContentCredentialQueue::remove(self, identity)
    }

    fn resolve_identity(&self, context: &Value) -> anyhow::Result<String> {
        super::content_credentials::SyncContentCredentialQueue::resolve_identity(self, context)
    }
}

/// `prepareUpload()` result.
#[derive(Debug, Clone, PartialEq)]
pub struct UploadPermission {
    pub sync_session_titles: bool,
    pub session_title_sync_generation: Option<i64>,
    pub identity: String,
    /// The abort epoch this permission belongs to.
    pub epoch: u64,
}

/// `configure(options)` input.
#[derive(Debug, Clone, Default)]
pub struct ConfigureOptions {
    pub kind: String,
    pub enabled: bool,
    pub identity: String,
    pub confirmed: bool,
    /// `local` or `server` for shared documents.
    pub source: String,
    pub revision: i64,
    pub local_fingerprint: String,
}

/// `createSyncContentRuntime`.
pub struct SyncContentRuntime<H: SyncContentHost, S: CleanupStore> {
    host: H,
    store: Option<S>,
    context: Value,
    identity: String,
    capabilities: Option<Value>,
    capability_at: i64,
    documents: Map<String, Value>,
    error: String,
    connection_error: String,
    title_policy: Option<Value>,
    title_enable_pending: Option<(String, Option<String>)>,
    epoch: u64,
    last_catch_up: (String, String, i64, bool),
    last_local_catch_up: (String, String, i64, bool),
    cleanup_contexts: HashMap<String, Value>,
    cleanup_loaded: bool,
    storage_blocked: bool,
    recovery_failed: bool,
    ephemeral: Option<(Value, String)>,
    cleanup_writes_pending: HashSet<String>,
    volatile_state: Option<Value>,
}

const NEVER: i64 = i64::MIN / 2;

impl<H: SyncContentHost, S: CleanupStore> SyncContentRuntime<H, S> {
    /// `store == None` uses an ephemeral identity (non-persistent adapters).
    pub fn new(host: H, store: Option<S>) -> Self {
        let mut rt = SyncContentRuntime {
            host,
            store,
            context: Value::Null,
            identity: String::new(),
            capabilities: None,
            capability_at: NEVER,
            documents: Map::new(),
            error: String::new(),
            connection_error: String::new(),
            title_policy: None,
            title_enable_pending: None,
            epoch: 0,
            last_catch_up: (String::new(), String::new(), NEVER, false),
            last_local_catch_up: (String::new(), String::new(), NEVER, false),
            cleanup_contexts: HashMap::new(),
            cleanup_loaded: false,
            storage_blocked: false,
            recovery_failed: false,
            ephemeral: None,
            cleanup_writes_pending: HashSet::new(),
            volatile_state: None,
        };
        rt.recover_storage();
        rt.context = rt.capture();
        rt.identity = rt.context["identity"].as_str().unwrap_or_default().to_string();
        rt
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    /// Whether an upload prepared under `epoch` was aborted since.
    pub fn is_aborted(&self, epoch: u64) -> bool {
        epoch != self.epoch
    }

    fn state(&mut self) -> Value {
        if let Some(v) = &self.volatile_state {
            return normalize_sync_content_state(Some(v));
        }
        match self.host.state() {
            Ok(v) => normalize_sync_content_state(Some(&v)),
            Err(_) => {
                self.storage_blocked = true;
                self.error = "cleanup_pending".into();
                normalize_sync_content_state(None)
            }
        }
    }

    fn persist(&mut self, next: &Value, retain_on_failure: bool) -> anyhow::Result<()> {
        let normalized = normalize_sync_content_state(Some(next));
        match self.host.save_state(&normalized) {
            Ok(()) => {
                self.volatile_state = None;
                Ok(())
            }
            Err(e) => {
                if retain_on_failure {
                    self.volatile_state = Some(normalized);
                }
                Err(e)
            }
        }
    }

    fn abort_uploads(&mut self) {
        self.epoch += 1;
        self.title_policy = None;
    }

    fn resolve_identity(&mut self, next: &Value) -> anyhow::Result<String> {
        if let Some(store) = &self.store {
            return store.resolve_identity(next);
        }
        if destination_binding(next).is_none() {
            return Ok(String::new());
        }
        if !self.ephemeral.as_ref().is_some_and(|(b, _)| same_destination(b, next)) {
            self.ephemeral = Some((next.clone(), uuid::Uuid::new_v4().to_string()));
        }
        Ok(self.ephemeral.as_ref().map(|(_, id)| id.clone()).unwrap_or_default())
    }

    fn capture(&mut self) -> Value {
        let mut next = self.host.context();
        if !next.is_object() {
            next = json!({});
        }
        let identity = if destination_binding(&next).is_some() {
            match self.resolve_identity(&next) {
                Ok(id) => id,
                Err(_) => {
                    self.storage_blocked = true;
                    self.error = "cleanup_pending".into();
                    String::new()
                }
            }
        } else {
            String::new()
        };
        next["identity"] = json!(identity);
        next
    }

    fn id_of(v: &Value) -> String {
        v.get("identity").and_then(Value::as_str).unwrap_or_default().to_string()
    }

    fn is_current(&mut self, captured: &Value) -> bool {
        let id = Self::id_of(captured);
        !id.is_empty() && same_destination(captured, &self.host.context()) && id == Self::id_of(&self.capture())
    }

    fn assert_current(&mut self, captured: &Value) -> Res<()> {
        if self.is_current(captured) { Ok(()) } else { Err(err("hub_changed")) }
    }

    fn pending_rows(saved: &Value) -> Vec<Value> {
        saved["pendingTitleCleanup"].as_array().cloned().unwrap_or_default()
    }

    fn has_pending_title_cleanup(&self, captured: &Value, pending: &[Value]) -> bool {
        let id = Self::id_of(captured);
        pending.iter().any(|row| {
            let rid = Self::id_of(row);
            rid == id || self.cleanup_contexts.get(&rid).is_some_and(|c| same_destination(c, captured))
        })
    }

    fn title_cleanup_blocks_admission(&self, current: &Value, saved: &Value) -> bool {
        let pending = Self::pending_rows(saved);
        let scoped = self.capabilities.as_ref().and_then(|c| c["sessionTitles"].get("scopedCleanup"))
            == Some(&Value::Bool(true));
        self.has_pending_title_cleanup(current, &pending)
            || pending.iter().any(|r| r.get("owner").is_none() || !scoped)
            || saved
                .get("committedTitleAdmission")
                .and_then(Value::as_str)
                .is_some_and(|c| self.cleanup_contexts.contains_key(c))
    }

    /// `status()`.
    pub fn status(&mut self) -> Value {
        let current = self.capture();
        let saved = self.state();
        let cid = Self::id_of(&current);
        let same = !cid.is_empty() && self.identity == cid;
        let revisions: Map<String, Value> = KINDS
            .iter()
            .map(|k| ((*k).into(), self.documents.get(*k).and_then(|d| d.get("revision")).cloned().unwrap_or(json!(0))))
            .collect();
        let enabled = if !self.storage_blocked && Self::id_of(&saved) == cid && !cid.is_empty() {
            saved["enabled"].clone()
        } else {
            empty_selection()
        };
        let pending = Self::pending_rows(&saved);
        json!({
            "identity": cid,
            "destination": destination_label(&current),
            "supported": same && self.capabilities.as_ref().and_then(|c| c.get("version")) == Some(&json!(1)),
            "serverTitlesEnabled": same && self.capabilities.as_ref().and_then(|c| c["sessionTitles"].get("enabled")) == Some(&Value::Bool(true)),
            "enabled": enabled,
            "revisions": revisions,
            "pendingTitleCleanup": self.storage_blocked || self.volatile_state.is_some() || !pending.is_empty() || !self.cleanup_contexts.is_empty(),
            "currentTitleCleanupPending": self.storage_blocked || self.volatile_state.is_some() || !self.cleanup_writes_pending.is_empty()
                || self.title_cleanup_blocks_admission(&current, &saved),
            "connectionError": if cid == self.identity { self.connection_error.clone() } else { String::new() },
            "error": if self.storage_blocked { "cleanup_pending".to_string() } else if !cid.is_empty() { self.error.clone() } else { "unsupported".to_string() },
        })
    }

    fn emit(&mut self) {
        let s = self.status();
        self.host.on_status(&s);
    }

    fn add_cleanup(&mut self, previous: &Value, saved: &Value) -> Value {
        let pid = Self::id_of(previous);
        let pending = Self::pending_rows(saved);
        let enable_pending = self.title_enable_pending.as_ref().is_some_and(|(id, _)| *id == pid);
        if pid.is_empty()
            || (saved["enabled"]["sessionTitles"] != json!(true)
                && !enable_pending
                && !pending.iter().any(|r| Self::id_of(r) == pid))
        {
            return saved.clone();
        }
        let existing = pending.iter().find(|r| Self::id_of(r) == pid);
        let owner = match existing {
            Some(e) => e.get("owner").cloned(),
            None if enable_pending => {
                self.title_enable_pending.as_ref().and_then(|(_, o)| o.clone()).map(Value::String)
            }
            None => saved.get("titleOwner").cloned(),
        };
        let mut target = previous.clone();
        match &owner {
            Some(o) => target["owner"] = o.clone(),
            None => {
                if let Some(m) = target.as_object_mut() {
                    m.shift_remove("owner");
                }
            }
        }
        self.cleanup_contexts.insert(pid.clone(), target.clone());
        match self.store.as_ref().map(|s| s.save(&target)).unwrap_or(Ok(())) {
            Ok(()) => {
                self.cleanup_writes_pending.remove(&pid);
            }
            Err(_) => {
                self.cleanup_writes_pending.insert(pid.clone());
                self.error = "cleanup_pending".into();
            }
        }
        let mut rows: Vec<Value> = pending.into_iter().filter(|r| Self::id_of(r) != pid).collect();
        let mut row = json!({ "identity": pid, "deviceId": previous.get("deviceId").cloned().unwrap_or(json!("")),
            "destination": destination_label(previous) });
        if let Some(o) = owner {
            row["owner"] = o;
        }
        rows.push(row);
        let mut out = saved.clone();
        out["pendingTitleCleanup"] = Value::Array(rows);
        out
    }

    /// `invalidate()`: notice a destination change.
    pub fn invalidate(&mut self) -> Value {
        let next = self.capture();
        let saved = self.state();
        let nid = Self::id_of(&next);
        if nid != self.identity || Self::id_of(&saved) != nid {
            self.abort_uploads();
            let previous = self.context.clone();
            let mut with_cleanup = self.add_cleanup(&previous, &saved);
            self.context = next.clone();
            self.identity = nid.clone();
            self.connection_error.clear();
            self.capabilities = None;
            self.documents.clear();
            self.title_policy = None;
            self.capability_at = NEVER;
            with_cleanup["identity"] = json!(nid);
            with_cleanup["enabled"] = empty_selection();
            if let Some(m) = with_cleanup.as_object_mut() {
                m.shift_remove("titleOwner");
            }
            if self.persist(&with_cleanup, true).is_err() {
                self.error = "cleanup_pending".into();
            }
        }
        next
    }

    fn recover_storage(&mut self) {
        let reset_consent = self.recovery_failed;
        self.storage_blocked = false;
        let result = (|| -> Res<()> {
            if !self.cleanup_loaded {
                let rows = self
                    .store
                    .as_ref()
                    .map(|s| s.load())
                    .unwrap_or_else(|| Ok(Vec::new()))
                    .map_err(|_| err("cleanup_pending"))?;
                self.cleanup_contexts.extend(rows);
                self.cleanup_loaded = true;
            }
            let current = self.capture();
            if self.storage_blocked {
                self.recovery_failed = true;
                return Ok(());
            }
            let saved = self.state();
            if self.storage_blocked {
                return Err(err("cleanup_pending"));
            }
            let mut pending: Vec<Value> = Self::pending_rows(&saved)
                .into_iter()
                .map(|row| {
                    let rid = Self::id_of(&row);
                    if let Some(m) = self
                        .cleanup_contexts
                        .values()
                        .find(|t| t.get("legacyIdentity").and_then(Value::as_str) == Some(rid.as_str()))
                    {
                        let mut r = row.clone();
                        r["identity"] = m["identity"].clone();
                        return r;
                    }
                    if rid.len() == 64 && rid.bytes().all(|b| b.is_ascii_hexdigit()) {
                        let mut r = row.clone();
                        r["identity"] = json!(uuid::Uuid::new_v4().to_string());
                        return r;
                    }
                    row
                })
                .collect();
            let committed = saved.get("committedTitleAdmission").and_then(Value::as_str).map(String::from);
            for (id, target) in self.cleanup_contexts.clone() {
                if committed.as_deref() == Some(id.as_str()) {
                    match self.store.as_ref().map(|s| s.remove(&id)).unwrap_or(Ok(())) {
                        Ok(()) => {
                            self.cleanup_contexts.remove(&id);
                            self.cleanup_writes_pending.remove(&id);
                        }
                        Err(_) => self.error = "cleanup_pending".into(),
                    }
                    continue;
                }
                if !pending.iter().any(|r| Self::id_of(r) == id) {
                    let mut row = json!({ "identity": id, "deviceId": target.get("deviceId").cloned().unwrap_or(json!("")),
                        "destination": destination_label(&target) });
                    if let Some(o) = target.get("owner") {
                        row["owner"] = o.clone();
                    }
                    pending.push(row);
                }
            }
            let mut next = saved.clone();
            next["pendingTitleCleanup"] = Value::Array(pending.clone());
            let current_cleanup = self.has_pending_title_cleanup(&current, &pending);
            let cid = Self::id_of(&current);
            let changed = Self::id_of(&saved) != cid;
            if (reset_consent || changed) && saved["enabled"]["sessionTitles"] == json!(true) && !cid.is_empty() {
                next = self.add_cleanup(&current, &next);
            }
            if changed {
                next["identity"] = json!(cid);
                next["enabled"] = empty_selection();
                if let Some(m) = next.as_object_mut() {
                    m.shift_remove("titleOwner");
                }
            } else if reset_consent || current_cleanup {
                next["enabled"]["sessionTitles"] = json!(false);
            }
            if self.volatile_state.is_some() || normalize_sync_content_state(Some(&next)) != saved {
                self.persist(&next, true).map_err(|_| err("cleanup_pending"))?;
            }
            self.recovery_failed = false;
            Ok(())
        })();
        if result.is_err() {
            self.recovery_failed = true;
            self.storage_blocked = true;
            self.error = "cleanup_pending".into();
        }
    }

    /// `beforeDestinationChange(nextContext)`: make the OFF choice and old
    /// context durable before the host commits a new destination.
    pub fn before_destination_change(&mut self, next_context: &Value) -> Res<()> {
        if same_destination(&self.context, next_context) {
            return Ok(());
        }
        self.abort_uploads();
        self.capabilities = None;
        self.documents.clear();
        self.capability_at = NEVER;
        self.recover_storage();
        let saved = self.state();
        let attempt = (|| -> Res<()> {
            if self.storage_blocked || self.volatile_state.is_some() || !self.cleanup_writes_pending.is_empty() {
                return Err(err("cleanup_pending"));
            }
            let previous = self.context.clone();
            let mut next = self.add_cleanup(&previous, &saved);
            next["enabled"] = empty_selection();
            self.persist(&next, true).map_err(|_| err("cleanup_pending"))?;
            if !self.cleanup_writes_pending.is_empty() {
                return Err(err("cleanup_pending"));
            }
            Ok(())
        })();
        if attempt.is_err() {
            let mut v = self.state();
            v["enabled"] = empty_selection();
            self.volatile_state = Some(v);
            self.error = "cleanup_pending".into();
            self.emit();
            return Err(err("cleanup_pending"));
        }
        self.emit();
        Ok(())
    }

    fn api(&mut self, captured: &Value, path: &str, method: &str, body: Option<&Value>) -> Res<Value> {
        let response = self.host.request(captured, path, method, body);
        let failure = match &response {
            None => "unreachable",
            Some((409, _)) => "conflict",
            Some((404 | 405, _)) => "unsupported",
            Some((401, _)) => "unauthorized",
            Some((403, b)) => {
                if b.get("error").and_then(Value::as_str) == Some("title_owner_changed") {
                    "title_owner_changed"
                } else {
                    "titles_not_allowed"
                }
            }
            Some((s, _)) if !(200..300).contains(s) => "unreachable",
            _ => "",
        };
        if ["unreachable", "unauthorized", "unsupported"].contains(&failure)
            && Self::id_of(captured) == self.identity
            && same_destination(captured, &self.host.context())
        {
            self.connection_error = failure.into();
        }
        if failure == "conflict" {
            return Err(SyncError { code: failure.into(), document: response.map(|r| r.1) });
        }
        if !failure.is_empty() {
            return Err(err(failure));
        }
        Ok(response.map(|r| r.1).unwrap_or(Value::Null))
    }

    fn discover(&mut self, captured: &Value, force: bool) -> Res<Value> {
        if self.storage_blocked || self.volatile_state.is_some() || !self.cleanup_writes_pending.is_empty() {
            return Err(err("cleanup_pending"));
        }
        if Self::id_of(captured).is_empty() {
            return Err(err("unsupported"));
        }
        let now = self.host.now_ms();
        if !force && now - self.capability_at < 60_000 {
            return match &self.capabilities {
                Some(c) => Ok(c.clone()),
                None => Err(err(if self.error.is_empty() { "unsupported" } else { &self.error })),
            };
        }
        self.capability_at = now;
        let value = self.api(captured, "/api/sync/content", "GET", None)?;
        self.assert_current(captured)?;
        if value.get("version") != Some(&json!(1))
            || value.get("sharedSettings") != Some(&Value::Bool(true))
            || !value.get("sessionTitles").and_then(|t| t.get("enabled")).is_some_and(Value::is_boolean)
        {
            self.connection_error = "unsupported".into();
            return Err(err("unsupported"));
        }
        self.capabilities = Some(value.clone());
        self.capability_at = self.host.now_ms();
        Ok(value)
    }

    fn normalize(kind: &str, value: &Value) -> Res<Value> {
        normalize_shared_sync_value(kind, value).map_err(|_| err("unsupported"))
    }

    fn document(kind: &str, value: &Value) -> Res<Value> {
        let rev = value.get("revision").and_then(Value::as_i64);
        if value.get("version") != Some(&json!(1)) || rev.is_none_or(|r| r < 0) || value.get("value").is_none() {
            return Err(err("unsupported"));
        }
        let mut d = value.clone();
        if !value["value"].is_null() {
            d["value"] = Self::normalize(kind, &value["value"])?;
        }
        Ok(d)
    }

    fn read_document(&mut self, captured: &Value, kind: &str) -> Res<Value> {
        let raw = self.api(captured, &format!("/api/sync/settings/{kind}"), "GET", None)?;
        let d = Self::document(kind, &raw)?;
        self.assert_current(captured)?;
        Ok(d)
    }

    fn fingerprint(kind: &str, value: &Value) -> String {
        normalize_shared_sync_value(kind, value)
            .map(|v| serde_json::to_string(&v).unwrap_or_default())
            .unwrap_or_default()
    }

    fn count(kind: &str, value: &Value) -> usize {
        if kind == "customPricing" {
            value.as_array().map_or(0, Vec::len)
        } else {
            value.get("modelAliases").and_then(Value::as_object).map_or(0, Map::len)
        }
    }

    fn titles_path(captured: &Value) -> String {
        format!(
            "/api/sync/titles/{}",
            crate::fixed_range_pages::encode_query(captured["deviceId"].as_str().unwrap_or(""))
        )
    }

    fn revoke(&mut self, captured: &Value, owner: Option<&str>) -> Res<()> {
        let mut body = json!({ "enabled": false });
        if let Some(o) = owner {
            body["owner"] = json!(o);
        }
        let result = self.api(captured, &Self::titles_path(captured), "PUT", Some(&body))?;
        if owner.is_some() && result.get("ok") != Some(&Value::Bool(true)) {
            return Err(err("unsupported"));
        }
        let cid = Self::id_of(captured);
        let saved = self.state();
        let mut next = saved.clone();
        next["pendingTitleCleanup"] =
            Value::Array(Self::pending_rows(&saved).into_iter().filter(|r| Self::id_of(r) != cid).collect());
        self.persist(&next, false).map_err(|_| err("cleanup_pending"))?;
        if self.store.as_ref().map(|s| s.remove(&cid)).unwrap_or(Ok(())).is_err() {
            let mut pending = Self::pending_rows(&saved);
            if !pending.iter().any(|r| Self::id_of(r) == cid) {
                let mut row = json!({ "identity": cid, "deviceId": captured["deviceId"], "destination": destination_label(captured) });
                if let Some(o) = owner {
                    row["owner"] = json!(o);
                }
                pending.push(row);
            }
            let mut s = self.state();
            s["pendingTitleCleanup"] = Value::Array(pending);
            let _ = self.persist(&s, true);
            return Err(err("cleanup_pending"));
        }
        self.cleanup_contexts.remove(&cid);
        self.cleanup_writes_pending.remove(&cid);
        if self.is_current(captured) {
            self.title_policy = Some(json!({ "enabled": false }));
        }
        Ok(())
    }

    fn retry_cleanup_inner(&mut self) {
        self.recover_storage();
        let current = self.invalidate();
        if self.storage_blocked {
            return;
        }
        if let Some(v) = self.volatile_state.clone()
            && self.persist(&v, false).is_err()
        {
            self.error = "cleanup_pending".into();
        }
        for row in Self::pending_rows(&self.state()) {
            let rid = Self::id_of(&row);
            let target = if rid == Self::id_of(&current) {
                Some(current.clone())
            } else {
                self.cleanup_contexts.get(&rid).cloned()
            };
            let Some(target) = target else {
                self.error = "cleanup_pending".into();
                continue;
            };
            if self.cleanup_writes_pending.contains(&rid) {
                let mut t = target.clone();
                if let Some(o) = row.get("owner") {
                    t["owner"] = o.clone();
                }
                match self.store.as_ref().map(|s| s.save(&t)).unwrap_or(Ok(())) {
                    Ok(()) => {
                        self.cleanup_writes_pending.remove(&rid);
                    }
                    Err(_) => {
                        self.error = "cleanup_pending".into();
                        continue;
                    }
                }
            }
            let owner = row.get("owner").and_then(Value::as_str).map(String::from);
            if self.revoke(&target, owner.as_deref()).is_err() {
                self.error = "cleanup_pending".into();
            }
        }
        if Self::pending_rows(&self.state()).is_empty()
            && self.cleanup_contexts.is_empty()
            && self.error == "cleanup_pending"
        {
            self.error.clear();
        }
    }

    fn ensure_title_policy(
        &mut self,
        captured: &Value,
        enabled: bool,
        force: bool,
        owner: Option<&str>,
        claim: bool,
    ) -> Res<Value> {
        if !force && let Some(p) = self.title_policy.as_ref().filter(|p| p.get("enabled") == Some(&json!(enabled))) {
            return Ok(p.clone());
        }
        let mut body = json!({ "enabled": enabled });
        if let Some(o) = owner {
            body["owner"] = json!(o);
        }
        if claim {
            body["claim"] = json!(true);
        }
        let value = self.api(captured, &Self::titles_path(captured), "PUT", Some(&body))?;
        self.assert_current(captured)?;
        let generation = value.get("generation").and_then(Value::as_i64);
        if value.get("enabled") != Some(&json!(enabled))
            || generation.is_none_or(|g| g < 1)
            || owner.is_some_and(|o| value.get("owner").and_then(Value::as_str) != Some(o))
        {
            return Err(err("unsupported"));
        }
        self.title_policy = Some(value.clone());
        Ok(value)
    }

    /// `refresh()`.
    pub fn refresh(&mut self) -> Value {
        let captured = self.invalidate();
        let result = (|| -> Res<()> {
            self.retry_cleanup_inner();
            self.discover(&captured, true)?;
            for kind in KINDS {
                if self.state()["enabled"][kind] != json!(true) {
                    continue;
                }
                let next = self.read_document(&captured, kind)?;
                let previous = self.documents.get(kind).cloned();
                self.documents.insert(kind.into(), next.clone());
                let applied = (|| -> Res<()> {
                    if !next["value"].is_null()
                        && Self::fingerprint(kind, &next["value"])
                            != Self::fingerprint(kind, &self.host.local_value(kind))
                    {
                        self.host.apply_local_value(kind, next["value"].clone()).map_err(|_| err("unreachable"))?;
                        self.assert_current(&captured)?;
                    }
                    Ok(())
                })();
                if let Err(e) = applied {
                    if self.is_current(&captured) {
                        match previous {
                            Some(p) => self.documents.insert(kind.into(), p),
                            None => self.documents.shift_remove(kind),
                        };
                    }
                    return Err(e);
                }
            }
            self.assert_current(&captured)?;
            self.connection_error.clear();
            self.error =
                if Self::pending_rows(&self.state()).is_empty() { String::new() } else { "cleanup_pending".into() };
            if self.last_catch_up.3 {
                self.last_catch_up = (String::new(), String::new(), NEVER, false);
            }
            Ok(())
        })();
        if let Err(e) = result
            && self.is_current(&captured)
        {
            self.error = e.code;
        }
        self.emit();
        self.status()
    }

    /// `preview(kind)`.
    pub fn preview(&mut self, kind: &str) -> Value {
        let captured = self.invalidate();
        let result = (|| -> Res<Value> {
            if !KINDS.contains(&kind) {
                return Err(err("unsupported"));
            }
            self.discover(&captured, true)?;
            let remote = self.read_document(&captured, kind)?;
            let local = Self::normalize(kind, &self.host.local_value(kind))?;
            self.documents.insert(kind.into(), remote.clone());
            self.emit();
            let lf = Self::fingerprint(kind, &local);
            Ok(json!({ "ok": true, "identity": captured["identity"], "kind": kind, "revision": remote["revision"],
                "localFingerprint": lf, "localCount": Self::count(kind, &local),
                "serverCount": Self::count(kind, &remote["value"]), "hasServerValue": !remote["value"].is_null(),
                "equal": !remote["value"].is_null() && Self::fingerprint(kind, &remote["value"]) == lf }))
        })();
        match result {
            Ok(v) => v,
            Err(e) => {
                if self.is_current(&captured) {
                    self.error = e.code.clone();
                }
                self.emit();
                json!({ "ok": false, "error": e.code, "status": self.status() })
            }
        }
    }

    /// `configure(options)`.
    pub fn configure(&mut self, options: &ConfigureOptions) -> Value {
        let captured = self.invalidate();
        let cid = Self::id_of(&captured);
        let mut admission_epoch = self.epoch;
        let mut admission_journal: Option<Value> = None;
        if options.kind == "sessionTitles" && !options.enabled && options.identity == cid {
            let saved = self.state();
            self.abort_uploads();
            let mut next = self.add_cleanup(&captured, &saved);
            next["enabled"]["sessionTitles"] = json!(false);
            if self.persist(&next, true).is_err() {
                self.error = "cleanup_pending".into();
            }
            self.emit();
        }
        let result = (|| -> Res<()> {
            self.assert_current(&captured)?;
            if options.identity != cid || cid.is_empty() {
                return Err(err("hub_changed"));
            }
            let kind = options.kind.as_str();
            if kind != "sessionTitles" && !KINDS.contains(&kind) {
                return Err(err("unsupported"));
            }
            if !options.enabled {
                let saved = self.state();
                if kind == "sessionTitles" {
                    let owner = Self::pending_rows(&saved)
                        .iter()
                        .find(|r| Self::id_of(r) == cid)
                        .and_then(|r| r.get("owner").and_then(Value::as_str).map(String::from))
                        .or_else(|| saved.get("titleOwner").and_then(Value::as_str).map(String::from));
                    self.revoke(&captured, owner.as_deref())?;
                } else {
                    let mut next = saved.clone();
                    next["enabled"][kind] = json!(false);
                    self.persist(&next, false).map_err(|_| err("cleanup_pending"))?;
                }
            } else {
                let caps = self.discover(&captured, true)?;
                if kind == "sessionTitles" {
                    let saved = self.state();
                    if self.title_cleanup_blocks_admission(&captured, &saved) {
                        return Err(err("cleanup_pending"));
                    }
                    if !options.confirmed {
                        return Err(err("confirmation_required"));
                    }
                    if caps["sessionTitles"]["enabled"] != json!(true) {
                        return Err(err("titles_not_allowed"));
                    }
                    if self.is_aborted(admission_epoch) {
                        return Err(err("hub_changed"));
                    }
                    if saved["enabled"]["sessionTitles"] == json!(true) {
                        return Ok(());
                    }
                    let journal_id = uuid::Uuid::new_v4().to_string();
                    let mut journal = captured.clone();
                    journal["identity"] = json!(journal_id);
                    let owner = (caps["sessionTitles"]["scopedCleanup"] == json!(true)).then(|| journal_id.clone());
                    if let Some(o) = &owner {
                        journal["owner"] = json!(o);
                    }
                    self.title_enable_pending = Some((cid.clone(), owner.clone()));
                    self.cleanup_contexts.insert(journal_id.clone(), journal.clone());
                    if self.store.as_ref().map(|s| s.save(&journal)).unwrap_or(Ok(())).is_err() {
                        self.cleanup_contexts.remove(&journal_id);
                        return Err(err("cleanup_pending"));
                    }
                    admission_journal = Some(journal.clone());
                    self.abort_uploads();
                    admission_epoch = self.epoch;
                    let saved = self.state();
                    let mut next = saved.clone();
                    next["enabled"]["sessionTitles"] = json!(false);
                    let mut rows = Self::pending_rows(&saved);
                    let mut row = json!({ "identity": journal_id, "deviceId": captured["deviceId"], "destination": destination_label(&captured) });
                    if let Some(o) = &owner {
                        row["owner"] = json!(o);
                    }
                    rows.push(row);
                    next["pendingTitleCleanup"] = Value::Array(rows);
                    let _ = self.persist(&next, true);
                    self.ensure_title_policy(&captured, true, false, owner.as_deref(), owner.is_some())?;
                    if self.is_aborted(admission_epoch) {
                        return Err(err("hub_changed"));
                    }
                } else {
                    if options.source != "local" && options.source != "server" {
                        return Err(err("confirmation_required"));
                    }
                    let remote = self.read_document(&captured, kind)?;
                    if remote["revision"].as_i64() != Some(options.revision)
                        || Self::fingerprint(kind, &self.host.local_value(kind)) != options.local_fingerprint
                    {
                        return Err(err("conflict"));
                    }
                    if options.source == "local" {
                        let value = Self::normalize(kind, &self.host.local_value(kind))?;
                        let body = json!({ "baseRevision": remote["revision"], "value": value });
                        let result = self.api(&captured, &format!("/api/sync/settings/{kind}"), "PUT", Some(&body))?;
                        self.assert_current(&captured)?;
                        let d = Self::document(kind, &result)?;
                        self.documents.insert(kind.into(), d);
                    } else {
                        let previous = self.documents.get(kind).cloned();
                        self.documents.insert(kind.into(), remote.clone());
                        let applied = (|| -> Res<()> {
                            if !remote["value"].is_null() {
                                self.host
                                    .apply_local_value(kind, remote["value"].clone())
                                    .map_err(|_| err("unreachable"))?;
                            }
                            self.assert_current(&captured)
                        })();
                        if let Err(e) = applied {
                            if self.is_current(&captured) {
                                match previous {
                                    Some(p) => self.documents.insert(kind.into(), p),
                                    None => self.documents.shift_remove(kind),
                                };
                            }
                            return Err(e);
                        }
                    }
                }
                let saved = self.state();
                let mut next = saved.clone();
                next["enabled"][kind] = json!(true);
                if let Some(j) = &admission_journal {
                    let jid = Self::id_of(j);
                    next["committedTitleAdmission"] = json!(jid);
                    match j.get("owner") {
                        Some(o) => next["titleOwner"] = o.clone(),
                        None => {
                            if let Some(m) = next.as_object_mut() {
                                m.shift_remove("titleOwner");
                            }
                        }
                    }
                    next["pendingTitleCleanup"] = Value::Array(
                        Self::pending_rows(&saved).into_iter().filter(|r| Self::id_of(r) != jid).collect(),
                    );
                }
                self.persist(&next, false).map_err(|_| err("cleanup_pending"))?;
                if let Some(j) = &admission_journal {
                    let jid = Self::id_of(j);
                    match self.store.as_ref().map(|s| s.remove(&jid)).unwrap_or(Ok(())) {
                        Ok(()) => {
                            self.cleanup_contexts.remove(&jid);
                        }
                        Err(_) => self.error = "cleanup_pending".into(),
                    }
                }
            }
            self.title_enable_pending = None;
            self.error = if !Self::pending_rows(&self.state()).is_empty() || !self.cleanup_contexts.is_empty() {
                "cleanup_pending".into()
            } else {
                String::new()
            };
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.emit();
                json!({ "ok": true, "status": self.status() })
            }
            Err(e) => {
                if self.title_enable_pending.as_ref().is_some_and(|(id, _)| *id == cid) {
                    self.abort_uploads();
                    let saved = self.state();
                    let mut next =
                        if admission_journal.is_some() { saved.clone() } else { self.add_cleanup(&captured, &saved) };
                    next["enabled"]["sessionTitles"] = json!(false);
                    if self.persist(&next, true).is_err() {
                        self.error = "cleanup_pending".into();
                    }
                    self.title_enable_pending = None;
                }
                let code = if options.kind == "sessionTitles"
                    && !options.enabled
                    && !Self::pending_rows(&self.state()).is_empty()
                {
                    "cleanup_pending".to_string()
                } else {
                    e.code
                };
                if self.is_current(&captured) {
                    self.error = code.clone();
                }
                self.emit();
                json!({ "ok": false, "error": code, "status": self.status() })
            }
        }
    }

    /// `prepareUpload()`: whether this upload may carry titles, and under
    /// which generation.
    pub fn prepare_upload(&mut self) -> UploadPermission {
        let captured = self.invalidate();
        let mut disabled = UploadPermission {
            sync_session_titles: false,
            session_title_sync_generation: None,
            identity: Self::id_of(&captured),
            epoch: self.epoch,
        };
        let mut renewal_owner: Option<String> = None;
        let result = (|| -> Res<Option<i64>> {
            self.retry_cleanup_inner();
            let saved = self.state();
            let desired = !self.storage_blocked
                && Self::id_of(&saved) == Self::id_of(&captured)
                && saved["enabled"]["sessionTitles"] == json!(true);
            let caps = self.discover(&captured, desired)?;
            self.assert_current(&captured)?;
            let saved = self.state();
            if !desired
                || saved["enabled"]["sessionTitles"] != json!(true)
                || caps["sessionTitles"]["enabled"] != json!(true)
            {
                if caps["sessionTitles"]["scopedCleanup"] != json!(true)
                    && saved.get("titleOwner").is_none()
                    && self.title_policy.as_ref().and_then(|p| p.get("enabled")) != Some(&Value::Bool(false))
                {
                    self.ensure_title_policy(&captured, false, false, None, false)?;
                }
                return Ok(None);
            }
            renewal_owner = saved.get("titleOwner").and_then(Value::as_str).map(String::from);
            let policy = self.ensure_title_policy(&captured, true, true, renewal_owner.as_deref(), false)?;
            if self.state()["enabled"]["sessionTitles"] != json!(true) {
                return Ok(None);
            }
            Ok(policy["generation"].as_i64())
        })();
        match result {
            Ok(Some(g)) => {
                UploadPermission { sync_session_titles: true, session_title_sync_generation: Some(g), ..disabled }
            }
            Ok(None) => disabled,
            Err(e) => {
                if self.is_current(&captured) {
                    let saved = self.state();
                    let pending = !Self::pending_rows(&saved).is_empty();
                    self.error = if pending { "cleanup_pending".into() } else { e.code.clone() };
                    if e.code == "title_owner_changed"
                        && renewal_owner.is_some()
                        && renewal_owner.as_deref() == saved.get("titleOwner").and_then(Value::as_str)
                        && saved["enabled"]["sessionTitles"] == json!(true)
                        && !self.is_aborted(disabled.epoch)
                    {
                        self.abort_uploads();
                        disabled.epoch = self.epoch;
                        let mut next = saved.clone();
                        next["enabled"]["sessionTitles"] = json!(false);
                        match self.persist(&next, true) {
                            Ok(()) => self.error = if pending { "cleanup_pending".into() } else { String::new() },
                            Err(_) => self.error = "cleanup_pending".into(),
                        }
                    }
                }
                self.emit();
                disabled
            }
        }
    }

    /// `publishPatch(patch, base)`: push local edits of an enabled shared group.
    pub fn publish_patch(&mut self, patch: &Value, base: &Value) -> Res<()> {
        let edits =
            ["modelAliases", "modelAliasGrouping", "customModelPricing"].iter().any(|k| patch.get(*k).is_some());
        if !edits {
            return Ok(());
        }
        let captured = self.invalidate();
        let cid = Self::id_of(&captured);
        if base.get("identity").is_some_and(|i| i.as_str() != Some(cid.as_str())) {
            return Err(err("hub_changed"));
        }
        for kind in KINDS {
            let touched = if kind == "modelAliases" {
                patch.get("modelAliases").is_some() || patch.get("modelAliasGrouping").is_some()
            } else {
                patch.get("customModelPricing").is_some()
            };
            if !touched || self.state()["enabled"][kind] != json!(true) {
                continue;
            }
            let result = (|| -> Res<()> {
                let rev = base.get("revisions").and_then(|r| r.get(kind)).and_then(Value::as_i64);
                if base.get("identity").and_then(Value::as_str) != Some(cid.as_str()) || rev.is_none() {
                    return Err(err("conflict"));
                }
                self.discover(&captured, false)?;
                let value = if kind == "modelAliases" {
                    let mut v = self.host.local_value(kind);
                    for k in ["modelAliases", "modelAliasGrouping"] {
                        if let Some(x) = patch.get(k) {
                            v[k] = x.clone();
                        }
                    }
                    v
                } else {
                    patch["customModelPricing"].clone()
                };
                let body = json!({ "baseRevision": rev, "value": Self::normalize(kind, &value)? });
                let result = self.api(&captured, &format!("/api/sync/settings/{kind}"), "PUT", Some(&body))?;
                self.assert_current(&captured)?;
                let d = Self::document(kind, &result)?;
                self.documents.insert(kind.into(), d);
                self.error.clear();
                self.emit();
                Ok(())
            })();
            if let Err(e) = result {
                if self.is_current(&captured) {
                    self.error = e.code.clone();
                }
                self.emit();
                return Err(e);
            }
        }
        Ok(())
    }

    /// `notifyStats(stats, {cached, localOverlay})`: catch up when the Hub's
    /// document revisions moved. Returns whether a refresh ran.
    pub fn notify_stats(&mut self, stats: &Value, cached: bool, local_overlay: bool) -> bool {
        if cached {
            return false;
        }
        let saved = self.state();
        let revisions = stats.get("syncSettingsRevisions");
        let changed = KINDS.iter().any(|k| {
            saved["enabled"][*k] == json!(true)
                && revisions.and_then(|r| r.get(*k)).and_then(Value::as_i64).is_some_and(|r| {
                    Some(r) != self.documents.get(*k).and_then(|d| d.get("revision")).and_then(Value::as_i64)
                })
        });
        let any_enabled = saved["enabled"].as_object().is_some_and(|m| m.values().any(|v| v == &json!(true)));
        let reconnect =
            !local_overlay && ["unreachable", "unauthorized"].contains(&self.connection_error.as_str()) && any_enabled;
        let key = serde_json::to_string(&json!([revisions, reconnect])).unwrap_or_default();
        let now = self.host.now_ms();
        let last = if local_overlay { &self.last_local_catch_up } else { &self.last_catch_up };
        let pending = !Self::pending_rows(&saved).is_empty();
        if (changed || reconnect || pending) && (last.0 != self.identity || last.1 != key || now - last.2 >= 60_000) {
            let attempt = (self.identity.clone(), key, now, reconnect);
            if local_overlay {
                self.last_local_catch_up = attempt;
            } else {
                self.last_catch_up = attempt;
            }
            self.refresh();
            return true;
        }
        false
    }

    /// `receiverPermissionChanged(enabled)`.
    pub fn receiver_permission_changed(&mut self, enabled: bool) {
        let captured = self.invalidate();
        let saved = self.state();
        self.abort_uploads();
        if !enabled {
            let mut next = self.add_cleanup(&captured, &saved);
            next["enabled"]["sessionTitles"] = json!(false);
            if self.persist(&next, true).is_err() {
                self.error = "cleanup_pending".into();
            }
        }
        self.capability_at = NEVER;
        self.capabilities = None;
        self.title_policy = None;
        self.emit();
    }

    /// `retryCleanup()`.
    pub fn retry_cleanup(&mut self) -> Value {
        self.retry_cleanup_inner();
        self.emit();
        let status = self.status();
        json!({ "ok": status["pendingTitleCleanup"] != json!(true), "status": status })
    }
}

#[cfg(test)]
mod tests;
