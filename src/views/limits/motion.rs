//! Limits meter motion: the reset refill (`limits/resetMotion.js`,
//! `limits/resetAnimator.js`), the entry fill when the view is opened
//! (`app.js:2455 applyBarScale` / `:2462 animateCachedLimitBarsFromZero`,
//! 420 ms `cubic-bezier(0.22, 1, 0.36, 1)`) and the `.limit-meter-fill`
//! transform transition between readings.
//!
//! GPUI has no CSS animations, so each meter is keyed (provider key + window
//! key, as upstream's `data-limit-motion-key`) and its fill/number/glow are
//! evaluated per frame from the time a motion started; while anything moves
//! the view repaints on a 16 ms timer.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tm_core::limits::{LimitProvider, LimitWindow};

/// `FULL_PERCENT`: a reading at or above this is "full" (a refill).
const FULL_PERCENT: f64 = 99.5;
/// `GLOW_MS` / `GLOW_LEAD_MS`.
const GLOW_MS: f64 = 700.;
const GLOW_LEAD_MS: f64 = 252.;
/// The meter transition / entry animation.
const BAR_MS: f64 = 420.;

fn clean(value: &str) -> &str {
    value.trim()
}

/// `opaqueKey`: FNV-1a over the UTF-16 units of the joined parts, base 36.
fn opaque_key(parts: &[&str]) -> String {
    let input = parts.iter().map(|p| clean(p)).collect::<Vec<_>>().join("\0");
    let mut hash: u32 = 2_166_136_261;
    for unit in input.encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(16_777_619);
    }
    to_base36(hash)
}

fn to_base36(mut n: u32) -> String {
    if n == 0 {
        return "0".into();
    }
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    while n > 0 {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `providerKey`.
pub(crate) fn provider_key(provider: &LimitProvider) -> String {
    let identity = [
        clean(&provider.account_key).to_string(),
        clean(&provider.web_account_key).to_string(),
        clean(&provider.account_email).to_lowercase(),
        clean(&provider.account_name).to_string(),
        clean(&provider.account_label).to_string(),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_else(|| "default".into());
    let id = clean(&provider.provider).to_lowercase();
    match id.as_str() {
        "alibaba" => {
            let region = if clean(&provider.region).is_empty() { "cn" } else { clean(&provider.region) };
            opaque_key(&[&id, &identity, region])
        }
        "muse" => opaque_key(&[&id, &identity, &clean(&provider.source).to_lowercase()]),
        _ => opaque_key(&[&id, &identity]),
    }
}

/// `windowKey`.
pub(crate) fn window_key(label: &str, window: &LimitWindow) -> String {
    let explicit = window.limit_id.as_deref().map(clean).unwrap_or("");
    let name = if window.label.is_empty() { label } else { &window.label };
    opaque_key(&[
        window.kind.as_str(),
        explicit,
        &clean(name).to_lowercase(),
        if window.additional { "additional" } else { "canonical" },
    ])
}

/// `remainingPercent`.
pub(crate) fn motion_remaining_percent(window: &LimitWindow) -> Option<f64> {
    let clamp = |v: f64| v.clamp(0.0, 100.0);
    window
        .remaining_percent
        .filter(|v| v.is_finite())
        .map(clamp)
        .or_else(|| window.used_percent.filter(|v| v.is_finite()).map(|u| 100.0 - clamp(u)))
}

/// `durationMs`.
fn duration_ms(from: f64, to: f64) -> f64 {
    (900.0 + (to - from).abs() * 7.0).round()
}

/// What a meter read when it was last painted (`capture`).
#[derive(Debug, Clone, PartialEq)]
struct Reading {
    remaining: Option<f64>,
    display: Option<f64>,
    resets_at: String,
}

/// `shouldAnimateReset`: a window that was not full and now is, with a
/// later (or unknown) reset boundary.
fn should_animate_reset(previous: &Reading, current: &Reading) -> bool {
    let (Some(from), Some(to)) = (previous.remaining, current.remaining) else { return false };
    if from >= FULL_PERCENT || to < FULL_PERCENT {
        return false;
    }
    let prev = tm_core::limits::util::parse_iso_ms(&previous.resets_at);
    let cur = tm_core::limits::util::parse_iso_ms(&current.resets_at);
    !matches!((prev, cur), (Some(p), Some(c)) if c <= p)
}

#[derive(Debug, Clone)]
struct ResetMotion {
    from: f64,
    to: f64,
    duration: f64,
    started: Instant,
    reading: Reading,
}

#[derive(Debug, Clone)]
struct BarMotion {
    from: f64,
    to: f64,
    started: Instant,
}

/// One meter as painted this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Frame {
    /// The fill, 0–100.
    pub fill: f64,
    /// The rolling percentage, while a refill runs.
    pub number: Option<f64>,
    /// `.limit-meter-completion` opacity.
    pub glow: f32,
}

/// Motion state on `LimitsState`.
#[derive(Default)]
pub(crate) struct LimitMotion {
    last: HashMap<String, Reading>,
    resets: HashMap<String, ResetMotion>,
    bars: HashMap<String, BarMotion>,
    /// `state.animateBarsFromZero`: the view was just opened.
    entry: Option<Instant>,
    /// Keys painted this frame.
    seen: Vec<String>,
    /// Refills found this frame, waiting for the shared group duration.
    pending: Vec<String>,
    pub(crate) reduced: bool,
}

/// `cubic-bezier(x1, y1, x2, y2)` at time `t` (0–1).
fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, t: f64) -> f64 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let bez = |a: f64, b: f64, s: f64| 3.0 * a * s * (1.0 - s).powi(2) + 3.0 * b * s * s * (1.0 - s) + s.powi(3);
    let (mut lo, mut hi) = (0.0, 1.0);
    let mut s = t;
    for _ in 0..30 {
        s = (lo + hi) / 2.0;
        if bez(x1, x2, s) < t {
            lo = s;
        } else {
            hi = s;
        }
    }
    bez(y1, y2, s)
}

