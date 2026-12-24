//! Codex Dots local ledger: usage of ChatGPT-desktop ("Dots") Codex threads
//! that run on this computer's executor and leave no rollout file.
//!
//! Port of upstream `providers/codex/localUsageStore.js` (the SQLite ledger:
//! `usageCounters`, `observe`, `updateThread`, `rows`, the observer lease),
//! `providers/codex/localUsage.js` (`buildLocalUsageView`,
//! `resolveLocalUsagePricing`, `estimatedCost`), the executor half of
//! `providers/codex/localExecutor.js` (`executorIdsFromProcesses`,
//! `localExecutorIds`, `localThreadEnvironment`) and the collector merge of
//! `collector.js:1700–1733` ([`CodexDotsHook`]).
//!
//! The ledger is `rs-codex-local-usage.sqlite`; when it does not exist yet
//! the installed app's `codex-local-usage.sqlite` is read read-only.
//!
//! The live observer (`localUsageSource.js`) is [`observer`]; it runs only
//! with `codexDotsEnabled`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Result;
use chrono::{DateTime, Datelike, Local, TimeZone};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use tm_core::UsageSummary;
use tm_core::usage::{Period, period_from_report, period_has_usage};

use crate::runtime::{CollectorHook, TickInfo};

pub mod observer;

pub const FILE_NAME: &str = "rs-codex-local-usage.sqlite";
pub const UPSTREAM_FILE_NAME: &str = "codex-local-usage.sqlite";
/// `APP_SERVER_URL` (used only by the observer).
pub const APP_SERVER_URL: &str = "wss://codex-cloud-backend.chatgpt.com/";
/// `DOTS_THREAD_SOURCES`: originator → required thread source.
pub const DOTS_THREAD_SOURCES: [(&str, &str); 3] =
    [("codex_work_cca", "aeon_child"), ("codex_work_web", "user"), ("codex_work_desktop", "user")];
const MAX_PRICING_LOOKUPS_PER_TICK: usize = 4;

/// `usageCounters`: one validated token-usage snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counters {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
    pub total: u64,
}

impl Counters {
    fn fields(&self) -> [u64; 6] {
        [self.input, self.cache_read, self.cache_write, self.output, self.reasoning, self.total]
    }

    fn to_json(self) -> Value {
        json!({ "input": self.input, "cacheRead": self.cache_read, "cacheWrite": self.cache_write,
            "output": self.output, "reasoning": self.reasoning, "total": self.total })
    }

    fn from_stored(v: &Value) -> Option<Self> {
        let g = |k: &str| v.get(k).and_then(Value::as_u64);
        Some(Self {
            input: g("input")?,
            cache_read: g("cacheRead")?,
            cache_write: g("cacheWrite")?,
            output: g("output")?,
            reasoning: g("reasoning")?,
            total: g("total")?,
        })
    }
}

/// `usageCounters(tokenUsage.total | .last)`.
pub fn usage_counters(value: &Value) -> Option<Counters> {
    let int = |k: &str| value.get(k).and_then(Value::as_u64).filter(|n| *n < (1u64 << 53));
    let input = int("inputTokens")?;
    let cached = int("cachedInputTokens")?;
    let output = int("outputTokens")?;
    let reasoning = int("reasoningOutputTokens")?;
    let total = int("totalTokens")?;
    let write = match value.get("cacheWriteInputTokens") {
        None | Some(Value::Null) => 0,
        Some(_) => int("cacheWriteInputTokens")?,
    };
    if cached + write > input || reasoning > output || total != input + output {
        return None;
    }
    Some(Counters { input: input - cached - write, cache_read: cached, cache_write: write, output, reasoning, total })
}

/// One ledger request row (`rows()`), metadata merged in.
#[derive(Debug, Clone, PartialEq)]
pub struct LedgerRow {
    pub thread_id: String,
    pub turn_id: String,
    pub model: String,
    pub cwd: String,
    pub observed_at: String,
    pub usage: Counters,
    pub title: String,
    pub turn_ended: bool,
    pub context_tokens: u64,
    pub context_window: u64,
    pub native_backed: bool,
}

