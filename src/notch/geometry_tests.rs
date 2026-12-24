//! Ported from upstream `tests/electron/notch.test.js` (pure geometry) and
//! `notchBlur.test.js`.

use super::*;

fn display() -> NotchDisplay {
    NotchDisplay {
        id: "1".into(),
        bounds: Rect::new(0.0, 0.0, 1470.0, 956.0),
        work_area: Some(Rect::new(0.0, 33.0, 1470.0, 923.0)),
        scale_factor: 2.0,
    }
}

fn native() -> NativeScreen {
    NativeScreen {
        display_id: "1".into(),
        frame: NsRect { x: 0.0, y: 0.0, width: 1470.0, height: 956.0 },
        safe_top: 32.0,
        left: Some(NsRect { x: 0.0, y: 924.0, width: 646.0, height: 32.0 }),
        right: Some(NsRect { x: 825.0, y: 924.0, width: 645.0, height: 32.0 }),
    }
}

fn slots(left: f64, right: f64) -> Option<Slots> {
    Some(Slots { left, right, icon_inset: 0.0 })
}

#[::core::prelude::v1::test]
fn physical_geometry_uses_appkit_gap_and_safe_top() {
    let d = display();
    let g = notch_geometry(&d, Some(&native()), "auto");
    assert_eq!(g, Geometry { notched: true, center_x: 735.5, gap_width: 179.0, height: 32.0, y: 0.0 });
    let b = notch_bounds(&d, &g, false, 180.0, Some(Slots::DEFAULT), 1.0, None);
    assert_eq!((b.height, b.y), (32.0, 0.0));
    assert!(!notch_geometry(&d, Some(&NativeScreen { right: None, ..native() }), "auto").notched);
    assert!(!notch_geometry(&d, Some(&NativeScreen { safe_top: 0.0, ..native() }), "auto").notched);
    let external = NotchDisplay { bounds: Rect::new(-1920.0, -300.0, 1920.0, 1080.0), ..display() };
    let fallback = notch_geometry(&external, None, "auto");
    assert_eq!((fallback.gap_width, fallback.y), (0.0, -294.0));
    let s = Some(Slots::DEFAULT);
    assert!(
        notch_bounds(&external, &fallback, false, 180.0, s, 1.0, None).width
            < notch_bounds(&external, &fallback, true, 180.0, s, 1.0, None).width
    );
    assert_eq!(notch_commands(200.0, 32.0, false, false, 32.0, 1.0).last(), Some(&Cmd::Z));
}

#[::core::prelude::v1::test]
fn open_flare_stays_within_the_notch_height() {
    for zoom in [0.8, 1.0, 1.5] {
        let w = 381.0 * zoom;
        let short = notch_commands(w, 220.0, true, true, 32.0, zoom);
        let tall = notch_commands(w, 800.0, true, true, 32.0, zoom);
        assert_eq!(short[1], tall[1]);
        let f = metrics::OPEN_FLARE * zoom;
        assert!(f <= 32.0);
        assert_eq!(short[1], Cmd::C(f * 0.35, 0.0, f, f * 0.15, f, f));
        assert_eq!(short[short.len() - 2], Cmd::C(w - f, f * 0.15, w - f * 0.35, 0.0, w, 0.0));
    }
}

