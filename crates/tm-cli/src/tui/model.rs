//! What the dashboards show (upstream `src/agent/tui/model.mjs`): period
//! summaries, recent sessions, quotas, the trend and the Hub's fleet. Only
//! counts, labels and timestamps reach the terminal — never titles, ids,
//! prompts, paths or account names.

use std::collections::BTreeMap;

use serde_json::Value;
use tm_core::UsageSummary;
use tm_core::limits::LimitsSummary;
use tm_core::usage::Session;

pub const PERIODS: [&str; 3] = ["today", "month", "allTime"];

/// `printable(value)`: drop terminal controls, format characters and line
/// or paragraph separators.
pub fn printable(value: &str) -> String {
    value
        .chars()
        .filter(|c| {
            let cp = *c as u32;
            !(c.is_control()
                || matches!(cp, 0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2
                    | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF
                    | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
                    | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
                || cp == 0x2028
                || cp == 0x2029)
        })
        .collect()
}

/// `toolColor(id)`: the vendor's brand colour; `None` (terminal ink) for
/// monochrome marks.
pub fn tool_color(id: Option<&str>) -> Option<String> {
    let vendor = id.and_then(tm_core::catalog::vendor);
    if vendor.is_some_and(|v| v.widget_ink || v.color == Some("#FFFFFF")) {
        return None;
    }
    Some(
        vendor
            .and_then(|v| v.color)
            .map(String::from)
            .unwrap_or_else(|| format!("#{:06x}", tm_core::catalog::DEFAULT_VENDOR_COLOR)),
    )
}

pub fn default_color() -> String {
    format!("#{:06x}", tm_core::catalog::DEFAULT_VENDOR_COLOR)
}

/// `toolLabel(id)`.
pub fn tool_label(id: &str) -> String {
    tm_core::catalog::client(id).map(|c| c.label.to_string()).unwrap_or_else(|| printable(id))
}

/// One tool, model or quota row.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: Option<String>,
    pub label: String,
    pub tokens: f64,
    pub color: Option<String>,
}

fn num(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(0.0)
}

fn opt_num(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

/// `toolRows(period)`.
pub fn tool_rows(period: &Value) -> Vec<Item> {
    let mut tools = Vec::new();
    let mut remaining = num(period.get("totalTokens"));
    if let Some(clients) = period.get("clients").and_then(Value::as_object) {
        for (id, tokens) in clients {
            let tokens = num(Some(tokens));
            if tokens <= 0.0 || id == tm_core::usage::UNATTRIBUTED_USAGE_CLIENT {
                continue;
            }
            tools.push(Item { id: Some(id.clone()), label: tool_label(id), tokens, color: tool_color(Some(id)) });
            remaining -= tokens;
        }
    }
    if remaining > 0.0 {
        tools.push(Item { id: None, label: "Unclassified".into(), tokens: remaining, color: Some(default_color()) });
    }
    tools.sort_by(|a, b| {
        b.tokens
            .partial_cmp(&a.tokens)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| locale_compare(&a.label, &b.label))
    });
    tools
}

/// `String.prototype.localeCompare` for labels (case-insensitive first).
pub fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| b.cmp(a))
}

/// `modelName(label)`: readable names for common model ids.
pub fn model_name(label: &str) -> String {
    let parts: Vec<&str> = label.split('-').collect();
    if parts.len() == 4
        && parts[0] == "claude"
        && ["opus", "sonnet", "haiku"].contains(&parts[1])
        && [parts[2], parts[3]].iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    {
        let family = parts[1];
        let mut chars = family.chars();
        let title = chars.next().map(|c| c.to_ascii_uppercase().to_string() + chars.as_str()).unwrap_or_default();
        return format!("Claude {title} {}.{}", parts[2], parts[3]);
    }
    if let Some(rest) = label.strip_prefix("gemini-")
        && let Some((version, kind)) = rest.rsplit_once('-')
        && ["pro", "flash"].contains(&kind)
        && valid_gemini_version(version)
    {
        return format!("Gemini {version}{}", if kind == "pro" { " Pro" } else { " Flash" });
    }
    if let Some(rest) = label.strip_prefix("gpt-")
        && rest.starts_with(|c: char| c.is_ascii_digit())
    {
        return format!("GPT-{rest}");
    }
    label.to_string()
}

