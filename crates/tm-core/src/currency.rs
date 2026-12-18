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
}
