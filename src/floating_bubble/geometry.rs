//! Pure placement logic for the floating bubble (upstream
//! `src/electron/floatingBubble.mts`). Lengths are DIPs in the global,
//! y-down space of [`crate::edge_dock::native`].

pub use crate::edge_dock::geometry::{Point, Rect};

pub const FLOATING_BUBBLE_HANDLE_WIDTH: f64 = 18.0;
pub const FLOATING_BUBBLE_HANDLE_HEIGHT: f64 = 34.0;
pub const FLOATING_BUBBLE_MARGIN: f64 = 8.0;

/// A clamp margin: upstream accepts a number or an `{x, y}` point, and only
/// the point form snaps to the horizontal edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Margin {
    Uniform(f64),
    Point { x: f64, y: f64 },
}

/// `FLOATING_BUBBLE_COLLAPSED_MARGIN` / the Windows variant.
pub fn collapsed_margin() -> Margin {
    if cfg!(target_os = "windows") {
        Margin::Point { x: 0.0, y: 0.0 }
    } else {
        Margin::Point { x: 0.0, y: FLOATING_BUBBLE_MARGIN }
    }
}

/// Which side the bubble docks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// The settings `canUseFloatingBubble` reads.
pub fn can_use_floating_bubble(enabled: bool, tray_mode: bool, window_behavior: &str) -> bool {
    enabled && !tray_mode && window_behavior != "desktop"
}

fn clamp(value: f64, min: f64, max: f64) -> f64 {
    min.max(max.min(value))
}

/// JS `Math.round` (half up).
fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}

fn normalize_handle_size(width: Option<f64>, height: Option<f64>) -> (f64, f64) {
    let pick = |v: Option<f64>, fallback: f64| match v {
        Some(v) if v.is_finite() && v != 0.0 => js_round(v),
        _ => fallback,
    };
    (12f64.max(pick(width, FLOATING_BUBBLE_HANDLE_WIDTH)), 32f64.max(pick(height, FLOATING_BUBBLE_HANDLE_HEIGHT)))
}

/// `floatingBubbleSide(bounds, workArea)`
pub fn floating_bubble_side(bounds: &Rect, work_area: &Rect) -> Side {
    let center = bounds.x + bounds.width / 2.0;
    let area_center = work_area.x + work_area.width / 2.0;
    if center <= area_center { Side::Left } else { Side::Right }
}

/// `clampBounds(bounds, workArea, margin)`
fn clamp_bounds(bounds: &Rect, work_area: &Rect, margin: Margin) -> Option<Rect> {
    let width = js_round(bounds.width);
    let height = js_round(bounds.height);
    if !bounds.x.is_finite() || !bounds.y.is_finite() || !width.is_finite() || !height.is_finite() {
        return None;
    }
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let (mx, my, snap) = match margin {
        Margin::Uniform(m) => (m, m, false),
        Margin::Point { x, y } => (x, y, true),
    };
    let min_x = work_area.x + mx;
    let max_x = work_area.x + work_area.width - width - mx;
    let min_y = work_area.y + my;
    let max_y = work_area.y + work_area.height - height - my;
    let mut x = clamp(bounds.x, min_x, min_x.max(max_x));
    if snap {
        if (x - min_x).abs() <= FLOATING_BUBBLE_MARGIN {
            x = min_x;
        } else if (x - max_x).abs() <= FLOATING_BUBBLE_MARGIN {
            x = max_x;
        }
    }
    Some(Rect::new(js_round(x), js_round(clamp(bounds.y, min_y, min_y.max(max_y))), width, height))
}

