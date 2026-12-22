//! DeepSeek limits (upstream `src/shared/providers/deepseek/{account,limits,balanceHistory}.js`).
//!
//! The API key (`deepseekApiKey`, or `DEEPSEEK_API_KEY` / `DEEPSEEK_KEY`)
//! reads the account balance; the topped-up balance drives a derived spend
//! history. An optional console session token adds this month's Search/Fetch
//! tool spend.
//!
//! The spend history lives in this app's own `rs-deepseek-balance-v2.json`
//! in the shared data dir. Upstream's `deepseek-balance-v2.json` (and its
//! legacy `deepseek-balance.json`) seed it read-only on first use and are
//! never written.

use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::Mutex;
use std::sync::{Arc, OnceLock};

use chrono::{Datelike, Local, NaiveDate, TimeZone};
use serde_json::{Map, Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms, number_or_null};

use super::group_a_util::{clean_secret, env_get, js_number, merge, raw_setting, shared_data_dir};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::JsonOptions;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const DEEPSEEK_BALANCE_URL: &str = "https://api.deepseek.com/user/balance";
/// Private console endpoint: a signed-in session token, current month only.
pub const DEEPSEEK_CONSOLE_COST_URL: &str = "https://platform.deepseek.com/api/v0/usage/by_api_key/cost";
const STORE_FILE: &str = "rs-deepseek-balance-v2.json";
const UPSTREAM_STORE_FILES: [&str; 2] = ["deepseek-balance-v2.json", "deepseek-balance.json"];

/// Reads and writes the spend store (tests swap in memory).
pub trait JsonIo: Send + Sync {
    fn read(&self, path: &Path) -> Option<Value>;
    fn write(&self, path: &Path, value: &Value);
}

/// The real file system: atomic writes, read failures read as absent.
pub struct FsIo;

impl JsonIo for FsIo {
    fn read(&self, path: &Path) -> Option<Value> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    fn write(&self, path: &Path, value: &Value) {
        let Some(dir) = path.parent() else { return };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let text = format!("{}\n", serde_json::to_string_pretty(value).unwrap_or_default());
        if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// The DeepSeek provider.
pub struct DeepSeekLimits {
    io: Arc<dyn JsonIo>,
}

impl Default for DeepSeekLimits {
    fn default() -> Self {
        Self::new()
    }
}

impl DeepSeekLimits {
    pub fn new() -> Self {
        DeepSeekLimits { io: Arc::new(FsIo) }
    }

    pub fn with_io(io: Arc<dyn JsonIo>) -> Self {
        DeepSeekLimits { io }
    }
}

fn resolve_token(env: &Env) -> String {
    deepseek_token(env, "")
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "deepseek",
            vec![
                AccountSource {
                    id: "api",
                    kind: SourceKind::ApiKey,
                    relation: SourceRelation::Complement,
                    products: &["deepseek"],
                },
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Complement,
                    products: &["deepseek"],
                },
            ],
        );
        decl.fields = vec![
            AccountField::credential("deepseekApiKey").resolve(resolve_token),
            AccountField::credential("deepseekWebToken"),
        ];
        decl.form_fields = vec![
            FormField { key: "deepseekApiKey", required: true, secret: true },
            FormField { key: "deepseekWebToken", required: false, secret: true },
        ];
        decl.status_credential = Some("deepseekApiKey");
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for DeepSeekLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        let paths = shared_data_dir(&ctx.env)
            .map(|dir| (dir.join(STORE_FILE), UPSTREAM_STORE_FILES.iter().map(|f| dir.join(f)).collect::<Vec<_>>()));
        fetch_deepseek_limits(options, ctx, now_ms(), self.io.as_ref(), paths).map(|row| vec![row])
    }
}