fn valid_gemini_version(v: &str) -> bool {
    let mut parts = v.split('.');
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(a), None, None) => digits(a),
        (Some(a), Some(b), None) => digits(a) && digits(b),
        _ => false,
    }
}

/// `modelRows(period)`: the five heaviest named models.
pub fn model_rows(period: &Value) -> Vec<Item> {
    let mut models: Vec<(String, f64)> = period
        .get("models")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), num(Some(v)))).collect())
        .unwrap_or_default();
    models.retain(|(name, tokens)| *tokens > 0.0 && !name.is_empty() && name != "unknown");
    models.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    models
        .into_iter()
        .take(5)
        .map(|(name, tokens)| Item {
            id: None,
            label: model_name(&printable(&name)),
            tokens,
            color: tool_color(tm_core::model_vendor::model_vendor_for(&name)),
        })
        .collect()
}

/// `computeTokenAnatomy(period)` reduced to the counts the legend shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Components {
    pub cache_miss: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub output: f64,
    pub unclassified: f64,
    pub cache_hit_rate: Option<f64>,
}

pub fn token_anatomy(period: &Value) -> Components {
    let pos = |k: &str| num(period.get(k)).max(0.0);
    let total = pos("totalTokens");
    let cache_read = pos("cacheReadTokens");
    let cache_write = pos("cacheWriteTokens");
    let output = pos("outputTokens");
    let mut unclassified = pos("unclassifiedTokens");
    if period.pointer("/capabilities/tokenComponents") == Some(&Value::Bool(false))
        && period.get("unclassifiedTokens").is_none_or(Value::is_null)
    {
        unclassified = (total - cache_read - cache_write - output).max(0.0);
    }
    let accounted = cache_read + cache_write + output + unclassified;
    let cache_miss = match opt_num(period.get("inputTokens")) {
        Some(input) => (input.max(0.0) - cache_read - cache_write).max(0.0),
        None => (total - accounted).max(0.0),
    };
    let prompt = cache_read + cache_write + cache_miss;
    let cache_hit_rate = (prompt > 0.0).then(|| (cache_read / prompt).clamp(0.0, 1.0));
    Components { cache_miss, cache_read, cache_write, output, unclassified, cache_hit_rate }
}

/// One recent session (no titles, ids, prompts or paths).
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    pub label: String,
    pub color: Option<String>,
    pub model: String,
    pub effort: Option<String>,
    /// Last activity (epoch ms).
    pub time: i64,
    pub tokens: f64,
    pub cost: f64,
    pub unpriced: f64,
    pub details: Vec<String>,
    /// Context left, already resolved for `now` (`percentLeft`).
    pub context: Option<ContextInputs>,
}

/// The inputs needed to apply the desktop freshness rules between scans.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextInputs {
    pub client: String,
    pub last_used_ms: i64,
    pub archived: bool,
    pub turn_ended: Option<bool>,
    pub context_tokens: u64,
    pub context_window: u64,
}

impl ContextInputs {
    fn facts(&self) -> tm_core::session_live::LiveFacts {
        tm_core::session_live::LiveFacts {
            turn_ended: self.turn_ended,
            context_tokens: self.context_tokens,
            context_window: self.context_window,
            ..Default::default()
        }
    }

    fn session_ref(&self) -> tm_core::session_live::SessionRef<'_> {
        tm_core::session_live::SessionRef {
            client: &self.client,
            last_used_ms: self.last_used_ms,
            archived: self.archived,
            ..Default::default()
        }
    }

    /// `sessionContextForRow(context, now)`: percent left while fresh.
    pub fn percent_left(&self, now_ms: i64) -> Option<u32> {
        tm_core::session_live::context_for_row(&self.session_ref(), &self.facts(), now_ms).map(|c| c.percent_left)
    }
}

