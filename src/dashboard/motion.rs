//! Dashboard motion (`dashboard.js`): keyed tweens that stand in for the
//! Web Animations upstream runs on re-render.
//!
//! - `animateListSnapshot` (dashboard.js:1290): rows slide from their old
//!   place (300ms), new rows fade in (160ms, staggered 8ms), bar fills grow
//!   from their old width (or 0 on entry) over `DATA_MOTION_MS`.
//! - `animateBarGeometry` (dashboard.js:292): a bar that stays morphs from its
//!   old geometry; a new one grows from the baseline.
//! - `animateHeatmapEntry` (dashboard.js:356): heatmap cells fade in by column.
//! - `animateSectionReveal` (dashboard.js:443): a tab's sections from 0.72
//!   opacity over 160ms.
//! - `syncSegIndicator` (dashboard.js:467): the pill slides between buttons
//!   (`--segment-motion: 220ms cubic-bezier(0.32, 1.18, 0.48, 1)`).
//!
//! - CSS `transition`s of single properties: [`transition`].
//!
//! Every tween follows Reduce Motion and asks for frames while it moves.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;

use gpui_kit::{Bounds, Pixels};

/// `DATA_MOTION_MS`
pub const DATA_MS: f32 = 800.;
/// `KLINE_MOTION_MS`
pub const KLINE_MS: f32 = 560.;
/// `HEATMAP_MOTION_MS` / `HEAT_CELL_MOTION_MS`
pub const HEATMAP_MS: f32 = 720.;
pub const HEAT_CELL_MS: f32 = 280.;
/// Row slide and enter fade (`animateListSnapshot`).
pub const SLIDE_MS: f32 = 300.;
pub const ENTER_MS: f32 = 160.;
/// Slot changes under this many pixels are measurement noise.
const SLOT_EPSILON: f32 = 0.5;
/// `--segment-motion`
pub const SEGMENT_MS: f32 = 220.;

/// `cubic-bezier(0.22, 1, 0.36, 1)`
pub fn ease_out(t: f32) -> f32 {
    crate::shell::cubic_bezier(0.22, 1.0, 0.36, 1.0, t)
}

/// `cubic-bezier(0.32, 1.18, 0.48, 1)`
fn ease_segment(t: f32) -> f32 {
    crate::shell::cubic_bezier(0.32, 1.18, 0.48, 1.0, t)
}

#[derive(Debug, Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    delay_ms: f32,
    duration_ms: f32,
    segment: bool,
    touched: Instant,
}

impl Tween {
    fn settled(value: f32) -> Self {
        let now = Instant::now();
        Tween { from: value, to: value, start: now, delay_ms: 0., duration_ms: 0., segment: false, touched: now }
    }

    fn progress(&self) -> f32 {
        if self.duration_ms <= 0. {
            return 1.;
        }
        let elapsed = self.start.elapsed().as_secs_f32() * 1000. - self.delay_ms;
        (elapsed / self.duration_ms).clamp(0., 1.)
    }

    fn value(&self) -> f32 {
        let t = self.progress();
        let eased = if self.segment { ease_segment(t) } else { ease_out(t) };
        self.from + (self.to - self.from) * eased
    }
}

/// A CSS `transition: <property> <duration> ease` on one property. A new
/// target starts from the value shown now; turning back before the end
/// takes only the share of the duration already travelled (CSS Transitions
/// "faster reversing of interrupted transitions").
#[derive(Debug, Clone, Copy)]
struct Transition {
    from: f32,
    to: f32,
    start: Instant,
    duration_ms: f32,
    /// `reversing-adjusted start value` / `reversing shortening factor`.
    reversing_from: f32,
    shortening: f32,
    touched: Instant,
}

impl Transition {
    fn settled(value: f32, now: Instant) -> Self {
        Transition {
            from: value,
            to: value,
            start: now,
            duration_ms: 0.,
            reversing_from: value,
            shortening: 1.,
            touched: now,
        }
    }

