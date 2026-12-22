//! Codex reset forecast (`electron/providers/codex/resetForecast.js`): the
//! third-party `codex-resets.com` status, normalized from its loose JSON and
//! cached (15 minutes, 30 seconds after a failure, never past an active
//! signal's expiry). Opt-in (`codexResetForecastEnabled`); no credentials are
//! sent (`credentials: 'omit'`) and redirects fail the request.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};
use tm_core::limits::util::{iso_from_ms, now_ms, parse_iso_ms};

use crate::error::ProbeError;
use crate::http::{HttpClient, Request, Transport};

pub const PAGE_URL: &str = "https://codex-resets.com/";
pub const STATUS_URL: &str = "https://codex-resets.com/api/v1/status";
const DEFAULT_CACHE_MS: i64 = 15 * 60 * 1000;
const DEFAULT_ERROR_CACHE_MS: i64 = 30 * 1000;
const DEFAULT_TIMEOUT_MS: u64 = 6 * 1000;

/// `status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ForecastStatus {
    Scheduled,
    Active,
    Inactive,
    #[default]
    Unavailable,
}

/// `errorKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForecastErrorKind {
    InvalidResponse,
    Request,
}

/// One forecast reading (`normalizeCodexResetForecast` plus the client's
/// cache fields).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CodexResetForecast {
    pub status: ForecastStatus,
    pub chance_percent: Option<f64>,
    pub predicted_at: String,
    pub expires_at: String,
    pub observed_at: String,
    pub source_author: String,
    pub scheduled_for: String,
    pub scheduled_announced_at: String,
    pub scheduled_reset_type: String,
    pub latest_reset_at: String,
    pub latest_reset_type: String,
    pub checked_at: String,
    /// Served from the last good reading after a failed request.
    pub stale: bool,
    pub error: Option<String>,
    pub error_kind: Option<ForecastErrorKind>,
    pub retry_after_ms: Option<i64>,
}

impl CodexResetForecast {
    /// `codexResetForecastExpired`.
    pub fn expired(&self, now: i64) -> bool {
        self.status == ForecastStatus::Active && parse_iso_ms(&self.expires_at).is_some_and(|at| at <= now)
    }
}

/// `firstDefined`: not null / undefined / `''`.
fn first_defined<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    values.iter().flatten().copied().find(|v| !v.is_null() && v.as_str() != Some(""))
}

/// `objectValue`: the first plain object.
fn object_value<'a>(values: &[Option<&'a Value>]) -> &'a Map<String, Value> {
    static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    values.iter().flatten().find_map(|v| v.as_object()).unwrap_or_else(|| EMPTY.get_or_init(Map::new))
}

fn finite_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) => {
            let t = s.trim();
            let t2 = t.strip_prefix(['+', '-']).unwrap_or(t);
            let valid = !t2.is_empty()
                && t2.chars().all(|c| c.is_ascii_digit() || c == '.')
                && t2.matches('.').count() <= 1
                && t2 != "."
                && !t2.ends_with('.');
            valid.then(|| t.parse::<f64>().ok()).flatten().filter(|v| v.is_finite())
        }
        _ => None,
    }
}

fn finite_percent(value: Option<&Value>) -> Option<f64> {
    finite_number(value).filter(|n| (0.0..=100.0).contains(n))
}

fn finite_ratio_percent(value: Option<&Value>) -> Option<f64> {
    finite_number(value).filter(|n| (0.0..=1.0).contains(n)).map(|n| n * 100.0)
}

fn optional_boolean(value: Option<&Value>) -> Option<bool> {
    match value? {
        Value::Null => None,
        Value::Bool(b) => Some(*b),
        Value::Number(n) if n.as_f64() == Some(1.0) => Some(true),
        Value::Number(n) if n.as_f64() == Some(0.0) => Some(false),
        other => {
            let text = match other {
                Value::String(s) => s.trim().to_lowercase(),
                v => v.to_string().to_lowercase(),
            };
            match text.as_str() {
                "" => None,
                "true" | "active" | "open" | "yes" => Some(true),
                "false" | "inactive" | "closed" | "no" => Some(false),
                _ => None,
            }
        }
    }
}

/// `isoDate`.
fn iso_date(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) if !s.is_empty() => parse_iso_ms(s).map(iso_from_ms).unwrap_or_default(),
        Some(Value::Number(n)) => {
            n.as_f64().filter(|v| v.is_finite()).map(|v| iso_from_ms(v as i64)).unwrap_or_default()
        }
        _ => String::new(),
    }
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