#[::core::prelude::v1::test]
fn equal_ears_reserve_the_wider_content() {
    let d = display();
    let g = notch_geometry(&d, Some(&native()), "auto");
    let closed = notch_bounds(&d, &g, false, 180.0, slots(17.0, 36.0), 1.0, None);
    assert_eq!(closed.width, 179.0 + 2.0 * (36.0 + 12.0 + metrics::RESTING_FLARE));
    assert_eq!(closed.x + 36.0 + 12.0 + metrics::RESTING_FLARE, 646.0);
    assert_eq!(closed.x + closed.width - 36.0 - 12.0 - metrics::RESTING_FLARE, 825.0);
    assert_eq!(notch_bounds(&d, &g, false, 180.0, None, 1.0, None).width, 179.0 + 2.0 * metrics::RESTING_FLARE);
    let open = notch_bounds(&d, &g, true, 800.0, slots(17.0, 36.0), 1.5, None);
    assert!((open.x + open.width / 2.0 - g.center_x).abs() <= 0.5);
    assert_eq!(open.width, 1015.0);
    assert_eq!(open.height, notch_max_height(&d, &g));
    let short = NotchDisplay {
        bounds: Rect::new(0.0, 0.0, 1470.0, 400.0),
        work_area: Some(Rect::new(0.0, 33.0, 1470.0, 367.0)),
        ..display()
    };
    let sg = notch_geometry(&short, Some(&native()), "auto");
    assert_eq!(notch_bounds(&short, &sg, true, 800.0, None, 1.5, None).height, notch_max_height(&short, &sg));
    assert_eq!(notch_bounds(&d, &g, true, 100.0, None, 1.5, None).height, 132.0);
}

#[::core::prelude::v1::test]
fn expanded_width_reserves_camera_clearance() {
    let d = display();
    let g = notch_geometry(&d, Some(&native()), "auto");
    for s in [slots(17.0, 37.0), slots(37.0, 17.0)] {
        let open = notch_bounds(&d, &g, true, 180.0, s, 1.0, None);
        let available = (open.width - g.gap_width) / 2.0 - (28.0 + 14.0);
        let s = s.unwrap();
        assert!(available >= s.left.max(s.right) + 8.0);
        assert!((open.x + open.width / 2.0 - g.center_x).abs() <= 0.5);
    }
}

#[::core::prelude::v1::test]
fn resting_and_open_curves_interpolate_without_a_shape_swap() {
    for notched in [true, false] {
        let a = translate_commands(&notch_commands(272.0, 32.0, notched, false, 32.0, 1.0), 32.0, 0.0);
        let b = notch_commands(336.0, 300.0, notched, true, 32.0, 1.0);
        assert!(same_topology(&a, &b));
        let half = interpolate_commands(&a, &b, 0.5);
        let near = |x: &[Cmd], y: &[Cmd]| {
            x.iter().zip(y).all(|(p, q)| points(p).iter().zip(points(q)).all(|(u, v)| (u - v).abs() < 1e-9))
        };
        assert!(near(&interpolate_commands(&a, &b, 0.0), &a));
        assert!(near(&interpolate_commands(&a, &b, 1.0), &b));
        for (i, c) in half.iter().enumerate() {
            let (p, q, h) = (points(&a[i]), points(&b[i]), points(c));
            for j in 0..6 {
                assert!((h[j] - (p[j] + q[j]) / 2.0).abs() < 1e-9);
            }
        }
        assert_eq!(interpolate_commands(&half, &a, 0.0), half);
        if notched {
            let Cmd::C(.., y) = a[1] else { panic!() };
            assert!(y > 0.0 && y < 32.0);
        }
    }
}

#[::core::prelude::v1::test]
fn panel_height_caps_use_the_work_area() {
    for usable in [600.0, 820.0, 923.0, 1100.0, 1600.0] {
        let d = NotchDisplay {
            bounds: Rect::new(-1470.0, -200.0, 1470.0, usable + 93.0),
            work_area: Some(Rect::new(-1470.0, -167.0, 1470.0, usable)),
            ..display()
        };
        let g = Geometry { notched: true, center_x: -734.5, gap_width: 179.0, height: 32.0, y: -200.0 };
        let cap = 480f64.min(js_round(usable * 0.382));
        assert_eq!(notch_max_height(&d, &g), cap);
        for zoom in [0.85, 1.0, 1.25, 1.5] {
            assert_eq!(
                notch_bounds(&d, &g, true, 4000.0, None, zoom, None).height,
                js_round(cap.min(metrics::OPEN_HEIGHT * zoom))
            );
            assert_eq!(notch_bounds(&d, &g, true, 100.0, None, zoom, None).height, 132.0);
        }
    }
    let no_area = NotchDisplay { bounds: Rect::new(0.0, 0.0, 1000.0, 300.0), work_area: None, ..display() };
    let g = notch_geometry(&no_area, None, "auto");
    assert_eq!(notch_max_height(&no_area, &g), 115.0);
}

