//! Rolling and counting readings (upstream `src/electron/tokenNumberAnimation.js`
//! as the notch uses it: `notchNumber` in `renderer/notch/renderer.js` and
//! `rolling` / `playRolls` in `renderer/notch/panel.js`).
//!
//! `roll` (the default `tokenNumberAnimation`) keeps the unchanged prefix
//! sharp and rolls every later glyph: the outgoing glyph leaves where it
//! stood and the incoming one arrives from below (rising values) or above,
//! one left-to-right wave over 150ms, each glyph on the same sampled spring
//! envelope (650ms). `count` eases the value itself (quartic ease-out). A
//! trailing unit (`191.8M`, `43%`) stays sharp. GPUI elements have no blur
//! filter, so the envelope's blur channel is not drawn.

use std::collections::HashMap;
use std::time::Instant;

use gpui_kit::prelude::*;
use gpui_kit::*;

/// `glyphDuration`
const GLYPH_MS: f64 = 650.0;
/// `wave`: a live update crosses the changing span in this long.
const WAVE_MS: f64 = 150.0;
/// `duration` (`periodWave + glyphDuration`): when a roll settles.
pub const DURATION_MS: f64 = 250.0 + GLYPH_MS;
/// The notch summary's count (`1000ms`, `1 - (1 - t)^4`).
pub const SUMMARY_COUNT_MS: f64 = 1000.0;
/// Ink height of a digit as a share of the font size (`inkRatio` fallback).
const INK: f64 = 0.72;

/// `normalize(value)`: `count` or the default `roll`.
pub fn normalize(value: Option<&str>) -> &'static str {
    if value == Some("count") { "count" } else { "roll" }
}

/// `response(seconds, damping, period)`: a second-order step response.
pub fn response(seconds: f64, damping: f64, period: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI / period;
    if damping == 1.0 {
        return 1.0 - (1.0 + w * seconds) * (-w * seconds).exp();
    }
    let wd = w * (1.0 - damping * damping).sqrt();
    1.0 - (-damping * w * seconds).exp() * ((wd * seconds).cos() + damping * w / wd * (wd * seconds).sin())
}

/// One glyph's frame at `seconds` into its envelope: `(y in em, scale, opacity)`.
pub fn glyph_frame(seconds: f64, outgoing: bool, numeric: bool, direction: f64) -> (f64, f64, f64) {
    let t = seconds.clamp(0.0, GLYPH_MS / 1000.0);
    let end = t >= GLYPH_MS / 1000.0;
    let position = if end { 1.0 } else { response(t, 0.55, 0.353) };
    let body = if end { 1.0 } else { response(t, 1.0, 0.278) };
    let travel = direction * 0.59375 * INK;
    let scale = if !numeric {
        1.0
    } else if outgoing {
        1.0 - 0.6015625 * body
    } else {
        0.3984375 + 0.6015625 * body
    };
    if outgoing { (-travel * position, scale, 1.0 - body) } else { (travel * (1.0 - position), scale, body) }
}

/// `parts(text)`: each glyph's key: digits and symbols by index, the
/// trailing unit from the end.
pub fn parts(text: &str) -> Vec<(char, bool, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut unit = chars.len();
    while unit > 0 && !chars[unit - 1].is_ascii_digit() {
        unit -= 1;
    }
    if unit == 0 {
        unit = chars.len();
    }
    chars
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let numeric = c.is_ascii_digit();
            let key = if i >= unit {
                format!("unit:{}:{c}", chars.len() - i)
            } else if numeric {
                format!("digit:{i}")
            } else {
                format!("symbol:{i}:{c}")
            };
            (*c, numeric, key)
        })
        .collect()
}

#[derive(Debug, Clone)]
struct Entry {
    from_text: String,
    to_text: String,
    from_value: f64,
    to_value: f64,
    increasing: bool,
    started: Option<Instant>,
    mode: &'static str,
    milliseconds: f64,
}

/// Per-reading animation state, keyed by the reading's semantic key.
#[derive(Default)]
pub struct Rolls {
    entries: HashMap<String, Entry>,
    used: Vec<String>,
}

/// How a reading is drawn this frame.
pub enum Reading {
    Plain(String),
    /// Count: the interpolated value, formatted.
    Count(String),
    /// Roll: the glyphs and per-glyph frames.
    Roll {
        prefix: String,
        glyphs: Vec<RollGlyph>,
    },
}

