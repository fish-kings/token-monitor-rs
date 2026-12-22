//! Ported from upstream `tests/electron/edgeDock.test.js` (geometry + intent).

use super::*;
use serde_json::json;

const M: Metrics = EDGE_DOCK_METRICS;
const WORK_AREA: Rect = Rect::new(0.0, 25.0, 1440.0, 875.0);
const DISPLAY: Rect = Rect::new(0.0, 0.0, 1440.0, 900.0);
const P: CellKind = CellKind::Provider;
const S: CellKind = CellKind::Stat;

fn rail(side: Side, offset: f64, n: usize) -> RailBounds {
    rail_bounds(&WORK_AREA, side, offset, None, &vec![P; n], &M)
}

fn pt(x: f64, y: f64) -> Point {
    Point { x, y }
}

#[::core::prelude::v1::test]
fn placement_settings_normalize() {
    assert_eq!(Side::normalize(Some("left")), Side::Left);
    assert_eq!(Side::normalize(Some("top")), Side::Right);
    assert_eq!(normalize_offset(Some(&json!(null))), 0.3);
    assert_eq!(normalize_offset(Some(&json!("0.5"))), 0.5);
    assert_eq!(normalize_offset(Some(&json!(4))), 1.0);
    assert_eq!(normalize_offset(Some(&json!(-1))), 0.0);
    assert_eq!(normalize_display_id(Some(&json!(null))), None);
    assert_eq!(normalize_display_id(Some(&json!(42))).as_deref(), Some("42"));
    assert_eq!(normalize_display_id(Some(&json!("  secondary  "))).as_deref(), Some("secondary"));
}

#[::core::prelude::v1::test]
fn rail_hugs_edge_and_peek_is_flush() {
    let right = rail(Side::Right, 0.0, 3);
    assert_eq!(right.rect.right() + M.edge_inset, WORK_AREA.width);
    assert_eq!(right.rect.y, WORK_AREA.y + M.screen_margin);
    assert_eq!(right.rect.height, rail_length(3, &M, None));
    let peek = peek_bounds(&WORK_AREA, Side::Right, &right.rect, &M);
    assert_eq!(peek.right(), WORK_AREA.width);
    assert_eq!(peek.height, M.peek_length);
    assert_eq!(peek.y + peek.height / 2.0, right.rect.y + right.rect.height / 2.0);
    let left = rail(Side::Left, 1.0, 3);
    assert_eq!(left.rect.x, M.edge_inset);
    assert_eq!(left.rect.bottom(), WORK_AREA.bottom() - M.screen_margin);
    assert_eq!(peek_bounds(&WORK_AREA, Side::Left, &left.rect, &M).x, 0.0);
}

#[::core::prelude::v1::test]
fn trigger_reaches_display_edge_past_side_dock() {
    let narrowed = Rect::new(0.0, 25.0, 1380.0, 875.0);
    let r = rail_bounds(&narrowed, Side::Right, 0.5, None, &[P, P], &M);
    let t = trigger_bounds(&narrowed, Some(&DISPLAY), Side::Right, &r.rect, &M);
    assert_eq!(t.x, 1380.0 - M.trigger_depth);
    assert_eq!(t.right(), 1440.0);
    assert_eq!(t.y, r.rect.y);
    assert_eq!(t.height, r.rect.height);
}

#[::core::prelude::v1::test]
fn overshoot_extends_past_edge() {
    let lr = rail(Side::Left, 0.5, 2);
    let lt = trigger_bounds(&WORK_AREA, Some(&DISPLAY), Side::Left, &lr.rect, &M);
    let l = overshoot_bounds(Side::Left, &lt, &M);
    assert_eq!(l.x, -M.overshoot_depth);
    assert_eq!(l.right(), M.trigger_depth);
    assert_eq!((l.y, l.height), (lr.rect.y, lr.rect.height));
    let rr = rail(Side::Right, 0.5, 2);
    let rt = trigger_bounds(&WORK_AREA, Some(&DISPLAY), Side::Right, &rr.rect, &M);
    let r = overshoot_bounds(Side::Right, &rt, &M);
    assert_eq!(r.x, 1440.0 - M.trigger_depth);
    assert_eq!(r.right(), 1440.0 + M.overshoot_depth);
}

