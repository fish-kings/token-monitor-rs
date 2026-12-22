//! Pure placement and pointer-intent logic for the edge dock (upstream
//! `src/electron/edgeDock/geometry.js`). Nothing here touches a window, so the
//! whole interaction contract is unit-testable; the controller feeds it cursor
//! reads. All lengths are DIPs (logical points), y grows downwards.

/// A rectangle in screen DIPs.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Rect { x, y, width, height }
    }
    pub fn right(&self) -> f64 {
        self.x + self.width
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// `rectContains`: half-open on the far edges.
pub fn rect_contains(rect: Option<&Rect>, point: Point) -> bool {
    rect.is_some_and(|r| point.x >= r.x && point.x < r.x + r.width && point.y >= r.y && point.y < r.y + r.height)
}

/// `EDGE_DOCK_SIDES`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Side {
    #[default]
    Right,
    Left,
}

impl Side {
    pub fn id(self) -> &'static str {
        match self {
            Side::Right => "right",
            Side::Left => "left",
        }
    }
    /// `normalizeEdgeDockSide`
    pub fn normalize(value: Option<&str>) -> Side {
        if value == Some("left") { Side::Left } else { Side::Right }
    }
}

pub const EDGE_DOCK_DEFAULT_OFFSET: f64 = 0.3;

/// `EDGE_DOCK_METRICS` (rail metrics in DIPs).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub rail_width: f64,
    pub shoulder: f64,
    pub rail_radius: f64,
    pub padding: f64,
    pub cell_height: f64,
    pub min_cell_height: f64,
    pub stat_height: f64,
    pub min_stat_height: f64,
    pub cell_gap: f64,
    pub hit_radius: f64,
    pub edge_inset: f64,
    pub peek_width: f64,
    pub peek_length: f64,
    pub handle_width: f64,
    pub handle_length: f64,
    pub handle_near_width: f64,
    pub handle_near_length: f64,
    pub wake_depth: f64,
    pub approach_depth: f64,
    pub approach_slack: f64,
    pub refresh_size: f64,
    pub refresh_gap: f64,
    pub bubble_width: f64,
    pub bubble_tail: f64,
    pub bubble_neck: f64,
    pub bubble_radius: f64,
    pub bubble_gap: f64,
    pub trigger_depth: f64,
    pub overshoot_depth: f64,
    pub screen_margin: f64,
}

pub const EDGE_DOCK_METRICS: Metrics = Metrics {
    rail_width: 64.0,
    shoulder: 28.0,
    rail_radius: 20.0,
    padding: 4.0,
    cell_height: 70.0,
    min_cell_height: 54.0,
    stat_height: 56.0,
    min_stat_height: 48.0,
    cell_gap: 2.0,
    hit_radius: 28.0,
    edge_inset: 0.0,
    peek_width: 10.0,
    peek_length: 88.0,
    handle_width: 6.0,
    handle_length: 72.0,
    handle_near_width: 8.0,
    handle_near_length: 80.0,
    wake_depth: 24.0,
    approach_depth: 48.0,
    approach_slack: 24.0,
    refresh_size: 32.0,
    refresh_gap: 4.0,
    bubble_width: 280.0,
    bubble_tail: 12.0,
    bubble_neck: 18.0,
    bubble_radius: 18.0,
    bubble_gap: 4.0,
    trigger_depth: 2.0,
    overshoot_depth: 24.0,
    screen_margin: 8.0,
};

/// `EDGE_DOCK_TIMING`
pub mod timing {
    pub const REVEAL_DELAY_MS: f64 = 140.0;
    pub const HIDE_DELAY_MS: f64 = 320.0;
    pub const BUBBLE_DELAY_MS: f64 = 70.0;
}

/// `edgeDockPollDelay`
pub fn poll_delay_ms(drag: bool, revealed: bool, near: bool) -> u64 {
    if drag {
        16
    } else if revealed || near {
        40
    } else {
        90
    }
}

/// `EDGE_DOCK_MODES`
pub const EDGE_DOCK_MODES: [&str; 3] = ["autoHide", "always", "alwaysExceptFullScreen"];

/// `normalizeEdgeDockMode`
pub fn normalize_mode(value: Option<&str>) -> &'static str {
    EDGE_DOCK_MODES.into_iter().find(|m| Some(*m) == value).unwrap_or("autoHide")
}

