//! Quota history inside a dock card (upstream `renderer/edgeDock/dock.js`
//! `dockHistory` / `readDockHistory` / `openDockHistory`, the `'dock'` layout
//! of `renderer/limits/historyView.js` and the `.edge-dock-history` rules in
//! `dock.css`; controller `edgeDock:readLimitHistory` /
//! `edgeDock:limitHistoryChanged`).
//!
//! Hovering an account row (or clicking it, per `edgeDockHistoryOpenMode`)
//! unfolds its history under the quota bars: the window selector and the
//! day's reading on one line, an unlabelled 40px trend sparkline, and the
//! 14 daily bars. Readings come from `rs-limits-history.sqlite`
//! (`tm_limits::history`), or the synthesized demo history.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::limits::LimitProvider;
use tm_core::limits::display::window_label;
use tm_limits::history::model::{Distribution, distribution, history_readings};
use tm_limits::history::{
    HistoryQuery, HistoryRange, LimitsHistoryStore, Point as HistoryPoint, WindowHistory, day_key, segments,
    trend_bounds,
};

use crate::i18n::{resolved_language, t};
use crate::theme::{self, alpha};

/// `currentHubStatsIdentity()` for the local, hub-less app (as the Limits view).
const SCOPE: &str = "local|none";
const RECENT_DAYS: i64 = 14;
/// A hover rests this long before a row unfolds, and leaving folds it after
/// the same delay (`historyCollapseTimer`).
pub const HOVER_MS: u64 = 160;

/// An unfolded account history (`inlineHistory`).
#[derive(Debug, Clone)]
pub struct InlineHistory {
    /// `historyRowKey(provider)`
    pub key: String,
    /// Opened by a click: stays until clicked again.
    pub interactive: bool,
    pub provider: String,
    pub windows: Vec<WindowHistory>,
    pub persistent: bool,
    pub selected: String,
    pub hovered_bucket: Option<String>,
}

/// `edgeDock:readLimitHistory`: the account's history, off the UI thread.
pub fn read(
    store: Option<Arc<LimitsHistoryStore>>,
    demo: bool,
    provider: &LimitProvider,
) -> Option<(Vec<WindowHistory>, bool)> {
    let now = tm_core::limits::util::now_ms();
    let query = match (store, demo) {
        (Some(store), false) => store.query(SCOPE, provider, None),
        (_, true) => demo_query(provider, now),
        (None, false) => return None,
    };
    (!query.windows.is_empty()).then_some((query.windows, query.persistent))
}

/// The demo history of an account (`TOKEN_MONITOR_DEMO=1`), as the Limits view.
fn demo_query(provider: &LimitProvider, now: i64) -> HistoryQuery {
    let windows = tm_limits::history::identity::query_windows("demo", provider)
        .into_iter()
        .map(|w| {
            let seed = format!("{}|{}", provider.account_key, w.key);
            let basis = history_readings(&w.window).0.and_then(|r| r.basis);
            let points = tm_core::limits::demo::demo_limit_history(&seed, &w.window, now)
                .into_iter()
                .map(|r| HistoryPoint {
                    at: r.at,
                    value: r.used_percent,
                    unit: w.unit.clone(),
                    balance: w.balance,
                    basis: basis.clone(),
                    reset: Some(r.reset),
                    interval: r.interval,
                    ..HistoryPoint::default()
                })
                .collect();
            WindowHistory {
                key: w.key,
                window: w.window,
                unit: w.unit,
                balance: w.balance,
                points,
                distribution: None,
                summary_only: false,
            }
        })
        .collect();
    HistoryQuery { persistent: true, range: HistoryRange::today(now), detail_since: None, since: None, windows }
}

impl InlineHistory {
    pub fn new(
        key: String,
        interactive: bool,
        provider: &str,
        windows: Vec<WindowHistory>,
        persistent: bool,
        remembered: &HashMap<String, String>,
    ) -> Self {
        let mut history = InlineHistory {
            key,
            interactive,
            provider: provider.to_string(),
            windows,
            persistent,
            selected: String::new(),
            hovered_bucket: None,
        };
        history.selected = history.initial_selection(remembered.get(provider));
        history
    }