/// `deepseekToken(env, explicitKey)`.
pub fn deepseek_token(env: &Env, explicit: &str) -> String {
    let explicit = clean_secret(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    ["DEEPSEEK_API_KEY", "DEEPSEEK_KEY"]
        .iter()
        .map(|n| clean_secret(env_get(env, n)))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

/// One funded balance row.
#[derive(Debug, Clone, PartialEq)]
pub struct FundedRow {
    pub currency: String,
    pub amount: f64,
    pub paid: f64,
}

/// `selectFundedRow`: the largest funded row (tie → USD), else USD, else
/// the first usable row.
pub fn select_funded_row(rows: &[Value]) -> Result<FundedRow, ProbeError> {
    let parsed: Vec<FundedRow> = rows
        .iter()
        .filter_map(|row| {
            let amount = js_number(row.get("total_balance"));
            let paid = js_number(row.get("topped_up_balance"));
            let currency = tm_core::limits::util::text(row.get("currency")).to_uppercase();
            (amount.is_finite() && paid.is_finite() && !currency.is_empty()).then_some(FundedRow {
                currency,
                amount,
                paid,
            })
        })
        .collect();
    if parsed.is_empty() {
        return Err(ProbeError::unavailable("no usable balance rows"));
    }
    let mut funded: Vec<&FundedRow> = parsed.iter().filter(|r| r.amount > 0.0).collect();
    funded.sort_by(|a, b| {
        b.amount
            .partial_cmp(&a.amount)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| (b.currency == "USD").cmp(&(a.currency == "USD")))
    });
    if let Some(first) = funded.first() {
        return Ok((*first).clone());
    }
    Ok(parsed.iter().find(|r| r.currency == "USD").unwrap_or(&parsed[0]).clone())
}

/// `normalizeDeepseekWebToken`: a bare or pasted Authorization token.
pub fn normalize_deepseek_web_token(value: &str) -> String {
    let mut raw = clean_secret(value);
    for prefix in ["authorization", "bearer"] {
        if raw.len() >= prefix.len() && raw[..prefix.len()].eq_ignore_ascii_case(prefix) {
            let rest = &raw[prefix.len()..];
            let candidate = if prefix == "authorization" {
                rest.trim_start().strip_prefix(':').map(str::trim_start)
            } else {
                (rest.starts_with(char::is_whitespace)).then(|| rest.trim_start())
            };
            if let Some(c) = candidate {
                raw = c.to_string();
            }
        }
    }
    let raw = raw.trim().to_string();
    if raw.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f || c == ';' || c.is_whitespace()) {
        String::new()
    } else {
        raw
    }
}

const CONSOLE_TOOL_NAMES: [(&str, [&str; 2]); 2] =
    [("searchSpend", ["server-tool-search", "tool-search"]), ("fetchSpend", ["server-tool-fetch", "tool-fetch"])];

/// The console's month window `(start, end, tz)` in seconds for `now`.
fn console_window(now: i64) -> Option<(i64, i64, i64)> {
    let date = Local.timestamp_millis_opt(now).single()?;
    let tz = i64::from(date.offset().local_minus_utc());
    let utc = |y: i32, m: u32, d: u32| {
        NaiveDate::from_ymd_opt(y, m, d).map(|n| n.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc().timestamp())
    };
    let start = utc(date.year(), date.month(), 1)? - tz;
    let end = utc(date.year(), date.month(), date.day())? + 86_400 - tz;
    Some((start, end, tz))
}

fn fetch_tool_spends(
    token: &str,
    account_key: &str,
    currency: &str,
    now: i64,
    ctx: &ProbeContext,
) -> Option<Map<String, Value>> {
    if token.is_empty() {
        return None;
    }
    let (start, end, tz) = console_window(now)?;
    let cache_key = hash_key(&["deepseek-console", account_key, token, currency]);
    if let Some(cached) = ctx.runtime_state.get(&cache_key)
        && cached["start"].as_i64() == Some(start)
        && cached["expiresAt"].as_i64().is_some_and(|e| e > now)
    {
        return cached["toolSpends"].as_object().cloned();
    }
    let url = format!("{DEEPSEEK_CONSOLE_COST_URL}?start={start}&end={end}&tz={tz}");
    let auth = format!("Bearer {token}");
    // Optional console failures leave the balance intact and retry next refresh.
    let body = ctx.http.get_json(&url, &[("Authorization", &auth)], &JsonOptions::default()).ok()?;
    let data = body.pointer("/data/biz_data")?;
    if body.get("code").and_then(Value::as_f64) != Some(0.0)
        || body.pointer("/data/biz_code").and_then(Value::as_f64) != Some(0.0)
        || data.get("start").and_then(Value::as_f64) != Some(start as f64)
        || data.get("end").and_then(Value::as_f64) != Some(end as f64)
    {
        return None;
    }
    let row = data
        .get("data")
        .and_then(Value::as_array)?
        .iter()
        .find(|item| tm_core::limits::util::text(item.get("currency")).to_uppercase() == currency)?;
    let lists: Vec<&Vec<Value>> =
        ["series", "function_series"].iter().filter_map(|k| row.get(*k)?.as_array()).collect();
    if lists.is_empty() {
        return None;
    }
    let list: Vec<&Value> = lists.into_iter().flatten().collect();
    let mut spends = Map::new();
    for (key, names) in CONSOLE_TOOL_NAMES {
        let mut total = 0.0;
        for item in list.iter().filter(|i| i.get("model").and_then(Value::as_str).is_some_and(|m| names.contains(&m))) {
            for bucket in item.get("buckets")?.as_array()? {
                total += number_or_null(bucket.get("cost"))?;
            }
        }
        if total > 0.0 {
            spends.insert(key.to_string(), json!(total));
        }
    }
    ctx.runtime_state.set(cache_key, json!({ "start": start, "expiresAt": now + 3_600_000, "toolSpends": spends }));
    Some(spends)
}