/// `normalizeEdgeDockTriggerRange`
pub fn normalize_trigger_range(value: Option<&str>) -> &'static str {
    if value == Some("handle") { "handle" } else { "rail" }
}

/// `normalizeEdgeDockOffset` for a JSON value (numbers and numeric strings).
pub fn normalize_offset(value: Option<&serde_json::Value>) -> f64 {
    let number = match value {
        Some(serde_json::Value::Number(n)) => n.as_f64(),
        Some(serde_json::Value::String(s)) if !s.trim().is_empty() => s.trim().parse::<f64>().ok(),
        Some(serde_json::Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    };
    match number {
        Some(n) if n.is_finite() => n.clamp(0.0, 1.0),
        _ => EDGE_DOCK_DEFAULT_OFFSET,
    }
}

/// `normalizeEdgeDockFloatingX`: only a finite JSON number survives.
pub fn normalize_floating_x(value: Option<&serde_json::Value>) -> Option<f64> {
    value.and_then(serde_json::Value::as_f64).filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 1.0))
}

/// `EDGE_DOCK_SIZES`
pub const EDGE_DOCK_SIZES: [(&str, Option<f64>); 4] =
    [("small", Some(0.85)), ("medium", Some(1.0)), ("large", Some(1.25)), ("custom", None)];
/// `EDGE_DOCK_CUSTOM_SCALE`
pub const CUSTOM_SCALE_MIN: f64 = 0.75;
pub const CUSTOM_SCALE_MAX: f64 = 1.5;
pub const CUSTOM_SCALE_STEP: f64 = 0.05;

/// `normalizeEdgeDockSize`
pub fn normalize_size(value: Option<&str>) -> &'static str {
    EDGE_DOCK_SIZES.iter().map(|(k, _)| *k).find(|k| Some(*k) == value).unwrap_or("medium")
}

/// `normalizeEdgeDockCustomScale`
pub fn normalize_custom_scale(value: Option<&serde_json::Value>) -> f64 {
    let number = match value {
        Some(serde_json::Value::Number(n)) => n.as_f64(),
        Some(serde_json::Value::String(s)) if !s.trim().is_empty() => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    let Some(n) = number.filter(|n| n.is_finite()) else { return 1.0 };
    let stepped = (n.clamp(CUSTOM_SCALE_MIN, CUSTOM_SCALE_MAX) / CUSTOM_SCALE_STEP).round() * CUSTOM_SCALE_STEP;
    (stepped * 100.0).round() / 100.0
}

/// `edgeDockScale` from a normalized size and custom scale.
pub fn scale_for(size: &str, custom_scale: f64) -> f64 {
    EDGE_DOCK_SIZES.iter().find(|(k, _)| *k == normalize_size(Some(size))).and_then(|(_, v)| *v).unwrap_or(custom_scale)
}

/// `normalizeEdgeDockBubbleSize`
pub fn normalize_bubble_size(value: Option<&str>) -> &'static str {
    match value {
        Some("inherit") => "inherit",
        Some(v) if EDGE_DOCK_SIZES.iter().any(|(k, _)| *k == v) => normalize_size(Some(v)),
        _ => "inherit",
    }
}

/// `edgeDockBubbleScale`
pub fn bubble_scale_for(bubble_size: &str, bubble_custom_scale: f64, rail_scale: f64) -> f64 {
    match normalize_bubble_size(Some(bubble_size)) {
        "inherit" => rail_scale,
        size => scale_for(size, bubble_custom_scale),
    }
}

