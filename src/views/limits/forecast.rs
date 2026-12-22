//! The Codex reset forecast block under the Codex row (opt-in
//! `codexResetForecastEnabled`; `providers/codex/windows.js
//! renderCodexResetForecast` / `codexResetForecastTooltip`, fetched as
//! `app.js:5114 refreshCodexResetForecast` / `maybeFetchCodexResetForecast`
//! through `tm_limits::codex_forecast`).

use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::limits::util::{now_ms, parse_iso_ms};
use tm_limits::codex_forecast::{CodexResetForecast, ForecastClient, ForecastErrorKind, ForecastStatus, PAGE_URL};

use super::nodes::{Entry, expiry_date_label};
use super::render::info_node_with;
use crate::app::TokenMonitor;
use crate::i18n::{resolved_language, t, t_with};
use crate::theme;

/// Forecast state on `LimitsState`.
#[derive(Default)]
pub(crate) struct ForecastState {
    client: Option<ForecastClient>,
    pub busy: bool,
    pub forecast: Option<CodexResetForecast>,
    requested_at: i64,
    task: Option<Task<()>>,
    retry: Option<Task<()>>,
}

/// What the block paints (`resetForecast()`).
#[derive(Debug, Clone, Default)]
pub(crate) struct ForecastView {
    pub busy: bool,
    pub forecast: Option<CodexResetForecast>,
    pub now: i64,
}

impl TokenMonitor {
    pub(crate) fn forecast_view(&self) -> ForecastView {
        ForecastView { busy: self.limits.forecast.busy, forecast: self.limits.forecast.forecast.clone(), now: now_ms() }
    }

    /// `maybeFetchCodexResetForecast`: fetch when stale, else wake up when
    /// the reading is due (or expires).
    pub(crate) fn maybe_fetch_codex_forecast(&mut self, cx: &mut Context<Self>) {
        if !self.limits.prefs.codex_reset_forecast || crate::app::demo_mode_requested() {
            self.limits.forecast.retry = None;
            return;
        }
        let state = &mut self.limits.forecast;
        if state.busy {
            return;
        }
        let now = now_ms();
        let refresh_ms = match state.forecast.as_ref() {
            Some(f) if f.retry_after_ms.is_some_and(|ms| ms > 0) => f.retry_after_ms.unwrap_or(0),
            Some(f) if f.error.is_some() => 30_000,
            _ => 15 * 60_000,
        };
        let checked = state.forecast.as_ref().and_then(|f| parse_iso_ms(&f.checked_at));
        let base = checked.unwrap_or(if state.requested_at > 0 { state.requested_at } else { now });
        let remaining = (base + refresh_ms - now).max(0);
        if state.forecast.is_none() || remaining <= 0 {
            state.retry = None;
            self.refresh_codex_forecast(false, cx);
        } else if state.retry.is_none() {
            state.retry = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(remaining as u64)).await;
                let _ = this.update(cx, |this, cx| {
                    this.limits.forecast.retry = None;
                    if this.view == crate::views::View::Limits {
                        this.maybe_fetch_codex_forecast(cx);
                        cx.notify();
                    }
                });
            }));
        }
    }

    /// `refreshCodexResetForecast`.
    fn refresh_codex_forecast(&mut self, force: bool, cx: &mut Context<Self>) {
        let state = &mut self.limits.forecast;
        if state.busy {
            return;
        }
        state.busy = true;
        state.requested_at = now_ms();
        let client = state.client.get_or_insert_with(ForecastClient::default).clone();
        let fetch = cx.background_spawn(async move { client.get(force) });
        state.task = Some(cx.spawn(async move |this, cx| {
            let forecast = fetch.await;
            let _ = this.update(cx, |this, cx| {
                let state = &mut this.limits.forecast;
                state.busy = false;
                state.forecast = Some(forecast);
                state.task = None;
                if this.view == crate::views::View::Limits {
                    this.maybe_fetch_codex_forecast(cx);
                }
                cx.notify();
            });
        }));
    }
}