/// `nextSessionStatusChangeAt(contexts, now)`.
pub fn next_context_change_at(rows: &[SessionRow], now_ms: i64) -> i64 {
    let pairs: Vec<_> = rows.iter().filter_map(|r| r.context.as_ref()).map(|c| (c.session_ref(), c.facts())).collect();
    tm_core::session_live::next_status_change_at(&pairs, now_ms)
}

/// `recentSessions(period)`: the three most recent timestamped sessions.
pub fn recent_sessions(period: &tm_core::usage::Period) -> Vec<SessionRow> {
    let mut latest: Vec<&Session> = period
        .sessions
        .values()
        .filter(|s| !s.client.is_empty() && s.totals.tokens > 0 && s.last_active_ms.or(s.first_active_ms).is_some())
        .collect();
    latest.sort_by_key(|s| std::cmp::Reverse(s.last_active_ms.or(s.first_active_ms).unwrap_or(0)));
    latest.truncate(3);
    latest
        .into_iter()
        .map(|session| {
            let model = tm_core::sessions::model_label(session);
            let effort = if tm_core::sessions::is_reasoning_effort_client(&session.client) {
                tm_core::session_live::normalize_reasoning_effort(session.meta.reasoning_effort.as_deref())
            } else {
                None
            };
            let cache = tm_core::sessions::cache_hit_label(session);
            let last = session.last_active_ms.or(session.first_active_ms).unwrap_or(0);
            let context = (!session.archived && session.meta.context_window > 0).then(|| ContextInputs {
                client: session.client.clone(),
                last_used_ms: last,
                archived: session.archived,
                turn_ended: session.meta.turn_ended,
                context_tokens: session.meta.context_tokens,
                context_window: session.meta.context_window,
            });
            SessionRow {
                label: tool_label(&session.client),
                color: tool_color(Some(&session.client)),
                model: if !model.is_empty() && model != "unknown" {
                    model_name(&printable(&model))
                } else {
                    "—".into()
                },
                effort,
                time: last,
                tokens: session.totals.tokens as f64,
                cost: session.totals.cost_usd,
                unpriced: session.totals.unpriced as f64,
                details: vec![
                    tm_core::sessions::message_label(session.message_count),
                    if cache.is_empty() { String::new() } else { format!("{cache} cache") },
                    tm_core::sessions::token_rate_label(session),
                ],
                context,
            }
        })
        .collect()
}

/// One period as the dashboards show it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeriodView {
    pub total: f64,
    pub cost: Option<f64>,
    pub unpriced: f64,
    pub components: Components,
    pub active_time_ms: Option<f64>,
    pub messages: Option<f64>,
    pub sessions: Vec<SessionRow>,
    pub tools: Vec<Item>,
    pub models: Vec<Item>,
    pub day: Option<String>,
}

