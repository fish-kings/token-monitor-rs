//! The dock's timed motion: CSS transitions (`dock.css` / `styles.css`) and
//! the card's spring (`cardSpring.js`), as pure functions of time so every
//! frame samples the same curve whatever rate it is painted at.

/// `cubic-bezier(x1, y1, x2, y2)` evaluated at progress `t` (0…1), solved the
/// way browsers do (Newton's method, bisection fallback).
pub fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, t: f64) -> f64 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let (cx, cy) = (3.0 * x1, 3.0 * y1);
    let (bx, by) = (3.0 * (x2 - x1) - cx, 3.0 * (y2 - y1) - cy);
    let (ax, ay) = (1.0 - cx - bx, 1.0 - cy - by);
    let sample_x = |s: f64| ((ax * s + bx) * s + cx) * s;
    let sample_y = |s: f64| ((ay * s + by) * s + cy) * s;
    let slope_x = |s: f64| (3.0 * ax * s + 2.0 * bx) * s + cx;
    let mut s = t;
    for _ in 0..8 {
        let err = sample_x(s) - t;
        if err.abs() < 1e-7 {
            return sample_y(s);
        }
        let d = slope_x(s);
        if d.abs() < 1e-6 {
            break;
        }
        s -= err / d;
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    s = t;
    while hi - lo > 1e-7 {
        let x = sample_x(s);
        if (x - t).abs() < 1e-7 {
            break;
        }
        if x < t {
            lo = s
        } else {
            hi = s
        }
        s = (lo + hi) / 2.0;
    }
    sample_y(s)
}

/// A CSS timing function.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Easing {
    /// `ease`
    Ease,
    /// `ease-in-out`
    EaseInOut,
}

impl Easing {
    pub fn apply(self, t: f64) -> f64 {
        match self {
            Easing::Ease => cubic_bezier(0.25, 0.1, 0.25, 1.0, t),
            Easing::EaseInOut => cubic_bezier(0.42, 0.0, 0.58, 1.0, t),
        }
    }
}

/// One running CSS transition of a number. A change mid-flight starts from
/// the value on screen; a change back to where it came from runs for the
/// shortened duration CSS gives a reversal (css-transitions-1 §3.1, the
/// reversing shortening factor), so quick back-and-forth never restarts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transition {
    from: f64,
    to: f64,
    /// The reversing-adjusted start value.
    origin: f64,
    start: f64,
    duration: f64,
    full: f64,
    factor: f64,
    easing: Easing,
}

impl Transition {
    /// At rest on `value`.
    pub fn resting(value: f64, duration: f64, easing: Easing) -> Self {
        Transition {
            from: value,
            to: value,
            origin: value,
            start: 0.0,
            duration: 0.0,
            full: duration,
            factor: 1.0,
            easing,
        }
    }

    fn progress(&self, now: f64) -> f64 {
        if self.duration <= 0.0 { 1.0 } else { ((now - self.start) / self.duration).clamp(0.0, 1.0) }
    }

    pub fn at(&self, now: f64) -> f64 {
        self.from + (self.to - self.from) * self.easing.apply(self.progress(now))
    }

    pub fn done(&self, now: f64) -> bool {
        self.progress(now) >= 1.0
    }

    /// Change the target at `now`; `instant` (reduced motion) jumps.
    pub fn retarget(&mut self, to: f64, now: f64, instant: bool) {
        if to == self.to {
            return;
        }
        let current = self.at(now);
        if instant || self.full <= 0.0 {
            *self = Transition { from: to, to, origin: to, start: now, duration: 0.0, ..*self };
            return;
        }
        let running = !self.done(now);
        if running && to == self.origin {
            let eased = self.easing.apply(self.progress(now));
            let factor = (eased * self.factor + 1.0 - self.factor).abs().clamp(0.0, 1.0);
            *self = Transition {
                from: current,
                to,
                origin: self.to,
                start: now,
                duration: self.full * factor,
                factor,
                ..*self
            };
        } else {
            *self = Transition {
                from: current,
                to,
                origin: current,
                start: now,
                duration: self.full,
                factor: 1.0,
                ..*self
            };
        }
    }
}

/// `CARD_MOVE_MS` (`cardSpring.js`): the spring settles onto its target here.
pub const CARD_MOVE_MS: f64 = 650.0;
/// `CARD_SPRING`
pub const CARD_RESPONSE: f64 = 0.5;
pub const CARD_DAMPING: f64 = 0.86;

/// The card's moving keys: x, y, width, height, tailY.
pub type CardKeys = [f64; 5];

/// One card motion (`bubbleMotion`): a closed-form damped spring from the
/// painted frame to the target, carrying the velocity it was retargeted with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardMotion {
    pub from: CardKeys,
    pub to: CardKeys,
    pub initial_velocity: CardKeys,
    pub started: f64,
}

