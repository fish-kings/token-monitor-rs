//! The rows a provider's windows draw, as data (`renderer/limits/windowsView.js`
//! builders): a window with its meter (`limitWindowNode`), a meter-less note
//! (`limitNoteRowNode`), the reset-credit line (`resetCreditsNode`), the spend
//! summary (`providerSpendNode`), a money balance (`genericCreditWindowNode`)
//! and grouped windows (`.limit-window-group`). Pairing, hidden items
//! (`hideUsageItems` / `repairWindowPairs`) and the pending-row shape
//! (`limitRowShape`) work on this list before it is painted.

use gpui_kit::SharedString;
use tm_core::limits::display::{
    WindowTextOptions, credits_amount, credits_currency, format_compact_money, format_money, window_label, window_text,
};
use tm_core::limits::usage_items::usage_item_id;
use tm_core::limits::util::parse_iso_ms;
use tm_core::limits::{LimitProvider, LimitWindow, ProviderBalance, ResetCredits, WindowKind};

use super::motion::{motion_remaining_percent, window_key};
use super::prefs::LimitViewPrefs;
use crate::i18n::{resolved_language, t};

/// A tooltip entry (`detailTooltipNode`): a row of cells, or a full-width line.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Entry {
    Row(Vec<String>),
    Full { text: String, caption: bool, heading: bool, separated: bool },
}

impl Entry {
    pub(crate) fn row(cells: &[&str]) -> Self {
        Entry::Row(cells.iter().map(|s| s.to_string()).collect())
    }
    pub(crate) fn full(text: impl Into<String>) -> Self {
        Entry::Full { text: text.into(), caption: false, heading: false, separated: false }
    }
}

/// `limitWindowNode`.
#[derive(Debug, Clone)]
pub(crate) struct WindowItem {
    pub label: String,
    pub value: String,
    /// A plain percentage reading (`data-limit-motion-value`), and its suffix.
    pub motion_value: Option<(f64, SharedString)>,
    pub show_meter: bool,
    /// The meter fill, 0–100 (`limitFillPercent` in the display mode).
    pub fill: f64,
    pub tone: f32,
    pub reset: String,
    /// The absolute figure under the value (`.limit-detail`).
    pub detail: String,
    /// Mimo's Gift/Cash breakdown beside the value.
    pub value_info: Option<Vec<Entry>>,
    /// `data-limit-motion-key` / `-remaining-percent` / `-reset-at`.
    pub motion_key: String,
    pub motion_remaining: Option<f64>,
    pub resets_at: String,
}

/// What one grid cell shows.
#[derive(Debug, Clone)]
pub(crate) enum Body {
    Window(WindowItem),
    /// `limitNoteRowNode`: a label, a summary and an optional ⓘ.
    Note {
        label: String,
        summary: String,
        entries: Option<Vec<Entry>>,
    },
    /// `resetCreditsNode`.
    ResetCredits {
        value: String,
        timeline: Vec<String>,
        entries: Vec<Entry>,
    },
    /// `.limit-window-group`: a titled pair grid (Antigravity).
    Group {
        title: String,
        items: Vec<Item>,
    },
    /// One free model (OpenCode Free, not upstream's; `free_models.rs`).
    FreeModel(tm_core::limits::free_models::FreeModel),
}

/// One `.limit-window` (or group) in the `.limit-windows` grid.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub body: Body,
    /// `.limit-window-wide`: spans both columns.
    pub wide: bool,
    /// `.limit-window-no-reset`: the reset line is dropped.
    pub no_reset: bool,
    /// `data-usage-item` / `-label`.
    pub usage: Option<(String, String)>,
}

impl Item {
    pub(crate) fn new(body: Body) -> Self {
        Item { body, wide: false, no_reset: false, usage: None }
    }
    pub(crate) fn wide(mut self) -> Self {
        self.wide = true;
        self
    }
    pub(crate) fn no_reset(mut self) -> Self {
        self.no_reset = true;
        self
    }
    /// `tagUsageItem`.
    pub(crate) fn tag(mut self, id: &str, label: &str) -> Self {
        self.usage = (!id.is_empty()).then(|| (id.to_string(), label.to_string()));
        self
    }
    fn is_window_cell(&self) -> bool {
        !matches!(self.body, Body::Group { .. })
    }
    fn is_note(&self) -> bool {
        match &self.body {
            Body::Window(w) => !w.show_meter,
            Body::Note { .. } | Body::ResetCredits { .. } | Body::FreeModel(_) => true,
            Body::Group { .. } => false,
        }
    }
}

