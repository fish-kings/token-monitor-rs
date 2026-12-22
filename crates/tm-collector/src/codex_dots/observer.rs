//! The Codex Dots live observer (upstream
//! `providers/codex/localUsageSource.js`).
//!
//! It polls every five seconds (thirty while this computer runs no Codex
//! executor): it claims the ledger's observer lease, reads the Codex OAuth
//! context from `<CODEX_HOME>/auth.json`, finds the local `codex
//! exec-server` environment ids, and keeps one WebSocket to the Codex
//! app-server (`wss://codex-cloud-backend.chatgpt.com/`, Codex's own
//! backend — the token is sent nowhere else). Over JSON-RPC it lists the
//! Dots threads (`thread/list`), resumes the active ones that run on a local
//! executor (`thread/resume`), and records every
//! `thread/tokenUsage/updated` into the ledger. Failures back off
//! (`min(60 s, poll·2^n)`); a FedRAMP account is never observed.
//!
//! Gated on `codexDotsEnabled` by the caller ([`super::CodexDotsHook`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

use super::{APP_SERVER_URL, DOTS_THREAD_SOURCES, LedgerStore, Observation, local_thread_environment, usage_counters};

/// `codexOAuthRequestContext`: what the observer needs from `auth.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthContext {
    pub access_token: String,
    pub account_id: String,
    pub is_fedramp_account: bool,
}

impl AuthContext {
    fn usable(&self) -> bool {
        !self.access_token.is_empty() && !self.account_id.is_empty() && !self.is_fedramp_account
    }
}