/// What the observer reports for one `thread/tokenUsage/updated`.
pub struct Observation<'a> {
    pub account_key: &'a str,
    /// The app-server thread (`id`, `name`, `model`, `createdAt`, `status`).
    pub thread: &'a Value,
    pub environment_id: &'a str,
    pub cwd: &'a str,
    pub turn_id: &'a str,
    pub token_usage: &'a Value,
    pub baseline_only: bool,
    pub now_ms: i64,
}

/// The ledger (`createLocalUsageStore`).
pub struct LedgerStore {
    path: PathBuf,
    upstream: Option<PathBuf>,
    conn: Mutex<Option<Connection>>,
}

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS threads (
      account_key TEXT NOT NULL, thread_id TEXT NOT NULL, metadata TEXT NOT NULL,
      checkpoint TEXT, PRIMARY KEY (account_key, thread_id)
    );
    CREATE TABLE IF NOT EXISTS requests (
      account_key TEXT NOT NULL, thread_id TEXT NOT NULL, checkpoint_total INTEGER NOT NULL,
      observed_at TEXT NOT NULL, turn_id TEXT NOT NULL, model TEXT NOT NULL, cwd TEXT NOT NULL, usage TEXT NOT NULL,
      PRIMARY KEY (account_key, thread_id, checkpoint_total)
    );
    CREATE INDEX IF NOT EXISTS requests_thread ON requests(thread_id, observed_at);
    CREATE TABLE IF NOT EXISTS observer (
      singleton INTEGER PRIMARY KEY CHECK(singleton = 1), owner TEXT NOT NULL,
      pid INTEGER NOT NULL, expires_at INTEGER NOT NULL
    );";

fn iso(ms: i64) -> String {
    tm_core::archive::ms_to_iso(ms)
}

impl LedgerStore {
    pub fn in_data_dir(dir: &Path) -> Self {
        Self { path: dir.join(FILE_NAME), upstream: Some(dir.join(UPSTREAM_FILE_NAME)), conn: Mutex::new(None) }
    }

    pub fn with_paths(path: PathBuf, upstream: Option<PathBuf>) -> Self {
        Self { path, upstream, conn: Mutex::new(None) }
    }