/// `collapsedFloatingBubbleBounds(bounds, workArea, options)`
pub fn collapsed_bounds(
    bounds: &Rect,
    work_area: &Rect,
    handle: (Option<f64>, Option<f64>),
    previous: Option<&Rect>,
    margin: Option<Margin>,
    side: Option<Side>,
) -> Option<Rect> {
    let (width, height) = normalize_handle_size(handle.0, handle.1);
    let margin = margin.unwrap_or(Margin::Point { x: 0.0, y: FLOATING_BUBBLE_MARGIN });
    if let Some(prev) = previous
        && let Some(r) = clamp_bounds(&Rect::new(prev.x, prev.y, width, height), work_area, margin)
    {
        return Some(r);
    }
    let side = side.unwrap_or_else(|| floating_bubble_side(bounds, work_area));
    let y = bounds.y + (bounds.height - height) / 2.0;
    let x = if side == Side::Left { bounds.x } else { bounds.x + bounds.width - width };
    clamp_bounds(&Rect::new(x, y, width, height), work_area, margin)
}

/// `expandedFloatingBubbleBounds(collapsed, workArea, previousExpanded)`
pub fn expanded_bounds(collapsed: &Rect, work_area: &Rect, previous: &Rect) -> Option<Rect> {
    let width = js_round(previous.width);
    let height = js_round(previous.height);
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    let side = floating_bubble_side(collapsed, work_area);
    let x = if side == Side::Left { collapsed.x } else { collapsed.x + collapsed.width - width };
    let y = collapsed.y + (collapsed.height - height) / 2.0;
    clamp_bounds(&Rect::new(x, y, width, height), work_area, Margin::Uniform(FLOATING_BUBBLE_MARGIN))
}

/// `floatingBubbleCollapsePlan`'s result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CollapsePlan {
    pub side: Side,
    pub expanded: Rect,
    pub collapsed: Rect,
}

/// `floatingBubbleCollapsePlan(bounds, workArea, settings, options)`; the
/// caller checks `canUseFloatingBubble` / collapsed / suppressNextCollapse.
pub fn collapse_plan(
    bounds: &Rect,
    work_area: &Rect,
    collapsed_area: &Rect,
    margin: Margin,
    previous: Option<&Rect>,
    handle: (Option<f64>, Option<f64>),
) -> Option<CollapsePlan> {
    let expanded = clamp_bounds(bounds, work_area, Margin::Uniform(FLOATING_BUBBLE_MARGIN));
    let collapsed =
        collapsed_bounds(&expanded.unwrap_or(*bounds), collapsed_area, handle, previous, Some(margin), None)?;
    let expanded = expanded?;
    Some(CollapsePlan { side: floating_bubble_side(&collapsed, collapsed_area), expanded, collapsed })
}

/// `moveFloatingBubbleBounds(bounds, workArea, delta, margin)` (upstream's
/// keyboard-less move and Windows drop re-clamp; macOS drags by cursor).
#[cfg_attr(not(test), allow(dead_code))]
pub fn move_bounds(bounds: &Rect, work_area: &Rect, dx: f64, dy: f64, margin: Margin) -> Option<Rect> {
    clamp_bounds(&Rect::new(bounds.x + dx, bounds.y + dy, bounds.width, bounds.height), work_area, margin)
}

/// The pointer's grab point inside the bubble (`floatingBubblePointerOffset`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DragOffset {
    pub ratio_x: f64,
    pub ratio_y: f64,
}

/// `dragFloatingBubbleBounds(bounds, workArea, cursor, offset, margin)`
pub fn drag_bounds(bounds: &Rect, work_area: &Rect, cursor: Point, offset: DragOffset, margin: Margin) -> Option<Rect> {
    let (width, height) = normalize_handle_size(Some(bounds.width), Some(bounds.height));
    if !cursor.x.is_finite() || !cursor.y.is_finite() {
        return None;
    }
    let ox = if offset.ratio_x.is_finite() { clamp(offset.ratio_x * width, 0.0, width) } else { width / 2.0 };
    let oy = if offset.ratio_y.is_finite() { clamp(offset.ratio_y * height, 0.0, height) } else { height / 2.0 };
    clamp_bounds(&Rect::new(cursor.x - ox, cursor.y - oy, width, height), work_area, margin)
}