fn reset_type(value: Option<&Value>) -> String {
    let t = text(value).trim().to_lowercase();
    if t == "banked" || t == "regular" { t } else { String::new() }
}

/// `forecastAtTime`: an expired active signal reads as inactive.
fn forecast_at_time(mut forecast: CodexResetForecast, now: i64) -> CodexResetForecast {
    if forecast.expired(now) {
        forecast.status = ForecastStatus::Inactive;
    }
    forecast
}

/// `cacheDurationForForecast`.
fn cache_duration(forecast: Option<&CodexResetForecast>, now: i64, maximum: i64) -> i64 {
    match forecast {
        Some(f) if f.status == ForecastStatus::Active => match parse_iso_ms(&f.expires_at) {
            Some(at) => maximum.min((at - now).max(0)),
            None => maximum,
        },
        _ => maximum,
    }
}

/// `normalizeCodexResetForecast`.
pub fn normalize(payload: &Value, checked_at: &str, now: i64) -> CodexResetForecast {
    let unavailable = CodexResetForecast { checked_at: checked_at.to_string(), ..Default::default() };
    let Some(payload_obj) = payload.as_object() else { return unavailable };
    let g = |o: &'static str| payload_obj.get(o);
    let data = object_value(&[g("data"), Some(payload)]);
    let d = |k: &str| data.get(k);
    let scheduled =
        object_value(&[d("scheduledReset"), d("scheduled_reset"), g("scheduledReset"), g("scheduled_reset")]);
    let s = |k: &str| scheduled.get(k);
    let has_scheduled = text(s("status")).trim().eq_ignore_ascii_case("scheduled");
    let scheduled_for = iso_date(first_defined(&[s("scheduledFor"), s("scheduled_for")]));
    let scheduled_announced_at = iso_date(first_defined(&[s("announcedAt"), s("announced_at")]));
    let scheduled_reset_type = reset_type(first_defined(&[s("resetType"), s("reset_type")]));
    let no_watch = [data, payload_obj].iter().any(|c| {
        matches!(c.get("activeWatch"), Some(Value::Null)) || matches!(c.get("active_watch"), Some(Value::Null))
    });
    let watch = object_value(&[
        d("activeWatch"),
        d("active_watch"),
        d("watch"),
        d("resetWatch"),
        d("reset_watch"),
        d("forecast"),
        d("prediction"),
        g("activeWatch"),
        g("active_watch"),
        g("forecast"),
        g("prediction"),
    ]);
    let w = |k: &str| watch.get(k);
    let watch_value = Value::Object(watch.clone());
    let forecast = object_value(&[w("forecast"), w("prediction"), Some(&watch_value)]);
    let f = |k: &str| forecast.get(k);
    let watch_source = object_value(&[
        w("source"),
        w("signal"),
        w("sourcePost"),
        w("source_post"),
        w("sourceTweet"),
        w("source_tweet"),
        f("source"),
        d("source"),
    ]);
    let scheduled_source = object_value(&[s("source")]);
    let source = if has_scheduled { scheduled_source } else { watch_source };
    let src = |k: &str| source.get(k);
    let explicitly_active =
        optional_boolean(first_defined(&[w("active"), w("isActive"), w("is_active"), w("status"), f("active")]));
    let chance_percent = finite_percent(first_defined(&[
        f("resetChancePercent"),
        f("reset_chance_percent"),
        f("chancePercent"),
        f("chance_percent"),
        f("probabilityPercent"),
        f("probability_percent"),
        f("percentage"),
    ]))
    .or_else(|| {
        finite_ratio_percent(first_defined(&[
            f("probability"),
            f("probability48h"),
            f("probability_48h"),
            f("chance"),
            f("confidence"),
            f("score"),
            d("forecastProbability"),
            d("forecast_probability"),
        ]))
    });
    let predicted_at = iso_date(first_defined(&[
        f("predictedAt"),
        f("predicted_at"),
        f("expectedAt"),
        f("expected_at"),
        f("targetAt"),
        f("target_at"),
        f("predictedFor"),
        f("predicted_for"),
        f("expectedResetAt"),
        f("expected_reset_at"),
        f("deadline"),
        f("until"),
        f("by"),
    ]));
    let expires_at = iso_date(first_defined(&[
        f("validUntil"),
        f("valid_until"),
        f("expiresAt"),
        f("expires_at"),
        w("validUntil"),
        w("valid_until"),
        w("expiresAt"),
        w("expires_at"),
    ]));
    let observed_at = iso_date(first_defined(&[
        src("observedAt"),
        src("observed_at"),
        src("createdAt"),
        src("created_at"),
        src("publishedAt"),
        src("published_at"),
        src("postedAt"),
        src("posted_at"),
        src("timestamp"),
        w("observedAt"),
        w("observed_at"),
        f("observedAt"),
        f("observed_at"),
    ]));
    let latest = first_defined(&[
        d("latestReset"),
        d("latest_reset"),
        d("latestResetAt"),
        d("latest_reset_at"),
        d("lastReset"),
        d("last_reset"),
        d("lastResetAt"),
        d("last_reset_at"),
        g("latestReset"),
        g("latest_reset"),
        g("lastReset"),
        g("last_reset"),
    ]);
    let latest_record = object_value(&[latest]);
    let l = |k: &str| latest_record.get(k);
    let latest_reset_at = iso_date(first_defined(&[
        latest.filter(|v| !v.is_object()),
        l("resetAt"),
        l("reset_at"),
        l("occurredAt"),
        l("occurred_at"),
        l("announcedAt"),
        l("announced_at"),
        l("createdAt"),
        l("created_at"),
        l("timestamp"),
        l("date"),
        l("at"),
    ]));
    let latest_reset_type = reset_type(first_defined(&[l("resetType"), l("reset_type")]));
    let author_value = first_defined(&[
        src("authorHandle"),
        src("author_handle"),
        src("author").filter(|v| v.is_string()),
        src("handle"),
        src("username"),
    ]);
    let source_author: String = text(author_value).trim().chars().take(80).collect();
    let has_prediction = chance_percent.is_some() || !predicted_at.is_empty();
    let strong = text(w("level")).trim().eq_ignore_ascii_case("strong");
    let recognized = has_scheduled || no_watch || explicitly_active.is_some() || has_prediction || strong;
    if !recognized {
        return CodexResetForecast { observed_at, source_author, latest_reset_at, latest_reset_type, ..unavailable };
    }
    let active = if no_watch { false } else { explicitly_active.unwrap_or(has_prediction || strong) };
    let status = if has_scheduled {
        ForecastStatus::Scheduled
    } else if active {
        ForecastStatus::Active
    } else {
        ForecastStatus::Inactive
    };
    let reading = CodexResetForecast {
        status,
        chance_percent,
        predicted_at,
        expires_at,
        observed_at,
        source_author,
        scheduled_for: if has_scheduled { scheduled_for } else { String::new() },
        scheduled_announced_at: if has_scheduled { scheduled_announced_at } else { String::new() },
        scheduled_reset_type: if has_scheduled { scheduled_reset_type } else { String::new() },
        latest_reset_at,
        latest_reset_type,
        checked_at: checked_at.to_string(),
        ..Default::default()
    };
    forecast_at_time(reading, now)
}

