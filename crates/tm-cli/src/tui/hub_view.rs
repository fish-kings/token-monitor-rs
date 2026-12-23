//! The Hub dashboard (upstream `src/agent/tui/hubView.mjs`).

use super::kit::*;
use super::model::{DeviceView, Event, PeriodView, Trend};
use super::parts::*;

/// Everything the Hub view shows.
#[derive(Debug, Clone, Default)]
pub struct HubState {
    pub devices: Vec<DeviceView>,
    pub periods: [Option<PeriodView>; 3],
    pub trend: Option<Trend>,
    pub events: Vec<Event>,
    pub authenticated: bool,
    /// `host:port` the Hub listens on.
    pub address: String,
    /// The URL an Agent on another machine should use.
    pub url: String,
    /// Agent + Hub.
    pub combined: bool,
}

/// The local Agent's status in Agent + Hub.
#[derive(Debug, Clone, Default)]
pub struct LocalAgent {
    pub error: Option<String>,
    pub synced: Option<String>,
    pub uploading: bool,
}

fn mark(status: &str) -> (&'static str, Props) {
    match status {
        "live" => ("●", Props::color(MINT)),
        "idle" => ("◐", secondary()),
        _ => ("○", faint()),
    }
}

/// `orderDevices(devices, tab)`: the heaviest user of the period leads.
pub fn order_devices(devices: &[DeviceView], tab: usize) -> Vec<DeviceView> {
    let mut list = devices.to_vec();
    list.sort_by(|a, b| {
        b.periods[tab]
            .total
            .partial_cmp(&a.periods[tab].total)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.time.unwrap_or(i64::MIN).cmp(&a.time.unwrap_or(i64::MIN)))
            .then_with(|| super::model::locale_compare(&a.id, &b.id))
    });
    list
}

/// `selectedDeviceId(devices, tab, current)`: selection follows the device.
pub fn selected_device_id(devices: &[DeviceView], tab: usize, current: Option<&str>) -> Option<String> {
    if let Some(c) = current
        && devices.iter().any(|d| d.id == c)
    {
        return Some(c.to_string());
    }
    order_devices(devices, tab).first().map(|d| d.id.clone())
}

fn ago(time: Option<i64>, now: i64, short: bool) -> String {
    let Some(time) = time else { return "—".into() };
    let minutes = (now - time).div_euclid(60000);
    if minutes < 1 {
        return if short { "now".into() } else { "just now".into() };
    }
    let value = if minutes < 60 {
        format!("{minutes}m")
    } else if minutes < 1440 {
        format!("{}h", minutes / 60)
    } else {
        format!("{}d", minutes / 1440)
    };
    if short { value } else { format!("{value} ago") }
}

const STATUSES: [&str; 3] = ["live", "idle", "offline"];

/// `Fleet`: the period total, its cost and the device counts.
fn fleet(period: &PeriodView, devices: &[DeviceView], width: usize, full: bool) -> Vec<Spans> {
    let inner = width - 4;
    let exact = number(period.total);
    let cost = estimate(Some(period));
    let counts: Vec<(&str, usize)> = STATUSES
        .iter()
        .map(|s| (*s, devices.iter().filter(|d| d.status == *s).count()))
        .filter(|(_, c)| *c > 0)
        .collect();
    let named = len(&exact)
        + len(&cost)
        + counts.iter().map(|(s, c)| len(s) + c.to_string().len() + 6).sum::<usize>()
        + devices.len().to_string().len()
        + 22
        <= inner;
    let mut left = vec![fixed(heading(exact)), fixed(muted(" tokens"))];
    if inner >= 44 {
        left.push(fixed(muted("  ·  ")));
        left.push(fixed(plain(cost)));
    }
    let gap = if named { 3 } else { 2 };
    let mut right: Vec<Part> = Vec::new();
    if named {
        right.push(fixed(join([
            plain(devices.len().to_string()),
            muted(if devices.len() == 1 { " device" } else { " devices" }),
        ])));
    }
    for (status, count) in &counts {
        let (glyph, tone) = mark(status);
        let mut spans = join([text(format!("{glyph} "), tone), plain(count.to_string())]);
        if named {
            spans.extend(muted(format!(" {status}")));
        }
        right.push(fixed(spans));
    }
    let right = line_natural(
        right
            .into_iter()
            .enumerate()
            .flat_map(|(i, p)| if i > 0 { vec![fixed(plain(" ".repeat(gap))), p] } else { vec![p] })
            .collect(),
    );
    let mut lines = vec![row(inner, vec![shrink(line_natural(left))], vec![fixed(right)])];
    if full {
        lines.extend(mix(period, inner));
    }
    lines
}