impl LimitMotion {
    /// The Limits view was opened: bars grow from zero (420 ms).
    pub(crate) fn start_entry(&mut self) {
        if self.reduced {
            return;
        }
        self.entry = Some(Instant::now());
        self.bars.clear();
    }

    /// Start a paint pass.
    pub(crate) fn begin(&mut self) {
        self.seen.clear();
        self.pending.clear();
    }

    /// The frame for one meter (`capture` + `animate` against last paint).
    pub(crate) fn frame(
        &mut self,
        key: &str,
        remaining: Option<f64>,
        display: Option<f64>,
        resets_at: &str,
        fill: f64,
    ) -> Frame {
        let now = Instant::now();
        self.seen.push(key.to_string());
        let reading = Reading { remaining, display, resets_at: resets_at.to_string() };
        if self.reduced {
            self.last.insert(key.to_string(), reading);
            return Frame { fill, number: None, glow: 0.0 };
        }
        let previous = self.last.insert(key.to_string(), reading.clone());
        // A refill keeps running while the reading it was started for stands.
        if let Some(active) = self.resets.get(key)
            && (active.reading != reading
                || now.duration_since(active.started).as_secs_f64() * 1000.0
                    >= active.duration + GLOW_MS - GLOW_LEAD_MS)
        {
            self.resets.remove(key);
        }
        if !self.resets.contains_key(key)
            && let Some(previous) = previous.as_ref()
            && previous != &reading
            && should_animate_reset(previous, &reading)
            && let (Some(from), Some(to)) = (previous.display, reading.display)
        {
            self.resets.insert(
                key.to_string(),
                ResetMotion { from, to, duration: duration_ms(from, to), started: now, reading: reading.clone() },
            );
            self.pending.push(key.to_string());
        }
        if let Some(m) = self.resets.get(key) {
            let elapsed = now.duration_since(m.started).as_secs_f64() * 1000.0;
            let p = (elapsed / m.duration).clamp(0.0, 1.0);
            let eased = cubic_bezier(0.333, 0.667, 0.667, 1.0, p);
            let number_p = 1.0 - (1.0 - p) * (1.0 - p);
            let glow_t = elapsed - (m.duration - GLOW_LEAD_MS).max(0.0);
            let glow = if (0.0..GLOW_MS).contains(&glow_t) {
                let lead = GLOW_LEAD_MS;
                if glow_t < lead { glow_t / lead * 0.52 } else { (1.0 - (glow_t - lead) / (GLOW_MS - lead)) * 0.52 }
            } else {
                0.0
            };
            return Frame {
                fill: m.from + (m.to - m.from) * eased,
                number: (p < 1.0).then_some(m.from + (m.to - m.from) * number_p),
                glow: glow as f32,
            };
        }
        // Entry growth, then the transform transition between readings.
        if let Some(entry) = self.entry {
            let elapsed = now.duration_since(entry).as_secs_f64() * 1000.0;
            if elapsed < BAR_MS {
                let p = cubic_bezier(0.22, 1.0, 0.36, 1.0, elapsed / BAR_MS);
                self.bars.insert(key.to_string(), BarMotion { from: 0.0, to: fill, started: entry });
                return Frame { fill: fill * p, number: None, glow: 0.0 };
            }
        }
        let current = match self.bars.get(key) {
            Some(bar) => {
                let p = (now.duration_since(bar.started).as_secs_f64() * 1000.0 / BAR_MS).min(1.0);
                bar.from + (bar.to - bar.from) * cubic_bezier(0.22, 1.0, 0.36, 1.0, p)
            }
            None => fill,
        };
        let target_changed = self.bars.get(key).is_some_and(|b| (b.to - fill).abs() > 0.05);
        if target_changed {
            self.bars.insert(key.to_string(), BarMotion { from: current, to: fill, started: now });
            return Frame { fill: current, number: None, glow: 0.0 };
        }
        self.bars.entry(key.to_string()).or_insert(BarMotion { from: fill, to: fill, started: now });
        Frame { fill: current, number: None, glow: 0.0 }
    }

