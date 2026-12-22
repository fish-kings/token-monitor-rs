//! Display currency for costs (upstream `src/shared/currency.js`).
//!
//! Costs are stored in USD. The widget converts them with a per-currency rate
//! (a manual override, the cached live rate, or the built-in floor below) and
//! formats them with the currency's symbol. The active currency is process
//! wide, like upstream's `configureRates` overlay, so every cost label in the
//! app follows the setting without threading it through each view.

use std::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Currency {
    pub code: &'static str,
    pub symbol: &'static str,
    /// Built-in USD → currency rate (`CURRENCY_RATES[code].rate`).
    pub rate: f64,
    pub fraction_digits: u8,
}

/// `CURRENCY_RATES`: USD first, then alphabetical (the settings select order).
pub const CURRENCIES: &[Currency] = &[
    Currency { code: "USD", symbol: "$", rate: 1.0, fraction_digits: 2 },
    Currency { code: "AUD", symbol: "A$", rate: 1.44, fraction_digits: 2 },
    Currency { code: "BRL", symbol: "R$", rate: 5.51, fraction_digits: 2 },
    Currency { code: "CAD", symbol: "CA$", rate: 1.41, fraction_digits: 2 },
    Currency { code: "CHF", symbol: "CHF ", rate: 0.82, fraction_digits: 2 },
    Currency { code: "CNY", symbol: "¥", rate: 6.8, fraction_digits: 2 },
    Currency { code: "EUR", symbol: "€", rate: 0.89, fraction_digits: 2 },
    Currency { code: "GBP", symbol: "£", rate: 0.74, fraction_digits: 2 },
    Currency { code: "HKD", symbol: "HK$", rate: 7.8, fraction_digits: 2 },
    Currency { code: "INR", symbol: "₹", rate: 93.62, fraction_digits: 2 },
    Currency { code: "JPY", symbol: "JP¥", rate: 158.0, fraction_digits: 0 },
    Currency { code: "KRW", symbol: "₩", rate: 1380.0, fraction_digits: 0 },
    Currency { code: "SGD", symbol: "S$", rate: 1.28, fraction_digits: 2 },
    Currency { code: "TRY", symbol: "₺", rate: 51.03, fraction_digits: 2 },
    Currency { code: "TWD", symbol: "NT$", rate: 31.5, fraction_digits: 2 },
];

pub fn currency(code: &str) -> &'static Currency {
    CURRENCIES.iter().find(|c| c.code == normalize(code)).unwrap_or(&CURRENCIES[0])
}

/// `normalizeCurrency`: a known code (case-insensitive) or USD.
pub fn normalize(code: &str) -> &'static str {
    let code = code.trim().to_ascii_uppercase();
    CURRENCIES.iter().find(|c| c.code == code).map(|c| c.code).unwrap_or("USD")
}

/// `isValidRate`
pub fn is_valid_rate(rate: f64) -> bool {
    rate.is_finite() && rate > 0.0
}

/// `resolveEffectiveRates` for one code: override > fetched > built-in.
pub fn effective_rate(code: &str, override_rate: Option<f64>, fetched: Option<f64>) -> f64 {
    override_rate.filter(|r| is_valid_rate(*r)).or(fetched.filter(|r| is_valid_rate(*r))).unwrap_or(currency(code).rate)
}

/// `convertUsd`: rounded to six decimals like upstream's `toFixed(6)`.
pub fn convert_usd(value: f64, rate: f64) -> f64 {
    let amount = if value.is_finite() { value } else { 0.0 };
    ((amount * rate) * 1e6).round() / 1e6
}

/// `fractionDigitsFor`
fn fraction_digits_for(amount: f64, currency: &Currency) -> usize {
    if currency.fraction_digits == 0 {
        0
    } else if currency.code == "USD" {
        if amount.abs() >= 10.0 { 2 } else { 4 }
    } else if amount.abs() >= 1.0 {
        2
    } else {
        4
    }
}

/// `formatCurrencyFromUsd(value, code)` with an explicit rate.
pub fn format_from_usd(value: f64, code: &str, rate: f64) -> String {
    let currency = currency(code);
    let amount = convert_usd(value, rate);
    let digits = fraction_digits_for(amount, currency);
    format!("{}{amount:.digits$}", currency.symbol)
}

/// `formatRate`: two decimals from 1, four below, trailing zeros trimmed
/// (`31.6749…` → `31.67`).
pub fn format_rate(rate: f64) -> String {
    if !rate.is_finite() {
        return String::new();
    }
    let digits = if rate >= 1.0 { 2 } else { 4 };
    let text = format!("{rate:.digits$}");
    let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
    text.to_string()
}

static ACTIVE: RwLock<(&str, f64)> = RwLock::new(("USD", 1.0));

