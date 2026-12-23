//! The Agent dashboard (upstream `src/agent/tui/agentView.mjs`).

use super::kit::*;
use super::model::{Event, LimitRow, PeriodView, SessionRow, Trend};
use super::parts::*;

/// Everything the Agent view shows.
#[derive(Debug, Clone, Default)]
pub struct AgentState {
    pub device: String,
    pub host: String,
    pub events: Vec<Event>,
    pub usage: Option<[Option<PeriodView>; 3]>,
    pub limits: Option<Vec<LimitRow>>,
    pub trend: Option<Trend>,
    pub scan_error: Option<String>,
    pub sync_error: Option<String>,
    pub uploading: bool,
    /// `HH:MM:SS` of the last successful upload.
    pub synced: Option<String>,
    pub latest: Option<String>,
}

fn duration(ms: f64) -> String {
    let minutes = (ms / 60000.0).round() as i64;
    format!("{}{}m", if minutes >= 60 { format!("{}h ", minutes / 60) } else { String::new() }, minutes % 60)
}

/// `Usage`: the headline keeps each figure beside its label.
fn usage(period: Option<&PeriodView>, width: usize, empty: &str) -> Vec<Spans> {
    let inner = width - 4;
    let Some(period) = period.filter(|p| p.total != 0.0) else {
        let right = period.map(|p| muted(estimate(Some(p)))).unwrap_or_default();
        return vec![row(inner, vec![shrink(muted(empty))], vec![shrink(right)])];
    };
    let exact = number(period.total);
    let mut facts: Vec<(&str, String, &str)> = vec![("Cost", estimate(Some(period)), "")];
    if let Some(m) = period.messages {
        facts.push(("Messages", number(m), " msgs"));
    }
    if let Some(a) = period.active_time_ms {
        facts.push(("Active", duration(a), " active"));
    }
    let length = |list: &[(&str, String, &str)], named: bool| {
        list.iter().map(|(name, value, unit)| len(value) + if named { len(name) + 1 } else { len(unit) }).sum::<usize>()
            + 3 * list.len().saturating_sub(1)
    };
    let room = inner as i64 - len(&exact) as i64 - 2;
    let named = length(&facts, true) as i64 <= room;
    let shown: Vec<_> = if named || length(&facts, false) as i64 <= room { facts.clone() } else { facts[..1].to_vec() };
    let compact_total = compact(period.total);
    let mut left = vec![fixed(heading(exact))];
    if period.total >= 1000.0 && (length(&shown, named) + len(&compact_total) + 4) as i64 <= room {
        left.push(fixed(muted(format!("  ≈ {compact_total}"))));
    }
    let mut right: Vec<Part> = Vec::new();
    for (index, (name, value, unit)) in shown.iter().enumerate() {
        if named && index > 0 {
            right.push(fixed(plain("   ")));
        }
        let prefix = if named {
            format!("{name} ")
        } else if index > 0 {
            " · ".into()
        } else {
            String::new()
        };
        let mut spans = join([muted(prefix), plain(value.clone())]);
        if !named {
            spans.extend(muted(*unit));
        }
        right.push(fixed(spans));
    }
    let mut lines = vec![row(inner, left, right)];
    lines.extend(anatomy(period, inner));
    lines
}