/// `scaledEdgeDockMetrics`: whole pixels; the pointer distances stay unscaled.
pub fn scaled_metrics(scale: f64) -> Metrics {
    if !scale.is_finite() || scale == 1.0 {
        return EDGE_DOCK_METRICS;
    }
    let m = EDGE_DOCK_METRICS;
    let s = |v: f64| (v * scale).round();
    let mut out = Metrics {
        rail_width: s(m.rail_width),
        shoulder: s(m.shoulder),
        rail_radius: s(m.rail_radius),
        padding: s(m.padding),
        cell_height: s(m.cell_height),
        min_cell_height: s(m.min_cell_height),
        stat_height: s(m.stat_height),
        min_stat_height: s(m.min_stat_height),
        cell_gap: s(m.cell_gap),
        hit_radius: s(m.hit_radius),
        peek_width: s(m.peek_width),
        peek_length: s(m.peek_length),
        handle_width: s(m.handle_width),
        handle_length: s(m.handle_length),
        handle_near_width: s(m.handle_near_width),
        handle_near_length: s(m.handle_near_length),
        refresh_size: s(m.refresh_size),
        refresh_gap: s(m.refresh_gap),
        bubble_width: s(m.bubble_width),
        bubble_tail: s(m.bubble_tail),
        bubble_neck: s(m.bubble_neck),
        bubble_radius: s(m.bubble_radius),
        bubble_gap: s(m.bubble_gap),
        ..m
    };
    out.peek_width = m.peek_width.max(out.peek_width);
    out.handle_width = out.handle_width.max(5.0);
    out.handle_near_width = (out.handle_width + 1.0).max(out.handle_near_width);
    out
}

/// `normalizeEdgeDockDisplayId`
pub fn normalize_display_id(value: Option<&serde_json::Value>) -> Option<String> {
    let id = match value? {
        serde_json::Value::String(s) => s.trim().to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        _ => return None,
    };
    (!id.is_empty()).then_some(id)
}

/// One display's remembered placement (`edgeDockDisplayPlacements` values).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub side: Side,
    pub offset: f64,
    pub floating_x: Option<f64>,
}

/// `normalizeEdgeDockDisplayPlacements`: integer display ids → placements.
pub fn normalize_display_placements(value: Option<&serde_json::Value>) -> Vec<(String, Placement)> {
    let Some(map) = value.and_then(serde_json::Value::as_object) else { return Vec::new() };
    map.iter()
        .filter(|(id, p)| {
            let digits = id.strip_prefix('-').unwrap_or(id);
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && p.is_object()
        })
        .map(|(id, p)| {
            (
                id.clone(),
                Placement {
                    side: Side::normalize(p.get("side").and_then(serde_json::Value::as_str)),
                    offset: normalize_offset(p.get("offset")),
                    floating_x: normalize_floating_x(p.get("floatingX")),
                },
            )
        })
        .collect()
}

/// Cell kinds the rail lays out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellKind {
    Provider,
    Stat,
}

/// `edgeDockCellLayout` result: heights and offsets in the rail's own coords.
#[derive(Debug, Clone, PartialEq)]
pub struct CellLayout {
    pub kinds: Vec<CellKind>,
    pub heights: Vec<f64>,
    pub tops: Vec<f64>,
    pub compact: bool,
    pub length: f64,
}

#[cfg_attr(not(test), allow(dead_code))]
/// `cellKindsFrom`: an explicit list is authoritative, even empty.
pub fn cell_kinds_from(kinds: Option<&[CellKind]>, count: usize) -> Vec<CellKind> {
    match kinds {
        Some(k) => k.to_vec(),
        None => vec![CellKind::Provider; count.max(1)],
    }
}

fn natural_height(kind: CellKind, m: &Metrics, compact: bool) -> f64 {
    match (kind, compact) {
        (CellKind::Stat, true) => m.min_stat_height,
        (CellKind::Stat, false) => m.stat_height,
        (CellKind::Provider, true) => m.min_cell_height,
        (CellKind::Provider, false) => m.cell_height,
    }
}

/// `edgeDockCellLayout`
pub fn cell_layout(work_area: Option<&Rect>, kinds: &[CellKind], m: &Metrics) -> CellLayout {
    let chrome = m.shoulder * 2.0 + m.padding * 2.0;
    let measure = |compact: bool| {
        kinds.iter().map(|k| natural_height(*k, m, compact)).sum::<f64>()
            + kinds.len().saturating_sub(1) as f64 * m.cell_gap
    };
    let available = work_area.map_or(f64::INFINITY, |w| w.height - m.screen_margin * 2.0 - chrome);
    let compact = measure(false) > available;
    let heights: Vec<f64> = kinds.iter().map(|k| natural_height(*k, m, compact)).collect();
    let mut tops = Vec::with_capacity(heights.len());
    let mut cursor = m.shoulder + m.padding;
    for h in &heights {
        tops.push(cursor);
        cursor += h + m.cell_gap;
    }
    CellLayout { kinds: kinds.to_vec(), heights, tops, compact, length: chrome + measure(compact) }
}

