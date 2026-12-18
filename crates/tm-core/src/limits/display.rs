//! Display-layer helpers shared by every surface that paints limits:
//! window names (`limits/windowLabels.js`), money (`limits/balanceDisplay.js`)
//! and what a window reads (`limits/windowText.js`).
//!
//! Nothing here is written onto the wire: a window with no label of its own
//! is real information ("unlabelled all-models weekly"), so defaults are
//! applied only when drawing.

use super::model::{LimitProvider, LimitWindow, WindowKind, WindowMetric};
use crate::compact::{self, Units};

// ---------------------------------------------------------------------------
// windowLabels.js
// ---------------------------------------------------------------------------

/// Vendors whose rolling window is published as "5-hour" rather than
/// "Session".
pub const FIVE_HOUR_WINDOW_PROVIDERS: [&str; 8] =
    ["alibaba", "antigravity", "cline", "commandcode", "kimi", "volcengine", "zai", "zaiteam"];

pub const MIMO_CONSOLE_PRODUCT: &str = "Console";
pub const MIMO_DESKTOP_MEMBERSHIP_PRODUCT: &str = "Desktop Membership";
const MIMO_LEGACY_MEMBERSHIP_PRODUCT: &str = "Membership";

/// `limitWindowKindLabel`: what a provider calls a window of `kind` that
/// carries no label.
pub fn window_kind_label(provider: &str, kind: WindowKind) -> &'static str {
    match kind {
        WindowKind::Session => {
            if FIVE_HOUR_WINDOW_PROVIDERS.contains(&provider.trim().to_lowercase().as_str()) {
                "5-hour"
            } else {
                "Session"
            }
        }
        WindowKind::Daily => "Daily",
        WindowKind::Weekly => "Weekly",
        WindowKind::Billing => "Monthly",
    }
}

/// `limitWindowLabel`: the window's own label, else its kind's name, else
/// `fallback`.
pub fn window_label(provider: &str, window: &LimitWindow, fallback: &str) -> String {
    let explicit = window.label.trim();
    if provider.trim().eq_ignore_ascii_case("cursor")
        && explicit == "Included usage"
        && matches!(window.kind, WindowKind::Weekly | WindowKind::Billing)
    {
        return window_kind_label(provider, window.kind).to_string();
    }
    if !explicit.is_empty() {
        return explicit.to_string();
    }
    let kind = window_kind_label(provider, window.kind);
    if kind.is_empty() { fallback.to_string() } else { kind.to_string() }
}

/// `mimoProductLabel`.
pub fn mimo_product_label(provider: &LimitProvider) -> &str {
    let label = provider.account_label.trim();
    if [MIMO_CONSOLE_PRODUCT, MIMO_DESKTOP_MEMBERSHIP_PRODUCT, MIMO_LEGACY_MEMBERSHIP_PRODUCT].contains(&label) {
        label
    } else {
        ""
    }
}

/// `isMimoMembershipProduct`.
pub fn is_mimo_membership_product(provider: &LimitProvider) -> bool {
    matches!(mimo_product_label(provider), MIMO_DESKTOP_MEMBERSHIP_PRODUCT | MIMO_LEGACY_MEMBERSHIP_PRODUCT)
}

// ---------------------------------------------------------------------------
// balanceDisplay.js
// ---------------------------------------------------------------------------

/// `normalizeCurrencyCode`: 3–8 ASCII letters, else USD.
pub fn normalize_currency_code(value: Option<&str>) -> String {
    let code = value.unwrap_or("").trim().to_uppercase();
    if (3..=8).contains(&code.len()) && code.chars().all(|c| c.is_ascii_uppercase()) { code } else { "USD".into() }
}

fn currency_symbol(code: &str) -> Option<&'static str> {
    match code {
        "CNY" => Some("¥"),
        "USD" => Some("$"),
        _ => None,
    }
}

/// `formatMoney`: `$12.40`, `¥3.00`, `EUR 5.00`; provider Credits are
/// points and render bare.
pub fn format_money(value: Option<f64>, currency: Option<&str>) -> String {
    let Some(number) = value.filter(|v| v.is_finite()) else { return String::new() };
    let code = normalize_currency_code(currency);
    if code == "CREDITS" {
        return format!("{number:.2}");
    }
    match currency_symbol(&code) {
        Some(symbol) => format!("{symbol}{number:.2}"),
        None => format!("{code} {number:.2}"),
    }
}

