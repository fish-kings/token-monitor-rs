//! The Agent's session-title negotiation with a durable cleanup journal
//! (upstream `src/agent/titleSync.js`).
//!
//! Before a Hub admits this device's titles, the destination (Hub URL,
//! device and authorization) is journaled as `pending`; it becomes `active`
//! once the Hub acknowledges ON. Turning titles off — or moving to another
//! Hub, device or secret — queues the old destination for an explicit
//! `PUT /api/sync/titles/:device {enabled:false}` that is retried (four rows
//! per tick, failures rotate) until acknowledged. The journal holds the
//! shared secret, so it lives in the rewrite's private credential file
//! (`rs-agent-sync-credentials.json`, 0600) under `credentials.hub.titleSync`.
//! Concurrent processes coordinate with unique claim files in `<file>.locks`.

// `tm_limits::ProbeError` is the shared transport error (as in tm-sync's client).
#![allow(clippy::result_large_err)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tm_limits::credentials::FileBackend;
use tm_limits::credentials::{CredentialPath, CredentialStore, SecretJson};
use tm_limits::error::ProbeError;
use tm_limits::http::{Redirect, Request, Response, Transport};
use tm_sync::client::title_negotiator::{SessionTitleSyncNegotiator, TitleSync};

pub const FILE_NAME: &str = "rs-agent-sync-credentials.json";

fn held_claims() -> &'static Mutex<HashSet<PathBuf>> {
    static HELD: std::sync::OnceLock<Mutex<HashSet<PathBuf>>> = std::sync::OnceLock::new();
    HELD.get_or_init(Default::default)
}

/// A title-sync destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    pub hub_url: String,
    pub device_id: String,
    pub authorization: Option<String>,
}

impl Destination {
    /// `destination({hubUrl, deviceId, headers})`.
    pub fn new(hub_url: &str, device_id: &str, authorization: Option<&str>) -> Option<Destination> {
        let url = crate::settings::parse_url(hub_url)?;
        if url.has_userinfo || hub_url.contains(['?', '#']) || device_id.is_empty() {
            return None;
        }
        let port = url.port.map(|p| format!(":{p}")).unwrap_or_default();
        let href = format!("{}://{}{}{}", url.scheme, url.host, port, url.path);
        let href = href.strip_suffix('/').unwrap_or(&href).to_string();
        Some(Destination {
            hub_url: href,
            device_id: device_id.to_string(),
            authorization: authorization.filter(|a| !a.is_empty()).map(String::from),
        })
    }

    fn headers(&self) -> Vec<(String, String)> {
        self.authorization.iter().map(|a| ("authorization".to_string(), a.clone())).collect()
    }

    fn to_row(&self, id: &str) -> Value {
        let headers = match &self.authorization {
            Some(a) => json!({ "authorization": a }),
            None => json!({}),
        };
        json!({ "hubUrl": self.hub_url, "deviceId": self.device_id, "headers": headers, "id": id })
    }

    fn from_row(row: &Value) -> Option<(String, Destination)> {
        let id = row.get("id").and_then(Value::as_str)?;
        if id.len() != 36 || !id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase() || c == '-') {
            return None;
        }
        let headers = row.get("headers");
        let authorization = match headers.and_then(|h| h.get("authorization")) {
            None => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => return None,
        };
        let binding = Destination::new(
            row.get("hubUrl").and_then(Value::as_str)?,
            row.get("deviceId").and_then(Value::as_str)?,
            authorization,
        )?;
        // `same(binding, row)`: the row must already be normalized.
        if row.get("hubUrl").and_then(Value::as_str) != Some(binding.hub_url.as_str()) {
            return None;
        }
        Some((id.to_string(), binding))
    }

    fn same_target(&self, other: &Destination) -> bool {
        self.hub_url == other.hub_url && self.device_id == other.device_id
    }
}

#[derive(Debug, Clone, Default)]
struct Journal {
    active: Option<(String, Destination)>,
    pending: Vec<(String, Destination)>,
}