    /// End a paint pass: refills found together share the longest duration
    /// (`groupDurationMs`); meters no longer drawn are forgotten.
    pub(crate) fn end(&mut self) {
        if self.pending.len() > 1 {
            let longest =
                self.pending.iter().filter_map(|k| self.resets.get(k)).map(|m| m.duration).fold(0.0, f64::max);
            for key in &self.pending {
                if let Some(m) = self.resets.get_mut(key) {
                    m.duration = longest;
                }
            }
        }
        let seen = &self.seen;
        self.resets.retain(|k, _| seen.contains(k));
        self.bars.retain(|k, _| seen.contains(k));
        if self.entry.is_some_and(|e| e.elapsed() >= Duration::from_millis(BAR_MS as u64)) {
            self.entry = None;
        }
    }

    /// Whether anything is still moving (the view keeps repainting).
    pub(crate) fn animating(&self) -> bool {
        let now = Instant::now();
        self.entry.is_some()
            || self.resets.values().any(|m| now.duration_since(m.started).as_secs_f64() * 1000.0 < m.duration + GLOW_MS)
            || self
                .bars
                .values()
                .any(|b| (b.to - b.from).abs() > 0.05 && now.duration_since(b.started).as_secs_f64() * 1000.0 < BAR_MS)
    }

    /// Forget everything (the view was left).
    pub(crate) fn settle(&mut self) {
        self.resets.clear();
        self.bars.clear();
        self.entry = None;
    }
}

// ---------------------------------------------------------------------------
// Home (`limits/homeMotion.js`)
// ---------------------------------------------------------------------------

const HOME_FILL_MS: f64 = 500.;
const HOME_GHOST_DELAY_MS: f64 = 350.;
const HOME_GHOST_MS: f64 = 700.;
const HOME_FLARE_MS: f64 = 900.;
const HOME_ENTRY_MS: f64 = 420.;
const HOME_ENTRY_STAGGER_MS: f64 = 24.;

#[derive(Debug, Clone, Copy, PartialEq)]
enum HomeKind {
    Reset,
    Fill,
    Drain { ghost_from: f64 },
}

#[derive(Debug, Clone)]
struct HomeAnim {
    kind: HomeKind,
    from: f64,
    to: f64,
    duration: f64,
    started: Instant,
}

impl HomeAnim {
    /// `motionLength`.
    fn length(&self) -> f64 {
        match self.kind {
            HomeKind::Reset => self.duration,
            HomeKind::Drain { .. } => self.duration.max(HOME_GHOST_DELAY_MS + HOME_GHOST_MS).max(HOME_FLARE_MS),
            HomeKind::Fill => self.duration.max(HOME_FLARE_MS),
        }
    }
}

/// One Home meter as painted this frame.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct HomeFrame {
    /// `--home-limit-fill`, 0–100.
    pub fill: f64,
    /// `.home-limit-ghost`: width (0–100) and opacity while it drains.
    pub ghost: Option<(f64, f32)>,
    /// `.home-limit-tip::after` flare opacity.
    pub flare: f32,
    /// The refill sheen's position (−1…2 of the bar's width).
    pub sheen: Option<f32>,
    /// The reading while it counts.
    pub number: Option<f64>,
}

/// Home's limit meter motion (`createHomeLimitMotion`).
#[derive(Default)]
pub(crate) struct HomeMotion {
    last: HashMap<String, (Reading, f64)>,
    anims: HashMap<String, HomeAnim>,
    entry: Option<Instant>,
    entry_index: usize,
    seen: Vec<String>,
    pub(crate) reduced: bool,
}