#[::core::prelude::v1::test]
fn cursor_resolves_cell_including_gap() {
    let r = rail(Side::Right, 0.0, 3);
    let top = M.shoulder + M.padding;
    let at = |dy: f64| cell_at(pt(r.rect.x + 10.0, r.rect.y + dy), &r, 3, &M);
    assert_eq!(at(M.shoulder / 2.0), None);
    assert_eq!(at(top - 1.0), None);
    assert_eq!(at(top + 1.0), Some(0));
    assert_eq!(at(top + M.cell_height + M.cell_gap / 2.0), Some(0));
    assert_eq!(at(top + M.cell_height + M.cell_gap + 1.0), Some(1));
    assert_eq!(cell_at(pt(r.rect.x - 1.0, r.rect.y + top + 1.0), &r, 3, &M), None);
}

#[::core::prelude::v1::test]
fn only_mark_column_is_hover_target() {
    let r = rail(Side::Right, 0.0, 2);
    let y = r.rect.y + M.shoulder + M.padding + 20.0;
    let cx = r.rect.x + r.rect.width / 2.0;
    assert_eq!(cell_at(pt(cx, y), &r, 2, &M), Some(0));
    assert_eq!(cell_at(pt(cx + M.hit_radius, y), &r, 2, &M), Some(0));
    assert_eq!(cell_at(pt(r.rect.right() - 1.0, y), &r, 2, &M), None);
}

#[::core::prelude::v1::test]
fn leave_corridor_is_only_the_gap() {
    let r = Rect::new(1376.0, 100.0, 64.0, 700.0);
    let b = Rect::new(1080.0, 120.0, 292.0, 200.0);
    let c = corridor_bounds(Some(&r), Some(&b), 6.0).unwrap();
    assert_eq!(c, Rect::new(1366.0, 120.0, 16.0, 200.0));
    assert!(!rect_contains(Some(&c), pt(1200.0, 600.0)));
    let l = corridor_bounds(Some(&Rect::new(0.0, 0.0, 64.0, 700.0)), Some(&Rect::new(68.0, 50.0, 292.0, 100.0)), 6.0);
    assert_eq!(l, Some(Rect::new(58.0, 50.0, 16.0, 100.0)));
}

#[::core::prelude::v1::test]
fn stats_are_shorter_and_layout_compresses() {
    let mixed = cell_layout(Some(&WORK_AREA), &[S, P], &M);
    assert_eq!(mixed.heights, vec![M.stat_height, M.cell_height]);
    assert_eq!(mixed.tops[1], M.shoulder + M.padding + M.stat_height + M.cell_gap);
    let r = rail_bounds(&WORK_AREA, Side::Right, 0.0, None, &[S, P], &M);
    assert_eq!(cell_at(pt(r.rect.x + 32.0, r.rect.y + mixed.tops[1] + 5.0), &r, 2, &M), Some(1));
    let crowded = cell_layout(Some(&WORK_AREA), &[P; 14], &M);
    assert!(crowded.compact);
    assert_eq!(crowded.heights[0], M.min_cell_height);
}

#[::core::prelude::v1::test]
fn explicit_empty_list_keeps_rail_empty() {
    let empty = cell_layout(Some(&WORK_AREA), &[], &M);
    assert!(empty.kinds.is_empty() && empty.tops.is_empty());
    assert_eq!(empty.length, M.shoulder * 2.0 + M.padding * 2.0);
    let r = rail_bounds(&WORK_AREA, Side::Right, 0.0, None, &[], &M);
    assert_eq!(r.cells.kinds.len(), 0);
    assert_eq!(r.rect.height, empty.length);
    assert_eq!(cell_kinds_from(None, 0).len(), 1);
}