#[allow(clippy::too_many_arguments)]
fn devices_panel(
    devices: &[DeviceView],
    tab: usize,
    total: f64,
    width: usize,
    count: usize,
    index: usize,
    local: Option<&str>,
    url: &str,
    authenticated: bool,
    now: i64,
) -> Panel {
    let inner = width - 4;
    if devices.is_empty() {
        let mut body = vec![pad_to(plain("Waiting for the first Agent…"), inner)];
        if count > 1 {
            body.push(pad_to(
                muted(format!("Point an Agent at {url}{}", if authenticated { " with the shared secret" } else { "" })),
                inner,
            ));
        }
        return Panel::new("Devices", None, width, body);
    }
    // Keep the selection in view without remembering a scroll position.
    let start = (index as i64 - (count / 2) as i64).min(devices.len() as i64 - count as i64).max(0) as usize;
    let tag = if inner >= 70 { " · this device" } else { " · local" };
    let name = devices
        .iter()
        .map(|d| len(&d.id) + if Some(d.id.as_str()) == local { len(tag) } else { 0 })
        .max()
        .unwrap_or(0)
        .min(30)
        + 2;
    let system =
        if inner >= 70 { devices.iter().map(|d| len(&d.system)).max().unwrap_or(0).clamp(6, 14) + 2 } else { 0 };
    let cost = if inner >= 92 { 11 } else { 0 };
    let last = if inner >= 56 { 10 } else { 5 };
    let bar = (inner as i64 - 4 - name as i64 - system as i64 - 8 - 7 - cost as i64 - last as i64).min(24);
    let head = |value: &str, size: usize| fixed(muted(pad_start(value, size)));
    let mut header_parts = vec![grow(muted("    Device"))];
    if system > 0 {
        header_parts.push(fixed(pad_to(muted("System"), system)));
    }
    header_parts.push(head("Tokens", 8));
    if bar >= 6 {
        header_parts.push(fixed(pad_to(muted("  Share"), bar as usize + 7)));
    }
    if cost > 0 {
        header_parts.push(head("Cost", cost));
    }
    header_parts.push(head(if last > 5 { "Last sync" } else { "Sync" }, last));
    let mut body = vec![line(inner, header_parts, 0, false)];
    for (i, device) in devices.iter().enumerate().skip(start).take(count) {
        let period = &device.periods[tab];
        let active = i == index;
        let (glyph, tone) = mark(device.status);
        let accent = |p: Props| if active { Props { color: Some(MINT.into()), bold: true, ..p } } else { p };
        let mut name_spans = text(device.id.clone(), accent(Props::default()));
        let local_tag = Some(device.id.as_str()) == local;
        let mut parts = vec![fixed(join([
            text(if active { "❯ " } else { "  " }, Props { color: Some(MINT.into()), bold: true, ..Props::default() }),
            text(format!("{glyph} "), tone),
        ]))];
        if local_tag {
            // The tag stays visible; the id truncates in the middle.
            parts.push(Part::Shrink(std::mem::take(&mut name_spans), Trunc::Middle));
            parts.push(fixed(muted(tag)));
            parts.push(fill());
            parts.push(fixed(plain(" ")));
        } else {
            parts.push(Part::Grow { spans: name_spans, trunc: Trunc::Middle, right: false, pad_right: 1 });
        }
        if system > 0 {
            parts.push(fixed(pad_to(muted(device.system.clone()), system)));
        }
        parts.push(fixed(if period.total > 0.0 {
            text(pad_start(&compact(period.total), 8), accent(Props::default()))
        } else {
            muted(pad_start("—", 8))
        }));
        if bar >= 6 {
            let bar = bar as usize;
            parts.push(fixed(if period.total > 0.0 && total > 0.0 {
                join([
                    plain("  "),
                    meter(period.total / total, bar, period.tools.first().and_then(|t| t.color.as_deref())),
                    muted(pad_start(&percent(period.total, total), 5)),
                ])
            } else {
                join([plain("  "), plain(" ".repeat(bar + 5))])
            }));
        }
        if cost > 0 {
            parts.push(fixed(muted(pad_start(
                &if period.total > 0.0 { estimate(Some(period)) } else { String::new() },
                cost,
            ))));
        }
        parts.push(fixed(muted(pad_start(&ago(device.time, now, last == 5), last))));
        let mut l = line(inner, parts, 0, false);
        if active && palette().rich {
            for s in l.iter_mut() {
                s.style = s.style.bg(hex("#183943").unwrap_or_default());
            }
        }
        body.push(l);
    }
    let hint = (devices.len() > count).then(|| format!("{}–{} of {}", start + 1, start + count, devices.len()));
    Panel::new("Devices", hint, width, body)
}