    fn with_conn<R>(&self, write: bool, f: impl FnOnce(&mut Connection) -> Result<R>) -> Result<Option<R>> {
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            if !write && !self.path.exists() {
                return Ok(None);
            }
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let conn = Connection::open(&self.path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
            }
            conn.busy_timeout(std::time::Duration::from_millis(2000))?;
            conn.execute_batch(&format!("BEGIN IMMEDIATE; {SCHEMA} COMMIT;"))?;
            *guard = Some(conn);
        }
        let conn = guard.as_mut().expect("opened");
        f(conn).map(Some)
    }

    /// `observe`: record one request delta after the thread's checkpoint.
    /// True when a usage row was added.
    pub fn observe(&self, o: &Observation<'_>) -> Result<bool> {
        let (Some(mut last), Some(total)) =
            (o.token_usage.get("last").and_then(usage_counters), o.token_usage.get("total").and_then(usage_counters))
        else {
            return Ok(false);
        };
        let thread_id = o.thread.get("id").and_then(Value::as_str).unwrap_or("");
        let model = o.thread.get("model").and_then(Value::as_str).unwrap_or("");
        if o.account_key.is_empty()
            || thread_id.is_empty()
            || o.turn_id.is_empty()
            || model.is_empty()
            || last.fields().iter().zip(total.fields()).any(|(l, t)| *l > t)
        {
            return Ok(false);
        }
        let metadata = json!({
            "title": o.thread.get("name").and_then(Value::as_str).unwrap_or("").trim(),
            "model": model, "cwd": o.cwd, "environmentId": o.environment_id,
            "createdAt": o.thread.get("createdAt").cloned().unwrap_or(Value::Null),
            "turnEnded": o.thread.pointer("/status/type").and_then(Value::as_str) == Some("idle"),
            "contextTokens": last.total,
            "contextWindow": o.token_usage.get("modelContextWindow").and_then(Value::as_u64).unwrap_or(0),
        });
        let observed_at = iso(o.now_ms);
        let added = self.with_conn(true, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let previous: Option<(Option<String>, String)> = tx
                .query_row(
                    "SELECT checkpoint, metadata FROM threads WHERE account_key = ? AND thread_id = ?",
                    params![o.account_key, thread_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((_, meta)) = &previous
                && serde_json::from_str::<Value>(meta).ok().and_then(|m| m.get("nativeBacked").cloned()) == Some(json!(true))
            {
                tx.commit()?;
                return Ok(false);
            }
            let checkpoint = previous
                .as_ref()
                .and_then(|(c, _)| c.as_deref())
                .and_then(|c| serde_json::from_str::<Value>(c).ok())
                .and_then(|v| Counters::from_stored(&v));
            if let Some(cp) = checkpoint {
                if total.total <= cp.total {
                    tx.commit()?;
                    return Ok(false);
                }
                let monotonic = total.fields()[..5].iter().zip(cp.fields()[..5].iter()).all(|(t, c)| t >= c);
                if !monotonic {
                    tx.commit()?;
                    return Ok(false);
                }
                if total.total - cp.total < last.total {
                    let delta = Counters {
                        input: total.input - cp.input,
                        cache_read: total.cache_read - cp.cache_read,
                        cache_write: total.cache_write - cp.cache_write,
                        output: total.output - cp.output,
                        reasoning: total.reasoning - cp.reasoning,
                        total: total.total - cp.total,
                    };
                    if delta.fields().iter().zip(last.fields()).any(|(d, l)| *d > l) {
                        tx.commit()?;
                        return Ok(false);
                    }
                    last = delta;
                }
            }
            tx.execute(
                "INSERT INTO threads VALUES (?, ?, ?, ?)
                 ON CONFLICT(account_key, thread_id) DO UPDATE SET metadata = excluded.metadata, checkpoint = excluded.checkpoint",
                params![o.account_key, thread_id, metadata.to_string(), total.to_json().to_string()],
            )?;
            let record = !o.baseline_only && last.total > 0;
            if record {
                tx.execute(
                    "INSERT OR IGNORE INTO requests VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    params![o.account_key, thread_id, total.total as i64, observed_at, o.turn_id, model, o.cwd, last.to_json().to_string()],
                )?;
            }
            tx.commit()?;
            Ok(record)
        })?;
        Ok(added.unwrap_or(false))
    }

    /// `updateThread`: merge `patch` into a known thread's metadata.
    pub fn update_thread(&self, account_key: &str, thread_id: &str, patch: &Value) -> Result<bool> {
        let changed = self.with_conn(false, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<String> = tx
                .query_row(
                    "SELECT metadata FROM threads WHERE account_key = ? AND thread_id = ?",
                    params![account_key, thread_id],
                    |r| r.get(0),
                )
                .optional()?;
            let mut changed = false;
            if let Some(previous) = row.and_then(|m| serde_json::from_str::<Value>(&m).ok()) {
                let mut next = previous.clone();
                if let (Some(n), Some(p)) = (next.as_object_mut(), patch.as_object()) {
                    n.extend(p.clone());
                }
                if next != previous {
                    tx.execute(
                        "UPDATE threads SET metadata = ? WHERE account_key = ? AND thread_id = ?",
                        params![next.to_string(), account_key, thread_id],
                    )?;
                    changed = true;
                }
            }
            tx.commit()?;
            Ok(changed)
        })?;
        Ok(changed.unwrap_or(false))
    }

    /// `claimObserver`: one observing process per ledger (30 s lease).
    pub fn claim_observer(&self, owner: &str, now_ms: i64) -> Result<bool> {
        let pid = std::process::id() as i64;
        Ok(self
            .with_conn(true, |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let previous: Option<(String, i64, i64)> = tx
                    .query_row("SELECT owner, pid, expires_at FROM observer WHERE singleton = 1", [], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })
                    .optional()?;
                let allowed = previous.as_ref().is_none_or(|(o, p, exp)| {
                    o == owner || *exp <= now_ms || !crate::selfsync::process_id_is_alive(*p)
                });
                if allowed {
                    tx.execute(
                        "INSERT OR REPLACE INTO observer VALUES (1, ?, ?, ?)",
                        params![owner, pid, now_ms + 30_000],
                    )?;
                }
                tx.commit()?;
                Ok(allowed)
            })?
            .unwrap_or(false))
    }

    /// `releaseObserver`.
    pub fn release_observer(&self, owner: &str) -> Result<()> {
        self.with_conn(false, |conn| {
            conn.execute("DELETE FROM observer WHERE owner = ?", params![owner])?;
            Ok(())
        })?;
        Ok(())
    }

    /// `rows()`: every request with its thread metadata, oldest first. Reads
    /// the installed app's ledger (read-only) while ours does not exist.
    pub fn rows(&self) -> Result<Vec<LedgerRow>> {
        const SQL: &str = "SELECT r.thread_id, r.turn_id, r.model, r.cwd, r.observed_at, r.usage, t.metadata
            FROM requests r JOIN threads t ON r.account_key = t.account_key AND r.thread_id = t.thread_id
            ORDER BY r.observed_at, r.checkpoint_total";
        let read = |conn: &Connection| -> Result<Vec<LedgerRow>> {
            let mut stmt = conn.prepare(SQL)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                    ))
                })?
                .filter_map(|r| r.ok())
                .filter_map(|(thread_id, turn_id, model, cwd, observed_at, usage, meta)| {
                    let usage = Counters::from_stored(&serde_json::from_str(&usage).ok()?)?;
                    let m: Value = serde_json::from_str(&meta).unwrap_or_default();
                    Some(LedgerRow {
                        thread_id,
                        turn_id,
                        model,
                        cwd,
                        observed_at,
                        usage,
                        title: m.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                        turn_ended: m.get("turnEnded") == Some(&json!(true)),
                        context_tokens: m.get("contextTokens").and_then(Value::as_u64).unwrap_or(0),
                        context_window: m.get("contextWindow").and_then(Value::as_u64).unwrap_or(0),
                        native_backed: m.get("nativeBacked") == Some(&json!(true)),
                    })
                })
                .collect();
            Ok(rows)
        };
        if let Some(rows) = self.with_conn(false, |conn| read(conn))? {
            return Ok(rows);
        }
        match self.upstream.as_deref().filter(|p| p.exists()) {
            Some(upstream) => {
                let conn = Connection::open_with_flags(
                    upstream,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )?;
                read(&conn)
            }
            None => Ok(Vec::new()),
        }
    }
}

