//! Shared dashboard parts (upstream `src/agent/tui/parts.mjs`): the header,
//! footer, tool mix, token anatomy, rankings, trend chart and activity.

use super::kit::*;
use super::model::{Event, Item, PeriodView, Trend};

pub const LABELS: [&str; 3] = ["Today", "Month", "Total"];

/// `formatCompactTokens(value)` (western units, English).
pub fn compact(value: f64) -> String {
    tm_core::compact::format_tokens(value.round(), tm_core::compact::Units::Western, "en")
}

/// `number.format(value)` (en-US grouping).
pub fn number(value: f64) -> String {
    let rounded = value.round();
    if rounded < 0.0 {
        format!("-{}", tm_core::format::number((-rounded) as u64))
    } else {
        tm_core::format::number(rounded as u64)
    }
}

/// JS `String.length` for the layout arithmetic (UTF-16 units).
pub fn len(value: &str) -> usize {
    value.encode_utf16().count()
}

pub fn pad_start(value: &str, width: usize) -> String {
    let n = len(value);
    if n >= width { value.to_string() } else { format!("{}{value}", " ".repeat(width - n)) }
}

/// `estimate(period)`: the cost, `—` when unknown, `+ ?` when partly unpriced.
pub fn estimate_parts(cost: Option<f64>, unpriced: f64) -> String {
    let Some(cost) = cost.filter(|c| c.is_finite()) else { return "—".into() };
    if unpriced > 0.0 && cost == 0.0 {
        return "—".into();
    }
    let amount =
        if cost >= 0.01 { format!("${cost:.2}") } else { tm_core::currency::format_from_usd(cost, "USD", 1.0) };
    format!("{amount}{}", if unpriced > 0.0 { " + ?" } else { "" })
}

pub fn estimate(period: Option<&PeriodView>) -> String {
    match period {
        Some(p) => estimate_parts(p.cost, p.unpriced),
        None => "—".into(),
    }
}

/// The header status.
#[derive(Debug, Clone)]
pub struct Status {
    pub label: String,
    pub short: Option<String>,
    pub bold: bool,
    pub color: String,
}

/// `Header`: the brand, the role or the view switcher, the periods and one
/// status. The status gives up its detail, then the periods their
/// unselected names.
pub fn header(
    width: usize,
    role: &str,
    views: Option<&[&str]>,
    view: usize,
    tab: Option<usize>,
    status: &Status,
) -> Spans {
    let used = 15
        + match views {
            Some(v) => len(&v.join("  ")) + 6,
            None => len(role) + 2,
        };
    let name = if len(&status.label) + used + 25 <= width || status.short.is_none() {
        status.label.clone()
    } else {
        status.short.clone().unwrap_or_default()
    };
    let all = width >= used + len(&name) + 25;
    let compact = used + len(&name) + if tab.is_none() { 2 } else { 9 } > width;
    let brand = if compact { text("Σ", Props::bold()) } else { text(crate::brand::TITLE, Props::bold()) };
    let mut left = vec![fixed(brand), fixed(plain("  "))];
    match views {
        Some(v) => {
            for (i, item) in v.iter().enumerate() {
                left.push(fixed(super::kit::tab(if compact && i > 0 { "Local" } else { item }, i == view)));
            }
        }
        None => left.push(shrink(muted(role))),
    }
    let mut parts = vec![Part::Shrink(line_natural(left), Trunc::End)];
    if let Some(tab) = tab {
        let mut periods = Vec::new();
        for (i, item) in LABELS.iter().enumerate() {
            if i == tab || all {
                if !periods.is_empty() {
                    periods.push(fixed(plain("  ")));
                }
                let props =
                    if i == tab { Props { bold: true, underline: all, ..Props::default() } } else { secondary() };
                periods.push(fixed(text(*item, props)));
            }
        }
        parts.push(Part::Shrink(line_natural(periods), Trunc::End));
    }
    parts.push(Part::Shrink(
        text(name, Props { color: Some(status.color.clone()), bold: status.bold, ..Props::default() }),
        Trunc::End,
    ));
    line(width, parts, 0, true)
}

/// `Footer` inputs.
pub struct Footer<'a> {
    pub width: usize,
    pub left: Spans,
    pub latest: Option<&'a str>,
    pub devices: bool,
    pub target: Option<&'a str>,
    pub panels: bool,
    pub chart: bool,
}

