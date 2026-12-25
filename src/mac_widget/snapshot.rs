//! The macOS Widget snapshot (upstream `src/shared/macWidgetSnapshot.js`,
//! schema v10): a bounded, privacy-safe projection of the app's usage,
//! history and limits that the WidgetKit extension decodes
//! (`native/macos/TokenMonitorWidget/WidgetSnapshot.swift`).
//!
//! Input is the rewrite's typed model instead of upstream's `stats` object;
//! every normalization, ordering, masking and id rule is upstream's.

use std::collections::HashMap;

use chrono::{DateTime, Datelike, Local, NaiveDate, SecondsFormat, Utc};
use serde_json::{Map, Value, json};
use tm_core::history::History;
use tm_core::limits::model::{LimitProvider, LimitStatus, LimitWindow, WindowMetric};
use tm_core::usage::Period;

/// `MAC_WIDGET_SCHEMA_VERSION`
pub const SCHEMA_VERSION: u64 = 10;
/// `MAC_WIDGET_FRESHNESS_HEARTBEAT_MS`
pub const FRESHNESS_HEARTBEAT_MS: i64 = 5 * 60 * 1000;
/// `MAC_WIDGET_ACTIVITY_DAYS`
pub const ACTIVITY_DAYS: usize = 182;
const TREND_WINDOW_DAYS: i64 = 7;
/// The `widgetVendorPalette()` table, generated from upstream
/// `src/shared/vendorPresentation.js` (regenerate, don't hand-edit).
const VENDOR_PALETTE: &str = include_str!("vendor_palette.json");

/// `macWidgetPresentation()`
#[derive(Debug, Clone)]
pub struct Presentation {
    pub currency_code: String,
    pub currency_rate: f64,
    pub compact_numbers: bool,
    pub compact_token_units: String,
    pub locale: String,
    pub custom_theme: bool,
}

/// What the snapshot is built from (upstream `stats` + `options`).
pub struct Input<'a> {
    pub today: &'a Period,
    pub month: &'a Period,
    pub all_time: &'a Period,
    pub providers: &'a [LimitProvider],
    pub history: Option<&'a History>,
    /// `stats.updatedAt`: when this machine last collected.
    pub updated_at: Option<DateTime<Utc>>,
    pub stale: bool,
    pub presentation: Presentation,
    /// `activeCodexAccount`: `(accountKey, accountEmail)`.
    pub active_codex_account: Option<(String, String)>,
    pub now: DateTime<Utc>,
}

fn iso(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// `normalizedIso(value)`: any parseable date as `toISOString()`.
fn normalized_iso(value: Option<&str>) -> Value {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else { return Value::Null };
    let parsed = DateTime::parse_from_rfc3339(raw)
        .map(|d| d.with_timezone(&Utc))
        .ok()
        .or_else(|| raw.parse::<i64>().ok().and_then(DateTime::from_timestamp_millis));
    parsed.map(|d| Value::String(iso(d))).unwrap_or(Value::Null)
}

fn non_negative(value: f64) -> f64 {
    if value.is_finite() { value.max(0.0) } else { 0.0 }
}

fn percent(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0))
}

/// `stableHash(value)`: two 32-bit FNV-style lanes over UTF-16 code units.
fn hash_lanes(source: &str) -> String {
    let (mut first, mut second) = (0x811c9dc5u32, 0x9e3779b9u32);
    for code in source.encode_utf16() {
        first = (first ^ u32::from(code)).wrapping_mul(0x01000193);
        second = (second ^ u32::from(code)).wrapping_mul(0x85ebca6b);
    }
    format!("{first:08x}{second:08x}")
}

pub fn stable_hash(value: &str) -> String {
    hash_lanes(value)[..12].to_string()
}

/// `isLikelySensitivePathOrUrl`
pub fn is_likely_sensitive(value: &str) -> bool {
    let raw = value.trim();
    if raw.is_empty() || raw.encode_utf16().count() > 80 || raw.chars().any(|c| c.is_control()) {
        return true;
    }
    let lower = raw.to_ascii_lowercase();
    let bytes = raw.as_bytes();
    let drive =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'/' | b'\\');
    let relative = ["~/", "~\\", "./", ".\\", "../", "..\\"].iter().any(|p| raw.starts_with(p));
    // `(?:^|[\\/])(?:\.\.?)(?:[\\/]|$)`: a `.` or `..` path segment.
    let dot_segment = raw.split(['/', '\\']).count() > 1 && raw.split(['/', '\\']).any(|s| s == "." || s == "..");
    let email = {
        let parts: Vec<&str> = raw.split('@').collect();
        parts.len() == 2
            && !parts[0].is_empty()
            && !parts[0].contains(char::is_whitespace)
            && !parts[1].contains(char::is_whitespace)
            && parts[1].split_once('.').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
    };
    raw.starts_with("\\\\")
        || raw.starts_with('/')
        || ["file://", "http://", "https://"].iter().any(|p| lower.starts_with(p))
        || relative
        || drive
        || dot_segment
        || email
}