// ---------------------------------------------------------------- executors

/// `executorIdsFromProcesses`: `--environment-id`s of `codex exec-server`
/// processes (never retaining the command line).
pub fn executor_ids_from_processes(text: &str) -> BTreeSet<String> {
    static EXEC: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        let assignment = r#"(?:[A-Za-z0-9_.-]+=(?:\\"|[^\s"']|"(?:[^"\\]|\\.)*"|'[^']*')+|"[A-Za-z0-9_.-]+=(?:[^"\\]|\\.)*"|'[A-Za-z0-9_.-]+=[^']*')"#;
        regex::Regex::new(&format!(
            r#"^\s*(?:"(?:[^"]*[\\/])?codex(?:\.exe)?"|(?:[^\s"]*[\\/])?codex(?:\.exe)?)(?:\s+(?:-c|--config)\s+{assignment})*\s+exec-server\s"#
        ))
        .expect("regex")
    });
    static ID: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?:^|\s)--environment-id\s+"?([A-Za-z0-9_-]+)(?:"|\s|$)"#).expect("regex")
    });
    let mut ids = BTreeSet::new();
    for line in text.lines() {
        let Some(m) = EXEC.find(line) else { continue };
        if let Some(c) = ID.captures(&line[m.end()..]) {
            ids.insert(c[1].to_string());
        }
    }
    ids
}

/// `localExecutorIds`: `ps -axo args=` (PowerShell on Windows), bounded.
/// `None` when the probe failed.
pub fn local_executor_ids(cancel: &crate::subprocess::CancelToken) -> Option<BTreeSet<String>> {
    let (bin, args, timeout): (&str, Vec<&str>, u64) = if cfg!(windows) {
        (
            "powershell.exe",
            vec![
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-CimInstance Win32_Process -Filter \"Name = 'codex.exe'\" | ForEach-Object { $_.CommandLine }",
            ],
            15_000,
        )
    } else {
        ("ps", vec!["-axo", "args="], 2000)
    };
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args);
    let out = crate::subprocess::run(cmd, std::time::Duration::from_millis(timeout), cancel, false).ok()?;
    (out.success() && out.stdout.len() <= 4 * 1024 * 1024)
        .then(|| executor_ids_from_processes(&String::from_utf8_lossy(&out.stdout)))
}