/// `Footer`: quit and the view switcher stay even in a split terminal.
pub fn footer(f: Footer<'_>) -> Spans {
    let mut hints: Vec<(String, String)> = vec![("q".into(), "quit".into())];
    let mut room = f.width as i64 - 6;
    let add = |hints: &mut Vec<(String, String)>, room: &mut i64, key: &str, action: &str| {
        let size = (len(key) + len(action) + 4) as i64;
        if *room < size {
            return;
        }
        hints.insert(0, (key.into(), action.into()));
        *room -= size;
    };
    let mut notice = String::new();
    if let Some(latest) = f.latest {
        let version = format!("↑ v{latest} · tm update");
        notice = if room >= len(&version) as i64 + 26 { version } else { "↑ tm update".into() };
        room -= len(&notice) as i64 + 3;
    }
    if let Some(target) = f.target {
        let action = if room >= 31 { target } else { "view" };
        add(&mut hints, &mut room, "tab", action);
    }
    if f.devices {
        add(&mut hints, &mut room, "↑ ↓", "device");
    }
    if room >= 26 {
        add(&mut hints, &mut room, "← →", "period");
    }
    if f.chart && room >= 36 {
        add(&mut hints, &mut room, "c", "chart");
    }
    if f.panels && room >= 37 {
        add(&mut hints, &mut room, "b", "frame");
    }
    let mut right = Vec::new();
    if !notice.is_empty() {
        right.extend(text(format!("{notice}   "), Props::color(MINT)));
    }
    right.extend(keys(&hints));
    let mut parts = Vec::new();
    if room > 5 {
        parts.push(Part::Grow { spans: f.left, trunc: Trunc::End, right: false, pad_right: 2 });
    }
    parts.push(fixed(right));
    line(f.width, parts, 0, true)
}

/// `Mix`: the tool strip and its legend, always over the same groups.
pub fn mix(period: &PeriodView, width: usize) -> Vec<Spans> {
    let total = period.total;
    let mut items: Vec<Item> = period.tools.iter().take(3).cloned().collect();
    let mut rest: f64 = period.tools.iter().skip(3).map(|t| t.tokens).sum();
    let fits = |items: &[Item], rest: f64| {
        items.iter().map(|t| len(&t.label) + len(&percent(t.tokens, total)) + 5).sum::<usize>()
            + if rest > 0.0 { 13 } else { 0 }
            <= width + 2
    };
    while items.len() > 1 && !fits(&items, rest) {
        rest += items.pop().map(|t| t.tokens).unwrap_or(0.0);
    }
    if rest > 0.0 {
        items.push(Item { id: None, label: "Other".into(), tokens: rest, color: Some(NEUTRAL.into()) });
    }
    let strip_items: Vec<StripItem> =
        items.iter().map(|t| StripItem { tokens: t.tokens, color: t.color.as_deref() }).collect();
    let legend: Vec<Part> = items
        .iter()
        .map(|t| {
            Part::Shrink(
                join([
                    swatch(t.color.as_deref()),
                    plain(t.label.clone()),
                    muted(format!(" {}", percent(t.tokens, total))),
                ]),
                Trunc::End,
            )
        })
        .collect();
    vec![pad_to(strip(&strip_items, width, total), width), line(width, legend, 2, true)]
}

const COMPONENT_STYLES: [(&str, &str, &str); 5] = [
    ("cacheMiss", "Input", "#70baf5"),
    ("cacheRead", "Cache read", MINT),
    ("cacheWrite", "Cache write", "#b394f4"),
    ("output", "Output", "#f4a073"),
    ("unclassified", "Unknown", "#929eac"),
];

/// `Anatomy`: the token components and the cache hit rate.
pub fn anatomy(period: &PeriodView, width: usize) -> Vec<Spans> {
    let c = &period.components;
    let value = |key: &str| match key {
        "cacheMiss" => c.cache_miss,
        "cacheRead" => c.cache_read,
        "cacheWrite" => c.cache_write,
        "output" => c.output,
        _ => c.unclassified,
    };
    let mut items: Vec<(String, &str, f64, String)> = COMPONENT_STYLES
        .iter()
        .filter(|(key, ..)| value(key) > 0.0)
        .map(|(key, name, color)| (name.to_string(), *color, value(key), compact(value(key))))
        .collect();
    if items.is_empty() {
        return Vec::new();
    }
    let rate = match c.cache_hit_rate {
        None => String::new(),
        Some(hit) if (0.9995..1.0).contains(&hit) => ">99.9%".into(),
        Some(hit) if (0.995..1.0).contains(&hit) => format!("{:.1}%", hit * 100.0),
        Some(hit) => format!("{}%", (hit * 100.0).round()),
    };
    let rate_width = if rate.is_empty() { 0 } else { "Cache hit ".len() + len(&rate) };
    let length =
        |items: &[(String, &str, f64, String)]| items.iter().map(|(l, _, _, v)| len(l) + len(v) + 5).sum::<usize>();
    if length(&items) + rate_width > width {
        for item in items.iter_mut() {
            item.0 = match item.0.as_str() {
                "Cache read" => "Read".into(),
                "Cache write" => "Write".into(),
                "Unknown" => "Other".into(),
                other => other.into(),
            };
        }
    }
    if length(&items) > width {
        for item in items.iter_mut() {
            item.0 = match item.0.as_str() {
                "Input" => "In".into(),
                "Output" => "Out".into(),
                other => other.into(),
            };
        }
    }
    let strip_items: Vec<StripItem> =
        items.iter().map(|(_, color, tokens, _)| StripItem { tokens: *tokens, color: Some(color) }).collect();
    let gap = if length(&items) > width { 1 } else { 2 };
    let legend: Vec<Part> = items
        .iter()
        .map(|(name, color, _, value)| {
            fixed(join([swatch(Some(color)), muted(format!("{name} ")), plain(value.clone())]))
        })
        .collect();
    let legend = line_natural(
        legend
            .into_iter()
            .enumerate()
            .flat_map(|(i, p)| if i > 0 { vec![fixed(plain(" ".repeat(gap))), p] } else { vec![p] })
            .collect(),
    );
    let mut right = Vec::new();
    if !rate.is_empty() && length(&items) + rate_width <= width {
        right.push(fixed(join([muted("Cache hit "), plain(rate)])));
    }
    vec![
        pad_to(strip(&strip_items, width, period.total), width),
        row(width, vec![Part::Shrink(legend, Trunc::End)], right),
    ]
}