/// `edgeDockFittingScale`: a larger dock that would not fit at full density
/// shrinks to the largest size (in hundredths) that does.
pub fn fitting_scale(work_area: Option<&Rect>, kinds: &[CellKind], scale: f64) -> f64 {
    let requested = if scale.is_finite() && scale != 0.0 { scale } else { 1.0 };
    let Some(wa) = work_area else { return requested };
    if requested <= 1.0 {
        return requested;
    }
    let fits = |v: f64| !cell_layout(Some(wa), kinds, &scaled_metrics(v)).compact;
    if fits(requested) {
        return requested;
    }
    if !fits(1.0) {
        return 1.0;
    }
    let mut low = 100i64;
    let mut high = (requested * 100.0).round() as i64;
    while high - low > 1 {
        let mid = (low + high).div_euclid(2);
        if fits(mid as f64 / 100.0) {
            low = mid;
        } else {
            high = mid;
        }
    }
    low as f64 / 100.0
}

/// `edgeDockCorridorBounds`: only the strip between card and rail.
pub fn corridor_bounds(rail: Option<&Rect>, bubble: Option<&Rect>, slack: f64) -> Option<Rect> {
    let (rail, bubble) = (rail?, bubble?);
    let (start, end) = if bubble.right() <= rail.x { (bubble.right(), rail.x) } else { (rail.right(), bubble.x) };
    Some(Rect::new(start - slack, bubble.y, (end - start).max(0.0) + slack * 2.0, bubble.height))
}

#[cfg_attr(not(test), allow(dead_code))]
/// `railLength`
pub fn rail_length(cell_count: usize, m: &Metrics, kinds: Option<&[CellKind]>) -> f64 {
    cell_layout(None, &cell_kinds_from(kinds, cell_count), m).length
}

fn rail_top(wa: &Rect, length: f64, offset: f64, m: &Metrics) -> f64 {
    let min_y = wa.y + m.screen_margin;
    let max_y = wa.y + wa.height - length - m.screen_margin;
    let travel = (max_y - min_y).max(0.0);
    js_round(min_y + travel * offset.clamp(0.0, 1.0))
}

/// `Math.round` (rounds .5 towards +∞).
pub fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}

/// `edgeDockRailBounds` result.
#[derive(Debug, Clone, PartialEq)]
pub struct RailBounds {
    pub rect: Rect,
    pub cells: CellLayout,
}

/// `edgeDockRailBounds`
pub fn rail_bounds(
    work_area: &Rect,
    side: Side,
    offset: f64,
    floating_x: Option<f64>,
    kinds: &[CellKind],
    m: &Metrics,
) -> RailBounds {
    let cells = cell_layout(Some(work_area), kinds, m);
    let length = cells.length.min((work_area.height - m.screen_margin * 2.0).max(0.0));
    let x = match (floating_x, side) {
        (Some(fx), _) => {
            work_area.x + m.screen_margin + (work_area.width - m.rail_width - m.screen_margin * 2.0).max(0.0) * fx
        }
        (None, Side::Left) => work_area.x + m.edge_inset,
        (None, Side::Right) => work_area.x + work_area.width - m.rail_width - m.edge_inset,
    };
    RailBounds { rect: Rect::new(js_round(x), rail_top(work_area, length, offset, m), m.rail_width, length), cells }
}

/// `edgeDockPeekBounds`: the handle's window, flush with the edge.
pub fn peek_bounds(work_area: &Rect, side: Side, rail: &Rect, m: &Metrics) -> Rect {
    let x = match side {
        Side::Left => work_area.x,
        Side::Right => work_area.x + work_area.width - m.peek_width,
    };
    let height = m.peek_length;
    let y = rail.y + js_round((rail.height - height) / 2.0);
    Rect::new(js_round(x), y, m.peek_width, height)
}