/// `Intl.NumberFormat('en-US', { notation: 'compact', maximumFractionDigits: 2 })`.
fn intl_compact_en(value: f64) -> String {
    let abs = value.abs();
    let table = [(1e12, "T"), (1e9, "B"), (1e6, "M"), (1e3, "K")];
    let fmt = |v: f64| {
        let s = format!("{:.2}", (v * 100.0).round() / 100.0);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    for (i, (divisor, suffix)) in table.iter().enumerate() {
        if abs >= *divisor {
            let scaled = (value / divisor * 100.0).round() / 100.0;
            if scaled.abs() >= 1000.0 && i > 0 {
                let (d, s) = table[i - 1];
                return format!("{}{s}", fmt(value / d));
            }
            return format!("{}{suffix}", fmt(value / divisor));
        }
    }
    fmt(value)
}

/// `formatCompactMoney`: below 100 000 the full amount, above it compact
/// (with the token table's 萬/億 when localized units are in effect).
pub fn format_compact_money(value: Option<f64>, currency: Option<&str>, units: Units, locale: &str) -> String {
    let Some(number) = value.filter(|v| v.is_finite()) else { return String::new() };
    if number.abs() < 100_000.0 {
        return format_money(Some(number), currency);
    }
    let code = normalize_currency_code(currency);
    let prefix = if code == "CREDITS" {
        String::new()
    } else {
        currency_symbol(&code).map(str::to_string).unwrap_or_else(|| format!("{code} "))
    };
    if compact::effective_units(units, locale) == Units::Localized {
        return format!("{prefix}{}", compact::format_tokens(number, Units::Localized, locale));
    }
    format!("{prefix}{}", intl_compact_en(number))
}

/// `isCreditsWindow`.
pub fn is_credits_window(window: &LimitWindow) -> bool {
    window.metric == Some(WindowMetric::Credits)
}

/// `spendWindow`: the spend meter (or a metric-less "Usage credits" billing
/// window from a hub older than the `spend` metric).
pub fn spend_window(provider: &LimitProvider) -> Option<&LimitWindow> {
    provider.windows.iter().find(|w| w.metric == Some(WindowMetric::Spend)).or_else(|| {
        provider
            .windows
            .iter()
            .find(|w| w.metric.is_none() && w.kind == WindowKind::Billing && w.label == "Usage credits")
    })
}

/// `creditsAmount`.
pub fn credits_amount(provider: &LimitProvider, window: Option<&LimitWindow>) -> Option<f64> {
    window.and_then(|w| w.remaining).or_else(|| provider.balance.as_ref().and_then(|b| b.amount))
}

/// `creditsCurrency`.
pub fn credits_currency(provider: &LimitProvider, window: Option<&LimitWindow>) -> String {
    match window.and_then(|w| w.currency.as_deref()).filter(|c| !c.trim().is_empty()) {
        Some(c) => normalize_currency_code(Some(c)),
        None => normalize_currency_code(provider.balance.as_ref().and_then(|b| b.currency.as_deref())),
    }
}

/// `creditsMeterPercent`: a real percentage when reported, else (display
/// only) the balance against this month's inferred starting funds.
pub fn credits_meter_percent(provider: &LimitProvider, window: &LimitWindow, infer_balance: bool) -> Option<f64> {
    if let Some(used) = window.used_percent {
        return Some((100.0 - used).clamp(0.0, 100.0));
    }
    if let Some(remaining) = window.remaining_percent {
        return Some(remaining.clamp(0.0, 100.0));
    }
    if !infer_balance {
        return None;
    }
    let funds = credits_amount(provider, Some(window))?.max(0.0);
    if funds == 0.0 {
        return Some(0.0);
    }
    let spend = provider.balance.as_ref().and_then(|b| b.month_spend).unwrap_or(0.0).max(0.0);
    Some((funds / (funds + spend) * 100.0).clamp(0.0, 100.0))
}

// ---------------------------------------------------------------------------
// windowText.js
// ---------------------------------------------------------------------------

/// What one window reads: `value` overrides the percentage headline,
/// `detail` is the absolute figure under the bar.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WindowText {
    pub value: Option<String>,
    pub detail: String,
    /// A money window whose headline is still the meter's percentage.
    pub percent_leads: bool,
}

fn result(value: String, detail: String, percent_leads: bool) -> WindowText {
    WindowText { value: (!value.is_empty()).then_some(value), detail, percent_leads }
}

fn usd(value: Option<f64>) -> String {
    value.map(|v| format!("${v:.2}")).unwrap_or_default()
}

fn counted(window: &LimitWindow, show_used: bool, format_compact: &dyn Fn(f64) -> String) -> String {
    match (window.remaining, window.limit) {
        (Some(remaining), Some(limit)) if limit > 0.0 => {
            let shown = if show_used { (limit - remaining).max(0.0) } else { remaining };
            format!("{} / {}", format_compact(shown), format_compact(limit))
        }
        _ => String::new(),
    }
}