/// `Ranks`: a ranking panel with aligned figures.
pub fn ranks(title: &str, items: &[Item], total: f64, width: usize, count: usize) -> Panel {
    let shown: Vec<Item> = items
        .iter()
        .take(count)
        .map(|item| {
            let mut item = item.clone();
            if len(&item.label) as i64 > width as i64 - 19 {
                for family in ["Sonnet", "Opus", "Haiku"] {
                    if let Some(rest) = item.label.strip_prefix("Claude ")
                        && rest.starts_with(family)
                    {
                        item.label = rest.to_string();
                        break;
                    }
                }
            }
            item
        })
        .collect();
    let inner = width - 4;
    let mut body: Vec<Spans> = shown
        .iter()
        .map(|item| {
            line(
                inner,
                vec![
                    fixed(swatch(item.color.as_deref())),
                    label(&item.label, Props::default()),
                    fixed(join([
                        plain(pad_start(&compact(item.tokens), 7)),
                        muted(pad_start(&percent(item.tokens, total), 5)),
                    ])),
                ],
                0,
                false,
            )
        })
        .collect();
    for index in 0..count.saturating_sub(shown.len()) {
        body.push(if shown.is_empty() && index == 0 { pad_to(muted("—"), inner) } else { blank(inner) });
    }
    Panel::new(title, (!shown.is_empty()).then(|| format!("Top {}", shown.len())), width, body)
}

fn month_name(year: i32, month0: i32) -> String {
    const NAMES: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let _ = year;
    NAMES[month0.rem_euclid(12) as usize].to_string()
}

/// `Trend`: the last 30 days (or 12 months under Total).
pub fn trend_chart(trend: &Trend, tab: usize, width: usize, height: usize, outline: bool) -> Vec<Spans> {
    let months = tab == 2;
    let values = if months { &trend.months } else { &trend.days };
    let average = values.iter().sum::<f64>() / values.len() as f64;
    let peak = values.iter().copied().fold(f64::MIN, f64::max);
    let hint =
        format!("Avg {}{}    Peak {}", compact(average.round()), if months { "/mo" } else { "/day" }, compact(peak));
    let end = chrono::DateTime::from_timestamp_millis(trend.end).unwrap_or_default();
    let ticks = if width >= 82 { 5 } else { 3 };
    let inner = width - 4;
    let axis: Vec<Part> = (0..ticks)
        .map(|i| {
            let ago = ((values.len() - 1) as f64 * (1.0 - i as f64 / (ticks - 1) as f64)).round() as i64;
            let label = if ago == 0 {
                if months { "This month".to_string() } else { "Today".to_string() }
            } else if months {
                use chrono::Datelike;
                month_name(end.year(), end.month0() as i32 - ago as i32)
            } else {
                let day = end - chrono::Duration::days(ago);
                format!("{} {}", day.format("%b"), day.format("%-d"))
            };
            shrink(muted(label))
        })
        .collect();
    let title = format!("Last {}{}", values.len(), if months { " months" } else { " days" });
    let mut lines = vec![blank(inner)];
    lines.push(row(
        inner,
        vec![shrink(text(title, Props { color: Some("#9dd8cb".into()), bold: true, ..Props::default() }))],
        vec![shrink(muted(hint))],
    ));
    lines.extend(columns(values, height.saturating_sub(1), inner, outline).into_iter().map(|l| pad_to(l, inner)));
    lines.push(line(inner, axis, 0, true));
    lines
}

/// `Events`: the latest activity lines (always `count` rows).
pub fn events(list: &[Event], count: usize, wide: bool, width: usize) -> Vec<Spans> {
    let mut lines: Vec<Spans> = list
        .iter()
        .take(count)
        .enumerate()
        .map(|(i, e)| {
            let time = if wide { e.time.clone() } else { e.time.chars().take(5).collect() };
            let icon_props = if e.dim { secondary() } else { Props::opt_color(e.color.as_deref()) };
            let message_props = if e.icon.as_deref() == Some("!") {
                Props::opt_color(e.color.as_deref())
            } else if i > 0 || e.dim {
                secondary()
            } else {
                Props::default()
            };
            line(
                width,
                vec![
                    fixed(join([
                        muted(format!("{time}  ")),
                        text(format!("{} ", e.icon.as_deref().unwrap_or("·")), icon_props),
                    ])),
                    shrink(text(e.message.clone(), message_props)),
                ],
                0,
                false,
            )
        })
        .collect();
    while lines.len() < count {
        lines.push(blank(width));
    }
    lines
}