    /// The eased progress at `now` and whether it still runs.
    fn progress(&self, now: Instant) -> (f32, bool) {
        let elapsed = now.saturating_duration_since(self.start).as_secs_f32() * 1000.;
        if elapsed >= self.duration_ms {
            return (1., false);
        }
        // `ease`
        (crate::shell::cubic_bezier(0.25, 0.1, 0.25, 1., elapsed / self.duration_ms), true)
    }

    fn value(&self, now: Instant) -> f32 {
        let (p, running) = self.progress(now);
        if running { self.from + (self.to - self.from) * p } else { self.to }
    }

    fn retarget(&mut self, to: f32, duration_ms: f32, now: Instant) {
        if (self.to - to).abs() <= 1e-4 {
            return;
        }
        let (p, running) = self.progress(now);
        let from = self.value(now);
        let reversing = running && (self.reversing_from - to).abs() <= 1e-4;
        let shortening =
            if reversing { (p * self.shortening + (1. - self.shortening)).abs().clamp(0., 1.) } else { 1. };
        *self = Transition {
            from,
            to,
            start: now,
            duration_ms: duration_ms * shortening,
            reversing_from: if reversing { self.to } else { from },
            shortening,
            touched: now,
        };
    }
}

/// A list's keys and row tops of the last frame.
type ListTops = (Vec<String>, Vec<f32>);

thread_local! {
    static TWEENS: RefCell<HashMap<String, Tween>> = RefCell::new(HashMap::new());
    static TRANSITIONS: RefCell<HashMap<String, Transition>> = RefCell::new(HashMap::new());
    /// `syncSegIndicator`: each seg's button bounds of the last frame.
    static SEG_BOUNDS: RefCell<HashMap<String, Vec<Bounds<Pixels>>>> = RefCell::new(HashMap::new());
    /// Each animated list's row tops of the last frame (relative to the
    /// first row) and the keys drawn there.
    static LIST_TOPS: RefCell<HashMap<String, ListTops>> = RefCell::new(HashMap::new());
    /// Each animated list's row offsets applied this frame: the measured
    /// bounds include them (`top` on a relative row moves its box), so
    /// [`record_list`] takes them back out to record the rows' layout slots.
    static APPLIED: RefCell<HashMap<String, Vec<f32>>> = RefCell::new(HashMap::new());
}