/// `summarizeHeroActivity([{history, range, liveUsageDay}], key)`.
fn activity(record: &Value, key: &str) -> (Option<f64>, Option<f64>) {
    let history = record.get("history");
    let day = record.pointer("/periodWindows/today/key").and_then(Value::as_str);
    let month = record.pointer("/periodWindows/month/key").and_then(Value::as_str);
    let rows: Vec<Option<&Value>> = if key == "allTime" {
        vec![history.and_then(|h| h.get("summary")).filter(|s| !s.is_null())]
    } else {
        let range = match (key, day, month) {
            ("today", Some(d), _) => Some((d.to_string(), d.to_string())),
            ("month", _, Some(m)) => Some((format!("{m}-01"), format!("{m}-31"))),
            _ => None,
        };
        let selected: Option<Vec<&Value>> = range.as_ref().map(|(start, end)| {
            history
                .and_then(|h| h.get("daily"))
                .and_then(Value::as_array)
                .map(|d| {
                    d.iter()
                        .filter(|r| {
                            r.get("date")
                                .and_then(Value::as_str)
                                .is_some_and(|x| x >= start.as_str() && x <= end.as_str())
                        })
                        .collect()
                })
                .unwrap_or_default()
        });
        if let (Some((start, end)), Some(live)) = (&range, day)
            && live >= start.as_str()
            && live <= end.as_str()
            && !selected.as_ref().is_some_and(|s| s.iter().any(|r| r.get("date").and_then(Value::as_str) == Some(live)))
        {
            return (None, None);
        }
        match selected {
            Some(s) if !s.is_empty() => s.into_iter().map(Some).collect(),
            _ => vec![None],
        }
    };
    let sum = |field: &str| {
        if !rows.is_empty() && rows.iter().all(|r| opt_num(r.and_then(|r| r.get(field))).is_some()) {
            Some(rows.iter().map(|r| num(r.and_then(|r| r.get(field))).max(0.0)).sum())
        } else {
            None
        }
    };
    (sum("activeTimeMs"), sum("messages"))
}

/// `summarize(record)`: the three periods; sessions come from the typed
/// snapshot when the caller has it (the local Agent).
pub fn summarize(record: &Value, local: Option<&UsageSummary>) -> [Option<PeriodView>; 3] {
    std::array::from_fn(|i| {
        let key = PERIODS[i];
        let period = record.get(key).filter(|p| p.is_object())?;
        let (active_time_ms, messages) = activity(record, key);
        let typed = local.map(|s| match i {
            0 => &s.today,
            1 => &s.month,
            _ => &s.all_time,
        });
        Some(PeriodView {
            total: num(period.get("totalTokens")),
            cost: opt_num(period.get("costUsd")),
            unpriced: num(period.get("unpricedTokens")),
            components: token_anatomy(period),
            active_time_ms,
            messages,
            sessions: typed.map(recent_sessions).unwrap_or_default(),
            tools: tool_rows(period),
            models: model_rows(period),
            day: if key == "today" {
                record.pointer("/periodWindows/today/key").and_then(Value::as_str).map(String::from)
            } else {
                None
            },
        })
    })
}

/// An activity line.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Event {
    pub time: String,
    pub message: String,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub dim: bool,
}

impl Event {
    pub fn message(message: &str) -> Event {
        Event { message: message.into(), ..Default::default() }
    }
}

/// `usageEvent(previous, current)`: only consecutive scans of one day are
/// evidence of new usage from a particular tool.
pub fn usage_event(previous: Option<&PeriodView>, current: Option<&PeriodView>) -> Option<Event> {
    let (Some(previous), Some(current)) = (previous, current.filter(|c| c.day.is_some())) else {
        return Some(Event::message("Local usage updated"));
    };
    if previous.day != current.day {
        return Some(Event::message("Local usage updated"));
    }
    let delta = current.total - previous.total;
    if delta == 0.0 {
        return None;
    }
    if delta < 0.0 {
        return Some(Event::message("Local totals revised"));
    }
    let before: BTreeMap<Option<&str>, f64> = previous.tools.iter().map(|t| (t.id.as_deref(), t.tokens)).collect();
    let changes: Vec<&Item> =
        current.tools.iter().filter(|t| t.tokens != before.get(&t.id.as_deref()).copied().unwrap_or(0.0)).collect();
    let single = changes.len() == 1
        && changes[0].id.is_some()
        && changes[0].tokens - before.get(&changes[0].id.as_deref()).copied().unwrap_or(0.0) == delta;
    Some(Event {
        icon: Some("↑".into()),
        color: if single { changes[0].color.clone() } else { None },
        message: format!(
            "{}  +{} tokens",
            if single { changes[0].label.as_str() } else { "Today" },
            tm_core::format::number(delta as u64)
        ),
        ..Default::default()
    })
}

