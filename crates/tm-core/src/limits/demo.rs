//! Demo limits (`TOKEN_MONITOR_DEMO=1`, or no provider configured): a
//! realistic snapshot modelled on upstream's Limits showcase screenshot
//! (`.github/assets/showcase/limits-view.png`) — upstream itself ships no
//! sample limits, so the numbers here mirror that screenshot plus a
//! few extra providers (Copilot, Gemini, an error row).

use serde_json::{Value, json};

use super::model::{LimitWindow, LimitsSummary, WindowKind, normalize_limits_summary};
use super::util::iso_from_ms;

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;

fn window(kind: &str, used_percent: f64, resets_in_ms: i64, now: i64, minutes: f64) -> Value {
    json!({
        "kind": kind,
        "usedPercent": used_percent,
        "resetsAt": iso_from_ms(now + resets_in_ms),
        "windowMinutes": minutes,
    })
}

fn session(used: f64, resets_in: i64, now: i64) -> Value {
    window("session", used, resets_in, now, 300.0)
}

fn weekly(used: f64, resets_in: i64, now: i64) -> Value {
    window("weekly", used, resets_in, now, 10_080.0)
}

fn monthly(used: f64, resets_in: i64, now: i64) -> Value {
    window("billing", used, resets_in, now, 43_200.0)
}

/// The demo limits snapshot, with resets relative to `now` (ms).
pub fn demo_limits_summary(now: i64) -> LimitsSummary {
    let updated = iso_from_ms(now - 20_000);
    let providers = json!([
        {
            "provider": "claude", "accountKey": "demo-claude", "accountEmail": "claude@example.com",
            "planLabel": "Max", "status": "ok", "source": "oauth", "updatedAt": updated,
            "windows": [session(64.0, 54 * MIN, now), weekly(41.0, 2 * DAY + 2 * HOUR, now)],
        },
        {
            "provider": "codex", "accountKey": "demo-codex-1", "accountEmail": "codex@example.com",
            "planLabel": "Pro", "status": "ok", "source": "oauth", "updatedAt": updated,
            "windows": [weekly(43.0, 6 * DAY + 10 * HOUR, now)],
        },
        {
            "provider": "codex", "accountKey": "demo-codex-2", "accountEmail": "team@example.com",
            "planLabel": "Plus", "status": "ok", "source": "oauth", "updatedAt": updated,
            "windows": [session(100.0, 44 * MIN, now), weekly(32.0, 5 * DAY + 7 * HOUR, now)],
        },
        {
            "provider": "antigravity", "accountKey": "demo-antigravity", "planLabel": "Pro",
            "status": "ok", "source": "local", "updatedAt": updated,
            "windows": [weekly(22.0, 5 * DAY + 8 * HOUR, now)],
        },
        {
            "provider": "opencode", "accountKey": "demo-opencode", "planLabel": "Go",
            "status": "ok", "source": "web", "updatedAt": updated,
            "windows": [
                session(4.0, 2 * HOUR + 11 * MIN, now),
                weekly(23.0, 4 * DAY + 18 * HOUR, now),
                monthly(79.0, 16 * DAY + 21 * HOUR, now),
            ],
        },
        // Off until switched on, like the real one.
        {
            "provider": "opencodefree", "status": "ok", "source": "web", "updatedAt": updated,
            "freeModels": [
                { "id": "sparrow-3-free", "name": "Sparrow 3", "type": "chat", "released": "2026-12-14",
                  "description": "Fast coding model for agentic edits", "context": 200_000, "output": 32_000 },
                { "id": "kestrel-1.1-free", "name": "Kestrel 1.1", "type": "chat", "released": "2026-12-08",
                  "description": "Reasoning model, free for a limited time", "context": 1_048_576, "output": 131_072 },
                { "id": "heron-flash-free", "name": "Heron Flash", "type": "chat", "released": "2026-11-16",
                  "description": "Lower-cost tier with image understanding", "context": 1_000_000, "output": 65_536 },
                { "id": "nightjar", "name": "Nightjar", "type": "chat", "released": "2026-11-06",
                  "description": "Stealth model, free for a limited time", "context": 262_144, "output": 131_072 },
                { "id": "wren-nano-free", "name": "Wren Nano", "type": "chat", "released": "2026-08-11",
                  "description": "Small open model for everyday tasks", "context": 131_072, "output": 16_384 },
                { "id": "plover-1-free", "name": "Plover 1", "type": "decision", "released": "2026-09-15",
                  "description": "Typed probabilistic decisions over text", "context": 64_000 },
            ],
        },
        {
            "provider": "copilot", "accountKey": "demo-copilot", "accountName": "octocat",
            "planLabel": "Pro", "status": "ok", "source": "oauth", "updatedAt": updated,
            "windows": [monthly(37.0, 12 * DAY + 6 * HOUR, now)],
        },
        {
            "provider": "gemini", "accountKey": "demo-gemini", "accountEmail": "gemini@example.com",
            "status": "unauthorized", "source": "oauth",
            "updatedAt": iso_from_ms(now - 3 * HOUR),
        },
    ]);
    normalize_limits_summary(&json!({
        "multiAccountProviders": ["codex"],
        "updatedAt": updated,
        "providers": providers,
    }))
}

/// One demo quota reading for the history card: the used percentage at
/// `at`, in the cycle that resets at `reset`, sampled every `interval` ms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DemoHistoryReading {
    pub at: i64,
    pub used_percent: f64,
    pub reset: i64,
    pub interval: i64,
}

/// A small deterministic generator (splitmix64) seeded from a string.
struct DemoRng(u64);

impl DemoRng {
    fn new(seed: &str) -> Self {
        DemoRng(seed.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)))
    }

    /// A uniform value in `[0, 1)`.
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.next()
    }
}