    /// `update(next)`: keep the selection while it still exists.
    pub fn replace(&mut self, windows: Vec<WindowHistory>, persistent: bool, remembered: &HashMap<String, String>) {
        self.windows = windows;
        self.persistent = persistent;
        if !self.windows.iter().any(|w| w.key == self.selected) {
            self.selected = self.initial_selection(remembered.get(&self.provider));
            self.hovered_bucket = None;
        }
    }

    /// The saved window, else Weekly, else the first.
    fn initial_selection(&self, preferred: Option<&String>) -> String {
        self.windows
            .iter()
            .find(|w| Some(&w.key) == preferred)
            .or_else(|| self.windows.iter().find(|w| w.window.kind == tm_core::limits::WindowKind::Weekly))
            .or(self.windows.first())
            .map(|w| w.key.clone())
            .unwrap_or_default()
    }

    pub fn current(&self) -> Option<&WindowHistory> {
        self.windows.iter().find(|w| w.key == self.selected).or(self.windows.first())
    }
}

/// `Intl.NumberFormat(locale, { maximumFractionDigits: 2 })`.
fn number(value: f64) -> String {
    let (group, decimal) = match resolved_language() {
        "es" | "pt-BR" => (".", ","),
        _ => (",", "."),
    };
    let rounded = (value.abs() * 100.0).round() / 100.0;
    let digits = (rounded.trunc() as u64).to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) && digits.len() > 3 {
            out.push_str(group);
        }
        out.push(c);
    }
    let frac = ((rounded - rounded.trunc()) * 100.0).round() as u64;
    if frac > 0 {
        out.push_str(decimal);
        out.push_str(format!("{frac:02}").trim_end_matches('0'));
    }
    if value < 0.0 { format!("-{out}") } else { out }
}

fn unit(entry: &WindowHistory) -> String {
    if !entry.unit.is_empty() {
        return entry.unit.clone();
    }
    entry
        .points
        .last()
        .map(|p| p.unit.clone())
        .or_else(|| history_readings(&entry.window).0.map(|r| r.unit))
        .unwrap_or_else(|| "pp".into())
}

fn amount(value: f64, entry: &WindowHistory) -> String {
    let u = unit(entry);
    if u == "pp" { format!("{}%", number(value)) } else { format!("{} {u}", number(value)) }
}

/// `{ month: 'numeric', day: 'numeric' }`.
fn month_day(at: i64) -> String {
    use chrono::{Datelike, TimeZone};
    let d = chrono::Local.timestamp_millis_opt(at).single().unwrap_or_default();
    match resolved_language() {
        "ko" => format!("{}. {}.", d.month(), d.day()),
        "es" | "pt-BR" => format!("{}/{}", d.day(), d.month()),
        _ => format!("{}/{}", d.month(), d.day()),
    }
}

fn entry_distribution(entry: &WindowHistory, now: i64) -> Distribution {
    entry
        .distribution
        .clone()
        .unwrap_or_else(|| distribution(&entry.points, Default::default(), None, now, RECENT_DAYS))
}

/// Callbacks the section raises (selection and bar hover).
pub struct HistoryActions {
    pub select: Action<String>,
    pub hover_bucket: Action<Option<String>>,
}

/// One callback of [`HistoryActions`].
pub type Action<T> = Box<dyn Fn(T, &mut App)>;