/// `safeDisplayName(value, '')`
pub fn safe_display_name(value: &str) -> String {
    if is_likely_sensitive(value) {
        return String::new();
    }
    let name: String = value.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
    if name.is_empty() || name.contains('@') { String::new() } else { name }
}

/// `maskedWidgetEmail`: `f***t@domain`, or empty.
pub fn masked_email(value: &str) -> String {
    let email = value.trim().to_lowercase();
    let Some(at) = email.rfind('@') else { return String::new() };
    if at == 0 || at == email.len() - 1 {
        return String::new();
    }
    let (local, domain) = (&email[..at], &email[at + 1..]);
    let domain_ok = !domain.contains(char::is_whitespace)
        && !domain.contains('@')
        && domain.split_once('.').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty());
    if !domain_ok {
        return String::new();
    }
    let chars: Vec<char> = local.chars().collect();
    let first = chars.first().map(|c| c.to_string()).unwrap_or_default();
    let last = if chars.len() > 1 { chars[chars.len() - 1].to_string() } else { String::new() };
    format!("{first}***{last}@{domain}")
}

/// `toolLabel(id)`: the limits name wins over the client label.
fn tool_label(id: &str) -> String {
    let limits = tm_core::limits::catalog::provider_label(id);
    if !limits.is_empty() { limits.to_string() } else { tm_core::catalog::client_label(id) }
}

fn share(tokens: u64, denominator: u64) -> f64 {
    if denominator > 0 { (tokens as f64 / denominator as f64 * 100.0).clamp(0.0, 100.0) } else { 0.0 }
}

/// `buildTools(period)`
fn build_tools(period: &Period) -> Value {
    let mut tools: Vec<(&str, u64, f64)> = tm_core::catalog::CLIENTS
        .iter()
        .filter_map(|c| {
            let totals = period.clients.get(c.id)?;
            let cost = non_negative(totals.cost_usd);
            (totals.tokens > 0 || cost > 0.0).then_some((c.id, totals.tokens, cost))
        })
        .collect();
    tools.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.total_cmp(&a.2)).then(a.0.cmp(b.0)));
    let denominator: u64 = tools.iter().map(|t| t.1).sum();
    Value::Array(
        tools
            .into_iter()
            .take(10)
            .map(|(id, tokens, cost)| {
                json!({
                    "id": id,
                    "displayName": tool_label(id),
                    "totalTokens": tokens,
                    "costUsd": cost,
                    "sharePercent": share(tokens, denominator),
                })
            })
            .collect(),
    )
}

/// `buildModels(period)`
fn build_models(period: &Period) -> Value {
    struct Row {
        name: String,
        tokens: u64,
        cost: f64,
        key: String,
    }
    let mut rows: Vec<Row> = Vec::new();
    for (raw, totals) in &period.models {
        let name = safe_display_name(raw);
        if name.is_empty() || totals.tokens == 0 {
            continue;
        }
        let key = name.to_lowercase();
        let cost = non_negative(totals.cost_usd);
        match rows.iter_mut().find(|r| r.key == key) {
            Some(row) => {
                row.tokens += totals.tokens;
                row.cost += cost;
                if name < row.name {
                    row.name = name;
                }
            }
            None => rows.push(Row { name, tokens: totals.tokens, cost, key }),
        }
    }
    rows.sort_by(|a, b| b.tokens.cmp(&a.tokens).then(a.name.cmp(&b.name)));
    let denominator: u64 = rows.iter().map(|r| r.tokens).sum();
    Value::Array(
        rows.into_iter()
            .take(10)
            .map(|r| {
                json!({
                    "displayName": r.name,
                    "id": format!("model-{}", stable_hash(&r.key)),
                    "totalTokens": r.tokens,
                    "costUsd": r.cost,
                    "sharePercent": share(r.tokens, denominator),
                })
            })
            .collect(),
    )
}

#[derive(Clone, Copy, Default)]
struct Point {
    tokens: u64,
    cost: f64,
}

fn valid_day(day: &str) -> bool {
    NaiveDate::parse_from_str(day, "%Y-%m-%d").is_ok_and(|d| d.format("%Y-%m-%d").to_string() == day)
}