/// One quota row.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitRow {
    pub label: String,
    pub color: Option<String>,
    pub window: String,
    pub left: f64,
    /// Reset time (epoch ms), when known.
    pub resets_at: Option<i64>,
}

/// `limitRows(limits)`: percentage quotas only; account names never reach
/// the terminal.
pub fn limit_rows(limits: Option<&LimitsSummary>) -> Vec<LimitRow> {
    use tm_core::limits::model::{LimitStatus, WindowMetric};
    let mut rows = Vec::new();
    for provider in limits.map(|l| l.providers.as_slice()).unwrap_or_default() {
        if !matches!(provider.status, LimitStatus::Ok | LimitStatus::RateLimited) {
            continue;
        }
        for window in &provider.windows {
            let Some(remaining) = window.remaining_percent.filter(|_| window.show_meter) else { continue };
            if tm_core::limits::display::is_credits_window(window) || window.metric == Some(WindowMetric::Spend) {
                continue;
            }
            let label = tm_core::limits::catalog::provider_label(&provider.provider);
            rows.push(LimitRow {
                label: if label.is_empty() { printable(&provider.provider) } else { label.to_string() },
                color: tool_color(Some(&provider.provider)),
                window: printable(&tm_core::limits::display::window_label(&provider.provider, window, "Quota")),
                left: remaining.clamp(0.0, 100.0),
                resets_at: window
                    .resets_at
                    .as_deref()
                    .and_then(|r| chrono::DateTime::parse_from_rfc3339(r).ok())
                    .map(|d| d.timestamp_millis()),
            });
        }
    }
    rows
}

/// The trend chart's series.
#[derive(Debug, Clone, PartialEq)]
pub struct Trend {
    pub days: Vec<f64>,
    pub months: Vec<f64>,
    /// The last day (UTC midnight, epoch ms).
    pub end: i64,
}

fn day_ms(day: &str) -> Option<i64> {
    chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .ok()
        .map(|d| d.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc().timestamp_millis())
}

/// `trend(history, day, live)`: a stable 30-day / 12-month scale including
/// the live day and month.
pub fn trend(history: Option<&Value>, day: &str, live: &Value) -> Option<Trend> {
    let daily_rows = history.and_then(|h| h.get("daily")).and_then(Value::as_array).filter(|d| !d.is_empty())?;
    let end = day_ms(day).filter(|_| day.len() == 10)?;
    let daily: BTreeMap<&str, f64> =
        daily_rows.iter().filter_map(|e| Some((e.get("date")?.as_str()?, num(e.get("tokens"))))).collect();
    let monthly: BTreeMap<&str, f64> = history
        .and_then(|h| h.get("monthly"))
        .and_then(Value::as_array)
        .map(|m| m.iter().filter_map(|e| Some((e.get("month")?.as_str()?, num(e.get("tokens"))))).collect())
        .unwrap_or_default();
    let mut days: Vec<f64> = (0..30)
        .map(|i| {
            let key = chrono::DateTime::from_timestamp_millis(end - (29 - i) * 86_400_000)
                .map(|d| d.format("%Y-%m-%d").to_string())
                .unwrap_or_default();
            daily.get(key.as_str()).copied().unwrap_or(0.0)
        })
        .collect();
    let year: i32 = day[0..4].parse().ok()?;
    let month: i32 = day[5..7].parse().ok()?;
    let mut months: Vec<f64> = (0..12)
        .map(|i| {
            // `Date.UTC(year, month - 12 + i)`: zero-based month index.
            let index = year * 12 + (month - 12 + i);
            let key = format!("{:04}-{:02}", index.div_euclid(12), index.rem_euclid(12) + 1);
            monthly.get(key.as_str()).copied().unwrap_or(0.0)
        })
        .collect();
    days[29] = days[29].max(num(live.pointer("/today/totalTokens")));
    months[11] = months[11].max(num(live.pointer("/month/totalTokens")));
    (days.iter().any(|v| *v != 0.0) || months.iter().any(|v| *v != 0.0)).then_some(Trend { days, months, end })
}

