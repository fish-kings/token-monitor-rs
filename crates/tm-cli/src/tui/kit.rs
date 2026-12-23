//! Terminal drawing primitives (upstream `src/agent/tui/kit.mjs`): the
//! palette, text styles, a one-line flex layout (Ink's row boxes), panels,
//! meters, strips, the braille chart, key hints and view tabs.
//!
//! Upstream lays out with Ink (Yoga flexbox). Every dashboard row is one
//! line high, so a line is composed from [`Part`]s: fixed parts keep their
//! width, shrinking parts truncate (end or middle) and growing parts take
//! the spare columns, as in the upstream boxes.

use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

pub const MINT: &str = "#b7ead4";
pub const DANGER: &str = "#f47788";
pub const WARNING: &str = "#f1d973";
pub const NEUTRAL: &str = "#929eac";

/// Colour support, resolved once from the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// `NO_COLOR` without `FORCE_COLOR`.
    pub no_color: bool,
    /// 256 colours or more.
    pub rich: bool,
}

impl Palette {
    pub fn detect() -> Palette {
        let env = |k: &str| std::env::var(k).ok();
        let no_color = env("NO_COLOR").is_some_and(|v| !v.is_empty()) && env("FORCE_COLOR").is_none();
        let force: Option<u32> = env("FORCE_COLOR").and_then(|v| v.parse().ok());
        let term = env("TERM").unwrap_or_default();
        let colorterm = env("COLORTERM").unwrap_or_default();
        let has_256 = colorterm == "truecolor"
            || colorterm == "24bit"
            || term.contains("256color")
            || term.contains("truecolor")
            || env("TERM_PROGRAM")
                .is_some_and(|p| ["iTerm.app", "Apple_Terminal", "vscode", "WezTerm", "ghostty"].contains(&p.as_str()));
        Palette { no_color, rich: !no_color && (has_256 || force.is_some_and(|f| f >= 2)) }
    }

    /// A rich-colour palette (tests and snapshots).
    pub fn rich() -> Palette {
        Palette { no_color: false, rich: true }
    }
}

thread_local! {
    static PALETTE: std::cell::Cell<Palette> = std::cell::Cell::new(Palette::rich());
}

pub fn set_palette(p: Palette) {
    PALETTE.with(|c| c.set(p));
}

pub fn palette() -> Palette {
    PALETTE.with(|c| c.get())
}