thread_local! {
    /// When the last frame began.
    static LAST_FRAME: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    /// A tween moved this render: the view asks for another render.
    static PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a tween is still moving (cleared by reading). The Dashboard
/// re-renders on it: a repaint alone does not re-run the view's render.
pub fn take_pending() -> bool {
    PENDING.with(|p| p.replace(false))
}

fn moving() {
    PENDING.with(|p| p.set(true));
    crate::shell::request_frame();
}

fn reduced() -> bool {
    crate::theme::reduce_motion()
}

/// The animated value for `key` heading to `to`. A key seen for the first
/// time starts at `first` (`None`: no motion). A new target starts from the
/// current value. Settled when `to` is reached.
fn tween(key: &str, to: f32, first: Option<f32>, duration_ms: f32, delay_ms: f32, segment: bool) -> f32 {
    if reduced() {
        TWEENS.with(|t| t.borrow_mut().insert(key.to_string(), Tween::settled(to)));
        return to;
    }
    TWEENS.with(|t| {
        let mut map = t.borrow_mut();
        let now = Instant::now();
        let entry = map.entry(key.to_string()).or_insert_with(|| match first {
            Some(from) if (from - to).abs() > f32::EPSILON => {
                Tween { from, to, start: now, delay_ms, duration_ms, segment, touched: now }
            }
            _ => Tween::settled(to),
        });
        entry.touched = now;
        if (entry.to - to).abs() > 1e-4 {
            let current = entry.value();
            *entry = Tween { from: current, to, start: now, delay_ms: 0., duration_ms, segment, touched: now };
        }
        let progress = entry.progress();
        if progress < 1. {
            moving();
        }
        entry.value()
    })
}

/// A bar fill's share (`.dash-bd-bar-fill` / `.dash-project-bar-fill`):
/// from its old share, or 0 the first time it is drawn.
pub fn bar(key: &str, share: f32) -> f32 {
    tween(&format!("bar:{key}"), share, Some(0.), DATA_MS, 0., false)
}

/// A value that grows from 0 the first time (after `delay_ms`) and morphs
/// from its old value after that (`animateBarGeometry`).
pub fn grow(key: &str, value: f32, delay_ms: f32) -> f32 {
    tween(&format!("grow:{key}"), value, Some(0.), DATA_MS, delay_ms, false)
}

/// A value that eases from its previous one with no entry motion.
pub fn follow(key: &str, value: f32, duration_ms: f32) -> f32 {
    tween(&format!("follow:{key}"), value, None, duration_ms, 0., false)
}

/// The shown value of a property with a CSS `transition` of `duration_ms`
/// (`ease`) whose computed value is `to`. The first sight of `key` shows
/// `to` at once, as a new element does.
pub fn transition(key: &str, to: f32, duration_ms: f32) -> f32 {
    let now = Instant::now();
    let (value, running) = TRANSITIONS.with(|t| {
        let mut map = t.borrow_mut();
        if !map.contains_key(key) {
            map.insert(key.to_string(), Transition::settled(to, now));
        }
        let entry = map.get_mut(key).expect("inserted above");
        if reduced() {
            *entry = Transition::settled(to, now);
        }
        entry.retarget(to, duration_ms, now);
        entry.touched = now;
        (entry.value(now), entry.progress(now).1)
    });
    if running {
        moving();
    }
    value
}

/// A row's vertical offset while it slides from its old place
/// (`translateY(oldTop - newTop)` → `none`): add it to the row's top.
pub fn slide(key: &str, top: f32) -> f32 {
    let key = format!("slide:{key}");
    // Layout snaps boxes to device pixels, so a slot measured under a
    // fractional offset wobbles by a fraction of a pixel; retargeting on
    // that would restart the slide every frame and never let it settle.
    // Upstream also ignores moves under half a pixel (`Math.abs(dy) >= 0.5`).
    let to = TWEENS
        .with(|t| t.borrow().get(&key).map(|tw| tw.to))
        .filter(|current| (current - top).abs() < SLOT_EPSILON)
        .unwrap_or(top);
    tween(&key, to, None, SLIDE_MS, 0., false) - to
}

/// A new row's opacity (`[{ opacity: 0 }]`, 160ms, `min(index, 6) * 8ms`
/// stagger). `index` counts the rows entering this frame.
pub fn enter(key: &str, index: usize) -> f32 {
    tween(&format!("enter:{key}"), 1., Some(0.), ENTER_MS, index.min(6) as f32 * 8., false)
}

/// A heatmap cell's opacity on entry: columns fade in left to right.
pub fn heat_cell(key: &str, position: f32) -> f32 {
    tween(
        &format!("heat:{key}"),
        1.,
        Some(0.),
        HEAT_CELL_MS,
        position.clamp(0., 1.) * (HEATMAP_MS - HEAT_CELL_MS),
        false,
    )
}

/// A section's opacity after a tab switch (`animateSectionReveal`).
pub fn reveal(key: &str) -> f32 {
    tween(&format!("reveal:{key}"), 1., Some(0.72), ENTER_MS, 0., false)
}

/// Forgets every tween under `prefix`, so the next frame plays entry
/// motion again (`state.motion = 'entry'`).
pub fn reset(prefix: &str) {
    TWEENS.with(|t| t.borrow_mut().retain(|k, _| !k.contains(prefix)));
}

/// Forgets everything (the Dashboard opens with entry motion).
pub fn reset_all() {
    TWEENS.with(|t| t.borrow_mut().clear());
    TRANSITIONS.with(|t| t.borrow_mut().clear());
    SEG_BOUNDS.with(|b| b.borrow_mut().clear());
    LIST_TOPS.with(|l| l.borrow_mut().clear());
    APPLIED.with(|a| a.borrow_mut().clear());
}

/// Starts a frame: drops tweens not drawn for a while (rows that left). What
/// the last frame drew stays, however long ago that was: a page that redraws
/// after a quiet spell must not play its entry motion again.
pub fn prune() {
    let last = LAST_FRAME.with(|l| l.replace(Some(Instant::now())));
    let keep = |touched: Instant| last.is_some_and(|last| touched >= last) || touched.elapsed().as_secs_f32() < 2.;
    TWEENS.with(|t| t.borrow_mut().retain(|_, tw| keep(tw.touched)));
    TRANSITIONS.with(|t| t.borrow_mut().retain(|_, tr| keep(tr.touched)));
}

/// One row's motion this frame: a vertical offset and an opacity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowMotion {
    pub offset: f32,
    pub opacity: f32,
}