/// `localDay(now)`.
pub fn local_day(now: chrono::DateTime<chrono::Local>) -> String {
    now.format("%Y-%m-%d").to_string()
}

/// A device in the Hub's fleet.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceView {
    pub id: String,
    /// `live`, `idle` or `offline`.
    pub status: &'static str,
    pub system: String,
    pub detail: Vec<String>,
    /// Last upload (epoch ms; NaN-like `None` when unknown).
    pub time: Option<i64>,
    pub day: Option<String>,
    pub periods: [PeriodView; 3],
}

fn parse_time(value: Option<&Value>) -> Option<i64> {
    value
        .and_then(Value::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
}

/// `deviceStatus(device, now)`: a closed laptop is idle; only a day of
/// silence reads as offline.
fn device_status(device: &Value, now: i64) -> &'static str {
    if device.get("stale") != Some(&Value::Bool(true)) {
        return "live";
    }
    let at = parse_time(device.get("receivedAt")).or_else(|| parse_time(device.get("updatedAt")));
    match at {
        Some(t) if now - t < 86_400_000 => "idle",
        _ => "offline",
    }
}

/// The Hub view's data.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HubSnapshot {
    pub devices: Vec<DeviceView>,
    pub periods: [Option<PeriodView>; 3],
    pub trend: Option<Trend>,
}