impl HomeMotion {
    /// Home was opened: meters grow from zero, staggered.
    pub(crate) fn start_entry(&mut self) {
        if !self.reduced {
            self.entry = Some(Instant::now());
            self.anims.clear();
        }
    }

    pub(crate) fn begin(&mut self) {
        self.seen.clear();
        self.entry_index = 0;
    }

    /// `animate` for one window: entry, refill, fill or drain.
    pub(crate) fn frame(&mut self, key: &str, remaining: Option<f64>, resets_at: &str, fill: f64) -> HomeFrame {
        let now = Instant::now();
        self.seen.push(key.to_string());
        let reading = Reading { remaining, display: Some(fill), resets_at: resets_at.to_string() };
        let previous = self.last.get(key).cloned();
        let shown = previous.as_ref().map(|(_, f)| *f);
        let still = HomeFrame { fill, ..HomeFrame::default() };
        if self.reduced {
            self.last.insert(key.to_string(), (reading, fill));
            return still;
        }
        if let Some(entry) = self.entry {
            let index = self.entry_index;
            self.entry_index += 1;
            let elapsed = now.duration_since(entry).as_secs_f64() * 1000.0 - index as f64 * HOME_ENTRY_STAGGER_MS;
            self.last.insert(key.to_string(), (reading, fill));
            if elapsed < HOME_ENTRY_MS {
                let p = cubic_bezier(0.22, 0.9, 0.24, 1.0, (elapsed / HOME_ENTRY_MS).max(0.0));
                return HomeFrame { fill: fill * p, ..HomeFrame::default() };
            }
            return still;
        }
        // `planMeterMotion` when the reading changed.
        if let Some((prev, prev_fill)) = &previous
            && (prev.display != reading.display
                || prev.resets_at != reading.resets_at
                || prev.remaining != reading.remaining)
        {
            let from = self.current(key, now).unwrap_or(*prev_fill);
            let motion = if should_animate_reset(prev, &reading) {
                Some(HomeAnim {
                    kind: HomeKind::Reset,
                    from,
                    to: fill,
                    duration: duration_ms(from, fill),
                    started: now,
                })
            } else if prev.display == Some(fill) || (fill - from).abs() < 0.05 {
                None
            } else if fill > from {
                Some(HomeAnim { kind: HomeKind::Fill, from, to: fill, duration: HOME_FILL_MS, started: now })
            } else {
                let ghost = self.ghost_width(key, now).unwrap_or(0.0).max(from);
                Some(HomeAnim {
                    kind: HomeKind::Drain { ghost_from: ghost },
                    from,
                    to: fill,
                    duration: HOME_FILL_MS,
                    started: now,
                })
            };
            match motion {
                Some(m) => {
                    self.anims.insert(key.to_string(), m);
                }
                None => {
                    self.anims.remove(key);
                }
            }
        }
        self.last.insert(key.to_string(), (reading, shown.map(|_| fill).unwrap_or(fill)));
        let Some(m) = self.anims.get(key) else { return still };
        let elapsed = now.duration_since(m.started).as_secs_f64() * 1000.0;
        if elapsed >= m.length() {
            self.anims.remove(key);
            return still;
        }
        let p = (elapsed / m.duration).clamp(0.0, 1.0);
        let eased = match m.kind {
            HomeKind::Reset => cubic_bezier(0.333, 0.667, 0.667, 1.0, p),
            _ => cubic_bezier(0.22, 0.9, 0.24, 1.0, p),
        };
        let mut out = HomeFrame { fill: m.from + (m.to - m.from) * eased, ..HomeFrame::default() };
        if m.kind == HomeKind::Reset {
            // `ease-in-out` sheen from −100 % to 200 %.
            let s = cubic_bezier(0.42, 0.0, 0.58, 1.0, p) as f32;
            out.sheen = (p < 1.0).then_some(-1.0 + 3.0 * s);
            out.number = (p < 1.0).then_some(m.from + (m.to - m.from) * (1.0 - (1.0 - p) * (1.0 - p)));
            return out;
        }
        if let HomeKind::Drain { ghost_from } = m.kind {
            let g = ((elapsed - HOME_GHOST_DELAY_MS) / HOME_GHOST_MS).clamp(0.0, 1.0);
            if g < 1.0 {
                let e = cubic_bezier(0.5, 0.0, 0.2, 1.0, g);
                out.ghost = Some((ghost_from + (m.to - ghost_from) * e, (1.0 - e) as f32));
            }
        }
        // `ease-out` flare: up to 1 at 30 %, back to 0.
        let f = (elapsed / HOME_FLARE_MS).clamp(0.0, 1.0);
        let f = 1.0 - (1.0 - f).powi(2);
        out.flare = if f < 0.3 { (f / 0.3) as f32 } else { (1.0 - (f - 0.3) / 0.7) as f32 };
        if p < 1.0 {
            out.number = Some(m.from + (m.to - m.from) * eased);
        }
        out
    }