/// `normalizedDaily(history)`: valid, de-duplicated, ascending.
fn daily(history: Option<&History>) -> Vec<(String, Point)> {
    let mut by: std::collections::BTreeMap<String, Point> = std::collections::BTreeMap::new();
    for d in history.map(|h| h.daily.as_slice()).unwrap_or_default() {
        if valid_day(&d.date) {
            by.insert(d.date.clone(), Point { tokens: d.tokens, cost: non_negative(d.cost) });
        }
    }
    by.into_iter().collect()
}

fn monthly(history: Option<&History>) -> Vec<(String, Point)> {
    let mut by: std::collections::BTreeMap<String, Point> = std::collections::BTreeMap::new();
    for m in history.map(|h| h.monthly.as_slice()).unwrap_or_default() {
        let ok = m.month.len() == 7
            && m.month.as_bytes()[4] == b'-'
            && m.month[..4].chars().all(|c| c.is_ascii_digit())
            && m.month[5..].parse::<u32>().is_ok_and(|n| (1..=12).contains(&n));
        if ok {
            by.insert(m.month.clone(), Point { tokens: m.tokens, cost: non_negative(m.cost) });
        }
    }
    by.into_iter().collect()
}

fn add_days(day: &str, delta: i64) -> String {
    NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.checked_add_signed(chrono::Duration::days(delta)))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// `buildActivity(history)`
fn build_activity(history: Option<&History>) -> Value {
    let all = daily(history);
    let days = &all[all.len().saturating_sub(ACTIVITY_DAYS)..];
    let peak = days.iter().map(|d| d.1.tokens).max().unwrap_or(0);
    json!({
        "activeDays": days.iter().filter(|d| d.1.tokens > 0).count(),
        "days": days.iter().map(|(date, p)| json!({
            "date": date,
            "intensity": if peak > 0 { ((p.tokens as f64 / peak as f64 * 4.0).ceil() as i64).clamp(0, 4) } else { 0 },
            "totalTokens": p.tokens,
            "costUsd": p.cost,
        })).collect::<Vec<_>>(),
    })
}

fn points_value(points: Vec<(String, Point)>) -> Value {
    json!({
        "points": points.into_iter().map(|(date, p)| json!({
            "date": date, "totalTokens": p.tokens, "costUsd": p.cost,
        })).collect::<Vec<_>>(),
    })
}

fn period_point(period: &Period) -> Point {
    Point { tokens: period.totals.tokens, cost: non_negative(period.totals.cost_usd) }
}

/// `buildTrend(history, { period, todayPeriod, monthPeriod, now })`
fn build_trend(input: &Input, which: &str, today: &str) -> Value {
    let days = daily(input.history);
    let by: HashMap<&str, Point> = days.iter().map(|(d, p)| (d.as_str(), *p)).collect();
    let live = period_point(input.today);
    let mut points: Vec<(String, Point)> = Vec::new();
    match which {
        "today" => {
            if !days.is_empty() || live.tokens > 0 || live.cost > 0.0 {
                for offset in -(TREND_WINDOW_DAYS - 1)..=0 {
                    let date = add_days(today, offset);
                    let point = match by.get(date.as_str()) {
                        None if date == today => live,
                        None => Point::default(),
                        Some(h) if date == today => {
                            Point { tokens: h.tokens.max(live.tokens), cost: h.cost.max(live.cost) }
                        }
                        Some(h) => *h,
                    };
                    points.push((date, point));
                }
            }
        }
        "month" => {
            let mut date = format!("{}-01", &today[..7]);
            while !date.is_empty() && date.as_str() <= today {
                let h = by.get(date.as_str()).copied().unwrap_or_default();
                let p = if date == today {
                    Point { tokens: h.tokens.max(live.tokens), cost: h.cost.max(live.cost) }
                } else {
                    h
                };
                let next = add_days(&date, 1);
                points.push((date, p));
                date = next;
            }
        }
        _ => {
            let mut by_month: std::collections::BTreeMap<String, Point> = std::collections::BTreeMap::new();
            for (date, p) in &days {
                let e = by_month.entry(date[..7].to_string()).or_default();
                e.tokens += p.tokens;
                e.cost += p.cost;
            }
            for (month, p) in monthly(input.history) {
                let recent = by_month.get(&month).copied().unwrap_or_default();
                by_month.insert(month, Point { tokens: p.tokens.max(recent.tokens), cost: p.cost.max(recent.cost) });
            }
            let current = today[..7].to_string();
            let live_month = period_point(input.month);
            if !by_month.is_empty() || live_month.tokens > 0 {
                let existing = by_month.get(&current).copied().unwrap_or_default();
                by_month.insert(
                    current,
                    Point { tokens: existing.tokens.max(live_month.tokens), cost: existing.cost.max(live_month.cost) },
                );
            }
            points = by_month.into_iter().collect();
        }
    }
    points_value(points)
}