/// Plausible quota history for a demo window (`TOKEN_MONITOR_DEMO=1`):
/// readings every 15 minutes (session windows) or hour over the last 14 days
/// (or the whole cycle when longer), rising through each cycle with a
/// daytime work pattern and ending at the window's current reading. Past
/// cycles end somewhere between a light and a heavy week. `seed` (e.g. the
/// account and window kind) keeps each window's history distinct and stable.
pub fn demo_limit_history(seed: &str, window: &LimitWindow, now: i64) -> Vec<DemoHistoryReading> {
    use chrono::{Datelike, Local, TimeZone, Timelike};
    let Some(current) = window.used_percent.or(window.remaining_percent.map(|r| 100.0 - r)) else {
        return Vec::new();
    };
    let Some(reset) = window.resets_at_ms() else { return Vec::new() };
    let default_minutes = match window.kind {
        WindowKind::Session => 300.0,
        WindowKind::Daily => 1_440.0,
        WindowKind::Weekly => 10_080.0,
        WindowKind::Billing => 43_200.0,
    };
    let duration = (window.window_minutes.filter(|m| *m > 0.0).unwrap_or(default_minutes) * MIN as f64) as i64;
    let step = if duration <= 6 * HOUR { 15 * MIN } else { HOUR };
    let span = (14 * DAY).max(duration);
    let first = (now - span).div_euclid(step) * step + step;
    let mut rng = DemoRng::new(seed);
    // Per-day intensity: a lighter weekend, a few busy days.
    let day_factor = |rng: &mut DemoRng, at: i64| {
        let local = Local.timestamp_millis_opt(at).single();
        let weekend = local.is_some_and(|d| d.weekday().number_from_monday() >= 6);
        rng.range(0.35, 1.45) * if weekend { 0.45 } else { 1.0 }
    };
    let hour_weight = |at: i64| {
        let hour = Local.timestamp_millis_opt(at).single().map(|d| d.hour()).unwrap_or(12);
        match hour {
            9..=12 => 1.0,
            13 => 0.6,
            14..=18 => 1.15,
            19..=22 => 0.55,
            23 => 0.2,
            _ => 0.02,
        }
    };
    // Sample times grouped by cycle (keyed by the cycle's reset).
    let mut cycles: Vec<(i64, Vec<(i64, f64)>)> = Vec::new();
    let mut day = i64::MIN;
    let mut factor = 1.0;
    let mut at = first;
    while at <= now {
        let k = (reset - 1 - at).div_euclid(duration);
        let cycle_reset = reset - k * duration;
        let day_index = (at
            + Local.timestamp_millis_opt(at).single().map_or(0, |d| d.offset().local_minus_utc() as i64 * 1000))
        .div_euclid(DAY);
        if day_index != day {
            day = day_index;
            factor = day_factor(&mut rng, at);
        }
        let weight = hour_weight(at) * factor * rng.range(0.2, 1.8);
        match cycles.last_mut() {
            Some((r, samples)) if *r == cycle_reset => samples.push((at, weight)),
            _ => cycles.push((cycle_reset, vec![(at, weight)])),
        }
        at += step;
    }
    let count = cycles.len();
    let mut readings = Vec::new();
    for (index, (cycle_reset, samples)) in cycles.into_iter().enumerate() {
        let target = if index + 1 == count {
            current.clamp(0.0, 100.0)
        } else {
            // A cut-off first cycle only shows its tail.
            let full = rng.range(38.0, 96.0);
            let covered = samples.len() as f64 * step as f64 / duration as f64;
            (full * covered.min(1.0)).round()
        };
        // The cycle's reading starts at zero; the first sample sees usage
        // already made before the window started when the cycle is cut off.
        let total: f64 = samples.iter().map(|(_, w)| w).sum::<f64>().max(f64::EPSILON);
        let mut sum = 0.0;
        for (at, weight) in samples {
            sum += weight;
            readings.push(DemoHistoryReading {
                at,
                used_percent: (target * sum / total).round().min(100.0),
                reset: cycle_reset,
                interval: step,
            });
        }
    }
    readings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::LimitStatus;

    #[test]
    fn demo_summary_is_well_formed() {
        let now = 1_765_000_000_000;
        let summary = demo_limits_summary(now);
        assert_eq!(summary.providers.len(), 8);
        assert!(summary.providers.iter().any(|p| p.status == LimitStatus::Unauthorized));
        let claude = &summary.providers[0];
        assert_eq!(claude.provider, "claude");
        assert_eq!(claude.windows.len(), 2);
        assert_eq!(claude.windows[0].resets_at_ms(), Some(now + 54 * MIN));
    }

    #[test]
    fn demo_history_rises_through_cycles_and_ends_at_the_reading() {
        let now = 1_765_000_000_000;
        let summary = demo_limits_summary(now);
        for provider in &summary.providers {
            for window in &provider.windows {
                let readings = demo_limit_history(&provider.account_key, window, now);
                assert!(!readings.is_empty(), "{} {:?}", provider.provider, window.kind);
                let last = readings.last().unwrap();
                assert!(last.at <= now && now - last.at < HOUR);
                assert_eq!(last.used_percent, window.used_percent.unwrap().round());
                assert_eq!(last.reset, window.resets_at_ms().unwrap());
                for pair in readings.windows(2) {
                    assert!(pair[1].at > pair[0].at);
                    if pair[1].reset == pair[0].reset {
                        assert!(pair[1].used_percent >= pair[0].used_percent);
                    } else {
                        assert!(pair[1].reset > pair[0].reset && pair[1].reset > pair[1].at);
                    }
                }
                assert_eq!(readings, demo_limit_history(&provider.account_key, window, now));
            }
        }
    }
}