/// Select the display currency and its effective USD rate.
pub fn set_active(code: &str, rate: f64) {
    let code = normalize(code);
    let rate = if is_valid_rate(rate) { rate } else { currency(code).rate };
    if let Ok(mut active) = ACTIVE.write() {
        *active = (code, rate);
    }
}

/// The active `(code, rate)`.
pub fn active() -> (&'static str, f64) {
    ACTIVE.read().map(|a| *a).unwrap_or(("USD", 1.0))
}

/// Format a USD cost in the active currency.
pub fn format_active(value: f64) -> String {
    let (code, rate) = active();
    format_from_usd(value, code, rate)
}

// ---------------------------------------------------------------- live rates

/// `SOURCES` (`shared/exchangeRates.js`): tried in order.
pub const RATE_SOURCES: [&str; 2] = [
    "https://cdn.jsdelivr.net/npm/@fawazahmed0/currency-api@latest/v1/currencies/usd.json",
    "https://latest.currency-api.pages.dev/v1/currencies/usd.json",
];
/// The rewrite's rate cache in the shared data directory.
pub const RATE_CACHE_FILE: &str = "rs-exchange-rates.json";
/// The installed app's cache (`exchange-rates.json`), read-only seed.
pub const UPSTREAM_RATE_CACHE_FILE: &str = "exchange-rates.json";
/// `fetchRates` timeout per source.
pub const RATE_FETCH_TIMEOUT_MS: u64 = 8000;
/// `rateRefreshTimer`: re-check every six hours (fetches only when stale).
pub const RATE_REFRESH_INTERVAL_MS: u64 = 6 * 60 * 60 * 1000;

/// The cached live rates (`{ rates, date, source, fetchedAt }`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RateCache {
    pub rates: std::collections::BTreeMap<String, f64>,
    pub date: String,
    pub source: String,
    pub fetched_at: Option<i64>,
}

fn has_rate(rates: &std::collections::BTreeMap<String, f64>, code: &str) -> bool {
    rates.get(code).is_some_and(|r| is_valid_rate(*r))
}

impl RateCache {
    pub fn from_json(value: &serde_json::Value) -> Self {
        let rates = value
            .get("rates")
            .and_then(serde_json::Value::as_object)
            .map(|m| m.iter().filter_map(|(k, v)| v.as_f64().map(|r| (k.clone(), r))).collect())
            .unwrap_or_default();
        let text = |k: &str| value.get(k).and_then(serde_json::Value::as_str).unwrap_or("").to_string();
        Self {
            rates,
            date: text("date"),
            source: text("source"),
            fetched_at: value.get("fetchedAt").and_then(serde_json::Value::as_i64),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "rates": self.rates, "date": self.date, "source": self.source, "fetchedAt": self.fetched_at })
    }

    /// `isCacheStale`: incomplete, or neither today's (UTC) nor fetched in
    /// the last 24 h.
    pub fn is_stale(&self, now_ms: i64) -> bool {
        if !CURRENCIES.iter().all(|c| has_rate(&self.rates, c.code)) {
            return true;
        }
        if !self.date.is_empty() && self.date == today_utc(now_ms) {
            return false;
        }
        !self.fetched_at.is_some_and(|at| now_ms - at < 24 * 60 * 60 * 1000)
    }

    /// `cachedRateInfo`: `(source, date, fetchedAt)` when `code` has a rate.
    pub fn rate_info(&self, code: &str) -> Option<(&str, &str, Option<i64>)> {
        (!self.source.is_empty() && !self.date.is_empty() && has_rate(&self.rates, code)).then_some((
            self.source.as_str(),
            self.date.as_str(),
            self.fetched_at,
        ))
    }
}