/// `Intl.RelativeTimeFormat(locale, { numeric: 'auto' })` for −1…1 days.
fn relative_day(delta: i64) -> &'static str {
    let lang = resolved_language();
    match (lang, delta) {
        ("zh-TW" | "zh-CN", -1) => "昨天",
        ("zh-TW" | "zh-CN", 0) => "今天",
        ("zh-TW" | "zh-CN", _) => "明天",
        ("ja", -1) => "昨日",
        ("ja", 0) => "今日",
        ("ja", _) => "明日",
        ("ko", -1) => "어제",
        ("ko", 0) => "오늘",
        ("ko", _) => "내일",
        ("es", -1) => "ayer",
        ("es", 0) => "hoy",
        ("es", _) => "mañana",
        ("pt-BR", -1) => "ontem",
        ("pt-BR", 0) => "hoje",
        ("pt-BR", _) => "amanhã",
        (_, -1) => "yesterday",
        (_, 0) => "today",
        _ => "tomorrow",
    }
}

/// `{ hour: 'numeric', minute: '2-digit' }` (`h23` for Chinese).
fn time_of_day(at: i64) -> String {
    use chrono::{TimeZone, Timelike};
    let d = chrono::Local.timestamp_millis_opt(at).single().unwrap_or_default();
    let (pm, h12) = d.hour12();
    match resolved_language() {
        "en" => format!("{h12}:{:02} {}", d.minute(), if pm { "PM" } else { "AM" }),
        "ko" => format!("{} {h12}:{:02}", if pm { "오후" } else { "오전" }, d.minute()),
        _ => format!("{}:{:02}", d.hour(), d.minute()),
    }
}

/// `codexResetForecastDate`.
fn forecast_date(value: &str, now: i64) -> String {
    use chrono::TimeZone;
    let Some(at) = parse_iso_ms(value) else { return String::new() };
    let day = |ms: i64| chrono::Local.timestamp_millis_opt(ms).single().map(|d| d.date_naive());
    let delta = match (day(at), day(now)) {
        (Some(a), Some(b)) => (a - b).num_days(),
        _ => i64::MAX,
    };
    if (-1..=1).contains(&delta) {
        format!("{} {}", relative_day(delta), time_of_day(at))
    } else {
        expiry_date_label(at)
    }
}

/// `Intl.NumberFormat(locale, { style: 'unit', unitDisplay: 'long' })`.
fn unit_long(amount: i64, unit: &str) -> String {
    let lang = resolved_language();
    let word = match (lang, unit) {
        ("zh-TW" | "zh-CN", "day") => return format!("{amount} 天"),
        ("zh-TW" | "zh-CN", "hour") => return format!("{amount} 小時"),
        ("zh-TW" | "zh-CN", _) => return format!("{amount} 分鐘"),
        ("ja", "day") => return format!("{amount} 日"),
        ("ja", "hour") => return format!("{amount} 時間"),
        ("ja", _) => return format!("{amount} 分"),
        ("ko", "day") => return format!("{amount}일"),
        ("ko", "hour") => return format!("{amount}시간"),
        ("ko", _) => return format!("{amount}분"),
        ("es", "day") => ("día", "días"),
        ("es", "hour") => ("hora", "horas"),
        ("es", _) => ("minuto", "minutos"),
        ("pt-BR", "day") => ("dia", "dias"),
        ("pt-BR", "hour") => ("hora", "horas"),
        ("pt-BR", _) => ("minuto", "minutos"),
        (_, "day") => ("day", "days"),
        (_, "hour") => ("hour", "hours"),
        _ => ("minute", "minutes"),
    };
    format!("{amount} {}", if amount == 1 { word.0 } else { word.1 })
}

/// `codexResetForecastTimeUntil`.
fn time_until(value: &str, now: i64) -> String {
    let Some(at) = parse_iso_ms(value) else { return String::new() };
    let remaining = at - now;
    if remaining <= 0 {
        return String::new();
    }
    let hours = remaining as f64 / 3_600_000.0;
    let (unit, divisor) = if hours >= 48.0 {
        ("day", 86_400_000.0)
    } else if hours >= 1.0 {
        ("hour", 3_600_000.0)
    } else {
        ("minute", 60_000.0)
    };
    let amount = ((remaining as f64 / divisor).round() as i64).max(1);
    t_with("limits.codexResetForecast.approximately", &[("duration", &unit_long(amount, unit))]).to_string()
}

