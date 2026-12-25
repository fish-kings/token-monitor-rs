//! Painting the window list (`.limit-windows` and its rows, `styles.css`
//! `.limit-window*`, `.limit-meter*`, `.limit-reset*`, `.limit-spend*`,
//! `.limit-reset-credits*`, `.limit-window-group*`) and the ⓘ detail
//! tooltip (`windowsView.js:51 detailTooltipNode`, `:411 limitDetailInfoNode`,
//! `.limit-detail-tooltip*`).

use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::motion::{Frame, LimitMotion};
use super::nodes::{Body, Entry, Item, WindowItem, Windows};
use crate::theme::{self, alpha};
use crate::ui::tabular_nums;

/// Hover affordances open at once (upstream shows them on `pointerenter`).
const TOOLTIP_DELAY: Duration = Duration::from_millis(60);

/// What a list paint needs beyond the data.
pub(crate) struct Paint<'a> {
    pub color: Rgba,
    pub account_row: bool,
    pub stale: bool,
    /// Element id prefix (unique per row).
    pub id: String,
    /// `providerKey` of the row (the motion key prefix).
    pub row_key: String,
    pub motion: &'a mut LimitMotion,
    /// Pending ghost rows: no values, pulsing meters.
    pub ghost: bool,
    /// A history-capable row's hover group: its meters glow on hover
    /// (`.limit-row[data-limit-history]:hover .limit-meter`), and while its
    /// card is open (`.is-history-active`).
    pub history_group: Option<SharedString>,
    pub history_active: bool,
}

// ---------------------------------------------------------------------------
// Tooltip
// ---------------------------------------------------------------------------

/// The popover (`.limit-detail-tooltip`).
pub(crate) struct DetailTooltip {
    entries: Vec<Entry>,
    /// `.codex-reset-forecast-disclaimer` footer.
    footer: Option<SharedString>,
    /// The forecast's narrower, wrapping card.
    forecast: bool,
}