/// `buildPeriodSnapshot(stats, period, history, now)`
fn build_period(input: &Input, which: &str, period: &Period, today: &str) -> Value {
    json!({
        "overview": { "totalTokens": period.totals.tokens, "costUsd": non_negative(period.totals.cost_usd) },
        "tools": build_tools(period),
        "models": build_models(period),
        "activity": build_activity(input.history),
        "trend": build_trend(input, which, today),
    })
}

/// `widgetWindowLabel(providerId, window, kind)`
fn widget_window_label(provider: &str, window: &LimitWindow) -> String {
    let explicit = safe_display_name(&window.label);
    let kind = window.kind.as_str();
    if !explicit.is_empty() {
        if provider == "antigravity" {
            let lower = explicit.to_lowercase();
            if kind == "session" && lower.ends_with("5-hour") && explicit.len() > 6 {
                let head = &explicit[..explicit.len() - 6];
                if head.ends_with(char::is_whitespace) {
                    return "5-hour".into();
                }
            }
            if kind == "weekly" && lower.ends_with("weekly") && explicit.len() > 6 {
                let head = &explicit[..explicit.len() - 6];
                if head.ends_with(char::is_whitespace) {
                    return "Weekly".into();
                }
            }
        }
        let mut labelled = window.clone();
        labelled.label = explicit;
        return tm_core::limits::display::window_label(provider, &labelled, "");
    }
    tm_core::limits::display::window_kind_label(provider, window.kind).to_string()
}

/// `buildLimitWindow(window, providerId)`
fn build_window(window: &LimitWindow, provider: &str, balance_currency: Option<&str>) -> Value {
    let used = percent(window.used_percent);
    let remaining = percent(window.remaining_percent.or(used.map(|u| 100.0 - u)));
    let mut out = Map::new();
    out.insert("kind".into(), json!(window.kind.as_str()));
    let label = widget_window_label(provider, window);
    if !label.is_empty() {
        out.insert("label".into(), json!(label));
    }
    out.insert("metric".into(), window.metric.map(|m| json!(m.as_str())).unwrap_or(Value::Null));
    out.insert("showMeter".into(), json!(window.show_meter));
    out.insert("usedPercent".into(), json!(used));
    out.insert("remainingPercent".into(), json!(remaining));
    out.insert("resetsAt".into(), normalized_iso(window.resets_at.as_deref()));
    if let Some(kind) = window.boundary_kind.as_deref().map(|k| k.trim().to_lowercase())
        && ["reset", "expiry", "mixed"].contains(&kind.as_str())
    {
        out.insert("boundaryKind".into(), json!(kind));
    }
    out.insert("windowMinutes".into(), json!(window.window_minutes.map(non_negative)));
    if let Some(v) = window.remaining.filter(|v| v.is_finite()) {
        out.insert("remaining".into(), json!(v));
    }
    if let Some(v) = window.used.filter(|v| v.is_finite()) {
        out.insert("used".into(), json!(v));
    }
    let own = window
        .currency
        .as_deref()
        .map(|c| c.trim().to_uppercase())
        .filter(|c| (3..=8).contains(&c.len()) && c.chars().all(|ch| ch.is_ascii_uppercase()));
    // `windows.map(...)`: a credits/spend window inherits the balance currency.
    let inherited = matches!(window.metric, Some(WindowMetric::Credits | WindowMetric::Spend))
        .then_some(balance_currency)
        .flatten()
        .map(str::to_string);
    if let Some(currency) = own.or(inherited) {
        out.insert("currency".into(), json!(currency));
    }
    if window.detail.trim().eq_ignore_ascii_case("unlimited") {
        out.insert("detail".into(), json!("unlimited"));
    }
    Value::Object(out)
}

/// `buildProviderBalance(provider)`
fn build_balance(provider: &LimitProvider) -> Option<Value> {
    let b = provider.balance.as_ref()?;
    let amount = b.amount.filter(|v| v.is_finite())?;
    let currency = b.currency.as_deref().unwrap_or("").trim().to_uppercase();
    let known = tm_core::currency::CURRENCIES.iter().any(|c| c.code == currency);
    if !known && currency != "CREDITS" {
        return None;
    }
    let mut out = Map::new();
    out.insert("amount".into(), json!(amount));
    out.insert("currency".into(), json!(currency));
    if let Some(spend) = b.all_time_spend.filter(|v| v.is_finite()) {
        out.insert("allTimeSpend".into(), json!(spend));
    }
    Some(Value::Object(out))
}