fn detail(device: &DeviceView, tab: usize, width: usize, now: i64) -> Panel {
    let period = &device.periods[tab];
    let compact_view = width < 40;
    let hint = if compact_view {
        device.status.to_string()
    } else {
        format!("{} · {}", device.status, ago(device.time, now, false))
    };
    let inner = width - 4;
    let mut body =
        vec![pad_to(muted([vec![device.system.clone()], device.detail.clone()].concat().join(" · ")), inner)];
    if period.total > 0.0 {
        let take = if compact_view {
            1
        } else if width >= 48 {
            3
        } else {
            2
        };
        let parts: Vec<Part> = period
            .tools
            .iter()
            .take(take)
            .map(|t| {
                Part::Shrink(
                    join([
                        swatch(t.color.as_deref()),
                        plain(t.label.clone()),
                        muted(format!(" {}", percent(t.tokens, period.total))),
                    ]),
                    Trunc::End,
                )
            })
            .collect();
        body.push(line(inner, parts, 2, false));
    } else {
        body.push(pad_to(muted("No usage in this period"), inner));
    }
    let mut left = Vec::new();
    if !compact_view && !period.models.is_empty() {
        left.push(fixed(muted("Top model ")));
    }
    left.push(Part::Shrink(plain(period.models.first().map(|m| m.label.clone()).unwrap_or_default()), Trunc::Middle));
    let right = if period.total > 0.0 {
        vec![fixed(join([muted(if compact_view { "  " } else { "  Cost " }), plain(estimate(Some(period)))]))]
    } else {
        Vec::new()
    };
    body.push(row(inner, left, right));
    Panel::new(&device.id, Some(hint), width, body)
}

/// The device table is the page; the summary and detail shrink first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubLayout {
    pub gap: bool,
    pub full: bool,
    pub detail: bool,
    pub visible: usize,
    pub chart: usize,
}

pub fn plan(rows: usize, period: &PeriodView, count: usize, trend: bool) -> HubLayout {
    let want = if count > 0 { count as i64 } else { 2 };
    let gap = rows >= 18;
    let mut left = rows as i64 - 3 - gap as i64;
    let full = period.total > 0.0 && left >= 8 + want.min(4);
    left -= if full { 5 } else { 3 };
    let detail = count > 0 && left >= 8 + want.min(4);
    if detail {
        left -= 5;
    }
    let visible = 1.max(want.min(left - if count > 0 { 3 } else { 2 }));
    left -= visible + if count > 0 { 3 } else { 2 };
    let chart = if count > 0 && trend && left >= 5 { (left - 2).min(9) as usize } else { 0 };
    HubLayout { gap, full, detail, visible: visible as usize, chart }
}