#[::core::prelude::v1::test]
fn auxiliary_geometry_outside_the_top_band_falls_back() {
    let d = display();
    let n = native();
    let candidates = [
        NativeScreen { left: Some(NsRect { x: 0.0, y: 700.0, ..n.left.unwrap() }), ..native() },
        NativeScreen { right: Some(NsRect { width: 645.0, height: 0.0, ..n.right.unwrap() }), ..native() },
        NativeScreen { frame: NsRect { width: 956.0, height: 1470.0, ..n.frame }, ..native() },
    ];
    for c in candidates {
        assert!(!notch_geometry(&d, Some(&c), "auto").notched);
    }
}

#[::core::prelude::v1::test]
fn summary_minimum_follows_the_gap_and_measured_content() {
    let d = display();
    for gap in [150.0, 179.0, 210.0] {
        let g = Geometry { gap_width: gap, center_x: 735.5, ..notch_geometry(&d, Some(&native()), "auto") };
        for icon in [17.0, 20.0, 28.0] {
            let minimum = notch_bounds(&d, &g, false, 180.0, slots(icon, 0.0), 1.0, None);
            for right in [0.0, 8.0, icon] {
                assert_eq!(notch_bounds(&d, &g, false, 180.0, slots(icon, right), 1.0, None), minimum);
            }
            let longer = notch_bounds(&d, &g, false, 180.0, slots(icon, 60.0), 1.0, None);
            assert!(longer.width > minimum.width);
            let ear = (minimum.width - gap) / 2.0;
            assert!(ear >= icon + 12.0 + metrics::RESTING_FLARE);
            assert!(ear < icon + 12.0 + metrics::RESTING_FLARE + 1.0);
            assert!((minimum.x + minimum.width / 2.0 - g.center_x).abs() <= 0.5);
            assert!((longer.x + longer.width / 2.0 - g.center_x).abs() <= 0.5);
            assert_eq!(notch_bounds(&d, &g, false, 180.0, None, 1.0, None).width, gap + 2.0 * metrics::RESTING_FLARE);
        }
    }
}

#[::core::prelude::v1::test]
fn hover_outline_scales_shoulders_and_corners_together() {
    let rest = notch_commands(300.0, 32.0, true, false, 32.0, 1.0);
    let grown = notch_commands(320.0, 37.0, true, false, 32.0, 1.0);
    let scale = 37.0 / 32.0;
    assert_eq!(points(&grown[1])[5], points(&rest[1])[5] * scale);
    assert_eq!(points(&grown[2])[1] / 37.0, points(&rest[2])[1] / 32.0);
    assert_eq!(points(&grown[3])[5], points(&rest[3])[5] * scale);
}