/// `mimoAccountGroups(providers).length`
fn mimo_group_count(rows: &[&LimitProvider]) -> usize {
    let mut keys: Vec<String> = Vec::new();
    for (index, p) in rows.iter().enumerate() {
        let name = p.account_name.trim();
        let suffix = name
            .rfind("MiMo ")
            .map(|i| &name[i..])
            .filter(|s| s.len() == 12 && s[5..].chars().all(|c| c.is_ascii_hexdigit()))
            .filter(|s| {
                let head = &name[..name.len() - s.len()];
                head.is_empty() || head.ends_with(' ') || head.ends_with("· ")
            });
        let email = p.account_email.trim().to_lowercase();
        let key = if let Some(s) = suffix {
            format!("suffix:{}", s.to_lowercase())
        } else if !email.is_empty() {
            format!("email:{email}")
        } else if !name.is_empty() {
            format!("name:{}", name.to_lowercase())
        } else {
            format!("row:{}", if p.account_key.is_empty() { index.to_string() } else { p.account_key.clone() })
        };
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys.len()
}

/// `buildQuota(limits, activeCodexAccount)`
fn build_quota(providers: &[LimitProvider], active_codex: Option<&(String, String)>) -> Value {
    let id_of = |p: &LimitProvider| p.provider.trim().to_lowercase();
    let mimo: Vec<&LimitProvider> = providers.iter().filter(|p| id_of(p) == "mimo").collect();
    let mimo_several = mimo_group_count(&mimo) > 1;
    let muse_sources: std::collections::BTreeSet<String> = providers
        .iter()
        .filter(|p| id_of(p) == "muse")
        .map(|p| p.source.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    struct Candidate {
        account_key: String,
        identity: String,
        index: usize,
        provider: String,
        record: Map<String, Value>,
        ready: bool,
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    for (index, p) in providers.iter().enumerate() {
        let id = id_of(p);
        // Quotas only: a model list has none.
        if !tm_core::limits::catalog::quota_provider_ids().any(|known| known == id) {
            continue;
        }
        let balance = build_balance(p);
        let balance_currency = balance.as_ref().and_then(|b| b["currency"].as_str()).map(str::to_string);
        let windows: Vec<Value> = p
            .windows
            .iter()
            .filter(|w| id != "codex" || !w.additional)
            .take(2)
            .map(|w| build_window(w, &id, balance_currency.as_deref()))
            .collect();
        let account_key = p.account_key.trim().to_string();
        let email = masked_email(&p.account_email);
        let name = safe_display_name(&p.account_name);
        let product =
            if id == "mimo" { tm_core::limits::display::mimo_product_label(p).to_string() } else { String::new() };
        let source = p.source.trim().to_lowercase();
        let source_detail = p.source_detail.trim().to_lowercase();
        let source_label = if id == "muse" && muse_sources.len() > 1 {
            match source.as_str() {
                "cli" => "Code",
                "web" => "Web",
                _ => "",
            }
        } else {
            ""
        };
        let account_label = if !product.is_empty() {
            if mimo_several {
                [email.as_str(), name.as_str(), product.as_str()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ")
            } else {
                product.clone()
            }
        } else if !email.is_empty() {
            email.clone()
        } else if !name.is_empty() {
            name.clone()
        } else {
            safe_display_name(&p.account_label)
        };
        let widget_label = if account_label.is_empty() { source_label.to_string() } else { account_label };
        let current = id == "codex"
            && active_codex.is_some_and(|(key, mail)| {
                let (pk, ak) = (p.account_key.trim(), key.trim());
                if !pk.is_empty() && !ak.is_empty() {
                    pk == ak
                } else {
                    let (pe, ae) = (p.account_email.trim().to_lowercase(), mail.trim().to_lowercase());
                    !pe.is_empty() && pe == ae
                }
            });
        let status = p.status.as_str();
        let mut record = Map::new();
        record.insert("provider".into(), json!(id));
        record.insert("status".into(), json!(status));
        record.insert("updatedAt".into(), normalized_iso(p.updated_at.as_deref()));
        if current {
            record.insert("isCurrentAccount".into(), json!(true));
        }
        if !widget_label.is_empty() {
            record.insert("accountLabel".into(), json!(widget_label));
        }
        let ready = p.status == LimitStatus::Ok && (balance.is_some() || !windows.is_empty());
        if let Some(b) = balance {
            record.insert("balance".into(), b);
        }
        record.insert("windows".into(), Value::Array(windows));
        let identity = if account_key.is_empty() {
            format!("anonymous:{source}|{source_detail}")
        } else {
            format!("key:{account_key}")
        };
        candidates.push(Candidate { account_key, identity, index, provider: id, record, ready });
    }
    candidates
        .sort_by(|a, b| a.provider.cmp(&b.provider).then(a.identity.cmp(&b.identity)).then(a.index.cmp(&b.index)));
    let mut totals: HashMap<String, usize> = HashMap::new();
    for c in &candidates {
        *totals.entry(c.provider.clone()).or_default() += 1;
    }
    let (mut ordinals, mut anonymous, mut identities) =
        (HashMap::<String, usize>::new(), HashMap::<String, usize>::new(), HashMap::<String, usize>::new());
    /// `(ready, provider, provider ordinal, instance id, record)`
    type Row = (bool, String, usize, String, Map<String, Value>);
    let mut out: Vec<Row> = Vec::new();
    for c in candidates {
        let ordinal = {
            let n = ordinals.entry(c.provider.clone()).or_default();
            *n += 1;
            *n
        };
        let identity_key = format!("{}|{}", c.provider, c.identity);
        let identity_ordinal = {
            let n = identities.entry(identity_key.clone()).or_default();
            *n += 1;
            *n
        };
        let suffix = if identity_ordinal > 1 { format!("-{identity_ordinal}") } else { String::new() };
        let instance = if !c.account_key.is_empty() {
            format!("{}-{}", c.provider, stable_hash(&format!("{identity_key}{suffix}")))
        } else {
            let n = anonymous.entry(c.provider.clone()).or_default();
            *n += 1;
            if totals.get(&c.provider) == Some(&1) {
                format!("{}-single", c.provider)
            } else {
                format!("{}-anonymous-{n}", c.provider)
            }
        };
        let mut record = c.record;
        record.insert("instanceId".into(), json!(instance));
        let label = tm_core::limits::catalog::provider_label(&c.provider);
        record.insert("displayName".into(), json!(if label.is_empty() { c.provider.as_str() } else { label }));
        out.push((c.ready, c.provider, ordinal, instance, record));
    }
    out.sort_by(|a, b| (!a.0).cmp(&!b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)).then(a.3.cmp(&b.3)));
    Value::Array(out.into_iter().map(|r| Value::Object(r.4)).collect())
}

/// `buildPresentation(source)`
fn build_presentation(p: &Presentation) -> Value {
    let code = p.currency_code.trim().to_uppercase();
    let currency =
        tm_core::currency::CURRENCIES.iter().find(|c| c.code == code).unwrap_or(&tm_core::currency::CURRENCIES[0]);
    let locales = ["auto", "en", "zh-CN", "zh-TW", "ko", "ja", "pt-BR", "es"];
    let locale = p.locale.trim();
    json!({
        "currencyCode": currency.code,
        "currencySymbol": currency.symbol,
        "currencyRate": if p.currency_rate.is_finite() { p.currency_rate.max(0.000001) } else { 1.0 },
        "numberStyle": if p.compact_numbers { "compact" } else { "full" },
        "compactTokenUnits": if p.compact_token_units == "localized" { "localized" } else { "western" },
        "showCost": true,
        "locale": if locales.contains(&locale) { locale } else { "auto" },
        "theme": if p.custom_theme { "custom" } else { "system" },
    })
}

/// `buildMacWidgetSnapshot(stats, options)`
pub fn build(input: &Input) -> Value {
    let today = input.now.with_timezone(&Local);
    let today = format!("{:04}-{:02}-{:02}", today.year(), today.month(), today.day());
    let source = input.updated_at.map(iso);
    let age = input.updated_at.map(|t| (input.now - t).num_milliseconds()).unwrap_or(0);
    let age_seconds = ((age as f64) / 1000.0).round().max(0.0);
    let vendors: Value = serde_json::from_str(VENDOR_PALETTE).unwrap_or_else(|_| json!({}));
    json!({
        "schemaVersion": SCHEMA_VERSION,
        "generatedAt": iso(input.now),
        "periods": {
            "day": build_period(input, "today", input.today, &today),
            "month": build_period(input, "month", input.month, &today),
            "total": build_period(input, "allTime", input.all_time, &today),
        },
        "quota": build_quota(input.providers, input.active_codex_account.as_ref()),
        "presentation": build_presentation(&input.presentation),
        "vendors": vendors,
        "status": {
            "isStale": input.stale || age_seconds > 20.0 * 60.0,
            "sourceUpdatedAt": source,
        },
    })
}

const VOLATILE_KEYS: [&str; 4] = ["generatedAt", "updatedAt", "sourceUpdatedAt", "isStale"];

/// `stableComparisonValue`: sorted keys, volatile keys dropped.
fn stable_value(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(stable_value).collect()),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().filter(|k| !VOLATILE_KEYS.contains(&k.as_str())).collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|k| (k.clone(), stable_value(&map[k]))).collect())
        }
        other => other.clone(),
    }
}