impl CardMotion {
    /// `advanceCardFrame`: the rounded frame and the velocity (px/s) at `now`.
    pub fn sample(&self, now: f64) -> (CardKeys, CardKeys) {
        let elapsed = (now - self.started).max(0.0);
        if elapsed >= CARD_MOVE_MS {
            return (self.to, [0.0; 5]);
        }
        let seconds = elapsed / 1000.0;
        let omega = 2.0 * std::f64::consts::PI / CARD_RESPONSE;
        let decay_rate = CARD_DAMPING * omega;
        let frequency = omega * (1.0 - CARD_DAMPING * CARD_DAMPING).sqrt();
        let decay = (-decay_rate * seconds).exp();
        let (sine, cosine) = (frequency * seconds).sin_cos();
        let mut frame = [0.0; 5];
        let mut velocity = [0.0; 5];
        for k in 0..5 {
            let displacement = self.from[k] - self.to[k];
            let b = (self.initial_velocity[k] + decay_rate * displacement) / frequency;
            velocity[k] = decay
                * ((frequency * b - decay_rate * displacement) * cosine
                    - (frequency * displacement + decay_rate * b) * sine);
            frame[k] = super::geometry::js_round(self.to[k] + decay * (displacement * cosine + b * sine));
        }
        (frame, velocity)
    }

    pub fn done(&self, now: f64) -> bool {
        now - self.started >= CARD_MOVE_MS
    }
}

/// The card switch's crossfade (`cardSwitch.js`): 160ms `ease-in-out`.
pub const CARD_SWITCH_MS: f64 = 160.0;

/// The incoming card's opacity `elapsed` ms into a switch (the outgoing one
/// is `1 - this`, scaled by its opacity when it was captured).
pub fn card_switch_progress(elapsed: f64) -> f64 {
    Easing::EaseInOut.apply((elapsed / CARD_SWITCH_MS).clamp(0.0, 1.0))
}

/// `1 - (1 - t)^3`: the windows' opacity fades (`createCardWindowVisibility`).
pub fn ease_out_cubic(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn bezier_matches_css_keywords() {
        // `ease` at its midpoint (browser value ≈ 0.8024).
        assert!((Easing::Ease.apply(0.5) - 0.8024).abs() < 1e-3);
        assert!((Easing::EaseInOut.apply(0.5) - 0.5).abs() < 1e-6);
        assert_eq!(Easing::Ease.apply(0.0), 0.0);
        assert_eq!(Easing::Ease.apply(1.0), 1.0);
        let mut last = 0.0;
        for i in 1..=100 {
            let v = Easing::Ease.apply(i as f64 / 100.0);
            assert!(v >= last, "ease is monotonic");
            last = v;
        }
    }

    #[::core::prelude::v1::test]
    fn transition_retargets_from_the_painted_value() {
        let mut t = Transition::resting(0.0, 180.0, Easing::Ease);
        t.retarget(1.0, 0.0, false);
        let mid = t.at(90.0);
        assert!(mid > 0.5 && mid < 1.0);
        // Reversing: starts where it is and takes the shortened duration.
        t.retarget(0.0, 90.0, false);
        assert!((t.at(90.0) - mid).abs() < 1e-9, "no jump on reversal");
        assert!((t.duration - 180.0 * mid).abs() < 1e-9);
        assert!(t.done(90.0 + 180.0 * mid));
        assert_eq!(t.at(90.0 + 180.0 * mid), 0.0);
        // Reduced motion jumps.
        t.retarget(1.0, 500.0, true);
        assert_eq!(t.at(500.0), 1.0);
    }

    #[::core::prelude::v1::test]
    fn spring_starts_at_from_settles_on_to_and_keeps_velocity() {
        let m = CardMotion {
            from: [0.0, 100.0, 280.0, 200.0, 50.0],
            to: [0.0, 300.0, 280.0, 260.0, 90.0],
            initial_velocity: [0.0; 5],
            started: 0.0,
        };
        let (start, v0) = m.sample(0.0);
        assert_eq!(start, m.from);
        assert!(v0.iter().all(|v| v.abs() < 1e-9));
        assert_eq!(m.sample(CARD_MOVE_MS).0, m.to);
        // Critically-near damping (0.86) eases in without visible overshoot.
        let (mid, v) = m.sample(100.0);
        assert!(mid[1] > 100.0 && mid[1] < 300.0);
        assert!(v[1] > 0.0);
        // Retarget mid-flight: the new motion starts at the painted frame with
        // the carried velocity, so the path stays continuous.
        let (frame, velocity) = m.sample(100.0);
        let back = CardMotion {
            from: frame,
            to: [0.0, 100.0, 280.0, 200.0, 50.0],
            initial_velocity: velocity,
            started: 100.0,
        };
        let (again, carried) = back.sample(100.0);
        assert_eq!(again, frame);
        assert!((carried[1] - velocity[1]).abs() < 1e-9);
        // One frame later it is still moving down (momentum), not snapping back.
        let (next, _) = back.sample(116.0);
        assert!(next[1] >= frame[1]);
    }

    #[::core::prelude::v1::test]
    fn crossfade_and_window_fade_curves() {
        assert_eq!(card_switch_progress(0.0), 0.0);
        assert_eq!(card_switch_progress(CARD_SWITCH_MS), 1.0);
        assert!((card_switch_progress(80.0) - 0.5).abs() < 1e-6);
        assert!((ease_out_cubic(0.5) - 0.875).abs() < 1e-12);
    }
}