impl Journal {
    fn to_value(&self) -> Value {
        json!({
            "version": 1,
            "active": self.active.as_ref().map(|(id, d)| d.to_row(id)),
            "pending": self.pending.iter().map(|(id, d)| d.to_row(id)).collect::<Vec<_>>(),
        })
    }
}

fn path() -> CredentialPath {
    CredentialPath::new(&["hub", "titleSync"]).expect("static path")
}

fn read_journal(store: &CredentialStore) -> anyhow::Result<Journal> {
    store.reload();
    let Some(state) = store.read_json(&path())? else { return Ok(Journal::default()) };
    let state = state.expose();
    let pending = state.get("pending").and_then(Value::as_array);
    if state.get("version") != Some(&json!(1)) || pending.is_none_or(|p| p.len() > 1000) {
        anyhow::bail!("invalid_journal");
    }
    let parse = |row: &Value| Destination::from_row(row).ok_or_else(|| anyhow::anyhow!("invalid_journal"));
    let active = match state.get("active") {
        None | Some(Value::Null) => None,
        Some(row) => Some(parse(row)?),
    };
    let pending: Vec<(String, Destination)> =
        pending.into_iter().flatten().map(parse).collect::<anyhow::Result<_>>()?;
    let mut ids: HashSet<&str> = pending.iter().map(|(id, _)| id.as_str()).collect();
    if let Some((id, _)) = &active {
        ids.insert(id);
    }
    if ids.len() != pending.len() + active.is_some() as usize {
        anyhow::bail!("invalid_journal");
    }
    Ok(Journal { active, pending })
}

fn is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only probes for the process.
        let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
        r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// `acquire()`: publish a unique claim, then refuse if another live claim
/// exists; dead processes' claims are removed.
fn acquire(file: &Path) -> anyhow::Result<PathBuf> {
    let directory = PathBuf::from(format!("{}.locks", file.display()));
    crate::settings::create_private_dir(&directory)?;
    let own = directory.join(format!("{}-{}.json", std::process::id(), uuid::Uuid::new_v4()));
    let result = (|| -> anyhow::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&own)?;
        held_claims().lock().unwrap_or_else(|e| e.into_inner()).insert(own.clone());
        use std::io::Write;
        handle.write_all(json!({ "pid": std::process::id() }).to_string().as_bytes())?;
        handle.sync_all()?;
        drop(handle);
        for entry in std::fs::read_dir(&directory)? {
            let claim = entry?.path();
            if claim == own {
                continue;
            }
            let name = claim.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let pid = name
                .strip_suffix(".json")
                .and_then(|n| n.split_once('-'))
                .filter(|(_, uuid)| uuid.len() == 36)
                .and_then(|(pid, _)| pid.parse::<u32>().ok())
                .filter(|pid| *pid > 0)
                .ok_or_else(|| anyhow::anyhow!("journal_busy"))?;
            let live = if pid == std::process::id() {
                held_claims().lock().unwrap_or_else(|e| e.into_inner()).contains(&claim)
            } else {
                is_alive(pid)
            };
            if live {
                anyhow::bail!("journal_busy");
            }
            let meta = std::fs::symlink_metadata(&claim)?;
            if !meta.is_file() {
                anyhow::bail!("journal_busy");
            }
            match std::fs::remove_file(&claim) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        held_claims().lock().unwrap_or_else(|e| e.into_inner()).remove(&own);
        let _ = std::fs::remove_file(&own);
        return Err(error);
    }
    Ok(own)
}

fn release(claim: &Path) -> std::io::Result<()> {
    held_claims().lock().unwrap_or_else(|e| e.into_inner()).remove(claim);
    std::fs::remove_file(claim)
}

/// `validPolicy(value, enabled)`.
fn valid_policy(value: &Value, enabled: bool) -> bool {
    value.get("ok") == Some(&json!(true))
        && value.get("enabled") == Some(&json!(enabled))
        && value.get("generation").and_then(Value::as_i64).is_some_and(|g| g > 0)
}