pub fn hex(value: &str) -> Option<Color> {
    let h = value.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(h, 16).ok()?;
    Some(Color::Rgb((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

/// Text properties (`text(value, props)`).
#[derive(Debug, Clone, Default)]
pub struct Props {
    pub color: Option<String>,
    pub background: Option<String>,
    pub bold: bool,
    pub dim: bool,
    pub underline: bool,
    pub inverse: bool,
}

impl Props {
    pub fn color(c: &str) -> Props {
        Props { color: Some(c.into()), ..Props::default() }
    }

    pub fn opt_color(c: Option<&str>) -> Props {
        Props { color: c.map(String::from), ..Props::default() }
    }

    pub fn bold() -> Props {
        Props { bold: true, ..Props::default() }
    }

    pub fn with_bold(mut self, bold: bool) -> Props {
        self.bold = bold;
        self
    }

    pub fn style(&self) -> Style {
        let p = palette();
        let mut style = Style::default();
        if !p.no_color {
            if let Some(c) = self.color.as_deref().and_then(hex) {
                style = style.fg(c);
            }
            if let Some(c) = self.background.as_deref().and_then(hex) {
                style = style.bg(c);
            }
        }
        if self.bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        if self.dim {
            style = style.add_modifier(Modifier::DIM);
        }
        if self.underline {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        if self.inverse {
            style = style.add_modifier(Modifier::REVERSED);
        }
        style
    }
}

/// `secondary`: receding text.
pub fn secondary() -> Props {
    if palette().rich { Props::color("#acbacb") } else { Props { dim: true, ..Props::default() } }
}

/// `faint`: rules and empty tracks.
pub fn faint() -> Props {
    if palette().rich { Props::color("#4b5d73") } else { Props { dim: true, ..Props::default() } }
}

/// One styled run.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

pub type Spans = Vec<Span>;

pub fn span(text: impl Into<String>, props: &Props) -> Span {
    Span { text: text.into(), style: props.style() }
}

pub fn text(value: impl Into<String>, props: Props) -> Spans {
    vec![span(value, &props)]
}

pub fn plain(value: impl Into<String>) -> Spans {
    text(value, Props::default())
}

pub fn muted(value: impl Into<String>) -> Spans {
    text(value, secondary())
}

pub fn heading(value: impl Into<String>) -> Spans {
    text(value, Props::bold())
}

/// `swatch(color)`: `■ ` in the brand colour.
pub fn swatch(color: Option<&str>) -> Spans {
    text("■ ", Props::opt_color(color))
}

pub fn width_of(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.text.width()).sum()
}

pub fn str_width(s: &str) -> usize {
    s.width()
}

/// Concatenates runs.
pub fn join(parts: impl IntoIterator<Item = Spans>) -> Spans {
    parts.into_iter().flatten().collect()
}

fn take_width(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > max {
            break;
        }
        used += w;
        out.push(c);
    }
    out
}

fn take_width_end(s: &str, max: usize) -> String {
    let mut out: Vec<char> = Vec::new();
    let mut used = 0;
    for c in s.chars().rev() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > max {
            break;
        }
        used += w;
        out.push(c);
    }
    out.into_iter().rev().collect()
}

/// How a shrinking part gives up columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trunc {
    End,
    Middle,
    /// Cut without an ellipsis (`overflow: hidden`).
    Clip,
}

/// Truncates runs to `max` columns (`wrap: 'truncate-end' | 'truncate-middle'`).
pub fn truncate(spans: &[Span], max: usize, how: Trunc) -> Spans {
    if width_of(spans) <= max {
        return spans.to_vec();
    }
    if max == 0 {
        return Vec::new();
    }
    match how {
        Trunc::Clip => {
            let mut out = Vec::new();
            let mut left = max;
            for s in spans {
                let t = take_width(&s.text, left);
                left -= t.width();
                out.push(Span { text: t, style: s.style });
                if left == 0 {
                    break;
                }
            }
            out
        }
        Trunc::End => {
            let mut out = truncate(spans, max - 1, Trunc::Clip);
            let style = out.last().map(|s| s.style).or(spans.first().map(|s| s.style)).unwrap_or_default();
            out.push(Span { text: "…".into(), style });
            out
        }
        Trunc::Middle => {
            // Ink truncates each text node; a middle cut applies to one run.
            let all: String = spans.iter().map(|s| s.text.as_str()).collect();
            let style = spans.first().map(|s| s.style).unwrap_or_default();
            let keep = max - 1;
            let head = take_width(&all, keep.div_ceil(2));
            let tail = take_width_end(&all, keep - head.width());
            vec![Span { text: format!("{head}…{tail}"), style }]
        }
    }
}

/// One part of a line.
#[derive(Debug, Clone)]
pub enum Part {
    /// `flexShrink: 0`.
    Fixed(Spans),
    /// Shrinks (truncating) but never grows.
    Shrink(Spans, Trunc),
    /// `flexGrow: 1`: takes spare columns (content left-aligned unless
    /// `right` is set) and shrinks when needed.
    Grow { spans: Spans, trunc: Trunc, right: bool, pad_right: usize },
    /// `flexGrow: 1, flexBasis: 0, overflow: hidden`: only spare columns,
    /// its content clipped (a rule, or an empty filler).
    Fill(Spans),
}

pub fn fill() -> Part {
    Part::Fill(Vec::new())
}

pub fn fixed(spans: Spans) -> Part {
    Part::Fixed(spans)
}

pub fn shrink(spans: Spans) -> Part {
    Part::Shrink(spans, Trunc::End)
}

pub fn grow(spans: Spans) -> Part {
    Part::Grow { spans, trunc: Trunc::End, right: false, pad_right: 0 }
}

/// `label(value)`: a growing label that truncates in the middle.
pub fn label(value: &str, props: Props) -> Part {
    Part::Grow { spans: text(value, props), trunc: Trunc::Middle, right: false, pad_right: 1 }
}

fn natural(part: &Part) -> usize {
    match part {
        Part::Fixed(s) | Part::Shrink(s, _) => width_of(s),
        Part::Grow { spans, pad_right, .. } => width_of(spans) + pad_right,
        Part::Fill(_) => 0,
    }
}

/// Lays out one line of `width` columns. `between` spreads spare columns
/// between the parts (`justifyContent: 'space-between'`).
pub fn line(width: usize, parts: Vec<Part>, gap: usize, between: bool) -> Spans {
    let parts: Vec<Part> =
        parts.into_iter().filter(|p| natural(p) > 0 || matches!(p, Part::Grow { .. } | Part::Fill(_))).collect();
    if parts.is_empty() {
        return vec![span(" ".repeat(width), &Props::default())];
    }
    let gaps = gap * parts.len().saturating_sub(1);
    let mut widths: Vec<usize> = parts.iter().map(natural).collect();
    let total: usize = widths.iter().sum::<usize>() + gaps;
    if total > width {
        // Shrink the flexible parts in proportion to their size.
        let mut excess = total - width;
        let flexible: Vec<usize> =
            (0..parts.len()).filter(|i| !matches!(parts[*i], Part::Fixed(_) | Part::Fill(_))).collect();
        let pool: usize = flexible.iter().map(|i| widths[*i]).sum();
        if pool > 0 {
            let mut taken = 0;
            for (n, i) in flexible.iter().enumerate() {
                let share = if n + 1 == flexible.len() {
                    excess - taken
                } else {
                    (excess * widths[*i]).div_ceil(pool).min(excess - taken)
                };
                let share = share.min(widths[*i]);
                widths[*i] -= share;
                taken += share;
            }
            excess -= taken;
        }
        // Still too wide: clip at the end.
        let _ = excess;
    }
    let used: usize = widths.iter().sum::<usize>() + gaps;
    let spare = width.saturating_sub(used);
    let growers: Vec<usize> =
        (0..parts.len()).filter(|i| matches!(parts[*i], Part::Grow { .. } | Part::Fill(_))).collect();
    if !growers.is_empty() {
        let each = spare / growers.len();
        let mut rest = spare - each * growers.len();
        for i in &growers {
            widths[*i] += each + if rest > 0 { 1 } else { 0 };
            rest = rest.saturating_sub(1);
        }
    }
    let mut gap_sizes = vec![gap; parts.len().saturating_sub(1)];
    if growers.is_empty() && between && parts.len() > 1 {
        let n = gap_sizes.len();
        for (k, g) in gap_sizes.iter_mut().enumerate() {
            *g += spare / n + usize::from(k < spare % n);
        }
    }
    let mut out: Spans = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let w = widths[i];
        match part {
            Part::Fixed(s) => out.extend(truncate(s, w, Trunc::Clip)),
            Part::Shrink(s, how) => out.extend(truncate(s, w, *how)),
            Part::Fill(s) => out.extend(pad_to(truncate(s, w, Trunc::Clip), w)),
            Part::Grow { spans, trunc, right, pad_right } => {
                let room = w.saturating_sub(*pad_right);
                let content = truncate(spans, room, *trunc);
                let pad = w - width_of(&content);
                if *right {
                    out.push(span(" ".repeat(pad), &Props::default()));
                    out.extend(content);
                } else {
                    out.extend(content);
                    out.push(span(" ".repeat(pad), &Props::default()));
                }
            }
        }
        if let Some(g) = gap_sizes.get(i) {
            out.push(span(" ".repeat(*g), &Props::default()));
        }
    }
    pad_to(out, width)
}