/// `edgeDockHandleBounds`: the handle within its window; `handle` is its
/// current (width, length), fractional mid-growth.
pub fn handle_bounds(side: Side, peek: &Rect, handle: Option<(f64, f64)>, m: &Metrics) -> Rect {
    let (width, height) = handle.unwrap_or((m.handle_width, m.handle_length));
    let x = match side {
        Side::Left => peek.x,
        Side::Right => peek.x + peek.width - width,
    };
    Rect::new(x, peek.y + (peek.height - height) / 2.0, width, height)
}

/// `edgeDockHandleZones`: (wake, approach).
pub fn handle_zones(side: Side, peek: &Rect, m: &Metrics) -> (Rect, Rect) {
    let zone = |depth: f64, slack: f64| {
        Rect::new(
            if side == Side::Left { peek.x } else { peek.x + peek.width - depth },
            peek.y - slack,
            depth,
            peek.height + slack * 2.0,
        )
    };
    (zone(m.wake_depth, 0.0), zone(m.approach_depth, m.approach_slack))
}

/// `edgeDockRefreshBounds`
pub fn refresh_bounds(display: &Rect, rail: &Rect, m: &Metrics) -> Rect {
    let size = m.refresh_size;
    let min_y = display.y + m.screen_margin;
    let max_y = display.y + display.height - m.screen_margin - size;
    let inset = js_round(m.shoulder * 0.7);
    let below = rail.y + rail.height - inset + m.refresh_gap;
    let x = rail.x + js_round((rail.width - size) / 2.0);
    Rect::new(x, below.min(max_y).max(min_y), size, size)
}

#[cfg_attr(not(test), allow(dead_code))] // Upstream API; the refresh button is not ported.
/// `edgeDockRefreshCorridor`
pub fn refresh_corridor(rail: &Rect, button: &Rect) -> Rect {
    if button.y >= rail.bottom() {
        return Rect::new(button.x, rail.bottom(), button.width, button.y - rail.bottom());
    }
    if button.bottom() <= rail.y {
        return Rect::new(button.x, button.bottom(), button.width, rail.y - button.bottom());
    }
    let x = rail.right().min(button.right());
    let right = rail.x.max(button.x);
    Rect::new(x, button.y, (right - x).max(0.0), button.height)
}

/// `edgeDockTriggerBounds`: from the work area's edge to the display edge,
/// along the rail's whole length.
pub fn trigger_bounds(work_area: &Rect, display: Option<&Rect>, side: Side, rail: &Rect, m: &Metrics) -> Rect {
    let display = display.unwrap_or(work_area);
    match side {
        Side::Left => {
            let x = display.x;
            let right = work_area.x + m.trigger_depth;
            Rect::new(x, rail.y, m.trigger_depth.max(right - x), rail.height)
        }
        Side::Right => {
            let x = work_area.x + work_area.width - m.trigger_depth;
            let right = display.x + display.width;
            Rect::new(x, rail.y, m.trigger_depth.max(right - x), rail.height)
        }
    }
}

/// `edgeDockOvershootBounds`
pub fn overshoot_bounds(side: Side, trigger: &Rect, m: &Metrics) -> Rect {
    let depth = m.overshoot_depth;
    let x = if side == Side::Left { trigger.x - depth } else { trigger.x };
    Rect::new(x, trigger.y, trigger.width + depth, trigger.height)
}

/// `edgeDockCellAt`: only the column around the marks counts; the gap below
/// a cell belongs to it.
pub fn cell_at(point: Point, rail: &RailBounds, cell_count: usize, m: &Metrics) -> Option<usize> {
    if !rect_contains(Some(&rail.rect), point) {
        return None;
    }
    let center_x = rail.rect.x + rail.rect.width / 2.0;
    if (point.x - center_x).abs() > m.hit_radius {
        return None;
    }
    let layout = &rail.cells;
    let local = point.y - rail.rect.y;
    (0..cell_count.min(layout.tops.len()))
        .find(|&i| local >= layout.tops[i] && local < layout.tops[i] + layout.heights[i] + m.cell_gap)
}

/// `edgeDockBubbleBounds` result: window bounds plus the tail tip's offset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BubbleBounds {
    pub rect: Rect,
    pub tail_y: f64,
}