#[::core::prelude::v1::test]
fn compact_entries_widen_around_the_same_center() {
    let d = display();
    for shape in ["auto", "notch", "pill"] {
        let g = notch_geometry(&d, None, shape);
        assert_eq!(g.gap_width, 0.0);
        assert_eq!(g.notched, shape == "notch");
        for zoom in [0.85, 1.0, 1.25, 1.5] {
            let s = slots(17.0, 42.0);
            let closed = notch_bounds(&d, &g, false, 180.0, s, zoom, None);
            let open = notch_bounds(&d, &g, true, 180.0, s, zoom, None);
            assert!(closed.width < open.width);
            assert!((closed.x + closed.width / 2.0 - g.center_x).abs() <= 0.5);
            assert!((open.x + open.width / 2.0 - g.center_x).abs() <= 0.5);
            assert_eq!(open.height, js_round(180f64.min(metrics::OPEN_HEIGHT * zoom)));
            let base = (metrics::OPEN_WIDTH + if g.notched { 2.0 * metrics::OPEN_FLARE } else { 0.0 }) * zoom;
            assert!(open.width >= base.ceil());
        }
    }
    let pill = notch_geometry(&d, Some(&native()), "pill");
    assert_eq!((pill.y, pill.gap_width, pill.notched), (38.0, 0.0, false));
    for expanded in [false, true] {
        let b = notch_bounds(&d, &pill, expanded, 180.0, Some(Slots::DEFAULT), 1.0, None);
        assert_eq!(b.x + b.width / 2.0, pill.center_x);
    }
}

#[::core::prelude::v1::test]
fn springs_settle() {
    assert_eq!(spring_state(0.0, springs::OPEN, 0.0).0, 0.0);
    let open = spring_duration(springs::OPEN, 0.0);
    let close = spring_duration(springs::CLOSE, 0.0);
    assert!(open > 300.0 && open < 3000.0 && close > 200.0 && close < 3000.0);
    // The open spring overshoots; the close spring never does.
    let peak = (1..200).map(|i| spring_state(i as f64 / 200.0, springs::OPEN, 0.0).0).fold(0.0, f64::max);
    assert!(peak > 1.0);
    assert!((1..200).all(|i| spring_state(i as f64 / 200.0, springs::CLOSE, 0.0).0 <= 1.0 + 1e-9));
}

// Reference values from upstream `springState` / `springDuration` (node).
#[::core::prelude::v1::test]
fn springs_match_upstream_values() {
    let durations = [
        (springs::OPEN, 742.0, 717.0),
        (springs::CLOSE, 625.0, 600.0),
        (springs::PEEK, 533.0, 525.0),
        (springs::UNPEEK, 442.0, 433.0),
    ];
    for (spec, rest, moving) in durations {
        assert_eq!(spring_duration(spec, 0.0), rest);
        assert_eq!(spring_duration(spec, 4.0), moving);
    }
    for (t, value, velocity) in [
        (0.1, 0.5118225575006301, 6.65790367149144),
        (0.2, 0.9890565247116366, 2.563803739772002),
        (0.3, 1.0822139773532704, -0.19146940134028642),
    ] {
        let (v, r) = spring_state(t, springs::OPEN, 0.0);
        assert!((v - value).abs() < 1e-12 && (r - velocity).abs() < 1e-12);
    }
    let (v, r) = spring_state(0.1, springs::CLOSE, 3.0);
    assert!((v - 0.5080413304961385).abs() < 1e-12 && (r - 4.6803503097633685).abs() < 1e-12);
}

#[::core::prelude::v1::test]
fn blur_bounds_clamp_to_the_display() {
    let b =
        notch_blur_bounds(&Rect::new(0.0, 0.0, 1470.0, 956.0), &Rect::new(10.0, 0.0, 700.0, 240.0), NOTCH_BLUR_FEATHER);
    assert_eq!(b, Rect::new(0.0, 0.0, 794.0, 324.0));
}

#[::core::prelude::v1::test]
fn canvas_holds_the_open_outline_and_shadow() {
    let d = display();
    let g = notch_geometry(&d, Some(&native()), "auto");
    let closed = notch_bounds(&d, &g, false, 180.0, Some(Slots::DEFAULT), 1.0, None);
    let open = notch_bounds(&d, &g, true, 200.0, Some(Slots::DEFAULT), 1.0, None);
    let canvas = notch_canvas_bounds(&open, &closed, 1.0);
    assert!(canvas.x < open.x && canvas.right() > open.right() && canvas.bottom() > open.bottom());
    assert_eq!(canvas.y, open.y);
}