/// `animateListSnapshot` for a list drawn in `keys` order: rows that were
/// there slide from their old top to the slot they now take; new rows fade
/// in. Pair it with [`record_list`] on the list's container.
pub fn list(list_key: &str, keys: &[String]) -> Vec<RowMotion> {
    let (old_keys, old_tops) = LIST_TOPS.with(|l| l.borrow().get(list_key).cloned()).unwrap_or_default();
    let pitch = if old_tops.len() > 1 { old_tops[old_tops.len() - 1] / (old_tops.len() - 1) as f32 } else { 0. };
    let mut entering = 0;
    let motions: Vec<RowMotion> = keys
        .iter()
        .enumerate()
        .map(|(i, key)| {
            let id = format!("{list_key}/{key}");
            let slot = old_tops.get(i).copied().unwrap_or_else(|| old_tops.last().copied().unwrap_or(0.) + pitch);
            let old_index = old_keys.iter().position(|k| k == key);
            if let Some(old) = old_index {
                // Seed a row's first slide at its recorded old top.
                if let Some(old_top) = old_tops.get(old).copied() {
                    TWEENS.with(|t| {
                        t.borrow_mut().entry(format!("slide:{id}")).or_insert_with(|| Tween::settled(old_top));
                    });
                }
                RowMotion { offset: slide(&id, slot), opacity: 1. }
            } else {
                // A new row has no old top: it settles where it lands.
                TWEENS.with(|t| t.borrow_mut().remove(&format!("slide:{id}")));
                let opacity = enter(&id, entering);
                entering += 1;
                RowMotion { offset: 0., opacity }
            }
        })
        .collect();
    APPLIED.with(|a| {
        a.borrow_mut().insert(list_key.to_string(), motions.iter().map(|m| m.offset).collect());
    });
    motions
}

/// Records a list's row tops (from `on_children_prepainted`).
/// The bounds carry this frame's slide offsets; recording them as slots
/// would feed each offset back into the next frame's target, so a row
/// would chase its own displacement and stay stuck away from its place
/// (the gaps and overlaps after a range change).
pub fn record_list(list_key: &str, keys: Vec<String>, bounds: &[Bounds<Pixels>]) {
    let applied = APPLIED.with(|a| a.borrow().get(list_key).cloned()).unwrap_or_default();
    let slot = |i: usize, b: &Bounds<Pixels>| f32::from(b.origin.y) - applied.get(i).copied().unwrap_or(0.);
    let Some(first) = bounds.first() else { return };
    let base = slot(0, first);
    let tops: Vec<f32> = bounds.iter().take(keys.len()).enumerate().map(|(i, b)| slot(i, b) - base).collect();
    LIST_TOPS.with(|l| {
        l.borrow_mut().insert(list_key.to_string(), (keys, tops));
    });
}