fn trim_number(n: f64) -> String {
    let rounded = (n.max(0.0) * 100.0).round() / 100.0;
    super::util::js_number_text(rounded)
}

/// `rawCount`: `120/500` for count pools.
pub fn raw_count(window: &LimitWindow, show_used: bool) -> String {
    match (window.used, window.limit) {
        (Some(used), Some(limit)) if limit > 0.0 => {
            format!("{}/{}", trim_number(if show_used { used } else { limit - used }), trim_number(limit))
        }
        _ => String::new(),
    }
}

fn money(value: f64, currency: Option<&str>) -> String {
    format_money(Some(value), Some(currency.unwrap_or("USD")))
}

fn money_of_remaining(window: &LimitWindow, show_used: bool) -> String {
    match (window.remaining, window.limit) {
        (Some(remaining), Some(limit)) if limit > 0.0 => {
            let shown = if show_used { (limit - remaining).max(0.0) } else { remaining };
            format!("{} / {}", money(shown, window.currency.as_deref()), money(limit, window.currency.as_deref()))
        }
        _ => String::new(),
    }
}

fn money_of_used(window: &LimitWindow, show_used: bool) -> String {
    match (window.used, window.limit) {
        (Some(used), Some(limit)) if limit > 0.0 => {
            let shown = if show_used { used } else { (limit - used).max(0.0) };
            format!("{} / {}", money(shown, window.currency.as_deref()), money(limit, window.currency.as_deref()))
        }
        _ => String::new(),
    }
}

/// `spendValue`: `$12.40 / $20.00` against a cap, `$12.40 spent` without.
pub fn spend_value(window: &LimitWindow) -> String {
    let Some(used) = window.used else { return String::new() };
    let used_text = money(used, window.currency.as_deref());
    match window.limit {
        Some(limit) if limit > 0.0 => format!("{used_text} / {}", money(limit, window.currency.as_deref())),
        _ => format!("{used_text} spent"),
    }
}

/// `overageValue`: `12.5 credits · $3.20`.
pub fn overage_value(window: &LimitWindow) -> String {
    let mut parts = Vec::new();
    if let Some(credits) = window.used {
        parts.push(format!("{} credits", super::util::js_number_text((credits * 100.0).round() / 100.0)));
    }
    let cost = usd(window.remaining);
    if !cost.is_empty() {
        parts.push(cost);
    }
    parts.join(" · ")
}

/// Options for [`window_text`].
#[derive(Default)]
pub struct WindowTextOptions<'a> {
    /// `showLimitUsed`: the display mode counts usage up.
    pub show_used: bool,
    /// Token compaction (only token pools consult it).
    pub format_compact: Option<&'a dyn Fn(f64) -> String>,
}