/// `fetchDeepSeekLimits` at `now`, with the spend store at `paths`
/// (`(store, legacy seeds)`).
pub fn fetch_deepseek_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    now: i64,
    io: &dyn JsonIo,
    paths: Option<(PathBuf, Vec<PathBuf>)>,
) -> Result<Value, ProbeError> {
    let updated_at = iso_from_ms(now);
    let key = deepseek_token(&ctx.env, &raw_setting(&options.settings, "deepseekApiKey"));
    if key.is_empty() {
        return Ok(
            json!({ "provider": "deepseek", "source": "api", "status": "notConfigured", "updatedAt": updated_at, "windows": [] }),
        );
    }
    // The key names the account before any request, so a failed read stays
    // on that account.
    let account_key = hash_key(&["deepseek", &key]);
    let result = (|| -> Result<Value, ProbeError> {
        let auth = format!("Bearer {key}");
        let data = ctx.http.get_json(
            DEEPSEEK_BALANCE_URL,
            &[("Authorization", &auth), ("Accept", "application/json")],
            &JsonOptions::default(),
        )?;
        let infos = data
            .get("balance_infos")
            .and_then(Value::as_array)
            .ok_or_else(|| ProbeError::parse("unexpected balance response shape"))?;
        let row = select_funded_row(infos)?;
        let (store, legacy) = paths.clone().ok_or_else(|| ProbeError::unavailable("no data directory"))?;
        let spend = record_consumption(io, &account_key, &row.currency, row.paid, now, &store, &legacy)?;
        let web_token = normalize_deepseek_web_token(&raw_setting(&options.settings, "deepseekWebToken"));
        let tool_spends = fetch_tool_spends(&web_token, &account_key, &row.currency, now, ctx);
        let mut balance = json!({
            "amount": row.amount, "currency": row.currency, "todaySpend": spend.today, "weekSpend": spend.week,
            "monthSpend": spend.month, "allTimeSpend": spend.all_time, "trackingSince": spend.tracking_since,
            "monthSinceTracking": spend.month_since_tracking
        });
        if let Some(tools) = tool_spends {
            merge(&mut balance, Value::Object(tools));
        }
        Ok(json!({
            "provider": "deepseek", "accountKey": account_key, "accountLabel": "Pay-as-you-go", "source": "api",
            "status": "ok", "updatedAt": updated_at,
            // No rate-limit windows: the balance ships as a credits window.
            "windows": [{ "kind": "billing", "metric": "credits", "label": "Balance", "remaining": row.amount, "currency": row.currency }],
            "balance": balance
        }))
    })();
    match result {
        Ok(row) => Ok(row),
        Err(error) if error.is_abort() => Err(error),
        Err(error) => Ok(json!({
            "provider": "deepseek", "source": "api", "accountKey": account_key,
            "status": error.provider_status().as_str(), "updatedAt": updated_at, "windows": []
        })),
    }
}

// ---------------------------------------------------------------------------
// balanceHistory.js
// ---------------------------------------------------------------------------

const RETENTION_MS: i64 = 40 * 24 * 60 * 60 * 1000;
const STORE_VERSION: i64 = 2;

/// The derived spend (`computeCompactConsumption`).
#[derive(Debug, Clone, PartialEq)]
pub struct Spend {
    pub today: f64,
    pub week: f64,
    pub month: f64,
    pub all_time: f64,
    pub tracking_since: String,
    pub month_since_tracking: bool,
}

/// `round2`.
pub fn round2(value: f64) -> f64 {
    ((value + f64::EPSILON) * 100.0).round() / 100.0
}

fn valid_date_ms(value: f64) -> Option<f64> {
    (value.is_finite() && value.abs() <= 8.64e15).then_some(value)
}

fn local_date(ms: i64) -> Option<NaiveDate> {
    Local.timestamp_millis_opt(ms).single().map(|d| d.date_naive())
}

fn local_midnight(date: NaiveDate) -> Option<i64> {
    Local.from_local_datetime(&date.and_hms_opt(0, 0, 0)?).earliest().map(|d| d.timestamp_millis())
}

fn start_of_local_day(ms: i64) -> Option<i64> {
    local_midnight(local_date(ms)?)
}