/// `.edge-dock-history` with the `is-dock` history view, scaled by `s`.
pub fn render(history: &InlineHistory, color: Rgba, s: f32, actions: HistoryActions) -> AnyElement {
    let now = tm_core::limits::util::now_ms();
    let Some(entry) = history.current().cloned() else { return div().into_any_element() };
    let provider = history.provider.clone();
    let actions = std::rc::Rc::new(actions);
    let label = |w: &WindowHistory| window_label(&provider, &w.window, w.window.kind.as_str());

    // `header`: the window selector and the reading on one line.
    let selector = (history.windows.len() >= 2).then(|| {
        div()
            .flex()
            .flex_none()
            .min_w_0()
            .gap(px(1. * s))
            .p(px(2. * s))
            .rounded(px(7. * s))
            .bg(alpha(theme::overlay_rgb(), 0.07))
            .children(history.windows.iter().enumerate().map(|(i, item)| {
                let text = label(item);
                let duplicate = history.windows.iter().any(|o| o.key != item.key && label(o) == text);
                let text = match (&item.window.currency, duplicate) {
                    (Some(c), true) => format!("{text} · {c}"),
                    _ => text,
                };
                let pressed = item.key == entry.key;
                let key = item.key.clone();
                let actions = actions.clone();
                div()
                    .id(SharedString::from(format!("edge-dock-history-window-{i}")))
                    .test_support()
                    .px(px(7. * s))
                    .py(px(2. * s))
                    .rounded(px(5. * s))
                    .text_size(px(9.5 * s))
                    .line_height(px(14. * s))
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .text_color(if pressed { theme::text() } else { theme::muted() })
                    .when(pressed, |el| el.bg(alpha(theme::overlay_rgb(), 0.13)))
                    .hover(|st| st.text_color(theme::text()))
                    .on_click(move |_, _, cx| (actions.select)(key.clone(), cx))
                    .child(text)
            }))
    });
    let dist = entry_distribution(&entry, now);
    let today_key = day_key(now);
    let hovered = history.hovered_bucket.as_ref().and_then(|k| dist.buckets.iter().find(|b| &b.key == k));
    let reading = {
        let (bucket, is_today) = match hovered {
            Some(b) => (Some(b), false),
            None => (dist.buckets.iter().find(|b| b.key == today_key), true),
        };
        let value = match bucket.and_then(|b| b.value) {
            Some(v) => amount(v, &entry),
            None => t("limits.history.insufficient").to_string(),
        };
        let when = if is_today {
            t("limits.history.today").to_string()
        } else {
            bucket.map(|b| month_day(b.at)).unwrap_or_default()
        };
        format!("{when} · {value}")
    };
    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8. * s))
        .min_h(px(20. * s))
        .mb(px(4. * s))
        .children(selector)
        .child(
            div()
                .id("edge-dock-history-reading")
                .test_support()
                .ml_auto()
                .min_w_0()
                .truncate()
                .text_size(px(10. * s))
                .text_color(theme::muted())
                .font_features(crate::ui::tabular_nums())
                .child(reading),
        );

    // The 40px sparkline: one baseline, the even-use guide, the curve.
    let bounds = trend_bounds(&entry.window, now, &provider);
    let shown: Vec<HistoryPoint> =
        entry.points.iter().filter(|p| p.at >= bounds.start && p.at <= bounds.end).cloned().collect();
    let money = unit(&entry) != "pp";
    let max = if money {
        let primary = history_readings(&entry.window).0.map(|r| r.value).unwrap_or(0.0);
        shown.iter().map(|p| p.value).fold(primary.max(1.0), f64::max) * 1.08
    } else {
        100.0
    };
    let guide = !money && bounds.cycle;
    let segs = segments(&shown);
    let span = (bounds.end - bounds.start).max(1) as f32;
    let empty = shown.is_empty();
    let trend = canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            let width = f32::from(b.size.width);
            let (left, right, top, bottom) = (1., width - 1., 3. * s, 37. * s);
            let x_of = |at: i64| left + (at - bounds.start) as f32 / span * (right - left);
            let y_of = |v: f64| bottom - (v.max(0.0) / max) as f32 * (bottom - top);
            let at = |x: f32, y: f32| point(b.origin.x + px(x), b.origin.y + px(y));
            window.paint_quad(fill(
                Bounds { origin: at(left, y_of(0.0).round() - 0.5), size: size(px(right - left), px(1.)) },
                theme::row_divider(),
            ));
            if guide {
                let mut path = PathBuilder::stroke(px(1.)).dash_array(&[px(3.), px(4.)]);
                path.move_to(at(x_of(bounds.start), y_of(100.0)));
                path.line_to(at(x_of(bounds.end), y_of(0.0)));
                if let Ok(path) = path.build() {
                    window.paint_path(path, Rgba { a: color.a * 0.35, ..color });
                }
            }
            for segment in &segs {
                let y_point = |p: &HistoryPoint| y_of(if money { p.value } else { 100.0 - p.value });
                let mut path = PathBuilder::stroke(px(1.5));
                if let [only] = segment.as_slice() {
                    let (x, y) = (x_of(only.at), y_point(only));
                    path.move_to(at((x - 1.5).max(left), y));
                    path.line_to(at((x + 1.5).min(right), y));
                } else {
                    for (i, p) in segment.iter().enumerate() {
                        let target = at(x_of(p.at), y_point(p));
                        if i == 0 { path.move_to(target) } else { path.line_to(target) }
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            }
        },
    )
    .w_full()
    .h(px(40. * s));

    // `.quota-history-distribution`: 22px bars and their date axis.
    let peak = dist.buckets.iter().map(|b| b.value.unwrap_or(0.0)).fold(1.0, f64::max);
    let magnitude = 10f64.powi(peak.log10().floor() as i32);
    let ceiling = [1.0, 2.0, 5.0, 10.0].into_iter().find(|v| v * magnitude >= peak).unwrap_or(10.0) * magnitude;
    let leave = actions.clone();
    let bars = div()
        .id("edge-dock-history-bars")
        .h(px(22. * s))
        .flex()
        .gap(px(2. * s))
        .border_b_1()
        .border_color(theme::row_divider())
        .on_hover(move |hovered, _, cx| {
            if !*hovered {
                (leave.hover_bucket)(None, cx);
            }
        })
        .children(dist.buckets.iter().enumerate().map(|(i, bucket)| {
            let is_hovered = history.hovered_bucket.as_ref() == Some(&bucket.key);
            let key = bucket.key.clone();
            let actions = actions.clone();
            div()
                .id(SharedString::from(format!("edge-dock-history-bar-{i}")))
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_end()
                .justify_center()
                .on_hover(move |hovered, _, cx| {
                    if *hovered {
                        (actions.hover_bucket)(Some(key.clone()), cx);
                    }
                })
                .when_some(bucket.value, |el, value| {
                    el.child(
                        div()
                            .w_full()
                            .max_w(px(10. * s))
                            .min_h(px(2.))
                            .h(relative((value / ceiling).clamp(0.0, 1.0) as f32))
                            .rounded_t(px(3. * s))
                            .bg(color)
                            .opacity(if is_hovered { 1.0 } else { 0.6 }),
                    )
                })
        }));
    let first = dist.buckets.first().map(|b| month_day(b.at)).unwrap_or_default();
    let last = dist.buckets.last().map(|b| month_day(b.at)).unwrap_or_default();
    let axis = div()
        .flex()
        .justify_between()
        .mt(px(3. * s))
        .text_size(px(9. * s))
        .text_color(theme::muted())
        .child(first)
        .child(last);
    // Only the notes the row cannot show (a save error or an unallocated amount).
    let notes: Vec<String> = [
        (!history.persistent).then(|| t("limits.history.persistenceError").to_string()),
        (dist.unallocated > 0.0).then(|| {
            crate::i18n::t_with("limits.history.unallocated", &[("amount", &amount(dist.unallocated, &entry))])
                .to_string()
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    div()
        .id(SharedString::from(format!("edge-dock-history-{}", history.key)))
        .test_support()
        .flex()
        .flex_col()
        .min_w_0()
        .pt(px(12. * s))
        .text_size(px(10. * s))
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(header)
        .when(empty, |el| {
            el.child(
                div()
                    .py(px(12. * s))
                    .text_size(px(10. * s))
                    .text_color(theme::muted())
                    .child(t("limits.history.empty")),
            )
        })
        .when(!empty, |el| el.child(trend))
        .child(div().mt(px(6. * s)).flex().flex_col().child(bars).child(axis))
        .children(notes.into_iter().map(|n| div().text_size(px(9.5 * s)).text_color(theme::muted()).child(n)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn demo_history_reads_and_selects_weekly_first() {
        let summary = tm_core::limits::demo::demo_limits_summary(1_765_000_000_000);
        let claude = summary.providers.iter().find(|p| p.provider == "claude").unwrap();
        let (windows, persistent) = read(None, true, claude).unwrap();
        assert!(persistent && windows.len() >= 2);
        let history = InlineHistory::new("k".into(), false, "claude", windows, persistent, &HashMap::new());
        assert_eq!(history.current().unwrap().window.kind, tm_core::limits::WindowKind::Weekly);
        assert!(read(None, false, claude).is_none());
    }
}