    fn current(&self, key: &str, now: Instant) -> Option<f64> {
        let m = self.anims.get(key)?;
        let p = (now.duration_since(m.started).as_secs_f64() * 1000.0 / m.duration).clamp(0.0, 1.0);
        Some(m.from + (m.to - m.from) * cubic_bezier(0.22, 0.9, 0.24, 1.0, p))
    }

    fn ghost_width(&self, key: &str, now: Instant) -> Option<f64> {
        let m = self.anims.get(key)?;
        let HomeKind::Drain { ghost_from } = m.kind else { return None };
        let g = ((now.duration_since(m.started).as_secs_f64() * 1000.0 - HOME_GHOST_DELAY_MS) / HOME_GHOST_MS)
            .clamp(0.0, 1.0);
        Some(ghost_from + (m.to - ghost_from) * cubic_bezier(0.5, 0.0, 0.2, 1.0, g))
    }

    pub(crate) fn end(&mut self) {
        let seen = &self.seen;
        self.anims.retain(|k, _| seen.contains(k));
        if let Some(entry) = self.entry
            && entry.elapsed().as_secs_f64() * 1000.0 >= HOME_ENTRY_MS + self.seen.len() as f64 * HOME_ENTRY_STAGGER_MS
        {
            self.entry = None;
        }
    }

    pub(crate) fn animating(&self) -> bool {
        self.entry.is_some() || !self.anims.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn keys_match_upstream_hashing() {
        // opaqueKey(['claude', 'default']) computed with resetMotion.js.
        assert_eq!(opaque_key(&["a"]), to_base36(0xe40c_292c));
        let w = LimitWindow::new(tm_core::limits::WindowKind::Session);
        assert_eq!(window_key("Session", &w), opaque_key(&["session", "", "session", "canonical"]));
    }

    #[::core::prelude::v1::test]
    fn refill_detection() {
        let before = Reading { remaining: Some(12.0), display: Some(12.0), resets_at: "2026-01-01T00:00:00Z".into() };
        let after = Reading { remaining: Some(100.0), display: Some(100.0), resets_at: "2026-01-01T05:00:00Z".into() };
        assert!(should_animate_reset(&before, &after));
        assert!(!should_animate_reset(&after, &before));
        let earlier = Reading { resets_at: "2025-12-31T00:00:00Z".into(), ..after.clone() };
        assert!(!should_animate_reset(&before, &earlier));
        assert_eq!(duration_ms(12.0, 100.0), 1516.0);
        let mut m = LimitMotion::default();
        m.begin();
        m.frame("k", Some(12.0), Some(12.0), "2026-01-01T00:00:00Z", 12.0);
        m.end();
        m.begin();
        let f = m.frame("k", Some(100.0), Some(100.0), "2026-01-01T05:00:00Z", 100.0);
        m.end();
        assert!(f.fill < 20.0 && f.number.is_some());
        assert!(m.animating());
    }

    #[::core::prelude::v1::test]
    fn home_drain_leaves_a_ghost() {
        let mut m = HomeMotion::default();
        m.begin();
        m.frame("k", Some(80.0), "", 80.0);
        m.end();
        m.begin();
        let f = m.frame("k", Some(60.0), "", 60.0);
        m.end();
        assert!(m.animating());
        assert!(f.fill > 75.0 && f.number.is_some());
        let mut m = HomeMotion::default();
        m.start_entry();
        m.begin();
        assert!(m.frame("k", Some(50.0), "", 50.0).fill < 5.0);
    }

    #[::core::prelude::v1::test]
    fn easing_endpoints() {
        assert_eq!(cubic_bezier(0.22, 1.0, 0.36, 1.0, 0.0), 0.0);
        assert_eq!(cubic_bezier(0.22, 1.0, 0.36, 1.0, 1.0), 1.0);
        assert!(cubic_bezier(0.22, 1.0, 0.36, 1.0, 0.5) > 0.8);
    }
}