/// Pads (or clips) runs to exactly `width` columns.
pub fn pad_to(spans: Spans, width: usize) -> Spans {
    let w = width_of(&spans);
    if w > width {
        return truncate(&spans, width, Trunc::Clip);
    }
    let mut spans = spans;
    if w < width {
        spans.push(span(" ".repeat(width - w), &Props::default()));
    }
    spans
}

/// `row(left, right)`: a space-between line.
pub fn row(width: usize, left: Vec<Part>, right: Vec<Part>) -> Spans {
    let l = line_natural(left);
    let r = line_natural(right);
    line(width, vec![Part::Shrink(l, Trunc::End), Part::Shrink(r, Trunc::End)], 0, true)
}

/// The natural composition of parts (no spare space).
pub fn line_natural(parts: Vec<Part>) -> Spans {
    let w: usize = parts.iter().map(natural).sum();
    line(w, parts, 0, false)
}

pub fn blank(width: usize) -> Spans {
    vec![span(" ".repeat(width), &Props::default())]
}

/// `percent(tokens, total)`.
pub fn percent(tokens: f64, total: f64) -> String {
    let rounded = (tokens / total * 100.0).round();
    if rounded != 0.0 && rounded.is_finite() { format!("{rounded}%") } else { "<1%".into() }
}

/// Panel frame style (`b` toggles).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Appearance {
    pub framed: bool,
    pub outline: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance { framed: true, outline: false }
    }
}

/// A titled panel. Both styles reserve two rows and four columns, so the
/// frame switch never moves the data.
#[derive(Debug, Clone)]
pub struct Panel {
    pub title: String,
    pub hint: Option<String>,
    pub width: usize,
    pub primary: bool,
    /// Body lines, each `width - 4` columns.
    pub body: Vec<Spans>,
}