#[::core::prelude::v1::test]
fn handle_is_flush_centred_and_grows() {
    let r = rail(Side::Right, 0.5, 3);
    let peek = peek_bounds(&WORK_AREA, Side::Right, &r.rect, &M);
    let rest = handle_bounds(Side::Right, &peek, None, &M);
    assert_eq!(rest.right(), peek.right());
    assert_eq!(rest.y + rest.height / 2.0, peek.y + peek.height / 2.0);
    assert_eq!((rest.width, rest.height), (M.handle_width, M.handle_length));
    assert!(rest.width < peek.width && rest.height < peek.height);
    let near = handle_bounds(Side::Right, &peek, Some((M.handle_near_width, M.handle_near_length)), &M);
    assert_eq!(near.x, peek.right() - M.handle_near_width);
    let lp = peek_bounds(&WORK_AREA, Side::Left, &r.rect, &M);
    assert_eq!(handle_bounds(Side::Left, &lp, None, &M).x, lp.x);
}

#[::core::prelude::v1::test]
fn handle_zones_stay_local() {
    let r = rail(Side::Right, 0.5, 3);
    let peek = peek_bounds(&WORK_AREA, Side::Right, &r.rect, &M);
    let (wake, approach) = handle_zones(Side::Right, &peek, &M);
    assert_eq!(wake, Rect::new(WORK_AREA.right() - M.wake_depth, peek.y, M.wake_depth, peek.height));
    assert_eq!(approach.right(), WORK_AREA.right());
    assert_eq!(approach.width, M.approach_depth);
    assert_eq!(approach.y, peek.y - M.approach_slack);
    assert_eq!(approach.height, peek.height + M.approach_slack * 2.0);
    assert!(approach.height < r.rect.height);
    let lp = peek_bounds(&WORK_AREA, Side::Left, &r.rect, &M);
    let (lw, la) = handle_zones(Side::Left, &lp, &M);
    assert_eq!((lw.x, la.x, la.width), (WORK_AREA.x, WORK_AREA.x, M.approach_depth));
}

#[::core::prelude::v1::test]
fn intent_wake_zone_uses_deliberate_delay() {
    let mut i = Intent::new();
    let wake = IntentInput { in_wake: true, ..Default::default() };
    assert!(i.tick(wake, 0.0).is_empty());
    assert!(i.tick(wake, 60.0).is_empty());
    assert_eq!(i.tick(wake, timing::REVEAL_DELAY_MS), vec![Effect::Reveal]);
}

#[::core::prelude::v1::test]
fn intent_always_visible_only_lets_card_go() {
    let mut i = Intent::new();
    assert_eq!(i.set_always(true), vec![Effect::Reveal]);
    i.focus_cell(Some(1));
    assert!(i.tick(IntentInput::default(), 0.0).is_empty());
    assert_eq!(i.tick(IntentInput::default(), timing::HIDE_DELAY_MS), vec![Effect::Bubble(None)]);
    assert!(i.tick(IntentInput::default(), 60_000.0).is_empty());
    assert!(i.revealed);
    assert!(i.retract().is_empty());
    assert!(i.revealed);
}

#[::core::prelude::v1::test]
fn bubble_opens_inward_with_tail_on_cell() {
    let r = rail(Side::Right, 0.5, 3);
    let b = bubble_bounds(&r, 1, 120.0, None, &WORK_AREA, Side::Right, &M);
    assert_eq!(b.rect.width, M.bubble_width + M.bubble_tail);
    assert_eq!(b.rect.right() + M.bubble_gap, r.rect.x);
    let center = r.rect.y + M.shoulder + M.padding + M.cell_height + M.cell_gap + M.cell_height / 2.0;
    assert_eq!(b.rect.y + b.rect.height / 2.0, center);
    assert_eq!(b.rect.y + b.tail_y, center);
    let expanded = bubble_bounds(&r, 1, 240.0, Some(120.0), &WORK_AREA, Side::Right, &M);
    assert_eq!(expanded, BubbleBounds { rect: Rect { height: 240.0, ..b.rect }, ..b });
    let top = rail(Side::Left, 0.0, 3);
    let tall = bubble_bounds(&top, 0, 600.0, None, &WORK_AREA, Side::Left, &M);
    assert_eq!(tall.rect.x, top.rect.right() + M.bubble_gap);
    assert_eq!(tall.rect.y, WORK_AREA.y + M.screen_margin);
    assert_eq!(tall.rect.y + tall.tail_y, top.rect.y + M.shoulder + M.padding + M.cell_height / 2.0);
    let fit = WORK_AREA.height - 2.0 * M.screen_margin;
    let fitted = bubble_bounds(&r, 1, fit, Some(120.0), &WORK_AREA, Side::Right, &M);
    assert_eq!(fitted.rect.y, WORK_AREA.y + M.screen_margin);
    assert_eq!(fitted.rect.y + fitted.tail_y, center);
}