struct Operation {
    journal: Journal,
    context: Option<Destination>,
    admission: Option<(String, Destination)>,
    failed: bool,
}

/// The transport the negotiator talks through: title PUTs are journaled
/// before they leave (`fetchFn` wrapper upstream).
struct Journaled<'a> {
    inner: &'a dyn Transport,
    store: &'a CredentialStore,
    op: &'a Mutex<Operation>,
}

impl Journaled<'_> {
    fn save(&self, op: &mut Operation, journal: Journal) -> Result<(), ProbeError> {
        let mut value = journal.to_value();
        if journal.active.is_none() {
            value["active"] = Value::Null;
        }
        if self.store.write_json(&path(), &SecretJson::new(value)).is_err() {
            op.failed = true;
            return Err(ProbeError::new(tm_core::limits::model::LimitStatus::Error, "journal_write_failed"));
        }
        op.journal = journal;
        Ok(())
    }
}

impl Transport for Journaled<'_> {
    fn execute(&self, request: &Request, timeout: Duration) -> Result<Response, ProbeError> {
        if !request.url.contains("/api/sync/titles/") {
            return self.inner.execute(request, timeout);
        }
        let enabled = request
            .body
            .as_ref()
            .and_then(|b| serde_json::from_slice::<Value>(b).ok())
            .and_then(|b| b.get("enabled").and_then(Value::as_bool))
            .unwrap_or(false);
        {
            let mut op = self.op.lock().unwrap_or_else(|e| e.into_inner());
            let context = op.context.clone();
            if enabled {
                let active_same = op.journal.active.as_ref().map(|(_, d)| d) == context.as_ref();
                if !active_same && let Some(context) = context {
                    if op.journal.pending.len() >= 1000 {
                        return Err(ProbeError::new(tm_core::limits::model::LimitStatus::Error, "journal_full"));
                    }
                    let row = (uuid::Uuid::new_v4().to_string(), context);
                    let mut next = op.journal.clone();
                    next.pending.push(row.clone());
                    self.save(&mut op, next)?;
                    op.admission = Some(row);
                }
            } else if let Some(active) = op.journal.active.clone() {
                let mut next = op.journal.clone();
                next.active = None;
                next.pending.push(active);
                self.save(&mut op, next)?;
            }
        }
        let response = self.inner.execute(&request.clone().redirect(Redirect::Error), timeout)?;
        if !enabled && response.ok() && response.json().is_ok_and(|v| valid_policy(&v, false)) {
            let mut op = self.op.lock().unwrap_or_else(|e| e.into_inner());
            let context = op.context.clone();
            let pending: Vec<_> =
                op.journal.pending.iter().filter(|(_, d)| Some(d) != context.as_ref()).cloned().collect();
            if pending.len() != op.journal.pending.len() {
                let mut next = op.journal.clone();
                next.pending = pending;
                self.save(&mut op, next)?;
            }
        }
        Ok(response)
    }
}

/// `createAgentTitleSync({dataDir, fetchFn, logger})`.
pub struct AgentTitleSync {
    file: PathBuf,
    store: CredentialStore,
    transport: Arc<dyn Transport>,
    negotiator: SessionTitleSyncNegotiator,
    requested: Option<Destination>,
    requested_enabled: bool,
    cached_admission: Option<Option<String>>,
    timeout_ms: u64,
    warn: Arc<dyn Fn(&str) + Send + Sync>,
}

impl AgentTitleSync {
    pub fn new(data_dir: &Path, transport: Arc<dyn Transport>, warn: Arc<dyn Fn(&str) + Send + Sync>) -> Self {
        let file = data_dir.join(FILE_NAME);
        let store = CredentialStore::with_backend(Box::new(FileBackend::new(file.clone())), None);
        AgentTitleSync {
            file,
            store,
            transport,
            negotiator: SessionTitleSyncNegotiator::new(60_000, 5_000),
            requested: None,
            requested_enabled: false,
            cached_admission: None,
            timeout_ms: 5_000,
            warn,
        }
    }