/// `formatAgo` (`serviceStatus.ago*`).
fn ago(value: &str, now: i64) -> String {
    let Some(at) = parse_iso_ms(value) else { return String::new() };
    let total = ((now - at).max(0) / 1000).max(0);
    let (key, n) = if total < 60 {
        ("serviceStatus.agoSeconds", total)
    } else if total < 3600 {
        ("serviceStatus.agoMinutes", total / 60)
    } else {
        ("serviceStatus.agoHours", total / 3600)
    };
    t_with(key, &[("n", &n.to_string())]).to_string()
}

fn author(value: &str) -> String {
    let a = value.trim().trim_start_matches('@');
    if a.is_empty() { String::new() } else { format!("@{a}") }
}

/// `codexResetForecastPercent`: up to two fraction digits.
fn percent_text(value: f64) -> String {
    let rounded = (value * 100.0).round() / 100.0;
    tm_core::limits::util::js_number_text(rounded)
}

fn reset_type(value: &str) -> String {
    match value {
        "banked" | "regular" => t(&format!("limits.codexResetForecast.resetType.{value}")).to_string(),
        _ => String::new(),
    }
}

fn join(parts: &[String], sep: &str) -> String {
    parts.iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(sep)
}

fn heading(text: String, separated: bool) -> Entry {
    Entry::Full { text, caption: false, heading: true, separated }
}

/// `codexResetForecastTooltip`.
fn tooltip_entries(f: Option<&CodexResetForecast>, now: i64) -> Vec<Entry> {
    let mut entries = Vec::new();
    let Some(f) = f else { return entries };
    let scheduled = f.status == ForecastStatus::Scheduled;
    let active = f.status == ForecastStatus::Active && !f.expired(now);
    if scheduled {
        entries.push(heading(
            join(&[t("limits.codexResetForecast.scheduled").to_string(), reset_type(&f.scheduled_reset_type)], " · "),
            false,
        ));
        let when = forecast_date(&f.scheduled_for, now);
        if !when.is_empty() {
            entries.push(Entry::full(join(&[when, time_until(&f.scheduled_for, now)], " · ")));
        }
    } else if active {
        entries.push(heading(t("limits.codexResetForecast.signal").to_string(), false));
        let expires = forecast_date(&f.expires_at, now);
        if !expires.is_empty() {
            entries.push(Entry::full(format!(
                "{} {}",
                t("limits.codexResetForecast.expiresLabel"),
                join(&[expires, time_until(&f.expires_at, now)], " · ")
            )));
        }
    }
    if scheduled || active {
        let observed = if scheduled { &f.scheduled_announced_at } else { &f.observed_at };
        let source = join(&[author(&f.source_author), ago(observed, now)], " · ");
        if !source.is_empty() {
            entries.push(Entry::Full { text: source, caption: true, heading: false, separated: false });
        }
    }
    let latest = forecast_date(&f.latest_reset_at, now);
    let latest_type = reset_type(&f.latest_reset_type);
    if !latest.is_empty() || !latest_type.is_empty() {
        let age = if latest.is_empty() { String::new() } else { ago(&f.latest_reset_at, now) };
        let separated = !entries.is_empty();
        entries.push(heading(join(&[t("limits.codexResetForecast.lastReset").to_string(), age], " · "), separated));
        entries.push(Entry::full(join(&[latest_type, latest], " · ")));
    }
    if f.error.is_some() && f.error_kind != Some(ForecastErrorKind::InvalidResponse) {
        entries.push(Entry::Row(vec![
            t("limits.codexResetForecast.connectionFailed").into(),
            t("limits.codexResetForecast.connectionHelp").into(),
        ]));
    }
    if f.error.is_some() {
        let last = ago(&f.checked_at, now);
        if !last.is_empty() {
            entries.push(Entry::Row(vec![t("limits.codexResetForecast.lastAttempt").into(), last]));
        }
    }
    entries
}