impl Render for DetailTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // Rows are grid cells padded to the widest row; consecutive rows form
        // one aligned table (columns of cells), full lines sit between them.
        let columns = self
            .entries
            .iter()
            .map(|e| match e {
                Entry::Row(cells) => cells.len(),
                Entry::Full { .. } => 0,
            })
            .max()
            .unwrap_or(0)
            .max(1);
        let line = theme::line_rgb();
        let forecast = self.forecast;
        let table = |rows: &[&Vec<String>]| -> AnyElement {
            div()
                .flex()
                .flex_none()
                .gap(px(12.))
                .children((0..columns).map(|c| {
                    let first = c == 0;
                    div().flex().flex_col().flex_none().gap(px(4.)).when(!first, |el| el.items_end()).children(
                        rows.iter().map(move |cells| {
                            let text = cells.get(c).cloned().unwrap_or_default();
                            let cell = div().h(theme::ts(12.)).whitespace_nowrap().child(text);
                            if first {
                                cell
                            } else {
                                let cell = cell.text_color(theme::text()).opacity(0.54);
                                if forecast && c + 1 == columns { cell.max_w(px(150.)) } else { cell }
                            }
                        }),
                    )
                }))
                .into_any_element()
        };
        let mut body: Vec<AnyElement> = Vec::new();
        let mut pending: Vec<&Vec<String>> = Vec::new();
        for entry in &self.entries {
            match entry {
                Entry::Row(cells) => pending.push(cells),
                Entry::Full { text, caption, heading, separated } => {
                    if !pending.is_empty() {
                        body.push(table(&pending));
                        pending.clear();
                    }
                    // A long line wraps at the 210px bound.
                    let long = text.chars().count() > 34;
                    let mut cell = div().flex_none();
                    cell = if long { cell.w(px(210.)).whitespace_normal() } else { cell.whitespace_nowrap() };
                    if *separated {
                        cell = if forecast {
                            cell.mt(px(1.)).pt(px(8.)).relative().child(feathered_line())
                        } else {
                            cell.mt(px(-1.)).pt(px(5.)).border_t_1().border_color(alpha(line, 0.16))
                        };
                    }
                    if *caption {
                        cell = cell.text_size(theme::ts(8.)).line_height(theme::ts(10.)).opacity(0.66);
                    }
                    if *heading {
                        cell = cell.text_color(theme::text()).font_weight(FontWeight::SEMIBOLD).opacity(0.82);
                    }
                    body.push(cell.child(text.clone()).into_any_element());
                }
            }
        }
        if !pending.is_empty() {
            body.push(table(&pending));
        }
        if let Some(footer) = &self.footer {
            body.push(
                div()
                    .w(px(210.))
                    .mt(px(-2.))
                    .pt(px(5.))
                    .border_t_1()
                    .border_color(alpha(line, 0.16))
                    .text_size(theme::ts(8.))
                    .line_height(theme::ts(10.8))
                    .opacity(0.66)
                    .whitespace_normal()
                    .child(footer.clone())
                    .into_any_element(),
            );
        }
        let glass = theme::glass_rgb();
        let overlay = theme::overlay_rgb();
        div().p(px(1.)).font_family(theme::ui_font()).child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(px(4.))
                .px(px(7.))
                .py(px(6.))
                .border_1()
                .border_color(alpha(line, 0.22))
                .rounded(px(7.))
                // `rgba(glass, .76)` over a 28px backdrop blur, which a GPUI
                // tooltip cannot sample: the glass is drawn near-opaque.
                .bg(alpha(glass, 0.96))
                .shadow(vec![BoxShadow {
                    color: Hsla::from(Rgba { r: 0., g: 0., b: 0., a: 0.2 }),
                    offset: point(px(0.), px(10.)),
                    blur_radius: px(28.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .text_size(theme::ts(10.))
                .line_height(theme::ts(12.))
                .text_color(theme::muted())
                .child(div().absolute().inset_0().rounded(px(7.)).bg(linear_gradient(
                    180.,
                    linear_color_stop(alpha(overlay, 0.075), 0.),
                    linear_color_stop(alpha(overlay, 0.025), 1.),
                )))
                .children(body),
        )
    }
}

fn feathered_line() -> AnyElement {
    super::feathered_rule()
}

/// Attach the detail popover to a trigger.
pub(crate) fn with_tooltip(
    el: Stateful<Div>,
    entries: Vec<Entry>,
    footer: Option<SharedString>,
    forecast: bool,
) -> Stateful<Div> {
    if entries.is_empty() && footer.is_none() {
        return el;
    }
    el.tooltip(move |_, cx| {
        let (entries, footer) = (entries.clone(), footer.clone());
        cx.new(|_| DetailTooltip { entries, footer, forecast }).into()
    })
    .tooltip_show_delay(TOOLTIP_DELAY)
}

/// `limitDetailInfoNode`: the 14px ⓘ wrap with its popover.
pub(crate) fn info_node(id: impl Into<ElementId>, entries: Vec<Entry>) -> Option<AnyElement> {
    info_node_with(id, entries, None, false)
}

pub(crate) fn info_node_with(
    id: impl Into<ElementId>,
    entries: Vec<Entry>,
    footer: Option<SharedString>,
    forecast: bool,
) -> Option<AnyElement> {
    if entries.is_empty() {
        return None;
    }
    let line = theme::line_rgb();
    let wrap = div().id(id).size(px(14.)).flex_none().flex().items_center().justify_center().group("limit-info").child(
        // `.limit-detail-tooltip-trigger`
        div()
            .size(px(10.))
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(alpha(line, 0.22))
            .rounded_full()
            .bg(alpha(theme::overlay_rgb(), 0.035))
            .text_color(theme::text())
            .text_size(theme::ts(7.))
            .line_height(theme::ts(7.))
            .font_weight(FontWeight::BOLD)
            .opacity(0.48)
            .group_hover("limit-info", |s| s.opacity(0.72))
            .child("i"),
    );
    Some(with_tooltip(wrap, entries, footer, forecast).into_any_element())
}

// ---------------------------------------------------------------------------
// The list
// ---------------------------------------------------------------------------

/// `.limit-windows`: two columns; a wide cell spans the row, a half cell
/// followed by a wide one sits alone.
pub(crate) fn render_windows(windows: &Windows, paint: &mut Paint) -> Option<AnyElement> {
    if windows.items.is_empty() {
        return None;
    }
    // `.limit-windows-cursor` and account rows: 8px; else 10px.
    let cursor = windows.single_column && !windows.items.iter().any(|i| matches!(i.body, Body::Group { .. }));
    let gap = if cursor || paint.account_row { 8. } else { 10. };
    let only = windows.items.len() == 1;
    let cells = layout(&windows.items, windows.single_column || only);
    let rows: Vec<AnyElement> = cells
        .into_iter()
        .map(|row| match row {
            Row::Full(i) => cell(&windows.items[i], i, paint),
            Row::Pair(a, b) => div()
                .flex()
                .gap(px(gap))
                .child(div().flex_1().min_w_0().flex().flex_col().child(cell(&windows.items[a], a, paint)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .when_some(b, |el, b| el.child(cell(&windows.items[b], b, paint))),
                )
                .into_any_element(),
        })
        .collect();
    Some(div().flex().flex_col().gap(px(gap)).children(rows).into_any_element())
}

enum Row {
    Full(usize),
    Pair(usize, Option<usize>),
}

/// CSS grid auto-placement for `1fr 1fr` with spanning cells.
fn layout(items: &[Item], single: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut i = 0;
    while i < items.len() {
        if single || items[i].wide {
            rows.push(Row::Full(i));
            i += 1;
            continue;
        }
        let partner = items.get(i + 1).filter(|n| !n.wide).map(|_| i + 1);
        rows.push(Row::Pair(i, partner));
        i += if partner.is_some() { 2 } else { 1 };
    }
    rows
}

fn cell(item: &Item, index: usize, paint: &mut Paint) -> AnyElement {
    let id = format!("{}-{index}", paint.id);
    match &item.body {
        Body::Window(w) => window_cell(w, item.no_reset, &id, paint),
        Body::Note { label, summary, entries } => note_cell(label, summary, entries.clone(), &id, paint),
        Body::ResetCredits { value, timeline, entries } => reset_credits_cell(value, timeline, entries.clone(), &id),
        Body::FreeModel(model) => super::free_models::model_cell(model, &id, paint.stale),
        Body::Group { title, items } => {
            let inner = Windows { items: items.clone(), single_column: false };
            let prev = std::mem::replace(&mut paint.id, format!("{id}-g"));
            let list = render_windows(&inner, paint);
            paint.id = prev;
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(px(6.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::ts(10.))
                        .line_height(theme::ts(12.))
                        .text_color(theme::text())
                        .child(title.clone()),
                )
                .children(list)
                .into_any_element()
        }
    }
}

/// `.limit-window-text`.
fn text_line(label: &str, right: AnyElement) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .min_w_0()
        .text_size(theme::ts(10.))
        .line_height(theme::ts(12.))
        .text_color(theme::readable_muted())
        .child(div().min_w_0().truncate().child(label.to_string()))
        .child(right)
}

/// A ghost bar (`.ghost-bar.is-<size>`).
pub(crate) fn ghost_bar(width: f32, height: f32, opacity: f32) -> AnyElement {
    div()
        .w(px(width))
        .h(px(height))
        .flex_none()
        .rounded(px(4.))
        .bg(alpha(theme::line_rgb(), 0.09))
        .opacity(opacity)
        .into_any_element()
}

/// `limitWindowNode`.
fn window_cell(w: &WindowItem, no_reset: bool, id: &str, paint: &mut Paint) -> AnyElement {
    let frame = if paint.ghost || !w.show_meter {
        Frame { fill: w.fill, number: None, glow: 0.0 }
    } else {
        let key = format!("{}\0{}", paint.row_key, w.motion_key);
        let display = w.motion_value.as_ref().map(|(v, _)| *v).or(Some(w.fill));
        paint.motion.frame(&key, w.motion_remaining, display, &w.resets_at, w.fill)
    };
    let value_text = match (&w.motion_value, frame.number) {
        (Some((_, suffix)), Some(n)) => format!("{} {suffix}", super::format_percent(n)),
        _ => w.value.clone(),
    };
    let value_color = if paint.stale { theme::muted() } else { theme::text() };
    let value =
        div().flex_none().text_color(value_color).whitespace_nowrap().font_features(tabular_nums()).child(value_text);
    let right = match &w.value_info {
        Some(entries) => div()
            .flex()
            .flex_none()
            .items_center()
            .justify_end()
            .gap(px(5.))
            .child(value)
            .children(info_node(SharedString::from(format!("{id}-info")), entries.clone()))
            .into_any_element(),
        None => value.into_any_element(),
    };
    let fill = paint.color;
    let glow = vec![BoxShadow {
        color: Hsla::from(Rgba { a: 0.55, ..fill }),
        offset: point(px(0.), px(0.)),
        blur_radius: px(3.),
        spread_radius: px(0.),
        inset: false,
    }];
    let meter = w.show_meter.then(|| {
        let fraction = (frame.fill / 100.0).clamp(0.0, 1.0) as f32;
        div()
            .when(paint.history_active, |el| el.shadow(glow.clone()))
            .when_some(paint.history_group.clone(), |el, group| el.group_hover(group, move |s| s.shadow(glow.clone())))
            .w_full()
            .h(px(6.))
            .rounded(px(3.))
            .overflow_hidden()
            .bg(Rgba { a: 0.16, ..fill })
            .child(
                div()
                    .relative()
                    .h_full()
                    .w(relative(fraction))
                    .rounded(px(3.))
                    .bg(Rgba { a: fill.a * w.tone, ..fill })
                    .when(frame.glow > 0.0, |el| {
                        el.child(div().absolute().inset_0().bg(Rgba { r: 1., g: 1., b: 1., a: 0.58 * frame.glow }))
                    }),
            )
    });
    let reset = (!no_reset).then(|| {
        let note = !w.show_meter;
        let base = div()
            .min_w_0()
            .text_size(theme::ts(if note { 10. } else { 9. }))
            .line_height(theme::ts(if note { 12. } else { 11. }))
            .text_color(theme::readable_muted())
            .when(!note, |el| el.min_h(px(11.)));
        if w.detail.is_empty() {
            base.when(!note, |el| el.truncate()).child(w.reset.clone()).into_any_element()
        } else {
            base.flex()
                .justify_between()
                .gap(px(8.))
                .child(div().min_w_0().truncate().child(w.reset.clone()))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_color(theme::text())
                        .opacity(0.7)
                        .font_features(tabular_nums())
                        .child(w.detail.clone()),
                )
                .into_any_element()
        }
    });
    let label = if paint.ghost { String::new() } else { w.label.clone() };
    let text = if paint.ghost {
        div()
            .flex()
            .items_center()
            .justify_between()
            .min_h(theme::ts(12.))
            .child(ghost_bar(48., 6., 1.))
            .child(ghost_bar(34., 7., 1.))
    } else {
        text_line(&label, right)
    };
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(if w.show_meter { 5. } else { 3. }))
        .child(text)
        .children(meter.map(|m| if paint.ghost { m.bg(alpha(theme::line_rgb(), 0.07)) } else { m }))
        .children(if paint.ghost { w.show_meter.then(|| ghost_bar(24., 6., 1.)) } else { reset })
        .into_any_element()
}