#[::core::prelude::v1::test]
fn drop_picks_nearer_side_and_normalized_offset() {
    let p = placement_for_drop(&WORK_AREA, pt(100.0, 500.0), &M, None, 30.0, &[P, P]);
    assert_eq!(p.side, Side::Left);
    assert!(p.offset > 0.0 && p.offset < 1.0);
    let back = rail_bounds(&WORK_AREA, p.side, p.offset, None, &[P, P], &M);
    assert!((back.rect.y - 470.0).abs() <= 1.0);
    assert_eq!(placement_for_drop(&WORK_AREA, pt(1400.0, 0.0), &M, None, 0.0, &[P, P]).offset, 0.0);
}

#[::core::prelude::v1::test]
fn free_drops_keep_grab_point_and_snap_near_edge() {
    let area = Rect::new(-1200.0, 40.0, 1200.0, 860.0);
    let drop = |x: f64| placement_for_drop(&area, pt(x, 400.0), &M, Some(20.0), 30.0, &[P; 3]);
    let free = drop(-600.0);
    let b = rail_bounds(&area, free.side, free.offset, free.floating_x, &[P; 3], &M);
    assert_eq!((b.rect.x, b.rect.y), (-620.0, 370.0));
    assert_eq!(drop(-1180.0).floating_x, None);
    assert_eq!(drop(-20.0).floating_x, None);
    let small = Rect::new(100.0, 0.0, 700.0, 500.0);
    let resized = rail_bounds(&small, free.side, free.offset, free.floating_x, &[P; 3], &M);
    assert!(resized.rect.x >= 108.0 && resized.rect.right() <= 792.0);
    assert!(resized.rect.y >= 8.0 && resized.rect.bottom() <= 492.0);
}

#[::core::prelude::v1::test]
fn floating_x_rejects_malformed_values() {
    for v in [json!(null), json!(""), json!("0.5"), json!({}), json!(false)] {
        assert_eq!(normalize_floating_x(Some(&v)), None);
    }
    assert_eq!(normalize_floating_x(None), None);
    assert_eq!(normalize_floating_x(Some(&json!(0))), Some(0.0));
    assert_eq!(normalize_floating_x(Some(&json!(2))), Some(1.0));
}

#[::core::prelude::v1::test]
fn intent_brief_touch_does_not_reveal() {
    let mut i = Intent::new();
    let t = IntentInput { in_trigger: true, ..Default::default() };
    assert!(i.tick(t, 0.0).is_empty());
    assert!(i.tick(IntentInput::default(), 50.0).is_empty());
    assert!(i.tick(t, 100.0).is_empty());
    assert_eq!(i.tick(t, 100.0 + timing::REVEAL_DELAY_MS), vec![Effect::Reveal]);
}

#[::core::prelude::v1::test]
fn intent_hover_opens_card_then_switches() {
    let mut i = Intent::new();
    i.reveal(false);
    let cell = |c| IntentInput { in_rail: true, cell_index: Some(c), ..Default::default() };
    assert!(i.tick(cell(0), 0.0).is_empty());
    assert_eq!(i.tick(cell(0), timing::BUBBLE_DELAY_MS), vec![Effect::Bubble(Some(0))]);
    assert_eq!(i.tick(cell(1), timing::BUBBLE_DELAY_MS + 10.0), vec![Effect::Bubble(Some(1))]);
    assert!(i.tick(IntentInput { in_bubble: true, ..Default::default() }, 1000.0).is_empty());
}