fn start_of_local_month(ms: i64) -> Option<i64> {
    local_midnight(local_date(ms)?.with_day(1)?)
}

fn local_day_key(ms: i64) -> String {
    local_date(ms).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

fn local_day_start_from_key(key: &str) -> Option<i64> {
    let b = key.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let date = NaiveDate::parse_from_str(key, "%Y-%m-%d").ok()?;
    let ms = local_midnight(date)?;
    (local_day_key(ms) == key).then_some(ms)
}

fn add_daily_spend(daily: &mut BTreeMap<String, f64>, ts: i64, amount: f64) {
    if amount > 0.0 {
        let key = local_day_key(ts);
        let current = daily.get(&key).copied().unwrap_or(0.0);
        daily.insert(key, round2(current + amount));
    }
}

/// A compact (v2) store entry.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    currency: String,
    tracking_since: f64,
    last_paid: Option<f64>,
    all_time_spend: f64,
    daily_spend: BTreeMap<String, f64>,
}

/// A JSON number in JS spelling (integers without a fraction).
fn num(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 9.0e15 { json!(v as i64) } else { json!(v) }
}

impl Entry {
    fn fresh(currency: &str, now: f64) -> Self {
        Entry {
            currency: currency.into(),
            tracking_since: now,
            last_paid: None,
            all_time_spend: 0.0,
            daily_spend: BTreeMap::new(),
        }
    }

    fn to_value(&self) -> Value {
        let daily: Map<String, Value> = self.daily_spend.iter().map(|(k, v)| (k.clone(), num(*v))).collect();
        json!({
            "version": STORE_VERSION, "currency": self.currency, "trackingSince": num(self.tracking_since),
            "lastPaid": self.last_paid.map(num), "allTimeSpend": num(self.all_time_spend), "dailySpend": daily
        })
    }
}

/// Numbers canonicalized like [`num`], so stored and rebuilt entries compare.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Number(n) => n.as_f64().map(num).unwrap_or(Value::Null),
        Value::Array(a) => Value::Array(a.iter().map(canonical).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), canonical(v))).collect()),
        other => other.clone(),
    }
}

fn compact_legacy_entry(entry: &Value, currency: &str, now: f64) -> Entry {
    let mut snapshots: Vec<(f64, f64)> = entry
        .get("snapshots")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|s| {
                    let ts = valid_date_ms(js_number(s.get("ts")))?;
                    let paid = js_number(s.get("paid"));
                    paid.is_finite().then_some((ts, paid))
                })
                .collect()
        })
        .unwrap_or_default();
    snapshots.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut daily = BTreeMap::new();
    for pair in snapshots.windows(2) {
        add_daily_spend(&mut daily, pair[1].0 as i64, (pair[0].1 - pair[1].1).max(0.0));
    }
    let all_time = round2(daily.values().sum());
    Entry {
        currency: currency.into(),
        tracking_since: snapshots.first().map_or(now, |s| s.0),
        last_paid: snapshots.last().map(|s| s.1),
        all_time_spend: all_time,
        daily_spend: daily,
    }
}

fn normalized_compact_entry(entry: Option<&Value>, currency: &str, now: f64) -> (Entry, bool) {
    let raw = entry.cloned().unwrap_or(Value::Null);
    let same_currency = raw.get("currency").and_then(Value::as_str) == Some(currency);
    if raw.get("version").and_then(Value::as_f64) != Some(STORE_VERSION as f64) || !same_currency {
        if same_currency && raw.get("snapshots").is_some_and(Value::is_array) {
            return (compact_legacy_entry(&raw, currency, now), true);
        }
        return (Entry::fresh(currency, now), true);
    }
    let tracking_since = valid_date_ms(js_number(raw.get("trackingSince")));
    let last_paid = match raw.get("lastPaid") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        other => Some(js_number(other)).filter(|v| v.is_finite()),
    };
    let mut daily = BTreeMap::new();
    if let Some(map) = raw.get("dailySpend").and_then(Value::as_object) {
        for (key, value) in map {
            let amount = js_number(Some(value));
            if local_day_start_from_key(key).is_some() && amount.is_finite() && amount > 0.0 {
                daily.insert(key.clone(), round2(amount));
            }
        }
    }
    let stored = js_number(raw.get("allTimeSpend"));
    let all_time = if stored.is_finite() && stored >= 0.0 { round2(stored) } else { round2(daily.values().sum()) };
    let normalized = Entry {
        currency: currency.into(),
        tracking_since: tracking_since.unwrap_or(now),
        last_paid,
        all_time_spend: all_time,
        daily_spend: daily,
    };
    let changed = normalized.to_value() != canonical(&raw);
    (normalized, changed)
}