/// `edgeDockBubbleBounds`
pub fn bubble_bounds(
    rail: &RailBounds,
    cell_index: usize,
    height: f64,
    anchor_height: Option<f64>,
    work_area: &Rect,
    side: Side,
    m: &Metrics,
) -> BubbleBounds {
    let bubble_height = js_round(if height.is_finite() { height } else { 0.0 }).max(40.0);
    let layout = &rail.cells;
    let top = layout.tops.get(cell_index).or(layout.tops.last()).copied().unwrap_or(m.shoulder + m.padding);
    let cell_center = rail.rect.y + top + layout.heights.get(cell_index).copied().unwrap_or(m.cell_height) / 2.0;
    let min_y = work_area.y + m.screen_margin;
    let max_y = work_area.y + work_area.height - bubble_height - m.screen_margin;
    let anchor = anchor_height.unwrap_or(height);
    let centered = js_round(if anchor.is_finite() { anchor } else { 0.0 }).max(40.0);
    let y = js_round(min_y.max(max_y.min(cell_center - centered / 2.0)));
    let width = m.bubble_width + m.bubble_tail;
    let x = match side {
        Side::Left => rail.rect.right() + m.bubble_gap,
        Side::Right => rail.rect.x - m.bubble_gap - width,
    };
    BubbleBounds { rect: Rect::new(js_round(x), y, width, bubble_height), tail_y: js_round(cell_center - y) }
}

/// `edgeDockPlacementForDrop`: snap only near an edge.
pub fn placement_for_drop(
    work_area: &Rect,
    pointer: Point,
    m: &Metrics,
    grab_offset_x: Option<f64>,
    grab_offset_y: f64,
    kinds: &[CellKind],
) -> Placement {
    let grab_x = grab_offset_x.unwrap_or(m.rail_width / 2.0);
    let side = if pointer.x < work_area.x + work_area.width / 2.0 { Side::Left } else { Side::Right };
    let length = cell_layout(Some(work_area), kinds, m).length.min((work_area.height - m.screen_margin * 2.0).max(0.0));
    let min_y = work_area.y + m.screen_margin;
    let travel = (work_area.height - length - m.screen_margin * 2.0).max(0.0);
    let top = pointer.y - if grab_offset_y.is_finite() { grab_offset_y } else { 0.0 };
    let offset = if travel > 0.0 { (top - min_y) / travel } else { EDGE_DOCK_DEFAULT_OFFSET };
    let left = pointer.x - grab_x;
    let right = work_area.x + work_area.width - m.rail_width;
    let snap = 24.0;
    let snapped = left <= work_area.x + snap || left >= right - snap;
    let horizontal = (work_area.width - m.rail_width - m.screen_margin * 2.0).max(0.0);
    let floating_x = if snapped {
        None
    } else if horizontal > 0.0 {
        Some(((left - work_area.x - m.screen_margin) / horizontal).clamp(0.0, 1.0))
    } else {
        Some(0.0)
    };
    let offset = if offset.is_finite() { offset.clamp(0.0, 1.0) } else { EDGE_DOCK_DEFAULT_OFFSET };
    Placement { side, offset, floating_x }
}

/// One effect the intent machine asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Reveal,
    Retract,
    /// Open the card of a cell, or close it (`None`).
    Bubble(Option<usize>),
}

/// One cursor observation (`tick` input).
#[derive(Debug, Clone, Copy, Default)]
pub struct IntentInput {
    pub dragging: bool,
    pub in_trigger: bool,
    pub in_peek: bool,
    pub in_wake: bool,
    pub in_rail: bool,
    pub in_bubble: bool,
    pub in_corridor: bool,
    pub cell_index: Option<usize>,
}

/// `createEdgeDockIntent`: the pointer-intent state machine. `tick` never
/// schedules timers; the poll loop (or a test) drives time explicitly.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Intent {
    pub revealed: bool,
    pub pinned: bool,
    pub always: bool,
    dwell_since: Option<f64>,
    leave_since: Option<f64>,
    pub cell: Option<usize>,
    candidate: Option<usize>,
    candidate_since: Option<f64>,
}

impl Intent {
    pub fn new() -> Self {
        Self::default()
    }

    fn reset(&mut self) {
        self.dwell_since = None;
        self.leave_since = None;
        self.cell = None;
        self.candidate = None;
        self.candidate_since = None;
    }

