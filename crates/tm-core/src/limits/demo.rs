//! Demo limits (`TOKEN_MONITOR_DEMO=1`, or no provider configured): a
//! realistic snapshot modelled on upstream's Limits showcase screenshot
//! (`.github/assets/showcase/limits-view.png`) — upstream itself ships no
//! sample limits, so the numbers here mirror that screenshot plus a
//! few extra providers (Copilot, Gemini, an error row).

use serde_json::{Value, json};

use super::model::{LimitsSummary, normalize_limits_summary};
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
        {
            "provider": "cursor", "accountKey": "demo-cursor", "planLabel": "Pro+",
            "status": "ok", "source": "local", "updatedAt": updated,
            "windows": [monthly(83.0, 11 * DAY + 4 * HOUR, now)],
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
}