/// What the block reads (value, detail, whether the value is muted).
fn block_text(view: &ForecastView) -> (String, String, bool) {
    let now = view.now;
    let stale =
        |f: &CodexResetForecast| if f.stale { t("limits.codexResetForecast.stale").to_string() } else { String::new() };
    match view.forecast.as_ref() {
        None if view.busy => (t("limits.codexResetForecast.loading").into(), String::new(), true),
        Some(f) if f.status == ForecastStatus::Scheduled => {
            let when = forecast_date(&f.scheduled_for, now);
            let first = if when.is_empty() {
                t("limits.codexResetForecast.schedulePending").to_string()
            } else {
                let date = join(&[when, time_until(&f.scheduled_for, now)], " · ");
                t_with("limits.codexResetForecast.expected", &[("date", &date)]).to_string()
            };
            (t("limits.codexResetForecast.scheduled").into(), join(&[first, stale(f)], " · "), false)
        }
        Some(f) if f.status == ForecastStatus::Active && !f.expired(now) => {
            let value = match f.chance_percent {
                Some(c) => t_with("limits.codexResetForecast.chance", &[("percent", &percent_text(c))]).to_string(),
                None => t("limits.codexResetForecast.signal").to_string(),
            };
            let predicted = forecast_date(&f.predicted_at, now);
            let first = if predicted.is_empty() {
                forecast_date(&f.expires_at, now)
            } else {
                t_with("limits.codexResetForecast.expected", &[("date", &predicted)]).to_string()
            };
            (value, join(&[first, stale(f)], " · "), false)
        }
        Some(f) if f.status == ForecastStatus::Inactive || f.expired(now) => {
            (t("limits.codexResetForecast.noSignal").into(), stale(f), false)
        }
        f => {
            let failed =
                f.is_some_and(|f| f.error.is_some() && f.error_kind != Some(ForecastErrorKind::InvalidResponse));
            let key = if failed {
                "limits.codexResetForecast.connectionFailed"
            } else {
                "limits.codexResetForecast.unavailable"
            };
            (t(key).into(), String::new(), true)
        }
    }
}

/// `renderCodexResetForecast` (`.codex-reset-forecast`): a block with a
/// feathered rule above, opening codex-resets.com when clicked.
pub(crate) fn forecast_node(view: &ForecastView, id: &str, _owner: WeakEntity<TokenMonitor>) -> Option<AnyElement> {
    let (value, detail, muted) = block_text(view);
    let entries = tooltip_entries(view.forecast.as_ref(), view.now);
    let info = info_node_with(
        SharedString::from(format!("{id}-forecast-info")),
        entries,
        Some(t("limits.codexResetForecast.disclaimer")),
        true,
    );
    Some(
        div()
            .id(SharedString::from(format!("{id}-forecast")))
            .test_support()
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(3.))
            .pt(px(8.))
            .cursor_pointer()
            .text_color(theme::muted())
            .child(super::feathered_rule())
            .on_click(|_, _, cx| {
                cx.stop_propagation();
                cx.open_url(PAGE_URL);
            })
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(theme::ts(10.))
                                    .line_height(theme::ts(12.))
                                    .text_color(theme::text())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t("limits.codexResetForecast.title")),
                            )
                            .children(info),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::ts(10.))
                            .line_height(theme::ts(12.))
                            .text_color(if muted { theme::muted() } else { theme::text() })
                            .child(value),
                    ),
            )
            .when(!detail.is_empty(), |el| {
                el.child(
                    div().min_w_0().truncate().text_size(theme::ts(9.)).line_height(theme::ts(12.15)).child(detail),
                )
            })
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn block_states() {
        let now = parse_iso_ms("2026-01-01T00:00:00Z").unwrap();
        let loading = ForecastView { busy: true, forecast: None, now };
        assert!(!block_text(&loading).0.is_empty());
        let active = CodexResetForecast {
            status: ForecastStatus::Active,
            chance_percent: Some(42.5),
            expires_at: "2026-01-05T00:00:00Z".into(),
            ..Default::default()
        };
        let view = ForecastView { busy: false, forecast: Some(active.clone()), now };
        assert!(block_text(&view).0.contains("42.5"));
        assert!(!tooltip_entries(Some(&active), now).is_empty());
        assert_eq!(percent_text(33.333), "33.33");
        assert_eq!(author("@@x"), "@x");
    }
}
