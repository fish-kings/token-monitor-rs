//! Upload interval rules. Ports upstream `src/shared/syncUploadInterval.js`.

/// `SYNC_UPLOAD_INTERVAL_OPTIONS`: 0 (live), 10, 20, 30 minutes.
pub const SYNC_UPLOAD_INTERVAL_OPTIONS: [u64; 4] = [0, 10 * 60 * 1000, 20 * 60 * 1000, 30 * 60 * 1000];
/// `DEFAULT_STALE_AFTER_MS`.
pub const DEFAULT_STALE_AFTER_MS: u64 = 10 * 60 * 1000;
/// `DEFAULT_SYNC_UPLOAD_INTERVAL_MS`.
pub const DEFAULT_SYNC_UPLOAD_INTERVAL_MS: u64 = 0;

fn option(value: f64) -> Option<u64> {
    SYNC_UPLOAD_INTERVAL_OPTIONS.iter().copied().find(|o| *o as f64 == value)
}

/// `normalizeSyncUploadIntervalMs(value, fallback)` over `Number(value)`.
pub fn normalize_sync_upload_interval_ms(value: f64, fallback: f64) -> u64 {
    option(value).or_else(|| option(fallback)).unwrap_or(DEFAULT_SYNC_UPLOAD_INTERVAL_MS)
}

/// `normalizeSyncUploadIntervalMs` for a JSON value (`Number(value)`).
pub fn normalize_interval_value(value: Option<&serde_json::Value>) -> u64 {
    normalize_sync_upload_interval_ms(json_number(value), DEFAULT_SYNC_UPLOAD_INTERVAL_MS as f64)
}

/// `Number(value)` for a JSON value.
pub fn json_number(value: Option<&serde_json::Value>) -> f64 {
    use serde_json::Value;
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() { 0.0 } else { t.parse().unwrap_or(f64::NAN) }
        }
        Some(_) => f64::NAN,
    }
}

/// `staleAfterMsForSyncUpload`: a slower upload interval widens the
/// staleness window to two intervals.
pub fn stale_after_ms_for_sync_upload(interval: f64, stale_after_ms: f64) -> u64 {
    let base = if stale_after_ms.is_finite() && stale_after_ms > 0.0 { stale_after_ms } else { 0.0 };
    if base <= 0.0 {
        return 0;
    }
    let interval = normalize_sync_upload_interval_ms(interval, DEFAULT_SYNC_UPLOAD_INTERVAL_MS as f64);
    let base = base as u64;
    if interval > 0 { base.max(interval * 2) } else { base }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_to_known_options() {
        assert_eq!(normalize_sync_upload_interval_ms(600_000.0, 0.0), 600_000);
        assert_eq!(normalize_sync_upload_interval_ms(123.0, 1_200_000.0), 1_200_000);
        assert_eq!(normalize_sync_upload_interval_ms(f64::NAN, 5.0), 0);
        assert_eq!(normalize_interval_value(Some(&serde_json::json!("1800000"))), 1_800_000);
        assert_eq!(normalize_interval_value(None), 0);
    }

    #[test]
    fn stale_window_widens_with_interval() {
        assert_eq!(stale_after_ms_for_sync_upload(0.0, 600_000.0), 600_000);
        assert_eq!(stale_after_ms_for_sync_upload(1_200_000.0, 600_000.0), 2_400_000);
        assert_eq!(stale_after_ms_for_sync_upload(600_000.0, 3_600_000.0), 3_600_000);
        assert_eq!(stale_after_ms_for_sync_upload(1_200_000.0, 0.0), 0);
        assert_eq!(stale_after_ms_for_sync_upload(999.0, 600_000.0), 600_000);
    }
}