/// `(open, closed, flare)` outlines for a notched or detached shell.
fn outline(notched: bool, zoom: f64, progress: f64) -> (Vec<Cmd>, f64, f64, f64, f64) {
    let open_w = (m::OPEN_WIDTH + if notched { 2.0 * m::OPEN_FLARE } else { 0.0 }) * zoom;
    let gap = 185.0;
    let closed_w = if notched { gap + 124.0 } else { 110.0 };
    let from = translate_commands(
        &notch_commands(closed_w, 32.0, notched, false, 32.0, zoom),
        100.0 + (open_w - closed_w) / 2.0,
        0.0,
    );
    let to = translate_commands(&notch_commands(open_w, m::OPEN_HEIGHT * zoom, notched, true, 32.0, zoom), 100.0, 0.0);
    let cmds = interpolate_commands(&from, &to, progress);
    let width = closed_w + (open_w - closed_w) * progress;
    let scale = width / open_w * zoom;
    let flare = if notched { m::OPEN_FLARE * scale } else { 0.0 };
    (cmds, 100.0 + (open_w - width) / 2.0, width, flare, scale)
}

#[::core::prelude::v1::test]
fn content_clip_stays_inside_the_outline_through_the_motion() {
    for notched in [true, false] {
        for zoom in [0.8, 1.0, 1.25, 1.5] {
            for step in 0..=55 {
                let progress = f64::from(step) / 50.0;
                let (cmds, x, width, flare, scale) = outline(notched, zoom, progress);
                let clip = content_clip(&cmds, x, width, flare, scale);
                let shell = to_polygons(&cmds, 48);
                assert!(clip.width > 0.0 && clip.height > 0.0, "{notched} {zoom} {progress}");
                let e = 0.05;
                for px in [clip.x + e, clip.x + clip.width - e] {
                    // Detached, the clip's top follows the tabs' own rounding.
                    let top = if notched { e } else { clip.y + clip.height / 2.0 };
                    for py in [top, clip.y + clip.height - e] {
                        assert!(polygons_contain(&shell, px, py), "{notched} {zoom} {progress}: {px},{py}");
                    }
                }
            }
        }
    }
}

#[::core::prelude::v1::test]
fn swipe_clip_at_rest_is_inside_the_walls_and_corners() {
    for (notched, band) in [(true, 32.0), (false, 34.0)] {
        for zoom in [1.0, 1.25] {
            let (cmds, x, width, flare, scale) = outline(notched, zoom, 1.0);
            assert!((scale - zoom).abs() < 1e-9);
            let shell = to_polygons(&cmds, 48);
            let band = if notched { band } else { band * zoom };
            let bottom = band + (6.0 + 176.0) * zoom;
            let left = x + flare + (PANEL_PADDING - HANDOFF_OUTSET) * zoom;
            let right = x + width - (left - x);
            for (px, py) in [(left, band), (right, band), (left, bottom), (right, bottom)] {
                assert!(polygons_contain(&shell, px, py), "{notched} {zoom}: {px},{py}");
            }
            // The open shell's own clip never cuts the pages or the tabs.
            let clip = content_clip(&cmds, x, width, flare, scale);
            assert!(clip.y + clip.height >= bottom && clip.y <= 3.0 * zoom);
            assert!((clip.x - (x + flare + 12.0 * zoom)).abs() < 1e-9);
        }
    }
}

#[::core::prelude::v1::test]
fn handoff_corners_mirror_the_css_shape() {
    let [left, right] = handoff_corners(616.0, 176.0, 1.0);
    assert_eq!(left[0], Cmd::M(0.0, 153.5));
    assert_eq!(left[1], Cmd::C(0.0, 153.5 + 16.66, 7.84, 178.0, 24.5, 178.0));
    assert_eq!(right[1], Cmd::C(616.0, 153.5 + 16.66, 616.0 - 7.84, 178.0, 616.0 - 24.5, 178.0));
}