#[derive(Default)]
struct Cache {
    value: Option<CodexResetForecast>,
    until: i64,
    last_good: Option<CodexResetForecast>,
}

/// `createCodexResetForecastClient`.
#[derive(Clone)]
pub struct ForecastClient {
    transport: Arc<dyn Transport>,
    endpoint: String,
    cache: Arc<Mutex<Cache>>,
}

impl Default for ForecastClient {
    fn default() -> Self {
        Self::new(Arc::new(HttpClient::for_env(&crate::process_env())), STATUS_URL)
    }
}

impl ForecastClient {
    pub fn new(transport: Arc<dyn Transport>, endpoint: &str) -> Self {
        ForecastClient { transport, endpoint: endpoint.to_string(), cache: Arc::default() }
    }

    fn fetch(&self) -> Result<Value, ProbeError> {
        let request = Request::get(&self.endpoint)
            .header("Accept", "application/json")
            .header(
                "User-Agent",
                format!("TokenMonitor/{} (+https://github.com/Javis603/token-monitor)", env!("CARGO_PKG_VERSION")),
            )
            .timeout_ms(DEFAULT_TIMEOUT_MS)
            .error_on_redirect();
        let response = self.transport.execute(&request, Duration::from_millis(DEFAULT_TIMEOUT_MS))?;
        if !response.ok() {
            return Err(ProbeError::unavailable(format!("HTTP {}", response.status)));
        }
        response.json()
    }