#[::core::prelude::v1::test]
fn intent_leaving_retracts_unless_pinned() {
    let none = IntentInput::default();
    let mut i = Intent::new();
    i.reveal(false);
    let cell = IntentInput { in_rail: true, cell_index: Some(0), ..Default::default() };
    i.tick(cell, 0.0);
    i.tick(cell, timing::BUBBLE_DELAY_MS);
    assert!(i.tick(none, 200.0).is_empty());
    assert!(i.tick(IntentInput { in_corridor: true, ..Default::default() }, 300.0).is_empty());
    assert!(i.tick(none, 400.0).is_empty());
    assert_eq!(i.tick(none, 400.0 + timing::HIDE_DELAY_MS), vec![Effect::Bubble(None), Effect::Retract]);

    let mut p = Intent::new();
    p.reveal(true);
    p.focus_cell(Some(0));
    assert!(p.tick(none, 0.0).is_empty());
    assert_eq!(p.tick(none, timing::HIDE_DELAY_MS), vec![Effect::Bubble(None)]);
    assert!(p.revealed);
    assert!(p.toggle_pin().is_empty());
    assert!(p.tick(none, 5000.0).is_empty());
    assert_eq!(p.tick(none, 5000.0 + timing::HIDE_DELAY_MS), vec![Effect::Retract]);
}

#[::core::prelude::v1::test]
fn intent_drag_never_retracts_and_clamp_closes_stale_card() {
    let mut i = Intent::new();
    i.reveal(false);
    i.focus_cell(Some(2));
    let drag = IntentInput { dragging: true, ..Default::default() };
    assert!(i.tick(drag, 0.0).is_empty());
    assert!(i.tick(drag, 10_000.0).is_empty());
    assert_eq!(i.clamp_cell(2), vec![Effect::Bubble(None)]);
}

#[::core::prelude::v1::test]
fn refresh_placement_preserves_rail_and_stays_reachable() {
    let area = Rect::new(-1200.0, 80.0, 1200.0, 700.0);
    for side in [Side::Left, Side::Right] {
        for offset in [0.0, 0.3, 1.0] {
            let r = rail_bounds(&area, side, offset, None, &[P, P], &M);
            let before = r.clone();
            let b = refresh_bounds(&area, &r.rect, &M);
            assert_eq!(r, before);
            assert_eq!(b.x + b.width / 2.0, r.rect.x + r.rect.width / 2.0);
            if offset == 1.0 {
                assert_eq!(b.bottom(), r.rect.bottom());
            } else {
                assert_eq!(r.rect.bottom() - b.y, js_round(M.shoulder * 0.7) - M.refresh_gap);
            }
            assert!(b.y >= area.y + M.screen_margin);
            assert!(b.bottom() <= area.bottom() - M.screen_margin);
            assert_eq!(refresh_corridor(&r.rect, &b).width, 0.0);
        }
        for count in [2usize, 12, 30] {
            for offset in [0.0, 0.3, 0.75, 0.95, 1.0] {
                let r = rail_bounds(&area, side, offset, None, &vec![P; count], &M);
                let a = refresh_bounds(&area, &r.rect, &M);
                assert_eq!(a.x + a.width / 2.0, r.rect.x + r.rect.width / 2.0);
                assert!(a.y >= r.rect.bottom() - a.height);
                assert!(a.bottom() <= area.bottom() - M.screen_margin);
            }
        }
    }
}

#[::core::prelude::v1::test]
fn refresh_keeps_bottom_when_display_extends_below_work_area() {
    let area = Rect::new(0.0, 24.0, 1200.0, 820.0);
    let display = Rect::new(0.0, 0.0, 1200.0, 900.0);
    for side in [Side::Left, Side::Right] {
        let r = rail_bounds(&area, side, 1.0, None, &[P; 12], &M);
        let b = refresh_bounds(&display, &r.rect, &M);
        assert_eq!(b.y, r.rect.bottom() - js_round(M.shoulder * 0.7) + M.refresh_gap);
        assert!(b.bottom() > area.bottom() - M.screen_margin);
        assert!(b.bottom() <= display.bottom() - M.screen_margin);
    }
}