    pub fn invalidate(&mut self) {
        self.negotiator.invalidate();
    }

    fn revoke(&self, row: &Destination) -> bool {
        let url = format!("{}/api/sync/titles/{}", row.hub_url, tm_sync::client::encode_uri_component(&row.device_id));
        let mut request = Request::post(url).redirect(Redirect::Error).timeout_ms(self.timeout_ms);
        request.method = reqwest_put();
        for (k, v) in row.headers() {
            request = request.header(k, v);
        }
        request = request.header("content-type", "application/json").body(br#"{"enabled":false}"#.to_vec());
        self.transport
            .execute(&request, Duration::from_millis(self.timeout_ms))
            .ok()
            .filter(Response::ok)
            .and_then(|r| r.json().ok())
            .is_some_and(|v| valid_policy(&v, false))
    }

    fn save(&self, journal: &Journal) -> anyhow::Result<()> {
        let mut value = journal.to_value();
        if journal.active.is_none() {
            value["active"] = Value::Null;
        }
        self.store.write_json(&path(), &SecretJson::new(value))?;
        Ok(())
    }

    /// `negotiate({hubUrl, headers, deviceId, enabled})`.
    pub fn negotiate(&mut self, hub_url: &str, secret: &str, device_id: &str, enabled: bool, now_ms: i64) -> TitleSync {
        let authorization = (!secret.is_empty()).then(|| format!("Bearer {secret}"));
        let context = Destination::new(hub_url, device_id, authorization.as_deref());
        let enabled = context.is_some() && enabled;
        if context != self.requested || enabled != self.requested_enabled {
            self.negotiator.invalidate();
            self.requested = context.clone();
            self.requested_enabled = enabled;
        }
        match self.negotiate_locked(context, enabled, now_ms) {
            Ok(result) => result,
            Err(_) => {
                self.negotiator.invalidate();
                (self.warn)("[title-sync] Private cleanup journal unavailable; title uploads disabled. Will retry.");
                TitleSync::default()
            }
        }
    }

    fn negotiate_locked(
        &mut self,
        context: Option<Destination>,
        enabled: bool,
        now_ms: i64,
    ) -> anyhow::Result<TitleSync> {
        let claim = acquire(&self.file)?;
        let result = self.negotiate_claimed(context, enabled, now_ms);
        if release(&claim).is_err() {
            (self.warn)("[title-sync] Could not release cleanup journal lock; title uploads disabled until recovery.");
        }
        result
    }

    fn negotiate_claimed(
        &mut self,
        context: Option<Destination>,
        enabled: bool,
        now_ms: i64,
    ) -> anyhow::Result<TitleSync> {
        let mut journal = read_journal(&self.store)?;
        // Another one-shot process may have revoked/replaced this admission.
        let active_id = journal.active.as_ref().map(|(id, _)| id.clone());
        if self.cached_admission.as_ref() != Some(&active_id) {
            self.negotiator.invalidate();
        }
        let active_same = journal.active.as_ref().map(|(_, d)| d) == context.as_ref();
        if !enabled || !active_same {
            if let Some(active) = journal.active.take() {
                journal.pending.push(active);
                self.save(&journal)?;
            }
            if enabled {
                self.negotiator.invalidate();
            }
        }
        // `cleanup()`: at most four rows per tick; failures rotate.
        for (id, row) in journal.pending.clone().into_iter().take(4) {
            let acknowledged = self.revoke(&row);
            let remaining: Vec<_> = journal.pending.iter().filter(|(i, _)| *i != id).cloned().collect();
            if acknowledged || !remaining.is_empty() {
                journal.pending = if acknowledged {
                    remaining
                } else {
                    let mut rotated = remaining;
                    rotated.push((id, row));
                    rotated
                };
                self.save(&journal)?;
            }
        }
        if !journal.pending.is_empty() {
            (self.warn)(&format!(
                "[title-sync] {} cleanup request(s) pending; retrying on later uploads.",
                journal.pending.len()
            ));
        }
        let Some(context) = context else { return Ok(TitleSync::default()) };
        // Retrying OFF for the same remote row must not revoke a new admission.
        if journal.pending.iter().any(|(_, d)| d.same_target(&context)) {
            return Ok(TitleSync::default());
        }
        let op = Mutex::new(Operation { journal, context: Some(context.clone()), admission: None, failed: false });
        let transport = Journaled { inner: self.transport.as_ref(), store: &self.store, op: &op };
        let result = self.negotiator.negotiate(
            &transport,
            &context.hub_url,
            &context.headers(),
            &context.device_id,
            enabled,
            now_ms,
        );
        let mut op = op.into_inner().unwrap_or_else(|e| e.into_inner());
        if op.failed {
            anyhow::bail!("journal_write_failed");
        }
        if result.sync_session_titles
            && let Some(admission) = op.admission.take()
        {
            op.journal.pending.retain(|(id, _)| *id != admission.0);
            op.journal.active = Some(admission);
            self.save(&op.journal)?;
        }
        self.cached_admission = Some(op.journal.active.as_ref().map(|(id, _)| id.clone()));
        Ok(result)
    }
}

fn reqwest_put() -> reqwest::Method {
    reqwest::Method::PUT
}

#[cfg(test)]
mod tests {
    use tm_limits::http::FixtureTransport;