    /// `getForecast({ force })`: blocking; call off the UI thread.
    pub fn get(&self, force: bool) -> CodexResetForecast {
        let now = now_ms();
        {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if !force
                && let Some(value) = &cache.value
                && now < cache.until
            {
                return value.clone();
            }
        }
        let result = self.fetch();
        let at = now_ms();
        let checked_at = iso_from_ms(at);
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let failure = match result {
            Ok(payload) => {
                let normalized = normalize(&payload, &checked_at, at);
                if normalized.status != ForecastStatus::Unavailable {
                    let ms = cache_duration(Some(&normalized), at, DEFAULT_CACHE_MS);
                    let value = CodexResetForecast { retry_after_ms: Some(ms), ..normalized };
                    cache.last_good = Some(value.clone());
                    cache.until = at + ms;
                    cache.value = Some(value.clone());
                    return value;
                }
                ("Unrecognized forecast response".to_string(), ForecastErrorKind::InvalidResponse)
            }
            Err(error) => (error.message.clone(), ForecastErrorKind::Request),
        };
        let fallback = cache.last_good.clone().map(|f| forecast_at_time(f, at));
        let retry = cache_duration(fallback.as_ref(), at, DEFAULT_ERROR_CACHE_MS);
        let value = match fallback {
            Some(f) => CodexResetForecast {
                stale: true,
                checked_at,
                error: Some(failure.0),
                error_kind: Some(failure.1),
                retry_after_ms: Some(retry),
                ..f
            },
            None => CodexResetForecast {
                checked_at,
                error: Some(failure.0),
                error_kind: Some(failure.1),
                retry_after_ms: Some(retry),
                ..Default::default()
            },
        };
        cache.until = at + retry;
        cache.value = Some(value.clone());
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use serde_json::json;

    #[test]
    fn normalizes_watch_and_schedule() {
        let now = parse_iso_ms("2026-01-01T00:00:00Z").unwrap();
        let active = normalize(
            &json!({ "data": { "activeWatch": { "level": "strong", "forecast": { "probability": 0.42,
                "validUntil": "2026-01-02T00:00:00Z" }, "source": { "authorHandle": "@someone",
                "observedAt": "2025-12-31T23:00:00Z" } }, "latestReset": { "resetAt": "2025-12-20T00:00:00Z", "resetType": "banked" } } }),
            "2026-01-01T00:00:00.000Z",
            now,
        );
        assert_eq!(active.status, ForecastStatus::Active);
        assert_eq!(active.chance_percent, Some(42.0));
        assert_eq!(active.source_author, "@someone");
        assert_eq!(active.latest_reset_type, "banked");
        let expired =
            normalize(&json!({ "activeWatch": { "active": true, "expiresAt": "2025-12-01T00:00:00Z" } }), "x", now);
        assert_eq!(expired.status, ForecastStatus::Inactive);
        let none = normalize(&json!({ "activeWatch": null }), "x", now);
        assert_eq!(none.status, ForecastStatus::Inactive);
        let scheduled = normalize(
            &json!({ "scheduledReset": { "status": "scheduled", "scheduledFor": "2026-01-03T00:00:00Z", "resetType": "regular" } }),
            "x",
            now,
        );
        assert_eq!(scheduled.status, ForecastStatus::Scheduled);
        assert_eq!(scheduled.scheduled_reset_type, "regular");
        assert_eq!(normalize(&json!({ "hello": 1 }), "x", now).status, ForecastStatus::Unavailable);
    }

    #[test]
    fn client_caches_and_falls_back() {
        let transport = FixtureTransport::new();
        transport.respond(STATUS_URL, Ok(Response::new(200, vec![], br#"{"activeWatch":null}"#.to_vec())));
        transport.respond(STATUS_URL, Ok(Response::new(503, vec![], b"".to_vec())));
        let client = ForecastClient::new(transport.clone(), STATUS_URL);
        let first = client.get(false);
        assert_eq!(first.status, ForecastStatus::Inactive);
        assert_eq!(first.retry_after_ms, Some(DEFAULT_CACHE_MS));
        let failed = client.get(true);
        assert!(failed.stale && failed.error.is_some());
        assert_eq!(failed.status, ForecastStatus::Inactive);
        assert_eq!(failed.retry_after_ms, Some(DEFAULT_ERROR_CACHE_MS));
    }
}