pub struct RollGlyph {
    pub incoming: Option<(char, (f64, f64, f64))>,
    pub outgoing: Option<(char, (f64, f64, f64))>,
}

impl Rolls {
    /// Start a frame: readings not asked for again are dropped by
    /// [`Rolls::end_frame`].
    pub fn begin_frame(&mut self) {
        self.used.clear();
    }

    pub fn end_frame(&mut self) {
        let used = std::mem::take(&mut self.used);
        self.entries.retain(|k, _| used.contains(k));
    }

    /// Whether any reading is still moving (the view keeps painting frames).
    pub fn animating(&self) -> bool {
        self.entries.values().any(|e| e.started.is_some_and(|s| (s.elapsed().as_secs_f64() * 1000.0) < e.milliseconds))
    }

    /// The reading for `key`, which now shows `text` (numeric `value`).
    /// `animate` is false while hidden or with Reduce Motion.
    #[allow(clippy::too_many_arguments)]
    pub fn reading(
        &mut self,
        key: &str,
        text: &str,
        value: Option<f64>,
        mode: &'static str,
        count_ms: f64,
        animate: bool,
        format: &dyn Fn(f64) -> String,
    ) -> Reading {
        self.used.push(key.to_string());
        let Some(value) = value.filter(|v| v.is_finite()) else {
            self.entries.remove(key);
            return Reading::Plain(text.to_string());
        };
        let fresh = Entry {
            from_text: text.to_string(),
            to_text: text.to_string(),
            from_value: value,
            to_value: value,
            increasing: true,
            started: None,
            mode,
            milliseconds: if mode == "count" { count_ms } else { DURATION_MS },
        };
        let entry = self.entries.entry(key.to_string()).or_insert(fresh);
        if entry.to_text != text || entry.mode != mode {
            let changed = entry.to_value != value && entry.mode == mode;
            // `playRolls`: only readings with digits on both sides roll.
            let digits = |s: &str| s.chars().any(|c| c.is_ascii_digit());
            let shown_value = current_value(entry);
            entry.from_text = entry.to_text.clone();
            entry.from_value = shown_value;
            entry.increasing = value >= shown_value || value.is_nan();
            entry.to_text = text.to_string();
            entry.to_value = value;
            entry.mode = mode;
            entry.milliseconds = if mode == "count" { count_ms } else { DURATION_MS };
            entry.started = (animate && changed && digits(&entry.from_text) && digits(text)).then(Instant::now);
        }
        if !animate {
            entry.started = None;
        }
        let Some(started) = entry.started else { return Reading::Plain(text.to_string()) };
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        if elapsed >= entry.milliseconds {
            entry.started = None;
            return Reading::Plain(text.to_string());
        }
        if entry.mode == "count" {
            let p = (elapsed / entry.milliseconds).clamp(0.0, 1.0);
            let v = entry.from_value + (entry.to_value - entry.from_value) * (1.0 - (1.0 - p).powi(4));
            return Reading::Count(format(v));
        }
        Reading::Roll {
            prefix: String::new(),
            glyphs: roll_glyphs(&entry.from_text, &entry.to_text, entry.increasing, elapsed),
        }
    }
}

fn current_value(entry: &Entry) -> f64 {
    match entry.started {
        Some(s) if entry.mode == "count" => {
            let p = (s.elapsed().as_secs_f64() * 1000.0 / entry.milliseconds).clamp(0.0, 1.0);
            entry.from_value + (entry.to_value - entry.from_value) * (1.0 - (1.0 - p).powi(4))
        }
        _ => entry.to_value,
    }
}

/// The glyph frames of a roll `elapsed` ms in.
pub fn roll_glyphs(from: &str, to: &str, increasing: bool, elapsed: f64) -> Vec<RollGlyph> {
    let before = parts(from);
    let after = parts(to);
    let direction = if increasing { 1.0 } else { -1.0 };
    let mut unchanged = 0;
    while unchanged < before.len().min(after.len()) && before[unchanged].0 == after[unchanged].0 {
        unchanged += 1;
    }
    let changing: Vec<usize> =
        (0..after.len()).filter(|i| *i >= unchanged && !after[*i].2.starts_with("unit:")).collect();
    let span = changing.len().saturating_sub(1).max(1) as f64;
    let delay_at = |i: usize| {
        let order = changing.iter().position(|c| *c == i).unwrap_or(0) as f64;
        if changing.len() > 1 { WAVE_MS * order / span } else { 0.0 }
    };
    after
        .iter()
        .enumerate()
        .map(|(i, (c, numeric, key))| {
            let unit = key.starts_with("unit:");
            let old = before.iter().find(|b| b.2 == *key);
            let keeps = i < unchanged || (unit && old.is_some_and(|o| o.0 == *c));
            if keeps {
                return RollGlyph { incoming: Some((*c, (0.0, 1.0, 1.0))), outgoing: None };
            }
            let t = ((elapsed - delay_at(i)) / 1000.0).max(0.0);
            RollGlyph {
                incoming: Some((*c, glyph_frame(t, false, *numeric, direction))),
                outgoing: old.map(|o| (o.0, glyph_frame(t, true, o.1, direction))),
            }
        })
        .collect()
}