/// `hubSnapshot(stats, now)`.
pub fn hub_snapshot(stats: &Value, now: i64) -> HubSnapshot {
    let devices = stats
        .get("devices")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|device| {
                    let platform = printable(device.get("platform").and_then(Value::as_str).unwrap_or(""));
                    let (os, arch) = match platform.split_once('-') {
                        Some((p, a)) => (p.to_string(), Some(a.split('-').next().unwrap_or(a).to_string())),
                        None => (platform.clone(), None),
                    };
                    let os_name = printable(device.get("osName").and_then(Value::as_str).unwrap_or(""));
                    let system = if !os_name.is_empty() {
                        os_name
                    } else {
                        match os.as_str() {
                            "darwin" => "macOS".into(),
                            "win32" => "Windows".into(),
                            "linux" => "Linux".into(),
                            "" => "—".into(),
                            other => other.to_string(),
                        }
                    };
                    let mut detail = Vec::new();
                    let os_version = printable(device.get("osVersion").and_then(Value::as_str).unwrap_or(""));
                    if !os_version.is_empty() {
                        detail.push(os_version);
                    }
                    if let Some(a) = arch.filter(|a| !a.is_empty()) {
                        detail.push(a);
                    }
                    if let Some(v) = device.get("agentVersion").and_then(Value::as_str).filter(|v| !v.is_empty()) {
                        detail.push(format!("v{}", printable(v)));
                    }
                    let periods = std::array::from_fn(|i| {
                        let key = PERIODS[i];
                        match device.pointer(&format!("/periods/{key}")).filter(|p| p.is_object()) {
                            Some(period) if !tm_sync::aggregate::is_period_expired(device, key, now) => PeriodView {
                                total: num(period.get("totalTokens")),
                                cost: opt_num(period.get("costUsd")),
                                unpriced: num(period.get("unpricedTokens")),
                                tools: tool_rows(period),
                                models: model_rows(period),
                                ..Default::default()
                            },
                            _ => PeriodView::default(),
                        }
                    });
                    DeviceView {
                        id: printable(device.get("deviceId").and_then(Value::as_str).unwrap_or("")),
                        status: device_status(device, now),
                        system,
                        detail,
                        time: parse_time(device.get("receivedAt")).or_else(|| parse_time(device.get("updatedAt"))),
                        day: device.pointer("/periodWindows/today/key").and_then(Value::as_str).map(String::from),
                        periods,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let empty = Value::Object(Default::default());
    let periods_value = stats.get("periods").unwrap_or(&empty);
    let today = local_day(
        chrono::DateTime::from_timestamp_millis(now)
            .map(|d| d.with_timezone(&chrono::Local))
            .unwrap_or_else(chrono::Local::now),
    );
    HubSnapshot {
        devices,
        periods: summarize(periods_value, None),
        trend: trend(stats.get("historyPreview"), &today, periods_value),
    }
}

/// `hubEvents(previous, current)`: arrivals, returns, silences and same-day
/// growth, at most one line per device and refresh.
pub fn hub_events(previous: &[DeviceView], current: &[DeviceView]) -> Vec<Event> {
    let before: BTreeMap<&str, &DeviceView> = previous.iter().map(|d| (d.id.as_str(), d)).collect();
    let mut events = Vec::new();
    for device in current {
        let event = |icon: &str, message: String, dim: bool| Event {
            icon: Some(icon.into()),
            message,
            dim,
            ..Default::default()
        };
        match before.get(device.id.as_str()) {
            None => events.push(event("+", format!("{} joined", device.id), false)),
            Some(old) if old.status != "live" && device.status == "live" => {
                events.push(event("●", format!("{} is back", device.id), false))
            }
            Some(old) if old.status == "live" && device.status != "live" => {
                events.push(event("○", format!("{} went quiet", device.id), true))
            }
            Some(old)
                if device.day.is_some() && device.day == old.day && device.periods[0].total > old.periods[0].total =>
            {
                events.push(event(
                    "↑",
                    format!(
                        "{}  +{} tokens",
                        device.id,
                        tm_core::format::number((device.periods[0].total - old.periods[0].total) as u64)
                    ),
                    false,
                ))
            }
            _ => {}
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn rows_and_names() {
        let period = json!({"totalTokens": 100, "clients": {"claude": 60, "codex": 30}, "models": {"claude-opus-4-1": 60, "gpt-5": 30, "unknown": 10}});
        let tools = tool_rows(&period);
        assert_eq!(tools.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(), ["Claude", "Codex", "Unclassified"]);
        let models = model_rows(&period);
        assert_eq!(models[0].label, "Claude Opus 4.1");
        assert_eq!(models[1].label, "GPT-5");
        assert_eq!(model_name("gemini-2.5-pro"), "Gemini 2.5 Pro");
        assert_eq!(printable("a\u{1b}[2Jb\u{200b}"), "a[2Jb");
    }

    #[test]
    fn usage_events() {
        let p = |total: f64, claude: f64| PeriodView {
            total,
            day: Some("2026-01-01".into()),
            tools: vec![Item {
                id: Some("claude".into()),
                label: "Claude".into(),
                tokens: claude,
                color: Some("#cc7c5e".into()),
            }],
            ..Default::default()
        };
        assert_eq!(usage_event(None, Some(&p(1.0, 1.0))).unwrap().message, "Local usage updated");
        assert_eq!(usage_event(Some(&p(1.0, 1.0)), Some(&p(1.0, 1.0))), None);
        assert_eq!(usage_event(Some(&p(1.0, 1.0)), Some(&p(1201.0, 1201.0))).unwrap().message, "Claude  +1,200 tokens");
        assert_eq!(usage_event(Some(&p(5.0, 5.0)), Some(&p(1.0, 1.0))).unwrap().message, "Local totals revised");
    }

    #[test]
    fn trend_series() {
        let history =
            json!({"daily": [{"date": "2026-03-01", "tokens": 5}], "monthly": [{"month": "2026-02", "tokens": 9}]});
        let t = trend(Some(&history), "2026-03-02", &json!({"today": {"totalTokens": 7}, "month": {"totalTokens": 3}}))
            .unwrap();
        assert_eq!((t.days[28], t.days[29]), (5.0, 7.0));
        assert_eq!((t.months[10], t.months[11]), (9.0, 3.0));
    }
}