/// `Sessions`: each metric keeps its column across rows.
fn sessions(rows: &[SessionRow], width: usize, expanded: bool, now: i64) -> Panel {
    let clock =
        tm_core::sessions::Clock { now_ms: now, utc_offset_secs: chrono::Local::now().offset().local_minus_utc() };
    let details: Vec<Vec<String>> = rows
        .iter()
        .map(|s| {
            let mut d = s.details.clone();
            d.push(
                s.context
                    .as_ref()
                    .and_then(|c| c.percent_left(now))
                    .map(|p| format!("{p}% ctx left"))
                    .unwrap_or_default(),
            );
            d
        })
        .collect();
    let inner = width - 4;
    let tool = (rows.iter().map(|s| len(&s.label)).max().unwrap_or(0) + 2).min(14);
    let tokens = rows.iter().map(|s| len(&number(s.tokens))).max().unwrap_or(0) + 2;
    let costs: Vec<String> = rows.iter().map(|s| estimate_parts(Some(s.cost), s.unpriced)).collect();
    let cost = costs.iter().map(|c| len(c)).max().unwrap_or(0) + 2;
    let names: Vec<String> = rows
        .iter()
        .map(|s| {
            [Some(s.model.clone()), s.effort.clone()]
                .into_iter()
                .flatten()
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .collect();
    let times: Vec<String> = rows.iter().map(|s| tm_core::sessions::compact_time(s.time, clock)).collect();
    let name_width = names.iter().map(|n| len(n)).max().unwrap_or(0).min(24);
    let mut sizes: Vec<usize> = Vec::new();
    let mut room = inner as i64 - 2 - tool as i64 - name_width as i64 - 2 - tokens as i64 - cost as i64;
    let columns = details.first().map(Vec::len).unwrap_or(0);
    if !expanded {
        for i in 0..=columns {
            let required = (0..rows.len())
                .map(|j| len(if i > 0 { details[j].get(i - 1).map(String::as_str).unwrap_or("") } else { &times[j] }))
                .max()
                .unwrap_or(0);
            let size = if required > 0 { required + if i > 0 { 2 } else { 0 } } else { 0 };
            if i > 0 && size as i64 > room {
                break;
            }
            sizes.push(size);
            room -= size as i64;
        }
    }
    let mut body = Vec::new();
    for (index, session) in rows.iter().enumerate() {
        let identity = fixed(join([swatch(session.color.as_deref()), pad_to(plain(session.label.clone()), tool)]));
        if expanded {
            let mut activity = times[index].clone();
            for detail in &details[index] {
                if !detail.is_empty() && (len(&activity) + len(detail) + 3) as i64 <= inner as i64 - cost as i64 - 2 {
                    activity = format!("{activity} · {detail}");
                }
            }
            body.push(line(
                inner,
                vec![identity, label(&names[index], secondary()), fixed(heading(number(session.tokens)))],
                0,
                false,
            ));
            body.push(row(
                inner,
                vec![shrink(muted(format!("  {activity}")))],
                vec![fixed(muted(costs[index].clone()))],
            ));
            continue;
        }
        let activity: String = sizes
            .iter()
            .enumerate()
            .map(|(i, size)| {
                let value =
                    if i > 0 { details[index].get(i - 1).cloned().unwrap_or_default() } else { times[index].clone() };
                pad_start(&value, *size)
            })
            .collect();
        body.push(line(
            inner,
            vec![
                identity,
                label(&names[index], secondary()),
                fixed(join([
                    muted(activity),
                    plain(pad_start(&number(session.tokens), tokens)),
                    muted(pad_start(&costs[index], cost)),
                ])),
            ],
            0,
            false,
        ));
    }
    Panel::new("Sessions", Some("Latest".into()), width, body)
}

fn remaining(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let minutes = ms / 60000;
    if minutes >= 1440 {
        return format!("{}d {}h", minutes / 1440, minutes % 1440 / 60);
    }
    format!("{}{}m", if minutes >= 60 { format!("{}h ", minutes / 60) } else { String::new() }, minutes % 60)
}

/// `Limits`: what is left of each quota, tightest first when they cannot
/// all show.
fn limits(list: &[LimitRow], width: usize, count: usize, now: i64) -> Panel {
    let inner = width - 4;
    let mut order: Vec<usize> = (0..list.len()).collect();
    order.sort_by(|a, b| list[*a].left.partial_cmp(&list[*b].left).unwrap_or(std::cmp::Ordering::Equal));
    let tightest: std::collections::HashSet<usize> = order.into_iter().take(count).collect();
    let shown: Vec<&LimitRow> = list.iter().enumerate().filter(|(i, _)| tightest.contains(i)).map(|(_, l)| l).collect();
    let name = shown.iter().map(|l| len(&l.label)).max().unwrap_or(0).min(12) + 1;
    let kind = shown.iter().map(|l| len(&l.window)).max().unwrap_or(0).min(10) + 1;
    let space = inner as i64 - 2 - name as i64 - kind as i64;
    let bar = (space - 14).min(24);
    let reset_width = if space >= 12 {
        8
    } else if space >= 8 {
        4
    } else {
        0
    };
    let hint = if list.len() > count {
        format!("{}+{} more", if width >= 32 { "Left · " } else { "" }, list.len() - count)
    } else {
        "Remaining".into()
    };
    let body = shown
        .iter()
        .enumerate()
        .map(|(index, limit)| {
            let tone = if limit.left > 30.0 {
                MINT
            } else if limit.left > 10.0 {
                WARNING
            } else {
                DANGER
            };
            let reset = limit.resets_at.map(|r| remaining(r - now)).unwrap_or_default();
            let repeated = index > 0 && shown[index - 1].label == limit.label;
            let reset_text = if reset_width == 4 { reset.split(' ').next().unwrap_or("").to_string() } else { reset };
            let mut parts = vec![
                fixed(if repeated { plain("  ") } else { swatch(limit.color.as_deref()) }),
                fixed(pad_to(plain(if repeated { String::new() } else { limit.label.clone() }), name)),
                Part::Shrink(pad_to(muted(limit.window.clone()), kind), Trunc::End),
            ];
            if bar >= 4 {
                parts.push(fixed(meter(limit.left / 100.0, bar as usize, Some(tone))));
            }
            let mut figure = text(format!("{}%", limit.left.round()), Props::color(tone));
            if reset_width > 0 {
                figure.extend(muted(pad_start(&reset_text, reset_width)));
            }
            parts.push(Part::Grow { spans: figure, trunc: Trunc::Clip, right: true, pad_right: 0 });
            line(inner, parts, 0, false)
        })
        .collect();
    Panel::new("Limits", Some(hint), width, body)
}

fn activity(list: &[Event], width: usize, count: usize) -> Panel {
    Panel::new("Activity", None, width, events(list, count, width >= 44, width - 4))
}

/// The panels' layout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    pub ranks: usize,
    pub sessions: usize,
    pub chart: usize,
    pub side: usize,
    pub lines: usize,
    pub log: usize,
    pub gap: bool,
    pub expanded: bool,
}

/// `plan(rows, period, state)`: the headline and a compact ranking first,
/// then the chart grows without sacrificing sessions or sync status.
pub fn plan(rows: usize, period: Option<&PeriodView>, state: &AgentState) -> Layout {
    let has_total = period.is_some_and(|p| p.total > 0.0);
    let left = std::cell::Cell::new(rows as i64 - 3 - if has_total { 5 } else { 3 });
    let take = |cost: i64, wanted: bool| {
        if !wanted || left.get() < cost {
            return false;
        }
        left.set(left.get() - cost);
        true
    };
    let ranked = if has_total { period.map(|p| p.tools.len().max(p.models.len())).unwrap_or(0) } else { 0 };
    let sessions = period.map(|p| p.sessions.len()).unwrap_or(0);
    let log = state.events.len().min(3);
    let limit_count = state.limits.as_ref().map(Vec::len).unwrap_or(0);
    let mut layout = Layout::default();
    if take(ranked.min(3) as i64 + 2, ranked > 0) {
        layout.ranks = ranked.min(3);
    }
    layout.gap = take(1, state.trend.is_none() || rows >= 28);
    if take(1, log > 0) {
        layout.lines = 1;
    }
    if take(5, state.trend.is_some()) {
        layout.chart = 3;
    }
    let initial = if limit_count > 0 && layout.chart > 0 && left.get() < 7 { 1 } else { 2 };
    if take(initial.min(sessions) as i64 + 2, sessions > 0) {
        layout.sessions = initial.min(sessions);
    }
    if take(4 - layout.lines as i64, limit_count > 0) {
        layout.lines = 0;
        layout.side = 2;
    }
    if layout.chart > 0 && take(1, true) {
        layout.chart += 1;
    }
    if layout.side > 0 && take(1, true) {
        layout.side += 1;
    }
    while layout.chart > 0 && layout.chart < 7 && take(1, true) {
        layout.chart += 1;
    }
    while layout.sessions > 0 && layout.sessions < sessions && take(1, true) {
        layout.sessions += 1;
    }
    if layout.lines > 0 && take(log as i64 + 1, true) {
        layout.lines = 0;
        layout.log = log;
    }
    while layout.lines > 0 && layout.lines < log && take(1, true) {
        layout.lines += 1;
    }
    layout.expanded = layout.sessions > 0 && take(layout.sessions as i64, true);
    while layout.ranks > 0 && layout.ranks < ranked.min(5) && take(1, true) {
        layout.ranks += 1;
    }
    while layout.side > 0 && layout.side < limit_count.min(5) && take(1, true) {
        layout.side += 1;
    }
    while layout.chart > 0 && layout.chart < 10 && take(1, true) {
        layout.chart += 1;
    }
    layout
}

fn models(period: &PeriodView, wide: bool, width: usize) -> Vec<Spans> {
    let mut lines = vec![row(width, vec![shrink(muted("Top models"))], vec![shrink(muted("Tokens    Share"))])];
    for item in period.models.iter().take(2) {
        lines.push(line(
            width,
            vec![
                Part::Grow { spans: plain(item.label.clone()), trunc: Trunc::Middle, right: false, pad_right: 2 },
                fixed(join([
                    plain(if wide { number(item.tokens) } else { compact(item.tokens) }),
                    muted(pad_start(&percent(item.tokens, period.total), 9)),
                ])),
            ],
            0,
            false,
        ));
    }
    lines
}

/// `Dashboard({state, columns, rows, tab, views, now})`.
pub fn dashboard(
    state: &AgentState,
    columns: usize,
    rows: usize,
    tab: usize,
    views: Option<&[&str]>,
    now: i64,
    appearance: Appearance,
) -> Vec<Spans> {
    let period = state.usage.as_ref().and_then(|u| u[tab].as_ref());
    let error = state.scan_error.clone().or_else(|| state.sync_error.clone());
    let working = if state.uploading {
        "Syncing"
    } else if state.synced.is_some() {
        "Synced"
    } else {
        "Scanning"
    };
    if columns < 38 || rows < 9 {
        let status = match &error {
            Some(e) => text(format!("! {e}"), Props { color: Some(DANGER.into()), bold: true, ..Props::default() }),
            None => text(format!("● {working}"), Props::color(MINT)),
        };
        let second = match period {
            Some(p) => plain(format!("{}  {} tokens", LABELS[tab], compact(p.total))),
            None => plain(crate::brand::TITLE),
        };
        return vec![status, second, muted("Resize to 38×9 · q Quit")]
            .into_iter()
            .map(|l| truncate(&l, columns, Trunc::End))
            .collect();
    }
    let panels = columns >= 60 && rows >= 15;
    let width = 120.min(columns - if panels { 2 } else { 4 });
    let wide = width >= 58;
    let time = match (&state.synced, wide) {
        (Some(s), true) => format!(" {}", &s[..5.min(s.len())]),
        _ => String::new(),
    };
    let status = match &error {
        Some(e) => Status {
            label: format!("! {e}{}", if time.is_empty() { String::new() } else { format!(" · last{time}") }),
            short: None,
            bold: true,
            color: DANGER.into(),
        },
        None => Status {
            label: format!("● {working}{}", if state.uploading { "" } else { &time }),
            short: None,
            bold: false,
            color: MINT.into(),
        },
    };
    let empty = if state.scan_error.is_some() {
        "Scan failed · check agent logs"
    } else if state.usage.is_none() {
        "Reading local usage…"
    } else if period.is_some() {
        "No tool usage in this period"
    } else {
        "Period unavailable"
    };
    let layout = panels.then(|| plan(rows, period, state));
    let chart_on = layout.as_ref().is_some_and(|l| l.chart > 0);
    let footer_line = |w: usize| {
        footer(Footer {
            width: w,
            left: muted(format!("{} → {}", state.device, state.host)),
            latest: state.latest.as_deref(),
            devices: false,
            target: views.map(|_| "hub"),
            panels,
            chart: chart_on,
        })
    };
    let mut out: Vec<Spans> = Vec::new();
    if let Some(layout) = layout {
        let pad = |l: Spans, x: usize| join([plain(" ".repeat(x)), l, plain(" ".repeat(x))]);
        out.push(pad(pad(header(width - 4, "Agent", views, 1, Some(tab), &status), 2), 1));
        if layout.gap {
            out.push(blank(width + 2));
        }
        let mut total = Panel::new("Total tokens", None, width, usage(period, width, empty));
        total.primary = true;
        if layout.chart > 0
            && let Some(trend) = &state.trend
        {
            total.body.extend(trend_chart(trend, tab, width, layout.chart, appearance.outline));
        }
        let mut block: Vec<Spans> = total.render(appearance, None);
        if layout.ranks > 0
            && let Some(p) = period
        {
            block.extend(pair(
                width,
                |half| ranks("AI Tools", &p.tools, p.total, half, layout.ranks),
                |half| ranks("Models", &p.models, p.total, half, layout.ranks),
                appearance,
            ));
        }
        if layout.sessions > 0
            && let Some(p) = period
        {
            let shown: Vec<SessionRow> = p.sessions.iter().take(layout.sessions).cloned().collect();
            block.extend(sessions(&shown, width, layout.expanded, now).render(appearance, None));
        }
        if layout.side > 0 {
            let list = state.limits.clone().unwrap_or_default();
            block.extend(pair(
                width,
                |half| limits(&list, half, layout.side, now),
                |half| activity(&state.events, half, layout.side.min(3)),
                appearance,
            ));
        }
        if layout.log > 0 {
            block.extend(activity(&state.events, width, layout.log).render(appearance, None));
        }
        if layout.lines > 0 {
            block.extend(events(&state.events, layout.lines, true, width - 4).into_iter().map(|l| pad(l, 2)));
        }
        out.extend(block.into_iter().map(|l| pad(l, 1)));
        out.push(pad(pad(footer_line(width - 4), 2), 1));
        return out;
    }
    // Leave a spare line for the terminal cursor, including in split panes.
    let roomy = rows >= 17;
    let spaced = rows >= 14;
    let has_models = rows >= 11 && period.is_some_and(|p| !p.models.is_empty());
    let cost = estimate(period);
    let exact = period.map(|p| number(p.total)).unwrap_or_else(|| "—".into());
    let total = match period {
        Some(p) if len(&exact) + len(&cost) + len(LABELS[tab]) + 11 > width => compact(p.total),
        _ => exact,
    };
    let recent = if !has_models || rows >= 12 { 3 } else { 2 };
    let mut lines = vec![header(width, if wide { "Agent" } else { "" }, views, 1, None, &status)];
    if roomy {
        lines.push(blank(width));
    }
    lines.push(row(
        width,
        vec![fixed(muted(format!("{}  ", LABELS[tab]))), shrink(text(format!("{total} tokens"), Props::bold()))],
        vec![shrink(muted(cost))],
    ));
    match period.filter(|p| !p.tools.is_empty()) {
        Some(p) => lines.extend(mix(p, width)),
        None => {
            lines.push(pad_to(muted(empty), width));
            lines.push(blank(width));
        }
    }
    if spaced {
        lines.push(blank(width));
    }
    if has_models && let Some(p) = period {
        lines.extend(models(p, wide, width));
    }
    if spaced && has_models {
        lines.push(blank(width));
    }
    if roomy {
        lines.push(pad_to(muted("Recent activity"), width));
    }
    lines.extend(events(&state.events, recent, wide, width));
    if roomy {
        lines.push(blank(width));
    }
    lines.push(footer_line(width));
    lines.into_iter().map(|l| join([plain("  "), pad_to(l, width), plain("  ")])).collect()
}