fn prune_daily_spend(daily: &BTreeMap<String, f64>, now: i64) -> BTreeMap<String, f64> {
    let Some(cutoff) = start_of_local_day(now - RETENTION_MS) else { return daily.clone() };
    daily
        .iter()
        .filter(|(k, _)| local_day_start_from_key(k).is_some_and(|start| start >= cutoff))
        .map(|(k, v)| (k.clone(), *v))
        .collect()
}

fn compute_compact_consumption(entry: &Entry, now: i64) -> Spend {
    let today = local_day_key(now);
    let week_start = local_date(now).and_then(|d| d.checked_sub_days(chrono::Days::new(6)));
    let week_start = week_start.map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default();
    let month = today.get(..7).unwrap_or("").to_string();
    let (mut week, mut month_spend) = (0.0, 0.0);
    for (key, amount) in &entry.daily_spend {
        if key.as_str() >= week_start.as_str() && key.as_str() <= today.as_str() {
            week += amount;
        }
        if key.starts_with(&month) {
            month_spend += amount;
        }
    }
    Spend {
        today: round2(entry.daily_spend.get(&today).copied().unwrap_or(0.0)),
        week: round2(week),
        month: round2(month_spend),
        all_time: round2(entry.all_time_spend),
        tracking_since: iso_from_ms(entry.tracking_since as i64),
        month_since_tracking: start_of_local_month(now).is_some_and(|m| entry.tracking_since > m as f64),
    }
}

/// `recordConsumption`: fold one balance observation into the store at
/// `store_path` (seeded from the first readable `legacy` path) and return
/// the derived spend.
pub fn record_consumption(
    io: &dyn JsonIo,
    account_key: &str,
    currency: &str,
    paid: f64,
    now: i64,
    store_path: &Path,
    legacy: &[PathBuf],
) -> Result<Spend, ProbeError> {
    if account_key.is_empty() || currency.is_empty() || !paid.is_finite() || valid_date_ms(now as f64).is_none() {
        return Err(ProbeError::unavailable("invalid DeepSeek balance observation"));
    }
    let nowf = now as f64;
    let mut migrated = false;
    let mut store: Map<String, Value> = match io.read(store_path) {
        Some(Value::Object(m)) => m,
        _ => legacy
            .iter()
            .filter(|p| p.as_path() != store_path)
            .find_map(|p| match io.read(p) {
                Some(Value::Object(m)) => Some(m),
                _ => None,
            })
            .inspect(|_| migrated = true)
            .unwrap_or_default(),
    };
    // compactLegacyEntries
    let mut changed = migrated;
    let keys: Vec<String> = store.keys().cloned().collect();
    for key in keys {
        let entry = &store[&key];
        let cur = tm_core::limits::util::text(entry.get("currency"));
        if cur.is_empty() || !entry.get("snapshots").is_some_and(Value::is_array) {
            continue;
        }
        let mut compact = compact_legacy_entry(entry, &cur, nowf);
        compact.daily_spend = prune_daily_spend(&compact.daily_spend, now);
        store.insert(key, compact.to_value());
        changed = true;
    }
    let (mut entry, normalized_changed) = normalized_compact_entry(store.get(account_key), currency, nowf);
    changed |= normalized_changed;
    match entry.last_paid {
        None => {
            entry.last_paid = Some(paid);
            changed = true;
        }
        Some(last) if last != paid => {
            let drop = (last - paid).max(0.0);
            add_daily_spend(&mut entry.daily_spend, now, drop);
            entry.all_time_spend = round2(entry.all_time_spend + drop);
            entry.last_paid = Some(paid);
            changed = true;
        }
        Some(_) => {}
    }
    let pruned = prune_daily_spend(&entry.daily_spend, now);
    if pruned != entry.daily_spend {
        changed = true;
    }
    entry.daily_spend = pruned;
    if changed {
        store.insert(account_key.to_string(), entry.to_value());
        io.write(store_path, &Value::Object(store));
    }
    Ok(compute_compact_consumption(&entry, now))
}

/// An in-memory [`JsonIo`] (tests).
#[cfg(test)]
#[derive(Default)]
pub struct MemIo {
    pub files: Mutex<HashMap<PathBuf, Value>>,
    pub writes: Mutex<Vec<PathBuf>>,
}

#[cfg(test)]
impl JsonIo for MemIo {
    fn read(&self, path: &Path) -> Option<Value> {
        self.files.lock().ok()?.get(path).cloned()
    }