#[::core::prelude::v1::test]
fn dock_size_resolves_preset_or_custom() {
    assert_eq!(normalize_size(Some("large")), "large");
    assert_eq!(normalize_size(Some("huge")), "medium");
    assert_eq!(normalize_size(None), "medium");
    assert_eq!(normalize_custom_scale(Some(&json!(1.234))), 1.25);
    assert_eq!(normalize_custom_scale(Some(&json!(9))), 1.5);
    assert_eq!(normalize_custom_scale(Some(&json!(0.1))), 0.75);
    assert_eq!(normalize_custom_scale(Some(&json!("x"))), 1.0);
    assert_eq!(scale_for("medium", 1.0), 1.0);
    assert_eq!(scale_for("small", 1.0), 0.85);
    assert_eq!(scale_for("large", 0.8), 1.25);
    assert_eq!(scale_for("custom", 0.8), 0.8);
}

#[::core::prelude::v1::test]
fn scaled_metrics_keep_pointer_distances() {
    assert_eq!(scaled_metrics(1.0), M);
    let large = scaled_metrics(1.5);
    assert_eq!((large.rail_width, large.cell_height, large.bubble_width), (96.0, 105.0, 420.0));
    assert_eq!(large.wake_depth, M.wake_depth);
    assert_eq!(large.approach_depth, M.approach_depth);
    assert_eq!(large.approach_slack, M.approach_slack);
    assert_eq!(large.trigger_depth, M.trigger_depth);
    assert_eq!(large.screen_margin, M.screen_margin);
    assert_eq!(large.edge_inset, M.edge_inset);
    let small = scaled_metrics(0.75);
    assert_eq!(small.peek_width, M.peek_width);
    assert!(small.handle_width >= 5.0);
    assert!(small.handle_near_width > small.handle_width);
}

#[::core::prelude::v1::test]
fn larger_dock_shrinks_to_fit_full_density() {
    let kinds = [S, P, P, P, P, P, P, S, S];
    let wa = Rect::new(0.0, 33.0, 1280.0, 799.0);
    let fitted = fitting_scale(Some(&wa), &kinds, 1.25);
    assert!(fitted > 1.0 && fitted < 1.25, "fitted {fitted}");
    assert!(!cell_layout(Some(&wa), &kinds, &scaled_metrics(fitted)).compact);
    assert!(cell_layout(Some(&wa), &kinds, &scaled_metrics(fitted + 0.01)).compact);
    assert_eq!(fitting_scale(Some(&wa), &[P], 1.25), 1.25);
    assert_eq!(fitting_scale(Some(&wa), &kinds, 0.85), 0.85);
    let short = Rect { height: 400.0, ..wa };
    assert_eq!(fitting_scale(Some(&short), &kinds, 1.5), 1.0);
}

#[::core::prelude::v1::test]
fn bubble_size_defaults_to_fitted_rail() {
    assert_eq!(normalize_bubble_size(None), "inherit");
    assert_eq!(normalize_bubble_size(Some("invalid")), "inherit");
    assert_eq!(normalize_bubble_size(Some("custom")), "custom");
    assert_eq!(bubble_scale_for("inherit", 1.0, 0.85), 0.85);
    assert_eq!(bubble_scale_for("inherit", 1.0, 0.9), 0.9);
    assert_eq!(bubble_scale_for("large", 1.0, 0.9), 1.25);
    assert_eq!(bubble_scale_for("custom", normalize_custom_scale(Some(&json!(1.234))), 1.0), 1.25);
    assert_eq!(bubble_scale_for("custom", normalize_custom_scale(Some(&json!(9))), 1.0), 1.5);
}

#[::core::prelude::v1::test]
fn display_placements_keep_integer_ids_only() {
    let v =
        json!({ "12": { "side": "left", "offset": 2 }, "abc": { "side": "left" }, "-3": { "floatingX": 0.4 }, "4": 1 });
    let out = normalize_display_placements(Some(&v));
    assert_eq!(out.len(), 2);
    assert_eq!(out[0], ("12".into(), Placement { side: Side::Left, offset: 1.0, floating_x: None }));
    assert_eq!(out[1].1.floating_x, Some(0.4));
    assert_eq!(out[1].1.offset, 0.3);
}