/// `localThreadEnvironment`: a Dots thread on one of this computer's
/// executors → `(environmentId, cwd)`.
pub fn local_thread_environment(thread: &Value, executor_ids: &BTreeSet<String>) -> Option<(String, String)> {
    let originator = thread.get("originator").and_then(Value::as_str)?;
    let (_, source) = DOTS_THREAD_SOURCES.iter().find(|(o, _)| *o == originator)?;
    let truthy = |k: &str| thread.get(k).is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)) && v != "");
    if thread.get("threadSource").and_then(Value::as_str) != Some(source)
        || truthy("path")
        || truthy("ephemeral")
        || thread.get("id").and_then(Value::as_str).is_none_or(str::is_empty)
        || thread.get("model").and_then(Value::as_str).is_none_or(str::is_empty)
    {
        return None;
    }
    let envs = thread.get("environments")?.as_array()?;
    let [env] = envs.as_slice() else { return None };
    let id = env.get("environmentId").and_then(Value::as_str)?;
    let cwd = env.get("cwd").and_then(Value::as_str)?;
    let absolute = cwd.starts_with('/')
        || cwd.starts_with("\\\\")
        || (cwd.len() > 2
            && cwd.as_bytes()[0].is_ascii_alphabetic()
            && &cwd[1..2] == ":"
            && matches!(cwd.as_bytes()[2], b'/' | b'\\'));
    (executor_ids.contains(id) && absolute).then(|| (id.to_string(), cwd.to_string()))
}

// ---------------------------------------------------------------- view

/// Per-token USD rates for a model (`lookupModelPricing(...).pricing`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rates {
    pub input: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
    pub output: Option<f64>,
}

/// `estimatedCost`: `(cost, unpricedTokens)`.
pub fn estimated_cost(usage: &Counters, rates: Option<&Rates>) -> (f64, u64) {
    let Some(r) = rates else { return (0.0, usage.total) };
    let mut cost = 0.0;
    let mut unpriced = 0;
    for (tokens, rate) in [
        (usage.input, r.input),
        (usage.cache_read, r.cache_read),
        (usage.cache_write, r.cache_write),
        (usage.output, r.output),
    ] {
        if tokens == 0 {
            continue;
        }
        match rate.filter(|x| x.is_finite() && *x >= 0.0) {
            Some(x) => cost += tokens as f64 * x,
            None => unpriced += tokens,
        }
    }
    (cost, unpriced)
}

/// The ledger as periods (`buildLocalUsageView`).
#[derive(Debug, Clone, Default)]
pub struct LocalUsageView {
    pub today: Period,
    pub month: Period,
    pub all_time: Period,
    /// A `tokscale graph`-shaped contribution list.
    pub graph: Value,
    /// `codex:<threadId>` (`codexLocalSessionKeys`).
    pub session_keys: Vec<String>,
}

