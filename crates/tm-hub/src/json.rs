//! The few JavaScript value semantics the Hub's HTTP and document layers
//! need beyond `tm_sync`: integer-preserving number encoding, `Date`
//! `toISOString()` and truthiness on optional fields. Record,
//! History, limits, project pages and sync content live in `tm_sync`.

use chrono::{SecondsFormat, TimeZone, Utc};
use serde_json::Value;

pub use tm_sync::record::js_normalize_numbers as js_normalize;

/// JavaScript truthiness of an optional field.
pub fn truthy(value: Option<&Value>) -> bool {
    value.is_some_and(tm_sync::delta::truthy)
}

/// `Number.isSafeInteger`
pub fn safe_integer(value: Option<&Value>) -> Option<i64> {
    let n = value?.as_number()?;
    if let Some(i) = n.as_i64() {
        return (i.abs() <= 9_007_199_254_740_991).then_some(i);
    }
    let f = n.as_f64()?;
    (f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0).then_some(f as i64)
}

/// `new Date().toISOString()`
pub fn now_iso() -> String {
    iso_from_ms(now_ms())
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub fn iso_from_ms(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms).single().map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn numbers_serialize_like_json_stringify() {
        let mut value = json!({"a": [2.0, 2.5, -0.0]});
        js_normalize(&mut value);
        assert_eq!(value.to_string(), r#"{"a":[2,2.5,0]}"#);
    }

    #[test]
    fn timestamps_round_trip() {
        assert_eq!(iso_from_ms(1_779_062_400_000), "2026-05-18T00:00:00.000Z");
    }
}