    use super::*;

    fn hub(t: &FixtureTransport, base: &str, titles: bool) {
        t.respond_json(
            &format!("{base}/api/sync/content"),
            200,
            &json!({"ok": true, "version": 1, "sharedSettings": true, "sessionTitles": {"enabled": titles}}),
        );
        t.respond_json(
            &format!("{base}/api/sync/titles/mac"),
            200,
            &json!({"ok": true, "enabled": titles, "generation": 3}),
        );
    }

    #[test]
    fn journals_admissions_and_revokes_old_destinations() {
        let dir = std::env::temp_dir().join(format!("tm-cli-titles-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = FixtureTransport::new();
        hub(&t, "http://a", true);
        let mut sync = AgentTitleSync::new(&dir, t.clone(), Arc::new(|_| {}));
        let on = sync.negotiate("http://a", "s", "mac", true, 0);
        assert!(on.sync_session_titles);
        assert_eq!(on.session_title_sync_generation, Some(3));
        let store = CredentialStore::with_backend(Box::new(FileBackend::new(dir.join(FILE_NAME))), None);
        let journal = read_journal(&store).unwrap();
        assert_eq!(journal.active.as_ref().map(|(_, d)| d.hub_url.as_str()), Some("http://a"));
        assert!(journal.pending.is_empty());
        // Moving to another Hub queues an explicit OFF for the old one.
        t.respond_json("http://a/api/sync/titles/mac", 200, &json!({"ok": true, "enabled": false, "generation": 4}));
        hub(&t, "http://b", false);
        let off = sync.negotiate("http://b", "s", "mac", false, 1);
        assert!(!off.sync_session_titles);
        // The fixture answers the first revoke with the stale ON policy: the
        // row stays pending and the next negotiation retries it.
        assert_eq!(read_journal(&store).unwrap().pending.len(), 1);
        sync.negotiate("http://b", "s", "mac", false, 2);
        let journal = read_journal(&store).unwrap();
        assert!(journal.active.is_none() && journal.pending.is_empty(), "{journal:?}");
        let revoked = t.requests.lock().unwrap().iter().any(|r| {
            r.url == "http://a/api/sync/titles/mac" && r.body.as_deref() == Some(br#"{"enabled":false}"#.as_slice())
        });
        assert!(revoked);
        // The journal file is private.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(FILE_NAME)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