/// `buildLocalUsageView`: requests not backed by a native rollout, as
/// Codex entries. `pricing(model)` gives the model's rates (lower-case id).
pub fn build_local_usage_view(
    rows: &[LedgerRow],
    now: DateTime<Local>,
    all_time_since: &str,
    native_all_time: &Period,
    pricing: &dyn Fn(&str) -> Option<Rates>,
) -> LocalUsageView {
    static UUID: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}").expect("regex")
    });
    let today_start = Local
        .with_ymd_and_hms(now.year(), now.month(), now.day(), 0, 0, 0)
        .earliest()
        .map(|d| d.timestamp_millis())
        .unwrap_or(0);
    let month_start = Local
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .earliest()
        .map(|d| d.timestamp_millis())
        .unwrap_or(0);
    let since = chrono::NaiveDate::parse_from_str(all_time_since, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|d| d.and_utc().timestamp_millis())
        .unwrap_or(0);
    let native_ids: BTreeSet<String> = native_all_time
        .sessions
        .values()
        .filter(|s| s.client == "codex")
        .flat_map(|s| UUID.find_iter(&s.session_id).map(|m| m.as_str().to_string()).collect::<Vec<_>>())
        .collect();
    let mut entries: Vec<(i64, Value)> = Vec::new();
    let mut meta: BTreeMap<String, &LedgerRow> = BTreeMap::new();
    let mut days: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for row in rows {
        if native_ids.contains(&row.thread_id) || row.native_backed {
            continue;
        }
        let Some(at) = tm_core::archive::iso_to_ms(&row.observed_at) else { continue };
        if at > now.timestamp_millis() {
            continue;
        }
        let rates = if row.model == "unknown" { None } else { pricing(&row.model.to_lowercase()) };
        let (cost, unpriced) = estimated_cost(&row.usage, rates.as_ref());
        let u = &row.usage;
        let mut entry = json!({
            "client": "codex", "provider": "openai", "sessionId": row.thread_id, "model": row.model,
            "input": u.input, "cacheRead": u.cache_read, "cacheWrite": u.cache_write,
            "output": u.output - u.reasoning, "reasoning": u.reasoning,
            "cost": cost, "messageCount": 1, "sessionTitle": row.title,
        });
        if unpriced > 0 {
            entry["unpricedTokens"] = json!(unpriced);
        }
        entries.push((at, entry));
        meta.insert(row.thread_id.clone(), row);
        let date = DateTime::from_timestamp_millis(at)
            .map(|d| d.with_timezone(&Local).format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        let day = days.entry(date).or_default();
        let model = match day.iter().position(|m| m["modelId"] == row.model) {
            Some(i) => &mut day[i],
            None => {
                day.push(json!({ "client": "codex", "modelId": row.model,
                    "tokens": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "reasoning": 0 }, "cost": 0.0, "messages": 0 }));
                day.last_mut().expect("pushed")
            }
        };
        for (k, v) in [
            ("input", u.input),
            ("output", u.output - u.reasoning),
            ("cacheRead", u.cache_read),
            ("cacheWrite", u.cache_write),
            ("reasoning", u.reasoning),
        ] {
            model["tokens"][k] = json!(model["tokens"][k].as_u64().unwrap_or(0) + v);
        }
        model["cost"] = json!(model["cost"].as_f64().unwrap_or(0.0) + cost);
        if unpriced > 0 {
            model["unpricedTokens"] =
                json!(model.get("unpricedTokens").and_then(Value::as_u64).unwrap_or(0) + unpriced);
        }
        model["messages"] = json!(model["messages"].as_u64().unwrap_or(0) + 1);
    }
    let period = |start: i64| {
        let list: Vec<Value> = entries.iter().filter(|(at, _)| *at >= start).map(|(_, e)| e.clone()).collect();
        let mut p = period_from_report(&json!({ "entries": list }));
        for s in p.sessions.values_mut() {
            if let Some(row) = meta.get(&s.session_id) {
                if s.title.is_empty() {
                    s.title.clone_from(&row.title);
                }
                let first = entries.iter().filter(|(_, e)| e["sessionId"] == s.session_id.as_str()).map(|(at, _)| *at);
                s.first_active_ms = first.clone().min();
                s.last_active_ms = first.max();
            }
        }
        p
    };
    LocalUsageView {
        today: period(today_start),
        month: period(month_start),
        all_time: period(since),
        graph: json!({ "contributions": days.into_iter().map(|(date, clients)| json!({ "date": date, "clients": clients })).collect::<Vec<_>>() }),
        session_keys: meta.keys().map(|id| format!("codex:{id}")).collect(),
    }
}

/// `resolveLocalUsagePricing` cache: model → rates, at most four lookups per
/// tick, retried after 30 s (5 min once priced).
#[derive(Default)]
pub struct PricingCache {
    entries: Mutex<BTreeMap<String, (Option<Rates>, i64)>>,
}

impl PricingCache {
    pub fn resolve(
        &self,
        models: &[String],
        revision: &str,
        now_ms: i64,
        lookup: &dyn Fn(&str) -> Result<Option<Rates>, String>,
    ) -> BTreeMap<String, Option<Rates>> {
        let mut out = BTreeMap::new();
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut lookups = 0;
        let unique: BTreeSet<String> = models.iter().map(|m| m.to_lowercase()).collect();
        for model in unique {
            if model == "unknown" {
                out.insert(model, None);
                continue;
            }
            let key = format!("{revision}:{model}");
            let cached = entries.get(&key).cloned();
            match cached {
                Some((rates, until)) if until > now_ms => {
                    out.insert(model, rates);
                }
                stale => {
                    if lookups < MAX_PRICING_LOOKUPS_PER_TICK {
                        lookups += 1;
                        let (rates, retry) = match lookup(&model) {
                            Ok(Some(r)) => (Some(r), 300_000),
                            Ok(None) => (None, 30_000),
                            Err(_) => (stale.and_then(|s| s.0), 30_000),
                        };
                        entries.insert(key, (rates, now_ms + retry));
                        out.insert(model, rates);
                    } else {
                        out.insert(model, stale.and_then(|s| s.0));
                    }
                }
            }
        }
        while entries.len() > 256 {
            let first = entries.keys().next().cloned().expect("non-empty");
            entries.remove(&first);
        }
        out
    }
}