    fn write(&self, path: &Path, value: &Value) {
        if let (Ok(mut files), Ok(mut writes)) = (self.files.lock(), self.writes.lock()) {
            files.insert(path.to_path_buf(), value.clone());
            writes.push(path.to_path_buf());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use tm_core::limits::{LimitStatus, normalize_limit_provider};

    fn local(y: i32, m: u32, d: u32, h: u32) -> i64 {
        Local.with_ymd_and_hms(y, m, d, h, 0, 0).earliest().unwrap().timestamp_millis()
    }
    fn x() -> PathBuf {
        PathBuf::from("/x")
    }
    fn seeded(value: Value) -> MemIo {
        let io = MemIo::default();
        io.files.lock().unwrap().insert(x(), value);
        io
    }
    fn peek(io: &MemIo, key: &str) -> Value {
        io.files.lock().unwrap()[&x()][key].clone()
    }

    #[test]
    fn records_compact_daily_spend() {
        let io = MemIo::default();
        let (t0, t1) = (local(2026, 6, 7, 8), local(2026, 6, 7, 9));
        record_consumption(&io, "sha256:abc", "CNY", 10.0, t0, &x(), &[]).unwrap();
        let r = record_consumption(&io, "sha256:abc", "CNY", 7.0, t1, &x(), &[]).unwrap();
        assert_eq!((r.today, r.week), (3.0, 3.0));
        assert_eq!(
            peek(&io, "sha256:abc"),
            json!({ "version": 2, "currency": "CNY", "trackingSince": t0, "lastPaid": 7, "allTimeSpend": 3, "dailySpend": { "2026-06-07": 3 } })
        );
        // Currency change resets the series.
        let r = record_consumption(&io, "sha256:abc", "USD", 4.0, t1, &x(), &[]).unwrap();
        assert_eq!(peek(&io, "sha256:abc")["allTimeSpend"], 0);
        assert_eq!(r.today, 0.0);
    }

    #[test]
    fn prunes_old_days_and_keeps_all_time() {
        let old = local(2026, 4, 1, 8);
        let now = local(2026, 6, 7, 9);
        let io = seeded(
            json!({ "k": { "version": 2, "currency": "CNY", "trackingSince": old, "lastPaid": 9, "allTimeSpend": 12, "dailySpend": { "2026-04-02": 12 } } }),
        );
        let r = record_consumption(&io, "k", "CNY", 8.0, now, &x(), &[]).unwrap();
        assert_eq!(peek(&io, "k")["dailySpend"], json!({ "2026-06-07": 1 }));
        assert_eq!(peek(&io, "k")["allTimeSpend"], 13);
        assert_eq!((r.today, r.week, r.month, r.all_time), (1.0, 1.0, 1.0, 13.0));
        assert_eq!(r.tracking_since, iso_from_ms(old));
        assert!(!r.month_since_tracking);
    }

    #[test]
    fn migrates_legacy_snapshots_and_files() {
        let (t0, t1, t2) = (local(2026, 6, 7, 8), local(2026, 6, 7, 9), local(2026, 6, 7, 10));
        let io = seeded(
            json!({ "k": { "currency": "CNY", "snapshots": [{ "ts": t0, "paid": 10 }, { "ts": t1, "paid": 10 }, { "ts": t2, "paid": 7 }] } }),
        );
        let r = record_consumption(&io, "k", "CNY", 7.0, t2 + 1000, &x(), &[]).unwrap();
        assert_eq!(
            peek(&io, "k"),
            json!({ "version": 2, "currency": "CNY", "trackingSince": t0, "lastPaid": 7, "allTimeSpend": 3, "dailySpend": { "2026-06-07": 3 } })
        );
        assert_eq!((r.today, r.all_time), (3.0, 3.0));
        assert_eq!(io.writes.lock().unwrap().len(), 1);

        let (old0, old1) = (local(2026, 4, 1, 8), local(2026, 4, 2, 8));
        let io = MemIo::default();
        let legacy = PathBuf::from("/legacy.json");
        io.files.lock().unwrap().insert(
            legacy.clone(),
            json!({
                "k": { "currency": "CNY", "snapshots": [{ "ts": t0, "paid": 10 }, { "ts": t1, "paid": 7 }] },
                "retired": { "currency": "CNY", "snapshots": [{ "ts": old0, "paid": 9 }, { "ts": old1, "paid": 5 }] }
            }),
        );
        let v2 = PathBuf::from("/v2.json");
        let r = record_consumption(&io, "k", "CNY", 7.0, t1 + 1000, &v2, std::slice::from_ref(&legacy)).unwrap();
        assert_eq!(*io.writes.lock().unwrap(), vec![v2.clone()]);
        let files = io.files.lock().unwrap();
        assert_eq!(files[&legacy]["k"]["snapshots"].as_array().unwrap().len(), 2);
        assert_eq!(files[&v2]["k"]["allTimeSpend"], 3);
        assert_eq!(
            files[&v2]["retired"],
            json!({ "version": 2, "currency": "CNY", "trackingSince": old0, "lastPaid": 5, "allTimeSpend": 4, "dailySpend": {} })
        );
        assert_eq!(r.all_time, 3.0);
    }

    #[test]
    fn top_up_idempotence_and_repair() {
        let io = MemIo::default();
        let t0 = local(2026, 6, 7, 8);
        record_consumption(&io, "k", "CNY", 10.0, t0, &x(), &[]).unwrap();
        record_consumption(&io, "k", "CNY", 60.0, t0 + 1000, &x(), &[]).unwrap();
        let r = record_consumption(&io, "k", "CNY", 57.0, t0 + 2000, &x(), &[]).unwrap();
        assert_eq!((r.today, r.all_time), (3.0, 3.0));

        let io = MemIo::default();
        for i in 0..3 {
            record_consumption(&io, "k", "CNY", 4.61, t0 + i * 300_000, &x(), &[]).unwrap();
        }
        assert_eq!(io.writes.lock().unwrap().len(), 1);

        let now = local(2026, 6, 7, 9);
        let io = seeded(
            json!({ "k": { "version": 2, "currency": "CNY", "trackingSince": 9007199254740991_i64, "lastPaid": 4.61, "allTimeSpend": 0, "dailySpend": {} } }),
        );
        let r = record_consumption(&io, "k", "CNY", 4.61, now, &x(), &[]).unwrap();
        assert_eq!(r.tracking_since, iso_from_ms(now));
        assert_eq!(io.writes.lock().unwrap().len(), 1);
    }

    #[test]
    fn week_spans_month_boundary() {
        let now = local(2026, 7, 2, 9);
        let io = seeded(
            json!({ "k": { "version": 2, "currency": "CNY", "trackingSince": local(2026, 6, 25, 9), "lastPaid": 20, "allTimeSpend": 15,
            "dailySpend": { "2026-06-25": 1, "2026-06-26": 2, "2026-06-30": 3, "2026-07-01": 4, "2026-07-02": 5 } } }),
        );
        let r = record_consumption(&io, "k", "CNY", 20.0, now, &x(), &[]).unwrap();
        assert_eq!((r.today, r.week, r.month), (5.0, 14.0, 9.0));
    }

    #[test]
    fn token_and_funded_row() {
        let env = |k: &str, v: &str| -> Env { [(k.to_string(), v.to_string())].into() };
        assert_eq!(deepseek_token(&env("DEEPSEEK_API_KEY", "  \"sk-abc\"  "), ""), "sk-abc");
        assert_eq!(deepseek_token(&env("DEEPSEEK_KEY", "sk-def"), ""), "sk-def");
        assert_eq!(deepseek_token(&Env::new(), ""), "");
        let sel = select_funded_row(&[
            json!({ "currency": "CNY", "total_balance": "4.61", "topped_up_balance": "4.61" }),
            json!({ "currency": "USD", "total_balance": "0.00", "topped_up_balance": "0.00" }),
        ])
        .unwrap();
        assert_eq!(sel, FundedRow { currency: "CNY".into(), amount: 4.61, paid: 4.61 });
        let sel = select_funded_row(&[
            json!({ "currency": "CNY", "total_balance": "0", "topped_up_balance": "0" }),
            json!({ "currency": "USD", "total_balance": "0", "topped_up_balance": "0" }),
        ])
        .unwrap();
        assert_eq!((sel.currency.as_str(), sel.amount), ("USD", 0.0));
        assert_eq!(normalize_deepseek_web_token("Authorization: Bearer console-token"), "console-token");
        assert_eq!(normalize_deepseek_web_token("a b"), "");
    }

    fn balance(amount: &str) -> Value {
        json!({ "is_available": true, "balance_infos": [{ "currency": "CNY", "total_balance": amount, "topped_up_balance": amount }] })
    }
    fn options(key: &str, web: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings.insert("deepseekApiKey".into(), json!(key));
        o.settings.insert("deepseekWebToken".into(), json!(web));
        o
    }
    fn paths() -> Option<(PathBuf, Vec<PathBuf>)> {
        Some((PathBuf::from("/rs.json"), vec![PathBuf::from("/v2.json")]))
    }

    #[test]
    fn fetch_balance_and_statuses() {
        let io = MemIo::default();
        let f = FixtureTransport::new();
        f.respond_json(DEEPSEEK_BALANCE_URL, 200, &balance("10.00"));
        f.respond_json(DEEPSEEK_BALANCE_URL, 200, &balance("7.00"));
        let ctx = ProbeContext::for_test(Env::new(), f.clone());
        let (t0, t1) = (local(2026, 6, 7, 8), local(2026, 6, 7, 9));
        fetch_deepseek_limits(&options("sk-secret-123", ""), &ctx, t0, &io, paths()).unwrap();
        let raw = fetch_deepseek_limits(&options("sk-secret-123", ""), &ctx, t1, &io, paths()).unwrap();
        assert!(!raw.to_string().contains("sk-secret-123"));
        let row = normalize_limit_provider(&raw).unwrap();
        assert_eq!(row.status, LimitStatus::Ok);
        assert!(row.account_key.starts_with("sha256:"));
        assert_eq!(raw["balance"]["todaySpend"], 3.0);
        assert_eq!(raw["balance"]["trackingSince"], iso_from_ms(t0));
        let w = &row.windows[0];
        assert_eq!(
            (w.label.as_str(), w.remaining, w.currency.as_deref(), w.used_percent),
            ("Balance", Some(7.0), Some("CNY"), None)
        );
        assert_eq!(*io.writes.lock().unwrap().last().unwrap(), PathBuf::from("/rs.json"));
        assert_eq!(f.requests.lock().unwrap()[0].headers[0], ("Authorization".into(), "Bearer sk-secret-123".into()));

        for (status, body, expected) in [
            (401, json!({}), "unauthorized"),
            (403, json!({}), "unavailable"),
            (200, json!({ "nope": true }), "unavailable"),
        ] {
            let f = FixtureTransport::new();
            f.respond_json(DEEPSEEK_BALANCE_URL, status, &body);
            let ctx = ProbeContext::for_test(Env::new(), f);
            let raw = fetch_deepseek_limits(&options("sk-x", ""), &ctx, t0, &MemIo::default(), paths()).unwrap();
            assert_eq!(raw["status"], expected);
            assert_eq!(raw["accountKey"], hash_key(&["deepseek", "sk-x"]));
        }
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let raw = fetch_deepseek_limits(&ProbeOptions::default(), &ctx, t0, &MemIo::default(), paths()).unwrap();
        assert_eq!(raw["status"], "notConfigured");
    }

    #[test]
    fn console_tool_spend_is_cached_and_optional() {
        let now = local(2026, 7, 31, 23);
        let (start, end, tz) = console_window(now).unwrap();
        let url = format!("{DEEPSEEK_CONSOLE_COST_URL}?start={start}&end={end}&tz={tz}");
        let console = |biz: i64| {
            json!({ "code": 0, "data": { "biz_code": biz, "biz_data": { "start": start, "end": end, "data": [{ "currency": "CNY", "series": [
                { "model": "tool-search", "buckets": [{ "cost": "1" }] },
                { "model": "tool-search", "buckets": [{ "cost": 2 }] },
                { "model": "tool-fetch", "buckets": [{ "cost": 0.02 }] },
                { "model": "deepseek-chat", "buckets": [{ "cost": 9 }] }
            ] }] } } })
        };
        let f = FixtureTransport::new();
        f.respond_json(DEEPSEEK_BALANCE_URL, 200, &balance("10"));
        f.respond_json(&url, 200, &console(1));
        f.respond_json(&url, 200, &console(0));
        let ctx = ProbeContext::for_test(Env::new(), f.clone());
        let io = MemIo::default();
        let o = options("sk-balance", "Authorization: Bearer console-token");
        let failed = fetch_deepseek_limits(&o, &ctx, now, &io, paths()).unwrap();
        assert_eq!(failed["balance"]["amount"], 10.0);
        assert!(failed["balance"].get("searchSpend").is_none());
        let ok = fetch_deepseek_limits(&o, &ctx, now, &io, paths()).unwrap();
        assert_eq!(ok["balance"]["searchSpend"], 3.0);
        assert_eq!(ok["balance"]["fetchSpend"], 0.02);
        fetch_deepseek_limits(&o, &ctx, now, &io, paths()).unwrap();
        let reqs = f.requests.lock().unwrap();
        assert_eq!(reqs.iter().filter(|r| r.url == url).count(), 2);
        let console_req = reqs.iter().find(|r| r.url == url).unwrap();
        assert_eq!(console_req.headers, vec![("Authorization".to_string(), "Bearer console-token".to_string())]);
        drop(reqs);
        let _ = Response::new(200, Vec::new(), Vec::new());
        assert!(declaration().validate().is_ok());
    }
}