/// `macWidgetSnapshotFingerprint(snapshot)`. Numbers serialize as
/// serde_json prints them, so the value is only compared with snapshots this
/// app wrote.
pub fn fingerprint(snapshot: &Value) -> String {
    hash_lanes(&stable_value(snapshot).to_string())
}

/// `macWidgetSnapshotNeedsWrite(current, previous, { now })`
pub fn needs_write(current: &Value, previous: Option<&Value>, now: DateTime<Utc>) -> bool {
    let Some(previous) = previous else { return true };
    if fingerprint(current) != fingerprint(previous) {
        return true;
    }
    let stale = |v: &Value| v["status"]["isStale"].as_bool().unwrap_or(false);
    if stale(current) != stale(previous) {
        return true;
    }
    let Some(generated) = previous["generatedAt"]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
    else {
        return false;
    };
    (now - generated).num_milliseconds() >= FRESHNESS_HEARTBEAT_MS
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tm_core::history::{Day, Month};
    use tm_core::limits::model::{WindowKind, normalize_limit_provider};
    use tm_core::usage::Totals;

    fn totals(tokens: u64, cost: f64) -> Totals {
        Totals { tokens, cost_usd: cost, ..Totals::default() }
    }

    fn period(tokens: u64, cost: f64) -> Period {
        let mut p = Period { totals: totals(tokens, cost), ..Period::default() };
        p.clients.insert("codex".into(), totals(tokens / 4, cost / 4.0));
        p.clients.insert("claude".into(), totals(tokens - tokens / 4, cost - cost / 4.0));
        p.clients.insert("not-a-client".into(), totals(5, 0.0));
        p.models.insert("gpt-5".into(), totals(tokens / 4, 1.0));
        p.models.insert("GPT-5".into(), totals(10, 0.5));
        p.models.insert("/Users/me/secret".into(), totals(99, 0.0));
        p
    }

    fn day(date: &str, tokens: u64) -> Day {
        Day { date: date.into(), tokens, cost: 1.0, ..Day::default() }
    }

    pub(crate) fn fixture() -> (Period, Period, Period, Vec<LimitProvider>, History) {
        let providers = vec![
            normalize_limit_provider(&json!({
                "provider": "codex", "status": "ok", "accountKey": "acct-1", "accountEmail": "Jane.Doe@example.com",
                "updatedAt": "2026-12-22T09:00:00Z",
                "windows": [
                    { "kind": "session", "usedPercent": 12, "resetsAt": "2026-12-22T12:00:00Z", "windowMinutes": 300 },
                    { "kind": "weekly", "remainingPercent": 66, "boundaryKind": "Reset" },
                    { "kind": "weekly", "additional": true, "usedPercent": 1 }
                ]
            }))
            .unwrap(),
            normalize_limit_provider(&json!({ "provider": "claude", "status": "unauthorized" })).unwrap(),
            normalize_limit_provider(&json!({
                "provider": "deepseek", "status": "ok", "balance": { "amount": 4.5, "currency": "usd" }
            }))
            .unwrap(),
            normalize_limit_provider(&json!({ "provider": "nope", "status": "ok" })).unwrap_or_else(|| {
                normalize_limit_provider(&json!({ "provider": "codex", "status": "error" })).unwrap()
            }),
        ];
        let history = History {
            daily: vec![day("2026-12-20", 100), day("2026-12-21", 400), day("bad", 1)],
            monthly: vec![Month { month: "2026-11".into(), tokens: 9000, cost: 3.0, ..Month::default() }],
            ..History::default()
        };
        (period(1000, 2.0), period(50_000, 20.0), period(900_000, 300.0), providers, history)
    }

    pub(crate) fn input<'a>(f: &'a (Period, Period, Period, Vec<LimitProvider>, History)) -> Input<'a> {
        Input {
            today: &f.0,
            month: &f.1,
            all_time: &f.2,
            providers: &f.3,
            history: Some(&f.4),
            updated_at: DateTime::parse_from_rfc3339("2026-12-22T09:59:00Z").ok().map(|d| d.with_timezone(&Utc)),
            stale: false,
            presentation: Presentation {
                currency_code: "eur".into(),
                currency_rate: 0.9,
                compact_numbers: true,
                compact_token_units: "western".into(),
                locale: "zh-CN".into(),
                custom_theme: false,
            },
            active_codex_account: Some(("acct-1".into(), String::new())),
            now: DateTime::parse_from_rfc3339("2026-12-22T10:00:00Z").unwrap().with_timezone(&Utc),
        }
    }

    #[::core::prelude::v1::test]
    fn the_widget_has_no_model_list() {
        let limits = tm_core::limits::demo::demo_limits_summary(1_700_000_000_000);
        assert!(limits.providers.iter().any(|p| p.provider == "opencodefree"));
        assert!(!build_quota(&limits.providers, None).to_string().contains("opencodefree"));
    }

    #[::core::prelude::v1::test]
    fn privacy_helpers_match_upstream() {
        assert_eq!(masked_email("Jane.Doe@Example.com"), "j***e@example.com");
        assert_eq!(masked_email("a@b"), "");
        assert_eq!(masked_email("x@y.io"), "x***@y.io");
        assert!(is_likely_sensitive("/Users/me"));
        assert!(is_likely_sensitive("https://x.y"));
        assert!(is_likely_sensitive("C:\\x"));
        assert!(is_likely_sensitive("a/../b"));
        assert!(is_likely_sensitive("me@x.com"));
        assert!(!is_likely_sensitive("gpt-5.1 codex"));
        assert_eq!(safe_display_name("  My   profile "), "My profile");
        // Two FNV lanes, 12 hex chars (checked against upstream's stableHash).
        assert_eq!(stable_hash("codex|key:acct-1"), "7deaddc6a865");
    }

    #[::core::prelude::v1::test]
    fn snapshot_shape_and_rules() {
        let f = fixture();
        let s = build(&input(&f));
        assert_eq!(s["schemaVersion"], 10);
        assert_eq!(s["generatedAt"], "2026-12-22T10:00:00.000Z");
        assert_eq!(s["status"]["isStale"], false);
        assert_eq!(s["presentation"]["currencyCode"], "EUR");
        assert_eq!(s["presentation"]["locale"], "zh-CN");
        let day = &s["periods"]["day"];
        assert_eq!(day["overview"]["totalTokens"], 1000);
        let tools = day["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["id"], "claude");
        assert_eq!(tools[0]["sharePercent"], 75.0);
        let models = day["models"].as_array().unwrap();
        assert_eq!(models.len(), 1, "case-merged, path dropped");
        assert_eq!(models[0]["displayName"], "GPT-5");
        assert_eq!(models[0]["totalTokens"], 260);
        let trend = day["trend"]["points"].as_array().unwrap();
        assert_eq!(trend.len(), 7);
        assert_eq!(day["activity"]["activeDays"], 2);
        assert_eq!(day["activity"]["days"][0]["intensity"], 1);
        let total_trend = s["periods"]["total"]["trend"]["points"].as_array().unwrap();
        assert_eq!(total_trend.iter().map(|p| p["date"].as_str().unwrap()).collect::<Vec<_>>(), ["2026-11", "2026-12"]);
        let quota = s["quota"].as_array().unwrap();
        // Ready rows first, then by provider id.
        let ids: Vec<&str> = quota.iter().map(|q| q["provider"].as_str().unwrap()).collect();
        assert_eq!(ids[..2], ["codex", "deepseek"]);
        let codex = &quota[0];
        assert_eq!(codex["accountLabel"], "j***e@example.com");
        assert_eq!(codex["isCurrentAccount"], true);
        assert_eq!(codex["windows"].as_array().unwrap().len(), 2, "additional window dropped");
        assert_eq!(codex["windows"][0]["label"], "Session", "codex is not a 5-hour provider");
        assert_eq!(codex["windows"][0]["remainingPercent"], 88.0);
        assert_eq!(codex["windows"][1]["boundaryKind"], "reset");
        assert_eq!(codex["windows"][0]["resetsAt"], "2026-12-22T12:00:00.000Z");
        assert!(codex["instanceId"].as_str().unwrap().starts_with("codex-"));
        assert_eq!(quota[1]["balance"]["currency"], "USD");
        assert_eq!(quota[1]["instanceId"], "deepseek-single");
        assert!(s["vendors"]["default"]["color"].is_string());
        let _ = WindowKind::Session;
    }

    #[::core::prelude::v1::test]
    fn fingerprint_ignores_volatile_keys() {
        let f = fixture();
        let a = build(&input(&f));
        let mut later = input(&f);
        later.now += chrono::Duration::minutes(1);
        let b = build(&later);
        assert_ne!(a["generatedAt"], b["generatedAt"]);
        assert_eq!(fingerprint(&a), fingerprint(&b));
        assert!(!needs_write(&b, Some(&a), later.now));
        assert!(needs_write(&b, Some(&a), later.now + chrono::Duration::minutes(5)));
        assert!(needs_write(&b, None, later.now));
    }
}
