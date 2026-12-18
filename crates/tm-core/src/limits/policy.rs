//! Pure per-provider observation policies (`limits/providerPolicies.js`
//! and each provider's `corePolicy.js`): how a provider's windows are
//! ordered and how its rows aggregate across devices.
//!
//! These are data-model rules (they run in normalization and on the Hub),
//! not collector behaviour, so they live in tm-core. A provider without a
//! policy uses the defaults. **To add one**, add a match arm for the
//! provider id to the function(s) it overrides — nothing else.

use super::model::{LimitProvider, LimitWindow};

/// `windowRank`: sort key for a provider's windows. Default: the
/// `session, daily, weekly, billing` order.
pub fn window_rank(provider: &str, window: &LimitWindow) -> usize {
    match provider {
        // codex/corePolicy.js: additional pools after the canonical windows.
        "codex" => usize::from(window.additional) * 4 + window.kind.order(),
        _ => window.kind.order(),
    }
}

/// `snapshotRank`: between equal statuses, a snapshot with windows beats
/// one without (Codex); default 0 (only freshness decides).
pub fn snapshot_rank(provider: &str, window_count: usize) -> u8 {
    match provider {
        "codex" => u8::from(window_count > 0),
        _ => 0,
    }
}

/// `preserveAccount`: keyed rows never collapse across accounts.
pub fn preserve_account(provider: &str) -> bool {
    let _ = provider;
    false
}

/// `isPlaceholder`: a keyed row that still stands for "nothing configured".
pub fn is_placeholder(row: &LimitProvider) -> bool {
    let _ = row;
    false
}

/// `freshnessKey`: the lane a row refreshes in (default: the provider).
pub fn freshness_key(row: &LimitProvider) -> String {
    row.provider.clone()
}

#[cfg(test)]
mod tests {
    use super::super::model::{LimitWindow, WindowKind};
    use super::*;

    #[test]
    fn codex_additional_windows_sort_after_canonical() {
        let mut extra = LimitWindow::new(WindowKind::Session);
        extra.additional = true;
        let weekly = LimitWindow::new(WindowKind::Weekly);
        assert!(window_rank("codex", &extra) > window_rank("codex", &weekly));
        assert!(window_rank("claude", &extra) < window_rank("claude", &weekly));
        assert_eq!(snapshot_rank("codex", 2), 1);
        assert_eq!(snapshot_rank("claude", 2), 0);
    }
}