/// `.limit-windows`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Windows {
    pub items: Vec<Item>,
    /// `.limit-windows-cursor` / `-antigravity-grouped`: one column.
    pub single_column: bool,
}

impl Windows {
    pub(crate) fn push(&mut self, item: Item) {
        self.items.push(item);
    }
}

/// What every builder reads (`deps` of `createLimitWindowsView`).
pub(crate) struct Ctx<'a> {
    pub prefs: &'a LimitViewPrefs,
    /// `showLimitUsed`.
    pub used: bool,
    pub now: i64,
    pub show_codex_forecast: bool,
}

/// `optionalFiniteNumber`.
fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|v| v.is_finite())
}

/// `formatLimitAmount`: `$12.40`.
pub(crate) fn format_limit_amount(value: f64) -> String {
    if value.is_finite() { format!("${value:.2}") } else { String::new() }
}

/// `Number#toLocaleString()` for a count.
pub(crate) fn group_digits(n: u64) -> String {
    let sep = if matches!(resolved_language(), "es" | "pt-BR") { '.' } else { ',' };
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

/// `formatCompact` with the active compact-units setting.
pub(crate) fn format_compact(value: f64) -> String {
    tm_core::compact::format(value)
}

/// `formatCompactMoney`.
fn compact_money(value: f64, currency: Option<&str>) -> String {
    let (units, locale) = tm_core::compact::active();
    format_compact_money(Some(value), currency, units, &locale)
}

/// `limitFillPercent`.
fn fill_percent(remaining: Option<f64>, used: Option<f64>, show_used: bool) -> f64 {
    if show_used {
        return remaining.map(|r| 100.0 - r).or(used).unwrap_or(0.0);
    }
    remaining.or(used.map(|u| 100.0 - u)).unwrap_or(0.0)
}

/// `formatLimitWindowValue`.
pub(crate) fn window_value(window: &LimitWindow, fill: f64, has_percent: bool, show_used: bool) -> String {
    if has_percent {
        return format!("{} {}", super::format_percent(fill), super::mode_suffix(show_used));
    }
    if window.detail.eq_ignore_ascii_case("unlimited") {
        return t("settings.thirdparty.unlimited").to_string();
    }
    if let Some(remaining) = finite(window.remaining) {
        return if window.show_meter {
            format!("{} left", format_limit_amount(remaining))
        } else {
            format_limit_amount(remaining)
        };
    }
    if let Some(limit) = finite(window.limit) {
        return format!("{} cap", format_limit_amount(limit));
    }
    window.detail.clone()
}

/// `limitWindowNode(label, window, color, tone, valueOverride, detailText)`.
pub(crate) fn window_node(
    cx: &Ctx,
    provider: &str,
    label: &str,
    window: &LimitWindow,
    tone: f32,
    value_override: Option<String>,
    detail: &str,
) -> Item {
    let remaining = finite(window.remaining_percent);
    let used = finite(window.used_percent);
    let has_percent = window.show_meter && (remaining.is_some() || used.is_some());
    // A fixed (money/amount) reading keeps its meter on "remaining".
    let show_used = cx.used && value_override.is_none();
    let fill = fill_percent(remaining, used, show_used).clamp(0.0, 100.0);
    let name = if window.label.is_empty() { label.to_string() } else { window.label.clone() };
    let motion_value = (value_override.is_none() && has_percent).then(|| (fill, super::mode_suffix(show_used)));
    let value = value_override.unwrap_or_else(|| window_value(window, fill, has_percent, show_used));
    let reset = if window.resets_at.is_some() {
        super::boundary_text(window, cx.now)
    } else {
        window.reset_description.clone()
    };
    let motion_remaining =
        if has_percent { motion_remaining_percent(window).map(|r| r.clamp(0.0, 100.0)) } else { None };
    let tag = usage_item_id(window, provider);
    Item::new(Body::Window(WindowItem {
        label: name.clone(),
        value,
        motion_value,
        show_meter: window.show_meter,
        fill,
        tone,
        reset,
        detail: detail.to_string(),
        value_info: None,
        motion_key: window_key(label, window),
        motion_remaining,
        resets_at: window.resets_at.clone().unwrap_or_default(),
    }))
    .tag(&tag, &name)
}

/// A window synthesized from scratch (`{ showMeter: false }` and friends).
pub(crate) fn bare_window(kind: WindowKind, show_meter: bool) -> LimitWindow {
    let mut w = LimitWindow::new(kind);
    w.show_meter = show_meter;
    w
}

/// `limitNoteRowNode`.
pub(crate) fn note_node(label: &str, summary: &str, entries: Option<Vec<Entry>>) -> Item {
    Item::new(Body::Note {
        label: label.to_string(),
        summary: summary.to_string(),
        entries: entries.filter(|e| !e.is_empty()),
    })
    .wide()
}

/// `providerWindowText`.
pub(crate) fn text_of(
    cx: &Ctx,
    provider: &LimitProvider,
    window: &LimitWindow,
) -> tm_core::limits::display::WindowText {
    let compact = |v: f64| format_compact(v);
    window_text(provider, window, &WindowTextOptions { show_used: cx.used, format_compact: Some(&compact) })
}

/// `providerWindowLabel`.
pub(crate) fn label_of(provider: &LimitProvider, window: &LimitWindow, fallback: &str) -> String {
    window_label(&provider.provider, window, fallback)
}

// ---------------------------------------------------------------------------
// Money rows
// ---------------------------------------------------------------------------

/// `providerSpendEntries`.
pub(crate) fn spend_entries(balance: Option<&ProviderBalance>) -> Vec<(&'static str, f64)> {
    let Some(b) = balance else { return Vec::new() };
    [("Today", b.today_spend), ("Week", b.week_spend), ("Month", b.month_spend), ("All time", b.all_time_spend)]
        .into_iter()
        .filter_map(|(label, v)| finite(v).map(|v| (label, v)))
        .collect()
}

/// `providerSpendNode` (the default; owners with their own call theirs).
pub(crate) fn spend_node(balance: Option<&ProviderBalance>) -> Option<Item> {
    let entries = spend_entries(balance);
    if entries.is_empty() {
        return None;
    }
    let b = balance?;
    let currency = b.currency.as_deref();
    let preferred: Vec<&(&str, f64)> = entries.iter().filter(|(l, _)| *l == "Today" || *l == "Month").collect();
    let summary_entries: Vec<&(&str, f64)> =
        if preferred.is_empty() { entries.iter().take(2).collect() } else { preferred };
    let mut formatted: Vec<(String, String)> =
        entries.iter().map(|(l, v)| (l.to_string(), format_money(Some(*v), currency))).collect();
    if let Some(search) = b.search_spend.filter(|v| *v > 0.0) {
        formatted.push(("Search".into(), format_money(Some(search), currency)));
    }
    if let Some(fetch) = b.fetch_spend.filter(|v| *v > 0.0) {
        formatted.push(("Fetch".into(), format_money(Some(fetch), currency)));
    }
    let summary = summary_entries
        .iter()
        .map(|(l, v)| format!("{l} {}", format_money(Some(*v), currency)))
        .collect::<Vec<_>>()
        .join(" · ");
    let detail = (formatted.len() > summary_entries.len())
        .then(|| formatted.iter().map(|(l, v)| Entry::Row(vec![l.clone(), v.clone()])).collect());
    Some(note_node("Spend", &summary, detail).tag("spend", "Spend"))
}

/// `creditsBalanceValue`.
pub(crate) fn credits_balance_value(provider: &LimitProvider, credits: Option<&LimitWindow>) -> String {
    if let Some(amount) = credits_amount(provider, credits) {
        let currency = credits
            .and_then(|w| w.currency.clone())
            .or_else(|| provider.balance.as_ref().and_then(|b| b.currency.clone()));
        return compact_money(amount, currency.as_deref());
    }
    if credits.is_some_and(|w| w.detail.eq_ignore_ascii_case("unlimited")) {
        t("settings.thirdparty.unlimited").to_string()
    } else {
        String::new()
    }
}

/// `genericCreditWindowNode`.
pub(crate) fn generic_credit_node(cx: &Ctx, provider: &LimitProvider, credits: &LimitWindow) -> Option<Item> {
    let amount = credits_amount(provider, Some(credits))?;
    let display = credits_display(credits);
    let explicit = matches!(display.as_deref(), Some("percent" | "balance"));
    let total = credits.limit;
    let percent_display = display.as_deref() == Some("percent")
        && credits.show_meter
        && total.is_some_and(|t| t.is_finite() && t > 0.0 && amount >= 0.0 && amount <= t);
    let mut shown = credits.clone();
    if explicit {
        shown.show_meter = percent_display;
        let remaining = percent_display.then(|| amount / total.unwrap_or(1.0) * 100.0);
        shown.remaining_percent = remaining;
        shown.used_percent = remaining.map(|r| 100.0 - r);
    } else {
        shown.remaining_percent = tm_core::limits::display::credits_meter_percent(provider, credits, true);
    }
    let currency = credits_currency(provider, Some(credits));
    let detail = if percent_display {
        let total = total.unwrap_or(0.0);
        let detail_amount = if cx.used { total - amount } else { amount };
        format!(
            "{} / {}",
            format_money(Some(detail_amount), Some(&currency)),
            format_money(Some(total), Some(&currency))
        )
    } else {
        String::new()
    };
    let value = (!percent_display).then(|| format_money(Some(amount), Some(&currency)));
    let mut item =
        window_node(cx, &provider.provider, &label_of(provider, credits, "Balance"), &shown, 0.95, value, &detail)
            .wide();
    if credits.resets_at.is_none() && credits.reset_description.is_empty() && !percent_display {
        item.no_reset = true;
    }
    Some(item)
}

/// `creditsWindow.creditsDisplay`: a plugin-quota field; built-in windows
/// never carry it.
fn credits_display(_window: &LimitWindow) -> Option<String> {
    None
}

// ---------------------------------------------------------------------------
// Reset credits (`windowsView.js:217–350`)
// ---------------------------------------------------------------------------

/// `expiryDateLabel`: `{ month: 'numeric', day: 'numeric', hour: 'numeric',
/// minute: '2-digit' }` in the UI locale.
pub(crate) fn expiry_date_label(at: i64) -> String {
    use chrono::{Datelike, TimeZone, Timelike};
    let d = chrono::Local.timestamp_millis_opt(at).single().unwrap_or_default();
    let (pm, h12) = d.hour12();
    match resolved_language() {
        "en" => format!("{}/{}, {}:{:02} {}", d.month(), d.day(), h12, d.minute(), if pm { "PM" } else { "AM" }),
        "zh-TW" => format!("{}/{} {}{}:{:02}", d.month(), d.day(), if pm { "下午" } else { "上午" }, h12, d.minute()),
        "ko" => format!("{}. {}. {} {}:{:02}", d.month(), d.day(), if pm { "오후" } else { "오전" }, h12, d.minute()),
        "es" | "pt-BR" => format!("{}/{}, {}:{:02}", d.day(), d.month(), d.hour(), d.minute()),
        "ja" => format!("{}/{} {}:{:02}", d.month(), d.day(), d.hour(), d.minute()),
        _ => format!("{}/{} {}:{:02}", d.month(), d.day(), d.hour(), d.minute()),
    }
}

/// `formatResetCreditsValue`: `2 resets`.
fn reset_credits_value(credits: &ResetCredits) -> String {
    let count = credits.available_count.unwrap_or(0);
    if count == 0 {
        return String::new();
    }
    format!("{count} reset{}", if count == 1 { "" } else { "s" })
}

/// `resetCreditExpirationDates`: sorted, else the next expiry.
fn reset_expirations(credits: &ResetCredits) -> Vec<i64> {
    let mut dates: Vec<i64> = credits.expirations.iter().filter_map(|v| parse_iso_ms(v)).collect();
    dates.sort_unstable();
    if dates.is_empty()
        && let Some(next) = credits.next_expires_at.as_deref().and_then(parse_iso_ms)
    {
        dates.push(next);
    }
    dates
}

fn expiry_label(at: i64, now: i64) -> String {
    let diff = at - now;
    if diff <= 0 { "now".into() } else { super::duration_text(diff) }
}

/// `resetCreditsNode(resetCredits, detail)`.
pub(crate) fn reset_credits_node(
    cx: &Ctx,
    credits: Option<&ResetCredits>,
    entries: Option<Vec<Entry>>,
) -> Option<Item> {
    let credits = credits?;
    let value = reset_credits_value(credits);
    if value.is_empty() {
        return None;
    }
    let dates = reset_expirations(credits);
    let mut timeline: Vec<String> = dates.iter().take(3).map(|d| expiry_label(*d, cx.now)).collect();
    if dates.len() > 3 {
        timeline.push(format!("+{}", dates.len() - 3));
    }
    let entries = match entries.filter(|e| !e.is_empty()) {
        Some(e) => e,
        None => dates.iter().map(|d| Entry::Row(vec![expiry_date_label(*d), expiry_label(*d, cx.now)])).collect(),
    };
    Some(Item::new(Body::ResetCredits { value, timeline, entries }).wide().tag("resets", "Resets"))
}

// ---------------------------------------------------------------------------
// Pairing, hidden items, row shapes
// ---------------------------------------------------------------------------

/// `repairWindowPairs`: a run of half-width cells with an odd count spans
/// its last one.
pub(crate) fn repair_window_pairs(items: &mut [Item]) {
    let mut run: Vec<usize> = Vec::new();
    let close = |run: &mut Vec<usize>, items: &mut [Item]| {
        if run.len() % 2 == 1
            && let Some(last) = run.last()
        {
            items[*last].wide = true;
        }
        run.clear();
    };
    for i in 0..items.len() {
        if items[i].is_window_cell() && !items[i].wide {
            run.push(i);
        } else {
            close(&mut run, items);
        }
    }
    close(&mut run, items);
}

/// `hideUsageItems`: drop hidden rows (and emptied groups), re-pairing what
/// is left.
pub(crate) fn hide_usage_items(items: &mut Vec<Item>, hidden: &[String]) {
    if hidden.is_empty() {
        return;
    }
    let mut removed = false;
    items.retain_mut(|item| {
        if let Some((id, _)) = &item.usage
            && hidden.contains(id)
        {
            removed = true;
            return false;
        }
        if let Body::Group { items: inner, .. } = &mut item.body {
            hide_usage_items(inner, hidden);
            if inner.is_empty() {
                removed = true;
                return false;
            }
        }
        true
    });
    if removed {
        repair_window_pairs(items);
    }
}

/// `limitRowShape` for one account: `h` half, `w` wide, `n` a note.
pub(crate) fn account_shape(windows: &Windows) -> String {
    let mut kinds = String::new();
    let mut push = |item: &Item, paired: bool| {
        kinds.push(if item.is_note() {
            'n'
        } else if paired && !item.wide {
            'h'
        } else {
            'w'
        });
    };
    for item in &windows.items {
        match &item.body {
            Body::Group { items, .. } => items.iter().for_each(|i| push(i, true)),
            _ => push(item, !windows.single_column),
        }
    }
    kinds.chars().take(8).collect()
}

/// `normalizeLimitRowShape`: anything malformed reads as one window.
pub(crate) fn normalize_shape(shape: Option<&Vec<String>>) -> Vec<String> {
    let valid = shape.is_some_and(|s| {
        !s.is_empty()
            && s.len() <= 6
            && s.iter().all(|a| a.len() <= 8 && a.chars().all(|c| matches!(c, 'h' | 'w' | 'n')))
    });
    if valid { shape.cloned().unwrap_or_default() } else { vec!["h".into()] }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn half() -> Item {
        let mut w = LimitWindow::new(WindowKind::Session);
        w.used_percent = Some(10.0);
        w.remaining_percent = Some(90.0);
        let prefs = LimitViewPrefs::default();
        let cx = Ctx { prefs: &prefs, used: false, now: 0, show_codex_forecast: false };
        window_node(&cx, "claude", "Session", &w, 0.95, None, "")
    }

    #[::core::prelude::v1::test]
    fn pairs_and_hiding() {
        let mut items = vec![half(), half(), half()];
        repair_window_pairs(&mut items);
        assert!(!items[0].wide && !items[1].wide && items[2].wide);
        let mut items = vec![half(), half().tag("spend", "Spend"), note_node("Spend", "x", None)];
        hide_usage_items(&mut items, &["spend".to_string()]);
        assert_eq!(items.len(), 2);
        assert!(items[0].wide);
        let shape = account_shape(&Windows { items, single_column: false });
        assert_eq!(shape, "wn");
        assert_eq!(normalize_shape(Some(&vec!["hx".into()])), vec!["h".to_string()]);
    }

    #[::core::prelude::v1::test]
    fn values_follow_upstream() {
        let mut w = LimitWindow::new(WindowKind::Billing);
        w.remaining = Some(3.2);
        w.show_meter = false;
        assert_eq!(window_value(&w, 0.0, false, false), "$3.20");
        w.show_meter = true;
        assert_eq!(window_value(&w, 0.0, false, false), "$3.20 left");
        let item = half();
        let Body::Window(win) = &item.body else { panic!() };
        assert!(win.value.starts_with("90% "));
        assert_eq!(item.usage.as_ref().unwrap().1, "Session");
    }
}