/// Merges the ledger into Codex's periods on every tick
/// (`collector.js:1700–1733`); the native ranges cannot include it, so they
/// are dropped when it holds usage (`composeNativeRanges`). Register it
/// before the session archive (whose `codexLocalSessionKeys` it fills via
/// [`CodexDotsHook::session_keys`]).
type Wake = Box<dyn Fn() + Send + Sync>;

pub struct CodexDotsHook {
    store: std::sync::Arc<LedgerStore>,
    tokscale: std::sync::Arc<crate::Tokscale>,
    options: crate::CollectOptions,
    pricing: PricingCache,
    keys: Mutex<Vec<String>>,
    /// The live observer (`codexDotsEnabled`, Codex tracked).
    source: Mutex<Option<observer::LocalUsageSource>>,
    /// `onChange`: the observer recorded usage → a Codex Today tick.
    wake: std::sync::Arc<Mutex<Option<Wake>>>,
    /// `codexDotsVisible` (default on): off keeps the ledger out of the
    /// periods (`collector.js` skips `readLocalUsageView`).
    visible: bool,
}

impl CodexDotsHook {
    /// `observe` is `codexDotsEnabled`: the observer runs only when it is on
    /// and Codex is tracked; the ledger is read either way.
    pub fn in_data_dir(
        dir: &Path,
        tokscale: std::sync::Arc<crate::Tokscale>,
        options: crate::CollectOptions,
        observe: bool,
    ) -> Self {
        let store = std::sync::Arc::new(LedgerStore::in_data_dir(dir));
        let wake: std::sync::Arc<Mutex<Option<Wake>>> = std::sync::Arc::default();
        let source = (observe && options.clients.iter().any(|c| c == "codex")).then(|| {
            let wake = wake.clone();
            let on_change = std::sync::Arc::new(move || {
                if let Some(f) = wake.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    f();
                }
            });
            observer::LocalUsageSource::start(store.clone(), observer::ObserverOptions::production(on_change))
        });
        Self {
            store,
            tokscale,
            options,
            pricing: PricingCache::default(),
            keys: Mutex::new(Vec::new()),
            source: Mutex::new(source),
            wake,
            visible: true,
        }
    }

    /// `codexDotsVisible`: whether the ledger's usage joins Codex's periods.
    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// What the observer's `onChange` runs (the collector's client tick).
    pub fn set_wake(&self, wake: Box<dyn Fn() + Send + Sync>) {
        *self.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake);
    }

    /// `getDiagnostics()` of the observer, when it runs.
    pub fn diagnostics(&self) -> Option<observer::Diagnostics> {
        self.source.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|s| s.diagnostics())
    }

    /// The ledger's session keys of the last tick.
    pub fn session_keys(&self) -> Vec<String> {
        self.keys.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn view(&self, summary: &UsageSummary, now: DateTime<Local>) -> Option<LocalUsageView> {
        if !self.visible || !self.options.clients.iter().any(|c| c == "codex") {
            return None;
        }
        let rows = self.store.rows().ok()?;
        if rows.is_empty() {
            return None;
        }
        let models: Vec<String> = rows.iter().map(|r| r.model.clone()).collect();
        let revision = crate::pricing::pricing_revision(&self.tokscale);
        let cancel = crate::subprocess::CancelToken::new();
        let prices = self.pricing.resolve(&models, &revision, now.timestamp_millis(), &|model| {
            crate::pricing::lookup_model_pricing(&self.tokscale, model, &cancel)
                .map(|p| {
                    p.map(|p| Rates {
                        input: p.input_cost_per_token,
                        cache_read: p.cache_read_input_token_cost,
                        cache_write: p.cache_creation_input_token_cost,
                        output: p.output_cost_per_token,
                    })
                })
                .map_err(|e| e.to_string())
        });
        Some(build_local_usage_view(&rows, now, &self.options.all_time_since, &summary.all_time, &|m| {
            prices.get(m).copied().flatten()
        }))
    }
}