/// `limitNoteRowNode` (`.limit-window-note.limit-spend`).
fn note_cell(label: &str, summary: &str, entries: Option<Vec<Entry>>, id: &str, paint: &Paint) -> AnyElement {
    let color = if paint.stale { theme::muted() } else { theme::text() };
    let right = div()
        .flex()
        .min_w_0()
        .items_center()
        .justify_end()
        .gap(px(5.))
        .text_color(color)
        .when(!summary.is_empty(), |el| {
            el.child(div().min_w_0().truncate().font_features(tabular_nums()).child(summary.to_string()))
        })
        .children(entries.and_then(|e| info_node(SharedString::from(format!("{id}-info")), e)));
    div().flex().flex_col().min_w_0().child(text_line(label, right.into_any_element())).into_any_element()
}

/// `resetCreditsNode` (`.limit-reset-credits`).
fn reset_credits_cell(value: &str, timeline: &[String], entries: Vec<Entry>, id: &str) -> AnyElement {
    let times = timeline.iter().enumerate().map(|(i, text)| {
        div()
            .flex()
            .items_baseline()
            .gap(px(3.))
            .whitespace_nowrap()
            .when(i > 0, |el| el.ml(px(3.)).child(div().opacity(0.72).child("·")))
            .child(text.clone())
    });
    let group = (!timeline.is_empty() || !entries.is_empty()).then(|| {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .when(!timeline.is_empty(), |el| {
                el.child(div().flex().items_baseline().text_color(theme::text()).opacity(0.66).children(times))
            })
            .children(info_node(SharedString::from(format!("{id}-info")), entries))
    });
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .min_h(px(11.))
        .text_size(theme::ts(9.))
        .line_height(theme::ts(10.35))
        .text_color(theme::muted())
        .opacity(0.92)
        .child(
            div()
                .flex()
                .min_w_0()
                .items_baseline()
                .justify_between()
                .gap(px(12.))
                .child(div().min_w_0().truncate().child(value.to_string()))
                .children(group),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::limits::nodes::note_node;

    #[::core::prelude::v1::test]
    fn grid_placement_matches_css() {
        let half = || note_node("a", "b", None);
        let mut items = vec![half(), half(), half(), half()];
        for i in &mut items {
            i.wide = false;
        }
        items[2].wide = true;
        let rows = layout(&items, false);
        assert!(matches!(rows[0], Row::Pair(0, Some(1))));
        assert!(matches!(rows[1], Row::Full(2)));
        assert!(matches!(rows[2], Row::Pair(3, None)));
    }
}