/// `floatingBubbleLayoutBounds(bounds, contentSize, collapsedBounds)`
pub fn layout_bounds(bounds: &Rect, content: Option<(f64, f64)>, collapsed: Option<&Rect>) -> Rect {
    let positive = |s: (f64, f64)| {
        let (w, h) = (js_round(s.0), js_round(s.1));
        (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h))
    };
    let size = content.and_then(positive).or_else(|| collapsed.and_then(|c| positive((c.width, c.height))));
    match size {
        Some((w, h)) => Rect::new(bounds.x, bounds.y, w, h),
        None => *bounds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect::new(0.0, 25.0, 1440.0, 875.0);

    #[::core::prelude::v1::test]
    fn availability_follows_upstream() {
        assert!(can_use_floating_bubble(true, false, "floating"));
        assert!(can_use_floating_bubble(true, false, "normal"));
        assert!(!can_use_floating_bubble(true, false, "desktop"));
        assert!(!can_use_floating_bubble(true, true, "floating"));
        assert!(!can_use_floating_bubble(false, false, "floating"));
    }

    #[::core::prelude::v1::test]
    fn collapses_to_the_nearer_edge() {
        let margin = Margin::Point { x: 0.0, y: 8.0 };
        let left =
            collapse_plan(&Rect::new(100.0, 200.0, 340.0, 650.0), &AREA, &AREA, margin, None, (None, None)).unwrap();
        assert_eq!(left.side, Side::Left);
        // 100 is more than 8 from the edge, so no snap.
        assert_eq!(left.collapsed, Rect::new(100.0, 200.0 + (650.0 - 34.0) / 2.0, 18.0, 34.0));
        let right =
            collapse_plan(&Rect::new(1000.0, 200.0, 340.0, 650.0), &AREA, &AREA, margin, None, (Some(34.0), None))
                .unwrap();
        assert_eq!(right.side, Side::Right);
        assert_eq!(right.collapsed.x, 1000.0 + 340.0 - 34.0);
        // A saved bubble position wins (re-clamped).
        let prev = Rect::new(1430.0, 10.0, 18.0, 34.0);
        let kept =
            collapse_plan(&Rect::new(100.0, 200.0, 340.0, 650.0), &AREA, &AREA, margin, Some(&prev), (None, None))
                .unwrap();
        assert_eq!(kept.collapsed, Rect::new(1440.0 - 18.0, 33.0, 18.0, 34.0));
        assert_eq!(kept.side, Side::Right);
    }

    #[::core::prelude::v1::test]
    fn point_margin_snaps_to_edges() {
        let r = move_bounds(&Rect::new(5.0, 300.0, 34.0, 34.0), &AREA, 0.0, 0.0, Margin::Point { x: 0.0, y: 8.0 });
        assert_eq!(r.unwrap().x, 0.0);
        let r = move_bounds(&Rect::new(5.0, 300.0, 34.0, 34.0), &AREA, 0.0, 0.0, Margin::Uniform(0.0));
        assert_eq!(r.unwrap().x, 5.0);
    }

    #[::core::prelude::v1::test]
    fn expands_from_the_bubble_side() {
        let prev = Rect::new(500.0, 100.0, 340.0, 650.0);
        let left = expanded_bounds(&Rect::new(0.0, 400.0, 34.0, 34.0), &AREA, &prev).unwrap();
        assert_eq!(left, Rect::new(8.0, 92.0, 340.0, 650.0));
        let right = expanded_bounds(&Rect::new(1406.0, 400.0, 34.0, 34.0), &AREA, &prev).unwrap();
        assert_eq!(right.x, 1440.0 - 340.0 - 8.0);
    }

    #[::core::prelude::v1::test]
    fn drag_keeps_the_grab_point() {
        let r = drag_bounds(
            &Rect::new(0.0, 0.0, 34.0, 34.0),
            &AREA,
            Point { x: 600.0, y: 400.0 },
            DragOffset { ratio_x: 0.5, ratio_y: 0.25 },
            Margin::Point { x: 0.0, y: 8.0 },
        )
        .unwrap();
        assert_eq!(r, Rect::new(583.0, 392.0, 34.0, 34.0));
        assert_eq!(layout_bounds(&r, Some((50.4, 34.0)), None).width, 50.0);
    }
}