/// `HubDashboard({state, columns, rows, tab, selected, views, now})`.
#[allow(clippy::too_many_arguments)]
pub fn hub_dashboard(
    state: &HubState,
    latest: Option<&str>,
    local: Option<&str>,
    agent: Option<&LocalAgent>,
    columns: usize,
    rows: usize,
    tab: usize,
    selected: Option<&str>,
    views: Option<&[&str]>,
    now: i64,
    appearance: Appearance,
) -> Vec<Spans> {
    let empty = PeriodView::default();
    let period = state.periods[tab].as_ref().unwrap_or(&empty);
    let devices = order_devices(&state.devices, tab);
    let index = devices.iter().position(|d| Some(d.id.as_str()) == selected).unwrap_or(0);
    if columns < 38 || rows < 10 {
        return vec![heading(format!("Hub · {} devices", devices.len())), muted("Resize to 38×10 · q Quit")]
            .into_iter()
            .map(|l| truncate(&l, columns, Trunc::End))
            .collect();
    }
    let panels = columns >= 60 && rows >= 15;
    let width = 120.min(columns - if panels { 2 } else { 4 });
    let wide = width >= 58;
    let status = Status {
        label: format!("● Listening {}", state.address),
        short: Some(format!("● {}", state.address)),
        bold: false,
        color: MINT.into(),
    };
    let local_status = agent.map(|a| match &a.error {
        Some(e) => text(format!("! This device · {e}"), Props::color(DANGER)),
        None => {
            let mut s = if width >= 80 { muted("This device ") } else { Vec::new() };
            let label = if a.uploading {
                "● syncing".to_string()
            } else if let Some(t) = &a.synced {
                format!("● synced {}", &t[..5.min(t.len())])
            } else {
                "● scanning".into()
            };
            s.extend(text(label, Props::color(MINT)));
            s
        }
    });
    let layout = panels.then(|| plan(rows, period, devices.len(), state.trend.is_some()));
    let chart_on = layout.as_ref().is_some_and(|l| l.chart > 0);
    let footer_line = |w: usize| {
        footer(Footer {
            width: w,
            left: local_status
                .clone()
                .unwrap_or_else(|| muted(if state.authenticated { "Secret required" } else { "Local only" })),
            latest,
            devices: devices.len() > 1,
            target: views.map(|_| "this device"),
            panels,
            chart: chart_on,
        })
    };
    if let Some(layout) = layout {
        let pad = |l: Spans, x: usize| join([plain(" ".repeat(x)), l, plain(" ".repeat(x))]);
        let mut out = vec![pad(pad(header(width - 4, "Hub", views, 0, Some(tab), &status), 2), 1)];
        if layout.gap {
            out.push(blank(width + 2));
        }
        let mut all = Panel::new("All devices", None, width, fleet(period, &devices, width, layout.full));
        all.primary = true;
        if layout.chart > 0
            && let Some(trend) = &state.trend
        {
            all.body.extend(trend_chart(trend, tab, width, layout.chart, appearance.outline));
        }
        let mut block = all.render(appearance, None);
        block.extend(
            devices_panel(
                &devices,
                tab,
                period.total,
                width,
                layout.visible,
                index,
                local,
                &state.url,
                state.authenticated,
                now,
            )
            .render(appearance, None),
        );
        if layout.detail
            && let Some(device) = devices.get(index)
        {
            block.extend(pair(
                width,
                |half| detail(device, tab, half, now),
                |half| Panel::new("Activity", None, half, events(&state.events, 3, half >= 44, half - 4)),
                appearance,
            ));
        }
        out.extend(block.into_iter().map(|l| pad(l, 1)));
        out.push(pad(pad(footer_line(width - 4), 2), 1));
        return out;
    }
    let count = 1.max(devices.len().min(rows.saturating_sub(if rows >= 12 { 7 } else { 5 })));
    let start = (index as i64 - (count / 2) as i64).min(devices.len() as i64 - count as i64).max(0) as usize;
    let mut lines = vec![header(width, "Hub", views, 0, None, &status)];
    if rows >= 12 {
        lines.push(blank(width));
    }
    let mut left =
        vec![fixed(muted(format!("{}  ", LABELS[tab]))), fixed(heading(format!("{} tokens", compact(period.total))))];
    if wide {
        left.push(fixed(muted(format!("  {}", estimate(Some(period))))));
    }
    let live = devices.iter().filter(|d| d.status == "live").count();
    lines.push(row(
        width,
        vec![shrink(line_natural(left))],
        vec![fixed(muted(format!("  {live} of {} live", devices.len())))],
    ));
    if devices.is_empty() {
        lines.push(pad_to(muted("Waiting for the first Agent…"), width));
    }
    for (i, device) in devices.iter().enumerate().skip(start).take(count) {
        let (glyph, tone) = mark(device.status);
        let active = i == index;
        let accent =
            if active { Props { color: Some(MINT.into()), bold: true, ..Props::default() } } else { Props::default() };
        let mut l = line(
            width,
            vec![
                fixed(join([
                    text(
                        if active { "❯ " } else { "  " },
                        Props { color: Some(MINT.into()), bold: true, ..Props::default() },
                    ),
                    text(format!("{glyph} "), tone),
                ])),
                Part::Grow { spans: text(device.id.clone(), accent), trunc: Trunc::Middle, right: false, pad_right: 1 },
                fixed(join([
                    plain(pad_start(&compact(device.periods[tab].total), 7)),
                    muted(pad_start(&ago(device.time, now, true), 5)),
                ])),
            ],
            0,
            false,
        );
        if active && palette().rich {
            for s in l.iter_mut() {
                s.style = s.style.bg(hex("#183943").unwrap_or_default());
            }
        }
        lines.push(l);
    }
    if rows >= 12 {
        lines.push(blank(width));
    }
    lines.push(footer_line(width));
    lines.into_iter().map(|l| join([plain("  "), pad_to(l, width), plain("  ")])).collect()
}