/// `limitWindowText`: a window's headline override and sub-line. Every rule
/// is scoped to the window kind its provider applies it to.
pub fn window_text(provider: &LimitProvider, window: &LimitWindow, options: &WindowTextOptions) -> WindowText {
    let id = provider.provider.trim().to_lowercase();
    let show_used = options.show_used;
    let kind = window.kind;
    let billing = kind == WindowKind::Billing;
    let empty = WindowText::default();
    if window.metric == Some(WindowMetric::Spend) {
        return result(spend_value(window), String::new(), false);
    }
    match id.as_str() {
        "commandcode" => {
            if !billing {
                return empty;
            }
            result(String::new(), money_of_remaining(window, show_used), window.show_meter)
        }
        "mistral" => {
            if !billing || window.metric == Some(WindowMetric::Credits) {
                return empty;
            }
            result(String::new(), money_of_used(window, show_used), false)
        }
        "kiro" => {
            if !billing {
                return empty;
            }
            if !window.show_meter {
                return result(overage_value(window), String::new(), false);
            }
            result(String::new(), raw_count(window, show_used), false)
        }
        "qoder" => {
            if billing {
                result(String::new(), raw_count(window, show_used), false)
            } else {
                empty
            }
        }
        "notion" if billing && ["Standard", "Select"].contains(&window.label.as_str()) => {
            result(String::new(), raw_count(window, show_used), false)
        }
        "zed" => {
            if !billing {
                return empty;
            }
            if window.limit_id.as_deref() == Some("zed.edit-predictions") {
                return result(String::new(), raw_count(window, show_used), false);
            }
            result(String::new(), money_of_used(window, show_used), false)
        }
        "zai" | "zaiteam" => {
            let pool = kind == WindowKind::Daily || (billing && window.limit_id.is_some());
            if !pool {
                return empty;
            }
            let detail = if !window.detail.is_empty() {
                window.detail.clone()
            } else {
                options.format_compact.map(|f| counted(window, show_used, f)).unwrap_or_default()
            };
            result(String::new(), detail, false)
        }
        "hark" if kind == WindowKind::Daily || billing => {
            let amount = if show_used { window.used } else { window.remaining };
            let detail = match (options.format_compact, amount, window.limit) {
                (Some(f), Some(a), Some(l)) if l > 0.0 => format!("{} / {}", f(a), f(l)),
                _ => String::new(),
            };
            result(String::new(), detail, false)
        }
        "kimi" => {
            if billing {
                result(String::new(), window.detail.clone(), false)
            } else {
                empty
            }
        }
        "minimax" => {
            if kind == WindowKind::Weekly && window.label == "Video" {
                result(String::new(), raw_count(window, show_used), false)
            } else {
                empty
            }
        }
        _ => empty,
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::normalize_limit_provider;
    use super::*;
    use serde_json::json;

    fn provider(value: serde_json::Value) -> LimitProvider {
        normalize_limit_provider(&value).unwrap()
    }

    #[test]
    fn labels_by_kind_and_vendor() {
        let session = LimitWindow::new(WindowKind::Session);
        assert_eq!(window_label("claude", &session, ""), "Session");
        assert_eq!(window_label("kimi", &session, ""), "5-hour");
        assert_eq!(window_label("codex", &LimitWindow::new(WindowKind::Billing), ""), "Monthly");
        let mut cursor = LimitWindow::new(WindowKind::Weekly);
        cursor.label = "Included usage".into();
        assert_eq!(window_label("cursor", &cursor, ""), "Weekly");
        assert_eq!(window_label("claude", &cursor, ""), "Included usage");
    }

    #[test]
    fn money_formats() {
        assert_eq!(format_money(Some(12.4), Some("usd")), "$12.40");
        assert_eq!(format_money(Some(3.0), Some("CNY")), "¥3.00");
        assert_eq!(format_money(Some(5.0), Some("EUR")), "EUR 5.00");
        assert_eq!(format_money(Some(680.0), Some("CREDITS")), "680.00");
        assert_eq!(format_money(Some(1.0), Some("x")), "$1.00");
        assert_eq!(format_money(None, None), "");
        assert_eq!(format_compact_money(Some(123_456.0), Some("USD"), Units::Western, "en"), "$123.46K");
        assert_eq!(format_compact_money(Some(1_500_000.0), Some("EUR"), Units::Western, "en"), "EUR 1.5M");
        assert_eq!(format_compact_money(Some(99.5), Some("USD"), Units::Western, "en"), "$99.50");
    }

    #[test]
    fn credits_meter_infers_from_month_spend() {
        let p = provider(json!({ "provider": "openrouter", "status": "ok",
            "balance": { "amount": 30, "monthSpend": 10 } }));
        let w = p.windows.iter().find(|w| w.is_credits()).unwrap();
        assert_eq!(credits_meter_percent(&p, w, true), Some(75.0));
        assert_eq!(credits_meter_percent(&p, w, false), None);
    }

    #[test]
    fn window_text_rules() {
        let claude = provider(json!({ "provider": "claude", "status": "ok", "windows": [
            { "kind": "billing", "metric": "spend", "label": "Usage credits", "used": 2.35, "limit": 20, "currency": "USD" },
            { "kind": "billing", "metric": "spend", "used": 2.35 }
        ]}));
        let opts = WindowTextOptions::default();
        assert_eq!(window_text(&claude, &claude.windows[0], &opts).value.as_deref(), Some("$2.35 / $20.00"));
        assert_eq!(window_text(&claude, &claude.windows[1], &opts).value.as_deref(), Some("$2.35 spent"));
        let qoder = provider(json!({ "provider": "qoder", "status": "ok", "windows": [
            { "kind": "billing", "used": 120, "limit": 500 }
        ]}));
        assert_eq!(window_text(&qoder, &qoder.windows[0], &opts).detail, "380/500");
        let used = WindowTextOptions { show_used: true, ..Default::default() };
        assert_eq!(window_text(&qoder, &qoder.windows[0], &used).detail, "120/500");
        let kiro = provider(json!({ "provider": "kiro", "status": "ok", "windows": [
            { "kind": "billing", "used": 12.5, "remaining": 3.2, "showMeter": false }
        ]}));
        assert_eq!(window_text(&kiro, &kiro.windows[0], &opts).value.as_deref(), Some("12.5 credits · $3.20"));
    }
}