/// `todayUtc`.
pub fn today_utc(now_ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(now_ms).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

/// `parseUsdRates`: every supported currency or nothing.
pub fn parse_usd_rates(json: &serde_json::Value) -> Option<std::collections::BTreeMap<String, f64>> {
    let usd = json.get("usd")?.as_object()?;
    let mut rates = std::collections::BTreeMap::new();
    for c in CURRENCIES {
        if c.code == "USD" {
            rates.insert("USD".to_string(), 1.0);
            continue;
        }
        let v = usd
            .get(&c.code.to_lowercase())
            .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
        if let Some(v) = v.filter(|v| is_valid_rate(*v)) {
            rates.insert(c.code.to_string(), v);
        }
    }
    CURRENCIES.iter().all(|c| has_rate(&rates, c.code)).then_some(rates)
}

/// `fetchRates`: the first source that answers with a complete payload.
/// `get(url)` performs the GET (8 s timeout) and returns the JSON body.
pub fn fetch_rates(get: &dyn Fn(&str) -> Result<serde_json::Value, String>, now_ms: i64) -> Result<RateCache, String> {
    let mut last = String::from("all exchange-rate sources failed");
    for url in RATE_SOURCES {
        match get(url) {
            Ok(json) => match parse_usd_rates(&json) {
                Some(rates) => {
                    let date = json.get("date").and_then(serde_json::Value::as_str).unwrap_or("").to_string();
                    return Ok(RateCache { rates, date, source: url.to_string(), fetched_at: Some(now_ms) });
                }
                None => last = "unexpected payload".into(),
            },
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// `readRateCache`: ours, else the installed app's (read-only).
pub fn read_rate_cache(data_dir: &std::path::Path) -> RateCache {
    for name in [RATE_CACHE_FILE, UPSTREAM_RATE_CACHE_FILE] {
        if let Some(v) = std::fs::read(data_dir.join(name)).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            return RateCache::from_json(&v);
        }
    }
    RateCache::default()
}

/// `refreshExchangeRates`: fetch when stale (or forced), write
/// `rs-exchange-rates.json`, and return the cache to apply. A failed fetch
/// keeps the last cache (silent, as upstream).
pub fn refresh_exchange_rates(
    data_dir: &std::path::Path,
    force: bool,
    now_ms: i64,
    get: &dyn Fn(&str) -> Result<serde_json::Value, String>,
) -> RateCache {
    let cache = read_rate_cache(data_dir);
    if !force && !cache.is_stale(now_ms) {
        return cache;
    }
    match fetch_rates(get, now_ms) {
        Ok(next) => {
            let path = data_dir.join(RATE_CACHE_FILE);
            let tmp = data_dir.join(format!(".{RATE_CACHE_FILE}.{}.tmp", std::process::id()));
            if std::fs::write(&tmp, next.to_json().to_string()).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
            next
        }
        Err(_) => cache,
    }
}

/// `resolveEffectiveRates`: per code, override > live > built-in.
pub fn resolve_effective_rates(
    live: &std::collections::BTreeMap<String, f64>,
    overrides: &serde_json::Map<String, serde_json::Value>,
) -> std::collections::BTreeMap<String, f64> {
    CURRENCIES
        .iter()
        .map(|c| {
            let o = overrides.get(c.code).and_then(serde_json::Value::as_f64);
            (c.code.to_string(), effective_rate(c.code, o, live.get(c.code).copied()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_currency_js() {
        assert_eq!(format_from_usd(18441.43, "USD", 1.0), "$18441.43");
        assert_eq!(format_from_usd(2.13364, "USD", 1.0), "$2.1336");
        assert_eq!(format_from_usd(2.0, "EUR", 0.89), "€1.78");
        assert_eq!(format_from_usd(0.5, "EUR", 0.89), "€0.4450");
        assert_eq!(format_from_usd(12.3, "JPY", 158.0), "JP¥1943");
        assert_eq!(format_from_usd(1.0, "CHF", 0.82), "CHF 0.8200");
        assert_eq!(format_from_usd(1.0, "nope", 1.0), "$1.0000");
    }

    #[test]
    fn normalizes_codes_and_rates() {
        assert_eq!(normalize(" twd "), "TWD");
        assert_eq!(normalize("xyz"), "USD");
        assert_eq!(effective_rate("EUR", Some(0.9), Some(0.8)), 0.9);
        assert_eq!(effective_rate("EUR", Some(0.0), Some(0.8)), 0.8);
        assert_eq!(effective_rate("EUR", None, Some(f64::NAN)), 0.89);
        assert_eq!(format_rate(31.67491), "31.67");
        assert_eq!(format_rate(0.873), "0.873");
        assert_eq!(format_rate(158.0), "158");
    }

    #[test]
    fn live_rates_parse_and_refresh_into_rs_cache() {
        let mut usd = serde_json::Map::new();
        for c in CURRENCIES {
            usd.insert(c.code.to_lowercase(), serde_json::json!(c.rate * 1.01));
        }
        let payload = serde_json::json!({ "date": "2026-12-23", "usd": usd });
        assert!(parse_usd_rates(&serde_json::json!({ "usd": { "eur": 0.9 } })).is_none());
        let dir = std::env::temp_dir().join(format!("tm-rates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let now = 1_798_000_000_000;
        let calls = std::cell::Cell::new(0);
        let get = |url: &str| {
            calls.set(calls.get() + 1);
            if url == RATE_SOURCES[0] { Err("HTTP 503".to_string()) } else { Ok(payload.clone()) }
        };
        let cache = refresh_exchange_rates(&dir, false, now, &get);
        assert_eq!(cache.source, RATE_SOURCES[1]);
        assert!(dir.join(RATE_CACHE_FILE).exists());
        assert!(!dir.join(UPSTREAM_RATE_CACHE_FILE).exists());
        // Fresh for 24 h: no second fetch.
        let again = refresh_exchange_rates(&dir, false, now + 1000, &get);
        assert_eq!((again.rates.len(), calls.get()), (CURRENCIES.len(), 2));
        assert!(again.is_stale(now + 25 * 60 * 60 * 1000));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