impl CollectorHook for CodexDotsHook {
    fn after_scan(&self, tick: &TickInfo, summary: &mut UsageSummary) {
        let Some(view) = self.view(summary, tick.collected_at) else {
            self.keys.lock().unwrap_or_else(|e| e.into_inner()).clear();
            return;
        };
        if !view.session_keys.is_empty() {
            summary.today.add_period(&view.today);
            summary.month.add_period(&view.month);
            summary.all_time.add_period(&view.all_time);
            if period_has_usage(Some(&view.all_time)) {
                summary.ranges.clear();
                summary.range_windows.clear();
            }
        }
        *self.keys.lock().unwrap_or_else(|e| e.into_inner()) = view.session_keys;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: u64, cached: u64, output: u64) -> Value {
        json!({ "inputTokens": input, "cachedInputTokens": cached, "outputTokens": output,
            "reasoningOutputTokens": 0, "totalTokens": input + output })
    }

    #[test]
    fn counters_validate_like_upstream() {
        let c = usage_counters(&usage(100, 40, 10)).unwrap();
        assert_eq!((c.input, c.cache_read, c.total), (60, 40, 110));
        assert!(
            usage_counters(&json!({ "inputTokens": 1, "cachedInputTokens": 2, "outputTokens": 0,
            "reasoningOutputTokens": 0, "totalTokens": 1 }))
            .is_none()
        );
    }

    #[test]
    fn ledger_records_deltas_and_builds_periods() {
        let dir = std::env::temp_dir().join(format!("tm-dots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = LedgerStore::with_paths(dir.join(FILE_NAME), None);
        let thread = json!({ "id": "t1", "model": "gpt-5", "name": "Fix", "status": { "type": "active" } });
        let now = Local::now().timestamp_millis();
        let obs = |total: Value, last: Value, baseline: bool, turn: &'static str| Observation {
            account_key: "sha256:x",
            thread: &thread,
            environment_id: "env",
            cwd: "/tmp/p",
            turn_id: turn,
            token_usage: Box::leak(Box::new(json!({ "total": total, "last": last }))),
            baseline_only: baseline,
            now_ms: now,
        };
        assert!(!store.observe(&obs(usage(100, 0, 10), usage(100, 0, 10), true, "a")).unwrap(), "baseline");
        assert!(store.observe(&obs(usage(150, 20, 20), usage(60, 20, 10), false, "b")).unwrap());
        assert!(!store.observe(&obs(usage(150, 20, 20), usage(60, 20, 10), false, "b")).unwrap(), "no growth");
        let rows = store.rows().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].usage.total, 60, "delta after the checkpoint");
        let view = build_local_usage_view(&rows, Local::now(), "2024-01-01", &Period::default(), &|_| {
            Some(Rates { input: Some(1e-6), cache_read: Some(1e-7), cache_write: None, output: Some(1e-5) })
        });
        assert_eq!(view.session_keys, vec!["codex:t1"]);
        assert_eq!(view.today.clients["codex"].tokens, 60);
        assert!(view.all_time.sessions["codex:t1"].title == "Fix");
        assert!(store.claim_observer("me", now).unwrap());
        assert!(store.update_thread("sha256:x", "t1", &json!({ "nativeBacked": true })).unwrap());
        let rows = store.rows().unwrap();
        let view = build_local_usage_view(&rows, Local::now(), "2024-01-01", &Period::default(), &|_| None);
        assert!(view.session_keys.is_empty(), "native-backed threads are left to the rollout");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn executors_and_thread_environment() {
        let ps = "/Applications/Codex.app/codex -c model=\"gpt\" exec-server --environment-id env_1 --x\nother codex exec-server";
        let ids = executor_ids_from_processes(ps);
        assert_eq!(ids, BTreeSet::from(["env_1".to_string()]));
        let thread = json!({ "id": "t", "model": "m", "originator": "codex_work_desktop", "threadSource": "user",
            "environments": [{ "environmentId": "env_1", "cwd": "/Users/x/p" }] });
        assert_eq!(local_thread_environment(&thread, &ids), Some(("env_1".into(), "/Users/x/p".into())));
        let mut cloud = thread.clone();
        cloud["path"] = json!("/rollout.jsonl");
        assert!(local_thread_environment(&cloud, &ids).is_none());
    }
}