fn text(v: &Value, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

/// base64url (no padding required).
fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0;
    for c in input.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn jwt_payload(token: &str) -> Value {
    token
        .split('.')
        .nth(1)
        .and_then(base64url_decode)
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

/// `codexOAuthRequestContext(auth)` (`codexAuthClaims`,
/// `codexStoredAccountId`).
pub fn auth_context(auth: &Value) -> AuthContext {
    let tokens = auth.get("tokens").filter(|t| t.is_object()).unwrap_or(&Value::Null);
    let mut id_token = text(tokens, &["id_token", "idToken"]);
    if id_token.is_empty() {
        id_token = text(auth, &["id_token", "idToken"]);
    }
    let payload = jwt_payload(&id_token);
    let nested = payload
        .get("https://api.openai.com/auth")
        .or_else(|| payload.get("https://api.openai.com/profile"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut claimed = text(&payload, &["chatgpt_account_id"]);
    if claimed.is_empty() {
        claimed = text(&nested, &["chatgpt_account_id"]);
    }
    let claimed = claimed.to_lowercase();
    let claimed_fedramp = nested
        .get("chatgpt_account_is_fedramp")
        .and_then(Value::as_bool)
        .or_else(|| payload.get("chatgpt_account_is_fedramp").and_then(Value::as_bool));
    let mut access = text(tokens, &["access_token", "accessToken"]);
    if access.is_empty() {
        access = text(auth, &["access_token", "accessToken"]);
    }
    let mut stored = text(tokens, &["account_id", "accountId"]);
    if stored.is_empty() {
        stored = text(auth, &["account_id", "accountId"]);
    }
    let account_id = [stored.to_lowercase(), claimed.clone()].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
    let is_fedramp_account = !account_id.is_empty() && account_id == claimed && claimed_fedramp == Some(true);
    AuthContext { access_token: access, account_id, is_fedramp_account }
}

/// `hashAccountKey`: `sha256:` of `codex\0<seed>\0`.
pub fn hash_account_key(seed: &str) -> String {
    use sha2::{Digest, Sha256};
    let raw = seed.trim();
    if raw.is_empty() {
        return String::new();
    }
    if raw.starts_with("sha256:") {
        return raw.to_string();
    }
    let mut h = Sha256::new();
    h.update(b"codex\0");
    h.update(raw.as_bytes());
    h.update(b"\0");
    format!("sha256:{}", h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// `codexHomeDir`: `CODEX_HOME` or `~/.codex`.
pub fn codex_home() -> Option<PathBuf> {
    std::env::var("CODEX_HOME").ok().filter(|v| !v.trim().is_empty()).map(PathBuf::from).or_else(|| {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| PathBuf::from(h).join(".codex"))
    })
}

type ReadAuth = Box<dyn Fn() -> Option<AuthContext> + Send + Sync>;
type FindExecutors = Box<dyn Fn() -> Option<BTreeSet<String>> + Send + Sync>;

/// Observer wiring (`deps` upstream): injectable for tests.
pub struct ObserverOptions {
    pub url: String,
    pub poll: Duration,
    pub idle_poll: Duration,
    pub request_timeout: Duration,
    pub read_auth: ReadAuth,
    pub find_executors: FindExecutors,
    pub on_change: Arc<dyn Fn() + Send + Sync>,
}

impl ObserverOptions {
    /// The production wiring: `auth.json`, `ps`, the Codex backend.
    pub fn production(on_change: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            url: APP_SERVER_URL.into(),
            poll: Duration::from_millis(5000),
            idle_poll: Duration::from_millis(30_000),
            request_timeout: Duration::from_millis(15_000),
            read_auth: Box::new(|| {
                let path = codex_home()?.join("auth.json");
                let auth: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
                Some(auth_context(&auth))
            }),
            find_executors: Box::new(|| super::local_executor_ids(&crate::subprocess::CancelToken::new())),
            on_change,
        }
    }
}

/// `getDiagnostics()`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diagnostics {
    pub state: String,
    pub subscriptions: usize,
    pub local_executors: usize,
    pub last_failure_code: Option<String>,
    pub last_usage_at: Option<String>,
}

#[derive(Clone)]
struct ThreadEntry {
    thread: Value,
    local: (String, String),
    baseline_pending: bool,
    resumed: bool,
    retiring: bool,
    disconnected: bool,
    /// turnId → rerouted model (≤ 32).
    turn_models: Vec<(String, String)>,
}

struct Retry {
    attempts: u32,
    at: Instant,
}

struct Conn {
    out: Sender<String>,
    pending: Mutex<HashMap<u64, Sender<Result<Value, ()>>>>,
    open: AtomicBool,
}

struct Inner {
    threads: BTreeMap<String, ThreadEntry>,
    subscribing: BTreeSet<String>,
    resume_retries: BTreeMap<String, Retry>,
    executor_ids: BTreeSet<String>,
    context: Option<AuthContext>,
    conn: Option<Arc<Conn>>,
    state: &'static str,
    failures: u32,
    retry_at: Option<Instant>,
    busy: bool,
    last_failure_code: Option<String>,
    last_usage_at: Option<String>,
}

struct Shared {
    store: Arc<LedgerStore>,
    owner: String,
    options: ObserverOptions,
    inner: Mutex<Inner>,
    counter: AtomicU64,
    stopped: AtomicBool,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        if !self.stopped.load(Ordering::SeqCst) {
            (self.options.on_change)();
        }
    }

    fn current(&self, conn: &Arc<Conn>) -> bool {
        !self.stopped.load(Ordering::SeqCst) && self.lock().conn.as_ref().is_some_and(|c| Arc::ptr_eq(c, conn))
    }

    fn account_key(&self) -> String {
        hash_account_key(&self.lock().context.as_ref().map(|c| c.account_id.clone()).unwrap_or_default())
    }

    /// `disconnect(code)`.
    fn disconnect(&self, code: Option<&str>) {
        let mut inner = self.lock();
        if let Some(conn) = inner.conn.take() {
            conn.open.store(false, Ordering::SeqCst);
            for (_, tx) in conn.pending.lock().unwrap_or_else(|e| e.into_inner()).drain() {
                let _ = tx.send(Err(()));
            }
        }
        inner.threads.clear();
        inner.subscribing.clear();
        match code {
            Some(code) => {
                inner.state = "retrying";
                inner.last_failure_code = Some(code.to_string());
                let backoff = self.options.poll.as_millis() as u64 * 2u64.pow(inner.failures.min(4));
                inner.failures += 1;
                inner.retry_at = Some(Instant::now() + Duration::from_millis(backoff.min(60_000)));
            }
            None => inner.state = if self.stopped.load(Ordering::SeqCst) { "stopped" } else { "waiting" },
        }
    }

    /// `request(method, params)`: one JSON-RPC call, bounded.
    fn request(&self, conn: &Arc<Conn>, method: &str, params: Value) -> Result<Value, ()> {
        if !conn.open.load(Ordering::SeqCst) {
            return Err(());
        }
        let id = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = channel();
        conn.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        if conn.out.send(json!({ "id": id, "method": method, "params": params }).to_string()).is_err() {
            conn.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return Err(());
        }
        match rx.recv_timeout(self.options.request_timeout) {
            Ok(result) => result,
            Err(_) => {
                conn.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                Err(())
            }
        }
    }

    /// `unsubscribe(threadId, current)`.
    fn unsubscribe(&self, thread_id: &str, conn: &Arc<Conn>) {
        {
            let mut inner = self.lock();
            let Some(entry) = inner.threads.get_mut(thread_id) else { return };
            if entry.retiring || !self.stopped_free() {
                return;
            }
            entry.retiring = true;
        }
        if !self.current(conn) {
            return;
        }
        match self.request(conn, "thread/unsubscribe", json!({ "threadId": thread_id })) {
            Ok(_) => {
                if self.current(conn) {
                    self.lock().threads.remove(thread_id);
                }
            }
            Err(()) => {
                if self.current(conn) {
                    self.disconnect(Some("local-usage-unsubscribe-failed"));
                }
            }
        }
    }

    fn stopped_free(&self) -> bool {
        !self.stopped.load(Ordering::SeqCst)
    }

    /// `subscribe(thread, current)`.
    fn subscribe(&self, thread: &Value, conn: &Arc<Conn>) {
        if !self.current(conn) {
            return;
        }
        let id = thread.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let status = thread.pointer("/status/type").and_then(Value::as_str).unwrap_or("");
        let executors = self.lock().executor_ids.clone();
        let Some(local) = local_thread_environment(thread, &executors) else {
            if !id.is_empty() && self.lock().threads.contains_key(&id) {
                let native = thread.get("path").is_some_and(|p| !p.is_null() && p != "");
                if self
                    .store
                    .update_thread(&self.account_key(), &id, &json!({ "nativeBacked": native }))
                    .unwrap_or(false)
                {
                    self.changed();
                }
                self.unsubscribe(&id, conn);
            }
            return;
        };
        let previous = {
            let mut inner = self.lock();
            match inner.threads.get_mut(&id) {
                Some(entry) => {
                    entry.thread = thread.clone();
                    entry.local = local.clone();
                    Some((entry.resumed, entry.disconnected))
                }
                None => None,
            }
        };
        if let Some((resumed, disconnected)) = previous {
            let patch = json!({ "title": thread.get("name").and_then(Value::as_str).unwrap_or("").trim(), "turnEnded": status == "idle" });
            if self.store.update_thread(&self.account_key(), &id, &patch).unwrap_or(false) {
                self.changed();
            }
            if status == "idle" && resumed && !disconnected {
                self.lock().resume_retries.remove(&id);
            }
            if status != "active" || disconnected {
                self.unsubscribe(&id, conn);
            }
            return;
        }
        if status != "active" {
            return;
        }
        let attempt = {
            let mut inner = self.lock();
            if inner.subscribing.contains(&id) {
                return;
            }
            let retry = inner.resume_retries.get(&id);
            if retry.is_some_and(|r| Instant::now() < r.at) {
                return;
            }
            let attempts = (retry.map(|r| r.attempts).unwrap_or(0) + 1).min(5);
            let wait = (30_000u64 * 2u64.pow(attempts - 1)).min(300_000);
            inner
                .resume_retries
                .insert(id.clone(), Retry { attempts, at: Instant::now() + Duration::from_millis(wait) });
            inner.subscribing.insert(id.clone());
            inner.threads.insert(
                id.clone(),
                ThreadEntry {
                    thread: thread.clone(),
                    local,
                    baseline_pending: true,
                    resumed: false,
                    retiring: false,
                    disconnected: false,
                    turn_models: Vec::new(),
                },
            );
            (attempts, wait)
        };
        let resumed = self.request(conn, "thread/resume", json!({ "threadId": id, "excludeTurns": true }));
        if self.current(conn) {
            match resumed {
                Ok(_) => {
                    if let Some(entry) = self.lock().threads.get_mut(&id) {
                        entry.resumed = true;
                    }
                }
                Err(()) => {
                    {
                        let mut inner = self.lock();
                        if !inner.resume_retries.contains_key(&id) {
                            inner.resume_retries.insert(
                                id.clone(),
                                Retry { attempts: attempt.0, at: Instant::now() + Duration::from_millis(attempt.1) },
                            );
                        }
                    }
                    self.unsubscribe(&id, conn);
                }
            }
            self.lock().subscribing.remove(&id);
        }
    }

    /// `discover(current)`: page through the Dots threads.
    fn discover(&self, conn: &Arc<Conn>) -> Result<(), ()> {
        let originators: Vec<&str> = DOTS_THREAD_SOURCES.iter().map(|(o, _)| *o).collect();
        let existing: Vec<String> = self.lock().threads.keys().cloned().collect();
        let mut seen = BTreeSet::new();
        let mut cursors = BTreeSet::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut params = json!({ "archived": false, "limit": 100, "sortKey": "updated_at", "sortDirection": "desc", "originators": originators });
            if let Some(c) = &cursor {
                params["cursor"] = json!(c);
            }
            let page = self.request(conn, "thread/list", params)?;
            if !self.current(conn) {
                return Ok(());
            }
            let candidates: Vec<Value> = page.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
            let executors = self.lock().executor_ids.clone();
            for thread in &candidates {
                let Some(id) = thread.get("id").and_then(Value::as_str) else { continue };
                seen.insert(id.to_string());
                let local = local_thread_environment(thread, &executors).is_some();
                if let Some(entry) = self.lock().threads.get_mut(id)
                    && !local
                {
                    entry.thread = thread.clone();
                }
            }
            // Up to four subscriptions at once.
            let next = AtomicU64::new(0);
            std::thread::scope(|scope| {
                for _ in 0..candidates.len().min(4) {
                    scope.spawn(|| {
                        loop {
                            let i = next.fetch_add(1, Ordering::SeqCst) as usize;
                            if i >= candidates.len() || !self.current(conn) {
                                break;
                            }
                            self.subscribe(&candidates[i], conn);
                        }
                    });
                }
            });
            cursor = page.get("nextCursor").and_then(Value::as_str).filter(|c| !c.is_empty()).map(String::from);
            match &cursor {
                Some(c) if !cursors.insert(c.clone()) => return Err(()),
                Some(_) => {}
                None => break,
            }
        }
        for id in existing {
            if !seen.contains(&id) {
                self.unsubscribe(&id, conn);
            }
        }
        if self.current(conn) {
            let mut inner = self.lock();
            let threads: BTreeSet<String> = inner.threads.keys().cloned().collect();
            inner.resume_retries.retain(|id, _| seen.contains(id) || threads.contains(id));
        }
        Ok(())
    }

    /// `notification(message, current)`.
    fn notification(self: &Arc<Self>, message: &Value, conn: &Arc<Conn>) {
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        if method == "thread/started" {
            let shared = self.clone();
            let conn = conn.clone();
            let thread = params.get("thread").cloned().unwrap_or(Value::Null);
            std::thread::spawn(move || shared.subscribe(&thread, &conn));
            return;
        }
        let thread_id = params.get("threadId").and_then(Value::as_str).unwrap_or("").to_string();
        let executors = self.lock().executor_ids.clone();
        let entry = {
            let inner = self.lock();
            inner.threads.get(&thread_id).cloned()
        };
        let Some(entry) = entry else { return };
        if entry.retiring || entry.disconnected || local_thread_environment(&entry.thread, &executors).is_none() {
            return;
        }
        let account_key = self.account_key();
        let turn_id = params
            .get("turnId")
            .and_then(Value::as_str)
            .or_else(|| params.pointer("/turn/id").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        if method == "model/rerouted"
            && let Some(model) = params.get("toModel").and_then(Value::as_str).map(str::trim).filter(|m| !m.is_empty())
            && !turn_id.is_empty()
        {
            let mut inner = self.lock();
            if let Some(e) = inner.threads.get_mut(&thread_id) {
                e.turn_models.retain(|(t, _)| *t != turn_id);
                e.turn_models.push((turn_id.clone(), model.to_string()));
                if e.turn_models.len() > 32 {
                    e.turn_models.remove(0);
                }
            }
        }
        match method {
            "thread/tokenUsage/updated" => {
                let usage = params.get("tokenUsage").cloned().unwrap_or(Value::Null);
                let (Some(total), Some(last)) =
                    (usage.get("total").and_then(usage_counters), usage.get("last").and_then(usage_counters))
                else {
                    return;
                };
                if turn_id.is_empty() || last.fields().iter().zip(total.fields()).any(|(l, t)| *l > t) {
                    return;
                }
                if !self.store.claim_observer(&self.owner, now_ms()).unwrap_or(false) {
                    self.disconnect(None);
                    let _ = self.store.release_observer(&self.owner);
                    return;
                }
                let mut thread = entry.thread.clone();
                if let Some((_, model)) = entry.turn_models.iter().find(|(t, _)| *t == turn_id) {
                    thread["model"] = json!(model);
                }
                let observation = Observation {
                    account_key: &account_key,
                    thread: &thread,
                    environment_id: &entry.local.0,
                    cwd: &entry.local.1,
                    turn_id: &turn_id,
                    token_usage: &usage,
                    baseline_only: entry.baseline_pending,
                    now_ms: now_ms(),
                };
                match self.store.observe(&observation) {
                    Ok(true) => {
                        let mut inner = self.lock();
                        inner.resume_retries.remove(&thread_id);
                        inner.last_usage_at = Some(super::iso(now_ms()));
                        drop(inner);
                        self.changed();
                    }
                    Ok(false) => {}
                    Err(_) => {
                        self.disconnect(Some("local-usage-store-failed"));
                        return;
                    }
                }
                if let Some(e) = self.lock().threads.get_mut(&thread_id) {
                    e.baseline_pending = false;
                }
            }
            "turn/started" | "turn/completed" => {
                let ended = method == "turn/completed";
                {
                    let mut inner = self.lock();
                    if let Some(e) = inner.threads.get_mut(&thread_id) {
                        e.thread["status"] = json!({ "type": if ended { "idle" } else { "active" } });
                    }
                    if ended {
                        inner.resume_retries.remove(&thread_id);
                    }
                }
                if self.store.update_thread(&account_key, &thread_id, &json!({ "turnEnded": ended })).unwrap_or(false) {
                    self.changed();
                }
            }
            "thread/name/updated" => {
                let name = params.get("threadName").and_then(Value::as_str).unwrap_or("").to_string();
                if let Some(e) = self.lock().threads.get_mut(&thread_id) {
                    e.thread["name"] = json!(name);
                }
                if self.store.update_thread(&account_key, &thread_id, &json!({ "title": name })).unwrap_or(false) {
                    self.changed();
                }
            }
            "thread/environment/disconnected"
                if params.get("environmentId").and_then(Value::as_str) == Some(entry.local.0.as_str()) =>
            {
                let mut inner = self.lock();
                if let Some(e) = inner.threads.get_mut(&thread_id) {
                    e.disconnected = true;
                }
                let attempts = inner.resume_retries.get(&thread_id).map(|r| r.attempts).unwrap_or(0);
                let previous = inner.resume_retries.get(&thread_id).map(|r| r.at);
                let at = (Instant::now() + Duration::from_secs(30)).max(previous.unwrap_or_else(Instant::now));
                inner.resume_retries.insert(thread_id, Retry { attempts, at });
            }
            _ => {}
        }
    }

    /// `connect(next)`: one socket thread per connection.
    fn connect(self: &Arc<Self>, next: AuthContext) {
        let (tx, rx) = channel::<String>();
        let conn = Arc::new(Conn { out: tx, pending: Mutex::new(HashMap::new()), open: AtomicBool::new(false) });
        {
            let mut inner = self.lock();
            if inner.context.as_ref().map(|c| &c.account_id) != Some(&next.account_id) {
                inner.resume_retries.clear();
            }
            inner.context = Some(next.clone());
            inner.state = "connecting";
            inner.conn = Some(conn.clone());
        }
        let shared = self.clone();
        let _ = std::thread::Builder::new()
            .name("tm-codex-dots-socket".into())
            .spawn(move || shared.run_socket(conn, rx, next));
    }

    fn run_socket(self: Arc<Self>, conn: Arc<Conn>, rx: Receiver<String>, context: AuthContext) {
        let mut socket = match open_socket(&self.options.url, &context, self.options.request_timeout) {
            Ok(s) => s,
            Err(code) => {
                if self.current(&conn) {
                    self.disconnect(Some(code));
                }
                return;
            }
        };
        conn.open.store(true, Ordering::SeqCst);
        // `open` → initialize, initialized, discover.
        {
            let shared = self.clone();
            let conn = conn.clone();
            std::thread::spawn(move || {
                let init = shared.request(
                    &conn,
                    "initialize",
                    json!({ "clientInfo": { "name": "token_monitor", "version": env!("CARGO_PKG_VERSION") },
                        "capabilities": { "experimentalApi": true } }),
                );
                if !shared.current(&conn) {
                    return;
                }
                if init.is_err() {
                    shared.disconnect(Some("local-usage-discovery-failed"));
                    return;
                }
                let _ = conn.out.send(json!({ "method": "initialized", "params": {} }).to_string());
                {
                    let mut inner = shared.lock();
                    inner.state = "connected";
                    inner.last_failure_code = None;
                    inner.failures = 0;
                    inner.busy = true;
                }
                let found = shared.discover(&conn);
                shared.lock().busy = false;
                if found.is_err() && shared.current(&conn) {
                    shared.disconnect(Some("local-usage-discovery-failed"));
                }
            });
        }
        loop {
            if !self.current(&conn) {
                let _ = socket.close(None);
                let _ = socket.flush();
                return;
            }
            while let Ok(text) = rx.try_recv() {
                if socket.send(Message::text(text)).is_err() {
                    if self.current(&conn) {
                        self.disconnect(Some("local-usage-disconnected"));
                    }
                    return;
                }
            }
            match socket.read() {
                Ok(Message::Text(text)) => self.handle_message(text.as_str(), &conn),
                Ok(Message::Close(_)) => {
                    if self.current(&conn) {
                        self.disconnect(Some("local-usage-disconnected"));
                    }
                    return;
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => {
                    if self.current(&conn) {
                        self.disconnect(Some("local-usage-disconnected"));
                    }
                    return;
                }
            }
        }
    }

    fn handle_message(self: &Arc<Self>, text: &str, conn: &Arc<Conn>) {
        let Ok(message) = serde_json::from_str::<Value>(text) else { return };
        if let Some(id) = message.get("id").filter(|v| !v.is_null()) {
            if message.get("method").is_some() {
                return;
            }
            let Some(id) = id.as_u64() else { return };
            let tx = conn.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            if let Some(tx) = tx {
                let _ = tx.send(if message.get("error").is_some_and(|e| !e.is_null()) {
                    Err(())
                } else {
                    Ok(message.get("result").cloned().unwrap_or(Value::Null))
                });
            }
            return;
        }
        let shared = self.clone();
        let conn = conn.clone();
        // Store work and resumes must not stall the reader.
        std::thread::spawn(move || shared.notification(&message, &conn));
    }

    /// `poll()`: one round; returns the delay to the next.
    fn poll(self: &Arc<Self>) -> Duration {
        if !self.store.claim_observer(&self.owner, now_ms()).unwrap_or(false) {
            self.disconnect(None);
            let _ = self.store.release_observer(&self.owner);
            self.lock().state = "standby";
            return self.options.poll;
        }
        let next = (self.options.read_auth)();
        let usable = next.as_ref().is_some_and(AuthContext::usable);
        let probed = if usable { (self.options.find_executors)() } else { Some(BTreeSet::new()) };
        if self.stopped.load(Ordering::SeqCst) {
            return self.options.poll;
        }
        let (owner_changed, ids, connected, context_changed) = {
            let mut inner = self.lock();
            let ids = probed.unwrap_or_else(|| inner.executor_ids.clone());
            let changed = inner.executor_ids != ids;
            inner.executor_ids = ids.clone();
            let context_changed = next.as_ref().is_some_and(|n| {
                inner.context.as_ref().is_some_and(|c| c.access_token != n.access_token || c.account_id != n.account_id)
            });
            (changed, ids, inner.conn.is_some(), context_changed)
        };
        if !usable || ids.is_empty() || (connected && (owner_changed || context_changed)) {
            self.disconnect(None);
        }
        if usable && !ids.is_empty() {
            let (has_conn, retry_ok, state, busy) = {
                let inner = self.lock();
                (inner.conn.clone(), inner.retry_at.is_none_or(|at| Instant::now() >= at), inner.state, inner.busy)
            };
            match has_conn {
                None if retry_ok => self.connect(next.expect("usable")),
                Some(conn) if state == "connected" && !busy => {
                    self.lock().busy = true;
                    let shared = self.clone();
                    std::thread::spawn(move || {
                        let found = shared.discover(&conn);
                        shared.lock().busy = false;
                        if found.is_err() && shared.current(&conn) {
                            shared.disconnect(Some("local-usage-discovery-failed"));
                        }
                    });
                }
                _ => {}
            }
        }
        let inner = self.lock();
        if inner.state == "standby" || !inner.executor_ids.is_empty() {
            self.options.poll
        } else {
            self.options.poll.max(self.options.idle_poll)
        }
    }
}

/// HTTP(S) proxy from the environment (`resolveProxyConfig`), honouring
/// `NO_PROXY` for the backend host.
fn env_proxy(host: &str) -> Option<(String, u16)> {
    let get = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let no_proxy = get("NO_PROXY").or_else(|| get("no_proxy")).unwrap_or_default();
    if no_proxy
        .split(',')
        .map(str::trim)
        .any(|p| p == "*" || (!p.is_empty() && host.ends_with(p.trim_start_matches('.'))))
    {
        return None;
    }
    let raw = get("HTTPS_PROXY")
        .or_else(|| get("https_proxy"))
        .or_else(|| get("HTTP_PROXY"))
        .or_else(|| get("http_proxy"))?;
    let rest = raw.trim().strip_prefix("http://").unwrap_or(raw.trim());
    let authority = rest.split('/').next()?.rsplit('@').next()?;
    let (h, p) = authority
        .rsplit_once(':')
        .map(|(h, p)| (h.to_string(), p.parse().unwrap_or(80)))
        .unwrap_or((authority.to_string(), 80));
    Some((h, p))
}

fn tcp_connect(host: &str, port: u16, timeout: Duration) -> std::io::Result<TcpStream> {
    let mut last = std::io::Error::other("no address");
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

type Socket = WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

/// The app-server handshake: bearer in the subprotocol list, Codex SKU,
/// account and user-agent headers (`makeSocket`).
fn open_socket(url: &str, context: &AuthContext, timeout: Duration) -> Result<Socket, &'static str> {
    let mut request = url.into_client_request().map_err(|_| "local-usage-connect-failed")?;
    let host = request.uri().host().unwrap_or("").to_string();
    let tls = request.uri().scheme_str() == Some("wss");
    let port = request.uri().port_u16().unwrap_or(if tls { 443 } else { 80 });
    let headers = request.headers_mut();
    let protocols = format!("codex-app-server, codex-client.desktop, openai-bearer.{}", context.access_token);
    let put = |h: &mut tungstenite::http::HeaderMap, k: &'static str, v: &str| -> Result<(), &'static str> {
        h.insert(k, v.parse().map_err(|_| "local-usage-connect-failed")?);
        Ok(())
    };
    put(headers, "sec-websocket-protocol", &protocols)?;
    put(headers, "x-openai-product-sku", "codex")?;
    put(headers, "originator", "token-monitor")?;
    put(headers, "user-agent", &format!("Token-Monitor/{}", env!("CARGO_PKG_VERSION")))?;
    put(headers, "chatgpt-account-id", &context.account_id)?;
    let stream = match env_proxy(&host) {
        Some((ph, pp)) if tls => {
            let mut s = tcp_connect(&ph, pp, timeout).map_err(|_| "local-usage-connect-failed")?;
            s.set_read_timeout(Some(timeout)).ok();
            write!(s, "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n")
                .map_err(|_| "local-usage-connect-failed")?;
            let mut buf = [0u8; 1024];
            let mut head = Vec::new();
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut buf).map_err(|_| "local-usage-connect-failed")?;
                if n == 0 || head.len() > 16 * 1024 {
                    return Err("local-usage-connect-failed");
                }
                head.extend_from_slice(&buf[..n]);
            }
            let status = String::from_utf8_lossy(&head);
            if !status.split_whitespace().nth(1).is_some_and(|c| c == "200") {
                return Err("local-usage-connect-failed");
            }
            s
        }
        _ => tcp_connect(&host, port, timeout).map_err(|_| "local-usage-connect-failed")?,
    };
    stream.set_read_timeout(Some(timeout)).ok();
    let handle = stream.try_clone().map_err(|_| "local-usage-connect-failed")?;
    let (socket, response) =
        tungstenite::client_tls_with_config(request, stream, None, None).map_err(|_| "local-usage-connect-failed")?;
    let _ = response;
    // Short reads so the socket thread can interleave writes.
    handle.set_read_timeout(Some(Duration::from_millis(50))).ok();
    Ok(socket)
}

/// A running observer; dropping it stops it (`stop()`).
pub struct LocalUsageSource {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LocalUsageSource {
    /// `start()`: poll at once, then on the cadence.
    pub fn start(store: Arc<LedgerStore>, options: ObserverOptions) -> Self {
        let owner = format!("{:016x}{:08x}", now_ms(), std::process::id()) + &format!("{:x}", rand_seed());
        let shared = Arc::new(Shared {
            store,
            owner,
            options,
            inner: Mutex::new(Inner {
                threads: BTreeMap::new(),
                subscribing: BTreeSet::new(),
                resume_retries: BTreeMap::new(),
                executor_ids: BTreeSet::new(),
                context: None,
                conn: None,
                state: "waiting",
                failures: 0,
                retry_at: None,
                busy: false,
                last_failure_code: None,
                last_usage_at: None,
            }),
            counter: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
        });
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("tm-codex-dots".into())
            .spawn(move || {
                while !s.stopped.load(Ordering::SeqCst) {
                    let delay = s.poll();
                    let until = Instant::now() + delay;
                    while Instant::now() < until && !s.stopped.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(50).min(delay));
                    }
                }
            })
            .ok();
        Self { shared, thread }
    }

    pub fn diagnostics(&self) -> Diagnostics {
        let inner = self.shared.lock();
        Diagnostics {
            state: inner.state.to_string(),
            subscriptions: inner.threads.len(),
            local_executors: inner.executor_ids.len(),
            last_failure_code: inner.last_failure_code.clone(),
            last_usage_at: inner.last_usage_at.clone(),
        }
    }

    /// `stop()`.
    pub fn stop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.disconnect(None);
        let _ = self.shared.store.release_observer(&self.shared.owner);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for LocalUsageSource {
    fn drop(&mut self) {
        self.stop();
    }
}

fn rand_seed() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(now_ms() as u64);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn jwt(payload: Value) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let bytes = payload.to_string().into_bytes();
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk.iter().enumerate().fold(0u32, |a, (i, b)| a | (*b as u32) << (16 - 8 * i));
            for i in 0..=chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        format!("h.{out}.s")
    }

    #[test]
    fn auth_context_matches_upstream_claims() {
        let id = jwt(
            json!({ "https://api.openai.com/auth": { "chatgpt_account_id": "WS-1", "chatgpt_account_is_fedramp": true } }),
        );
        let ctx = auth_context(&json!({ "tokens": { "access_token": "tok", "id_token": id } }));
        assert_eq!((ctx.access_token.as_str(), ctx.account_id.as_str(), ctx.is_fedramp_account), ("tok", "ws-1", true));
        let other =
            auth_context(&json!({ "tokens": { "access_token": "tok", "account_id": "personal", "id_token": id } }));
        assert!(!other.is_fedramp_account);
        assert!(hash_account_key("acct").starts_with("sha256:"));
    }

    /// A loopback app-server: lists one active local Dots thread, accepts
    /// its resume, then pushes a baseline and a real token-usage update.
    #[test]
    fn observer_records_usage_from_a_mock_app_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen_headers = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let headers = seen_headers.clone();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let callback = |req: &tungstenite::handshake::server::Request,
                            mut res: tungstenite::handshake::server::Response| {
                for k in ["sec-websocket-protocol", "chatgpt-account-id", "x-openai-product-sku", "originator"] {
                    let v = req.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                    headers.lock().unwrap().push((k.to_string(), v));
                }
                res.headers_mut().insert("sec-websocket-protocol", "codex-app-server".parse().unwrap());
                Ok(res)
            };
            let mut ws = tungstenite::accept_hdr(stream, callback).unwrap();
            let usage = |total: u64, last: u64| {
                json!({ "total": { "inputTokens": total, "cachedInputTokens": 0, "outputTokens": 0, "reasoningOutputTokens": 0, "totalTokens": total },
                        "last": { "inputTokens": last, "cachedInputTokens": 0, "outputTokens": 0, "reasoningOutputTokens": 0, "totalTokens": last } })
            };
            loop {
                let Ok(msg) = ws.read() else { return };
                let Message::Text(text) = msg else { continue };
                let m: Value = serde_json::from_str(text.as_str()).unwrap();
                let id = m.get("id").cloned();
                match m.get("method").and_then(Value::as_str) {
                    Some("initialize") => {
                        ws.send(Message::text(json!({ "id": id, "result": {} }).to_string())).unwrap()
                    }
                    Some("thread/list") => {
                        let thread = json!({ "id": "th-1", "model": "gpt-5", "name": "Dots", "originator": "codex_work_desktop",
                            "threadSource": "user", "status": { "type": "active" },
                            "environments": [{ "environmentId": "env-1", "cwd": "/Users/me/p" }] });
                        ws.send(Message::text(json!({ "id": id, "result": { "data": [thread] } }).to_string()))
                            .unwrap();
                    }
                    Some("thread/resume") => {
                        ws.send(Message::text(json!({ "id": id, "result": {} }).to_string())).unwrap();
                        for (total, last, turn) in [(100, 100, "t0"), (160, 60, "t1")] {
                            let note = json!({ "method": "thread/tokenUsage/updated",
                                "params": { "threadId": "th-1", "turnId": turn, "tokenUsage": usage(total, last) } });
                            ws.send(Message::text(note.to_string())).unwrap();
                            std::thread::sleep(Duration::from_millis(150));
                        }
                    }
                    Some(_) if id.is_some() => {
                        ws.send(Message::text(json!({ "id": id, "result": {} }).to_string())).unwrap()
                    }
                    _ => {}
                }
            }
        });
        let dir = std::env::temp_dir().join(format!("tm-dots-obs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(LedgerStore::with_paths(dir.join(super::super::FILE_NAME), None));
        let changes = Arc::new(AtomicU64::new(0));
        let c = changes.clone();
        let options = ObserverOptions {
            url: format!("ws://127.0.0.1:{port}/"),
            poll: Duration::from_millis(100),
            idle_poll: Duration::from_millis(100),
            request_timeout: Duration::from_secs(5),
            read_auth: Box::new(|| {
                Some(AuthContext {
                    access_token: "secret".into(),
                    account_id: "acct".into(),
                    is_fedramp_account: false,
                })
            }),
            find_executors: Box::new(|| Some(BTreeSet::from(["env-1".to_string()]))),
            on_change: Arc::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            }),
        };
        let mut source = LocalUsageSource::start(store.clone(), options);
        let deadline = Instant::now() + Duration::from_secs(10);
        while store.rows().unwrap_or_default().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let rows = store.rows().unwrap();
        assert_eq!(rows.len(), 1, "the baseline is not usage; the next update is");
        assert_eq!(
            (rows[0].usage.total, rows[0].thread_id.as_str(), rows[0].cwd.as_str()),
            (60, "th-1", "/Users/me/p")
        );
        assert!(changes.load(Ordering::SeqCst) >= 1);
        assert_eq!(source.diagnostics().state, "connected");
        source.stop();
        let headers = seen_headers.lock().unwrap().clone();
        let get = |k: &str| headers.iter().find(|(h, _)| h == k).map(|(_, v)| v.clone()).unwrap_or_default();
        assert_eq!(get("sec-websocket-protocol"), "codex-app-server, codex-client.desktop, openai-bearer.secret");
        assert_eq!(
            (get("chatgpt-account-id"), get("x-openai-product-sku"), get("originator")),
            ("acct".into(), "codex".into(), "token-monitor".into())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fedramp_or_no_executor_never_connects() {
        let dir = std::env::temp_dir().join(format!("tm-dots-obs2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(LedgerStore::with_paths(dir.join(super::super::FILE_NAME), None));
        let options = ObserverOptions {
            url: "ws://127.0.0.1:9/".into(),
            poll: Duration::from_millis(50),
            idle_poll: Duration::from_millis(50),
            request_timeout: Duration::from_millis(200),
            read_auth: Box::new(|| {
                Some(AuthContext { access_token: "t".into(), account_id: "a".into(), is_fedramp_account: true })
            }),
            find_executors: Box::new(|| panic!("never probed for a FedRAMP account")),
            on_change: Arc::new(|| {}),
        };
        let mut source = LocalUsageSource::start(store, options);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(source.diagnostics().state, "waiting");
        source.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