    pub fn tick(&mut self, input: IntentInput, now: f64) -> Vec<Effect> {
        let mut effects = Vec::new();
        if input.dragging {
            self.leave_since = None;
            return effects;
        }
        if !self.revealed {
            if input.in_trigger || input.in_peek || input.in_wake {
                let since = *self.dwell_since.get_or_insert(now);
                let delay = if input.in_peek { timing::REVEAL_DELAY_MS.min(60.0) } else { timing::REVEAL_DELAY_MS };
                if now - since >= delay {
                    self.revealed = true;
                    self.reset();
                    effects.push(Effect::Reveal);
                }
            } else {
                self.dwell_since = None;
            }
            return effects;
        }

        let inside = input.in_rail || input.in_bubble || input.in_corridor || input.in_trigger;
        if inside {
            self.leave_since = None;
        } else if !self.pinned && !self.always {
            let since = *self.leave_since.get_or_insert(now);
            if now - since >= timing::HIDE_DELAY_MS {
                self.revealed = false;
                let had_bubble = self.cell.is_some();
                self.reset();
                if had_bubble {
                    effects.push(Effect::Bubble(None));
                }
                effects.push(Effect::Retract);
                return effects;
            }
        }

        if let (true, Some(index)) = (input.in_rail, input.cell_index) {
            if Some(index) == self.cell {
                self.candidate = None;
                self.candidate_since = None;
            } else if self.cell.is_some() {
                self.cell = Some(index);
                self.candidate = None;
                self.candidate_since = None;
                effects.push(Effect::Bubble(Some(index)));
            } else {
                if self.candidate != Some(index) {
                    self.candidate = Some(index);
                    self.candidate_since = Some(now);
                }
                if now - self.candidate_since.unwrap_or(now) >= timing::BUBBLE_DELAY_MS {
                    self.cell = Some(index);
                    self.candidate = None;
                    self.candidate_since = None;
                    effects.push(Effect::Bubble(Some(index)));
                }
            }
        } else if !input.in_rail && !input.in_bubble && !input.in_corridor {
            self.candidate = None;
            self.candidate_since = None;
            let holds_rail = self.pinned || self.always;
            if holds_rail && self.cell.is_some() && self.leave_since.is_none() {
                self.leave_since = Some(now);
            }
            if holds_rail && self.cell.is_some() && now - self.leave_since.unwrap_or(now) >= timing::HIDE_DELAY_MS {
                self.cell = None;
                effects.push(Effect::Bubble(None));
            }
        }
        effects
    }

    pub fn reveal(&mut self, pinned: bool) -> Vec<Effect> {
        self.pinned = pinned;
        if self.revealed {
            return Vec::new();
        }
        self.revealed = true;
        self.reset();
        vec![Effect::Reveal]
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn toggle_pin(&mut self) -> Vec<Effect> {
        if !self.revealed {
            return self.reveal(true);
        }
        self.pinned = !self.pinned;
        self.leave_since = None;
        Vec::new()
    }

    pub fn retract(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if !self.revealed {
            return effects;
        }
        if self.always {
            self.pinned = false;
            if self.cell.is_some() {
                self.cell = None;
                effects.push(Effect::Bubble(None));
            }
            return effects;
        }
        let had_bubble = self.cell.is_some();
        self.revealed = false;
        self.pinned = false;
        self.reset();
        if had_bubble {
            effects.push(Effect::Bubble(None));
        }
        effects.push(Effect::Retract);
        effects
    }

    pub fn set_always(&mut self, always: bool) -> Vec<Effect> {
        self.always = always;
        if always && !self.revealed {
            self.revealed = true;
            self.reset();
            return vec![Effect::Reveal];
        }
        Vec::new()
    }

    /// A click opens a cell's card directly, without the hover delay.
    pub fn focus_cell(&mut self, index: Option<usize>) {
        self.cell = index;
        self.candidate = None;
        self.candidate_since = None;
        self.leave_since = None;
    }

    /// The cell list can shrink under an open card.
    pub fn clamp_cell(&mut self, cell_count: usize) -> Vec<Effect> {
        if self.cell.is_some_and(|c| c >= cell_count) {
            self.cell = None;
            return vec![Effect::Bubble(None)];
        }
        Vec::new()
    }
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod tests;