impl Panel {
    pub fn new(title: &str, hint: Option<String>, width: usize, body: Vec<Spans>) -> Panel {
        Panel { title: title.into(), hint, width, primary: false, body }
    }

    pub fn height(&self) -> usize {
        self.body.len() + 2
    }

    /// The panel's lines; `height` stretches the body (row alignment).
    pub fn render(&self, appearance: Appearance, height: Option<usize>) -> Vec<Spans> {
        let width = self.width;
        let framed = appearance.framed;
        let name = text(
            &self.title,
            Props { color: Some(if self.primary { MINT } else { "#c3d1e1" }.into()), bold: true, ..Props::default() },
        );
        let mut head = vec![
            fixed(text(if framed { "╭─ " } else { "  " }, faint())),
            Part::Shrink(name, Trunc::End),
            Part::Fill(if framed { text(format!(" {}", "─".repeat(width)), faint()) } else { Vec::new() }),
        ];
        if let Some(hint) = &self.hint {
            head.push(fixed(muted(format!(" {hint} "))));
        }
        head.push(fixed(text(if framed { "─╮" } else { "  " }, faint())));
        let mut lines = vec![line(width, head, 0, false)];
        let inner = width.saturating_sub(4);
        let mut body = self.body.clone();
        let extra = height.map(|h| h.saturating_sub(self.height())).unwrap_or(0);
        body.extend((0..extra).map(|_| blank(inner)));
        let edge = faint();
        for content in body {
            let content = pad_to(content, inner);
            if framed {
                lines.push(join([text("│ ", edge.clone()), content, text(" │", edge.clone())]));
            } else {
                lines.push(join([plain("  "), content, plain("  ")]));
            }
        }
        if framed {
            lines.push(text(format!("╰{}╯", "─".repeat(width.saturating_sub(2))), edge));
        } else {
            lines.push(blank(width));
        }
        lines
    }
}

/// `pair(width, left, right)`: two panels side by side, one column apart,
/// stretched to the same height.
pub fn pair(
    width: usize,
    left: impl FnOnce(usize) -> Panel,
    right: impl FnOnce(usize) -> Panel,
    appearance: Appearance,
) -> Vec<Spans> {
    let half = (width - 1) / 2;
    let a = left(half);
    let b = right(width - 1 - half);
    let height = a.height().max(b.height());
    let la = a.render(appearance, Some(height));
    let lb = b.render(appearance, Some(height));
    la.into_iter().zip(lb).map(|(l, r)| join([pad_to(l, half), plain(" "), pad_to(r, width - 1 - half)])).collect()
}

/// `meter(fraction, width, color)`.
pub fn meter(fraction: f64, width: usize, color: Option<&str>) -> Spans {
    let filled = if fraction > 0.0 { ((fraction * width as f64).round() as usize).clamp(1, width) } else { 0 };
    let track = if palette().rich { "━" } else { "─" };
    join([text("━".repeat(filled), Props::opt_color(color)), text(track.repeat(width - filled), faint())])
}

/// One strip segment.
pub struct StripItem<'a> {
    pub tokens: f64,
    pub color: Option<&'a str>,
}