/// Draw a reading at `size` (CSS px) in the inherited font.
pub fn render(reading: Reading, size: f32) -> AnyElement {
    match reading {
        Reading::Plain(t) | Reading::Count(t) => div().whitespace_nowrap().child(t).into_any_element(),
        Reading::Roll { prefix, glyphs } => div()
            .flex()
            .whitespace_nowrap()
            .child(prefix)
            .children(glyphs.into_iter().map(|g| {
                let place = div().relative().flex_none();
                let glyph = |(c, (y, scale, opacity)): (char, (f64, f64, f64)), absolute: bool| {
                    let s = scale as f32;
                    let el = div()
                        .top(px(y as f32 * size))
                        .opacity(opacity as f32)
                        .text_size(px(size * s))
                        .line_height(px(size * 1.15))
                        .child(c.to_string());
                    if absolute { el.absolute().left_0() } else { el.relative() }
                };
                let incoming = g.incoming.map(|i| glyph(i, false));
                // The place keeps the incoming glyph's full width.
                let sizer = g.incoming.map(|(c, _)| {
                    div().text_size(px(size)).line_height(px(size * 1.15)).opacity(0.).child(c.to_string())
                });
                place
                    .children(sizer)
                    .children(incoming.map(|e| e.absolute().left_0()))
                    .children(g.outgoing.map(|o| glyph(o, true)))
            }))
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn parts_key_units_from_the_end() {
        let p = parts("191.8M");
        assert_eq!(p[0].2, "digit:0");
        assert_eq!(p[3].2, "symbol:3:.");
        assert_eq!(p[5].2, "unit:1:M");
        assert_eq!(parts("abc")[0].2, "symbol:0:a");
    }

    #[::core::prelude::v1::test]
    fn envelope_ends_settled() {
        let (y, s, o) = glyph_frame(0.65, false, true, 1.0);
        assert!((y.abs(), s, o) == (0.0, 1.0, 1.0));
        let (y0, s0, o0) = glyph_frame(0.0, false, true, 1.0);
        assert!(y0 > 0.0 && s0 < 0.5 && o0 == 0.0, "arrives from below, small and clear");
        let (_, _, out) = glyph_frame(0.65, true, true, 1.0);
        assert_eq!(out, 0.0);
    }

    #[::core::prelude::v1::test]
    fn only_the_changed_suffix_rolls() {
        let g = roll_glyphs("1,234", "1,240", true, 0.0);
        assert!(g[0].outgoing.is_none() && g[2].outgoing.is_none());
        assert!(g[3].outgoing.is_some() && g[4].outgoing.is_some());
        let unit = roll_glyphs("42%", "43%", true, 0.0);
        assert!(unit[2].outgoing.is_none(), "the unit stays sharp");
    }

    #[::core::prelude::v1::test]
    fn readings_start_on_change_and_settle() {
        let mut r = Rolls::default();
        let fmt = |v: f64| format!("{v:.0}");
        assert!(matches!(r.reading("a", "10", Some(10.0), "roll", 1000.0, true, &fmt), Reading::Plain(_)));
        assert!(matches!(r.reading("a", "12", Some(12.0), "roll", 1000.0, true, &fmt), Reading::Roll { .. }));
        assert!(r.animating());
        assert!(
            matches!(r.reading("a", "13", Some(13.0), "count", 1000.0, true, &fmt), Reading::Plain(_)),
            "a mode change re-baselines"
        );
        assert!(matches!(r.reading("a", "15", Some(15.0), "count", 1000.0, true, &fmt), Reading::Count(_)));
        assert!(matches!(r.reading("a", "16", Some(16.0), "count", 1000.0, false, &fmt), Reading::Plain(_)));
        r.begin_frame();
        r.end_frame();
        assert!(!r.animating());
        assert_eq!(normalize(Some("x")), "roll");
    }
}
