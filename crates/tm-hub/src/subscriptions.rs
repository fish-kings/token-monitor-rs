//! The Hub's shared subscription list — the document half of upstream
//! `src/shared/subscriptionDisplay.js`. The model itself lives in
//! `tm_core::subscription` so the Hub, iCloud and the app share one
//! normalizer; the Hub passes `{ currencyApi: { normalizeCurrency } }`
//! (`server.js` `setSubscriptions`), i.e. [`Fx::Codes`].

use serde_json::Value;
use tm_core::subscription::{self as model, Fx};

pub use model::SUBSCRIPTION_DOCUMENT_VERSION;

/// `normalizeSubscription` with the Hub's currency API.
pub fn normalize_subscription(input: &Value) -> Option<Value> {
    model::normalize_subscription(input, Fx::Codes)
}

/// `findUnsupportedCurrency`: the first code the app carries no rate for.
pub fn find_unsupported_currency(subscriptions: &[Value]) -> Option<String> {
    model::find_unsupported_currency(subscriptions)
}

/// `emptySubscriptionDocument`
pub fn empty_subscription_document() -> Value {
    model::empty_subscription_document()
}

/// `subscriptionDocument`: `updatedAt` strictly increases on every write.
pub fn subscription_document(subscriptions: &[Value], previous_updated_at: &str) -> Value {
    model::subscription_document(subscriptions, previous_updated_at, Fx::Codes)
}

/// `isStaleSubscriptionWrite`
pub fn is_stale_subscription_write(stored: &Value, base_updated_at: Option<&Value>) -> bool {
    model::is_stale_subscription_write(stored, base_updated_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_record_becomes_one_period() {
        let s = normalize_subscription(&json!({"id": "sub_1", "provider": "Codex", "planName": "Plus", "amountMinor": 9000, "currency": "hkd", "startDate": "2026-05-31"})).unwrap();
        assert_eq!(s["provider"], "codex");
        assert_eq!(s["currency"], "HKD");
        assert_eq!(s["periods"][0]["id"], "per_1");
        assert_eq!(s["bindingMode"], "account");
        assert!(normalize_subscription(&json!({"provider": ""})).is_none());
    }

    #[test]
    fn overlapping_periods_hand_over() {
        let s = normalize_subscription(&json!({"provider": "claude", "periods": [
            {"id": "b", "startDate": "2026-03-01"}, {"id": "a", "startDate": "2026-01-15"}
        ]}))
        .unwrap();
        assert_eq!(s["periods"][0]["id"], "a");
        assert_eq!(s["periods"][0]["endDate"], "2026-03-01");
        assert_eq!(s["periods"][0]["autoRenew"], false);
    }

    #[test]
    fn document_tokens_increase_and_staleness() {
        let first = subscription_document(&[], "");
        let second = subscription_document(&[], first["updatedAt"].as_str().unwrap());
        assert!(second["updatedAt"].as_str().unwrap() > first["updatedAt"].as_str().unwrap());
        assert!(is_stale_subscription_write(&first, Some(&json!(""))));
    }
}