/// `strip(items, width, total)`: half-block segments in proportion.
pub fn strip(items: &[StripItem<'_>], width: usize, total: f64) -> Spans {
    let distinct = items.iter().enumerate().all(|(i, item)| i == 0 || item.color != items[i - 1].color);
    let spacing = if palette().rich && distinct { 0 } else { 1 };
    let cells = width as i64 - (spacing * (items.len() as i64 - 1).max(0));
    let mut consumed = 0.0;
    let mut end: i64 = 0;
    let mut out = Vec::new();
    for (index, item) in items.iter().enumerate() {
        consumed += item.tokens;
        let ideal = (cells as f64 * consumed / total).round() as i64;
        let next = (end + 1).max(ideal.min(cells - (items.len() - index - 1) as i64));
        if index > 0 && spacing > 0 {
            out.push(span(" ", &Props::default()));
        }
        out.push(span("▄".repeat((next - end).max(0) as usize), &Props::opt_color(item.color)));
        end = next;
    }
    out
}

const DOTS: [[u8; 4]; 2] = [[1, 2, 4, 64], [8, 16, 32, 128]];
const SHADES: [&str; 8] = ["#9fead4", "#7cdece", "#65c8cf", "#5bb0cc", "#5198c4", "#4b80b2", "#466c99", "#405c82"];

/// `columns(values, height, width, outline)`: a monotone-cubic braille area
/// (or outline) chart, coloured by height.
pub fn columns(values: &[f64], height: usize, width: usize, outline: bool) -> Vec<Spans> {
    if height == 0 || width == 0 || values.len() < 2 {
        return Vec::new();
    }
    let peak = values.iter().copied().fold(1.0_f64, f64::max);
    let levels: Vec<f64> = values.iter().map(|v| v / peak * height as f64 * 4.0).collect();
    let last = levels.len() - 1;
    let slopes: Vec<f64> = (0..levels.len())
        .map(|i| {
            if i == 0 {
                return levels[1] - levels[0];
            }
            if i == last {
                return levels[i] - levels[i - 1];
            }
            let left = levels[i] - levels[i - 1];
            let right = levels[i + 1] - levels[i];
            if left * right <= 0.0 { 0.0 } else { 2.0 * left * right / (left + right) }
        })
        .collect();
    let mut grid = vec![vec![0u8; width]; height];
    let rows = (height * 4) as i64;
    let mut previous: Option<i64> = None;
    for x in 0..width * 2 {
        let position = x as f64 * last as f64 / (width * 2 - 1) as f64;
        let i = (position.floor() as usize).min(last - 1);
        let t = position - i as f64;
        let value = levels[i]
            + (levels[i + 1] - levels[i]) * t * t * (3.0 - 2.0 * t)
            + t * (1.0 - t) * ((1.0 - t) * slopes[i] - t * slopes[i + 1]);
        let top = rows - rows.min(value.ceil() as i64);
        let col = x >> 1;
        let start = if outline { top.min(previous.unwrap_or(top)) } else { top };
        let bottom = if outline { rows.min(top.max(previous.unwrap_or(top)) + 2) } else { rows };
        for y in start.max(0)..bottom {
            grid[(y >> 2) as usize][col] |= DOTS[x % 2][(y % 4) as usize];
        }
        previous = Some(top);
    }
    let rich = palette().rich;
    grid.iter()
        .enumerate()
        .map(|(y, cells)| {
            let fill = SHADES[((y * (SHADES.len() - 1)) as f64 / (height.max(2) - 1) as f64).round() as usize];
            let line: Vec<char> = cells
                .iter()
                .map(|c| if *c != 0 { char::from_u32(0x2800 + *c as u32).unwrap_or(' ') } else { ' ' })
                .collect();
            let body: String = line[..line.len() - 1].iter().collect();
            let tail: String = line[line.len() - 1..].iter().collect();
            let props = Props {
                color: Some(if outline { "#8bd6d7" } else { fill }.into()),
                dim: !rich && !outline,
                ..Props::default()
            };
            vec![span(body, &props), span(tail, &Props::color(MINT))]
        })
        .collect()
}

/// `keys(...pairs)`: the key in terminal ink, its action receding.
pub fn keys(pairs: &[(String, String)]) -> Spans {
    let mut out = Vec::new();
    for (index, (key, action)) in pairs.iter().enumerate() {
        out.push(span(format!("{}{key} ", if index > 0 { "   " } else { "" }), &Props::default()));
        out.push(span(action.clone(), &secondary()));
    }
    out
}

/// `tab(value, active)`: the selected view; inverse without colour.
pub fn tab(value: &str, active: bool) -> Spans {
    if !active {
        return muted(format!(" {value} "));
    }
    let props = if palette().no_color {
        Props { inverse: true, ..Props::default() }
    } else {
        Props { background: Some("#204441".into()), color: Some("#aff2d7".into()), bold: true, ..Props::default() }
    };
    text(format!(" {value} "), props)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(spans: &Spans) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn layout_rules() {
        assert_eq!(s(&row(10, vec![fixed(plain("ab"))], vec![fixed(plain("cd"))])), "ab      cd");
        assert_eq!(s(&line(8, vec![label("abcdefghij", Props::default()), fixed(plain("12"))], 0, false)), "ab…ij 12");
        assert_eq!(s(&truncate(&plain("hello world"), 6, Trunc::End)), "hello…");
        assert_eq!(percent(0.1, 100.0), "<1%");
        assert_eq!(s(&meter(0.5, 4, None)), "━━━━");
    }

    #[test]
    fn panel_reserves_two_rows_and_four_columns() {
        let p = Panel::new("Title", Some("Top 1".into()), 20, vec![plain("x")]);
        let framed: Vec<String> = p.render(Appearance::default(), None).iter().map(s).collect();
        assert_eq!(framed, ["╭─ Title ── Top 1 ─╮", "│ x                │", "╰──────────────────╯"]);
        let plain_lines = p.render(Appearance { framed: false, outline: false }, None);
        assert_eq!(plain_lines.len(), 3);
        assert!(plain_lines.iter().all(|l| width_of(l) == 20));
    }
}