/// Records a laid-out list's row tops directly (absolute layouts).
pub fn record_tops(list_key: &str, keys: Vec<String>, tops: Vec<f32>) {
    LIST_TOPS.with(|l| {
        l.borrow_mut().insert(list_key.to_string(), (keys, tops));
    });
}

/// Records a seg's button bounds (from `on_children_prepainted`).
pub fn set_seg_bounds(key: &str, bounds: Vec<Bounds<Pixels>>) {
    SEG_BOUNDS.with(|b| {
        let mut map = b.borrow_mut();
        if map.get(key) != Some(&bounds) {
            map.insert(key.to_string(), bounds);
            crate::shell::request_frame();
        }
    });
}

/// The seg pill's `(left, width)` relative to the first button, sliding
/// to the active button; `None` until the buttons are measured.
pub fn seg_indicator(key: &str, active: usize) -> Option<(f32, f32)> {
    let bounds = SEG_BOUNDS.with(|b| b.borrow().get(key).cloned())?;
    let first = bounds.first()?;
    let target = bounds.get(active)?;
    // Only a single-row track slides; wrapped buttons jump.
    if bounds.iter().any(|b| (f32::from(b.origin.y) - f32::from(first.origin.y)).abs() > 1.) {
        return None;
    }
    let left = f32::from(target.origin.x) - f32::from(first.origin.x);
    let width = f32::from(target.size.width);
    let l = tween(&format!("seg-l:{key}"), left, None, SEGMENT_MS, 0., true);
    let w = tween(&format!("seg-w:{key}"), width, None, SEGMENT_MS, 0., true);
    Some((l, w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn first_sight_and_retarget() {
        reset_all();
        // No entry motion: settled at once.
        assert_eq!(follow("a", 5., 300.), 5.);
        // A bar grows from 0 on first sight.
        let v = bar("b", 0.5);
        assert!(v < 0.5);
        // Retargeting starts from the current value, not from 0.
        let w = bar("b", 0.8);
        assert!(w >= v - 1e-3 && w < 0.8);
        assert_eq!(slide("row", 40.), 0.);
        let off = slide("row", 10.);
        assert!(off > 0. && off <= 30.);
        reset("row");
        assert_eq!(slide("row", 10.), 0.);
    }

    #[::core::prelude::v1::test]
    fn a_quiet_page_does_not_enter_again() {
        reset_all();
        let ago = |s| Instant::now() - std::time::Duration::from_secs(s);
        let drawn = |key: &str, at: Instant| {
            TWEENS.with(|t| {
                let mut all = t.borrow_mut();
                let tween = all.get_mut(key).unwrap();
                (tween.start, tween.touched) = (at, at);
            })
        };
        reveal("page");
        bar("row", 0.5);
        bar("gone", 0.5);
        // The last frame, 9 seconds ago, drew all but one row.
        LAST_FRAME.with(|l| l.set(Some(ago(9))));
        drawn("reveal:page", ago(8));
        drawn("bar:row", ago(8));
        drawn("bar:gone", ago(12));
        prune();
        assert_eq!((reveal("page"), bar("row", 0.5)), (1., 0.5));
        assert!(!TWEENS.with(|t| t.borrow().contains_key("bar:gone")));
        reset("reveal:");
        assert!(reveal("page") < 1.);
    }

    #[::core::prelude::v1::test]
    fn list_rows_slide_and_enter() {
        reset_all();
        let keys = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let first = list("l", &keys(&["a", "b"]));
        assert!(first.iter().all(|m| m.offset == 0.));
        assert!(first[0].opacity < 1.);
        record_list("l", keys(&["a", "b"]), &[bounds(0.), bounds(30.)]);
        // `b` moves up into `a`'s slot: it starts 30px lower.
        let next = list("l", &keys(&["b", "a", "c"]));
        assert!(next[0].offset > 0. && next[0].offset <= 30.);
        assert!(next[1].offset < 0.);
        assert!(next[2].opacity < 1.);
    }

    #[::core::prelude::v1::test]
    fn recorded_slots_exclude_the_applied_offsets() {
        reset_all();
        let keys = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        list("m", &keys(&["a", "b"]));
        record_list("m", keys(&["a", "b"]), &[bounds(0.), bounds(30.)]);
        let moved = list("m", &keys(&["b", "a"]));
        // The rows are drawn displaced; the container reports the
        // displaced boxes over the unchanged 0 / 30 layout.
        let drawn = [bounds(moved[0].offset), bounds(30. + moved[1].offset)];
        record_list("m", keys(&["b", "a"]), &drawn);
        let tops = LIST_TOPS.with(|l| l.borrow().get("m").cloned()).unwrap().1;
        assert!((tops[0]).abs() < 1e-3 && (tops[1] - 30.).abs() < 1e-3, "{tops:?}");
    }

    #[::core::prelude::v1::test]
    fn sub_pixel_slot_noise_does_not_restart_a_slide() {
        reset_all();
        assert_eq!(slide("j", 10.), 0.);
        // Settled at 10: a 0.3px wobble keeps the slot, no motion.
        let _ = take_pending();
        assert_eq!(slide("j", 10.3), 0.);
        assert!(!take_pending());
        // A real move still slides.
        assert!(slide("j", 40.) < 0.);
    }

    fn bounds(y: f32) -> Bounds<Pixels> {
        Bounds {
            origin: gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(y)),
            size: gpui_kit::size(gpui_kit::px(10.), gpui_kit::px(20.)),
        }
    }

    #[::core::prelude::v1::test]
    fn entry_tweens_advance() {
        reset_all();
        let a = grow("g", 10., 0.);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let b = grow("g", 10., 0.);
        assert!(b > a, "{a} -> {b}");
        let h0 = heat_cell("c", 0.);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(heat_cell("c", 0.) > h0);
    }

    /// Scrolling a Live Flow column moves its cards under a still pointer:
    /// the hover focus drops for the frame or two an 8px gap is under it,
    /// then lands on the next card. The dimmed cards of the other columns
    /// must ease through that, never jump to full opacity and back.
    #[::core::prelude::v1::test]
    fn a_focus_gap_during_scroll_does_not_flash() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let mut tr = Transition::settled(0.24, t0);
        let mut last = 0.24;
        let mut peak = 0f32;
        for ms in (0..400).step_by(16) {
            // The gap is under the pointer for two frames.
            tr.retarget(if (32..64).contains(&ms) { 1. } else { 0.24 }, 180., at(ms));
            let v = tr.value(at(ms));
            assert!((v - last).abs() < 0.2, "jump {last} -> {v} at {ms}ms");
            peak = peak.max(v);
            last = v;
        }
        assert!(peak < 0.6, "flashed to {peak}");
        assert_eq!(last, 0.24);
    }

    #[::core::prelude::v1::test]
    fn an_interrupted_transition_reverses_in_the_time_travelled() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let mut tr = Transition::settled(1., t0);
        tr.retarget(0.24, 180., t0);
        assert_eq!(tr.value(t0), 1.);
        let mid = tr.value(at(60));
        assert!(mid < 1. && mid > 0.24);
        tr.retarget(1., 180., at(60));
        assert_eq!(tr.value(at(60)), mid);
        assert!(tr.duration_ms < 180.);
        assert_eq!(tr.value(at(240)), 1.);
        // A settled one takes the whole duration again.
        tr.retarget(0.24, 180., at(300));
        assert_eq!(tr.duration_ms, 180.);
    }

    #[::core::prelude::v1::test]
    fn eases_end_at_one() {
        assert!((ease_out(1.) - 1.).abs() < 1e-4);
        assert!((ease_segment(1.) - 1.).abs() < 1e-4);
        assert!(ease_out(0.) < 1e-4);
    }
}
