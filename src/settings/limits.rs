//! AI Tool Limits account/display settings (M11 WP-Limits accounts): the
//! keys the Limits section's Display card, per-provider settings lists,
//! usage-item checklists, the Antigravity source picker and the hand-built
//! account panels write. Upstream defaults: `settings/defaults.mts:216–246`.
//!
//! They live in [`Settings::limits_provider_settings`] (the provider-owned
//! map the limits runtime also reads) by upstream key, so a provider that
//! watches one (`antigravityQuotaSource`, `opencodeLocalLimitsEnabled`, …)
//! sees the change on the next reconfigure. Secrets never live here: saved
//! accounts, profiles and cookies go to the rewrite's credential store
//! (`views/limits/credential_store.rs`).

use serde_json::{Map, Value};

use super::Settings;

/// Display / behaviour keys this package owns, with upstream's defaults
/// (`defaults.mts`). Booleans and the source picker only; the object keys
/// follow in [`OBJECT_KEYS`].
pub const BOOL_KEYS: [(&str, bool); 8] = [
    ("showLimitSource", false),
    ("maskLimitAccountEmails", false),
    ("claudePrepaidBalanceEnabled", true),
    ("codexResetForecastEnabled", false),
    ("workbuddyQuotaTotalEnabled", false),
    ("opencodeLocalLimitsEnabled", false),
    ("opencodeAmbientEnabled", true),
    ("showCodexAdditionalLimits", true),
];

/// Object/array keys: hidden usage items (`{ provider: [itemId] }`), the
/// account names and order (`limitAccountPresentation`), Cursor's account
/// filters and MiMo's account metadata (cookies are stored separately).
pub const OBJECT_KEYS: [&str; 5] = [
    "limitProviderHiddenItems",
    "limitAccountPresentation",
    "cursorDisabledAccountIds",
    "cursorManualAccountIds",
    "mimoManagedAccounts",
];

/// `antigravityQuotaSource`: `cli` (default) | `auto` | `oauth`.
pub const ANTIGRAVITY_QUOTA_SOURCE: &str = "antigravityQuotaSource";

/// `{ accountEmail }`: the local Antigravity sign-in last accepted, kept for
/// the subscription editor (`persistAntigravityLocalAccount`).
pub const ANTIGRAVITY_LOCAL_ACCOUNT: &str = "antigravityLocalAccount";

/// Keys never written to `rs-settings.json` from the provider map: account
/// records and their identities live in the credential store
/// (`providers.<id>.accountSlots` / `ambientAccounts` /
/// `defaultAccountIdentity`, `providers.<id>.profiles`).
fn store_only(key: &str) -> bool {
    key.ends_with("AccountSlots")
        || key.ends_with("AmbientAccounts")
        || key.ends_with("DefaultAccountIdentity")
        || key.ends_with("Profiles")
        || (key.ends_with("ManagedAccounts") && key != "mimoManagedAccounts")
}

/// MiMo's account metadata without any cookie (cookies are stored under
/// `providers.mimo.accounts.<id>.cookieHeader`).
pub fn public_mimo_accounts(value: &Value) -> Value {
    let list = value.as_array().cloned().unwrap_or_default();
    Value::Array(
        list.into_iter()
            .filter_map(|mut item| {
                item.as_object_mut()?.remove("cookieHeader");
                Some(item)
            })
            .collect(),
    )
}

/// `normalizeAntigravityQuotaSource`: one of the three, else `cli`.
pub fn normalize_antigravity_quota_source(value: Option<&Value>) -> &'static str {
    match value.and_then(Value::as_str).map(|v| v.trim().to_lowercase()).as_deref() {
        Some("auto") => "auto",
        Some("oauth") => "oauth",
        _ => "cli",
    }
}

/// Load hook (`Settings::from_json`): copies this package's keys from the
/// merged settings object into the provider map, normalized.
pub fn load_into(settings: &mut Settings, saved: &Value) {
    let map = &mut settings.limits_provider_settings;
    for (key, default) in BOOL_KEYS {
        let on = match saved.get(key) {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) => match s.trim().to_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => true,
                "0" | "false" | "no" | "off" => false,
                _ => default,
            },
            _ => default,
        };
        map.insert(key.into(), Value::Bool(on));
    }
    for key in OBJECT_KEYS {
        if let Some(value) = saved.get(key).filter(|v| v.is_object() || v.is_array()) {
            map.insert(key.into(), value.clone());
        }
    }
    map.insert(
        ANTIGRAVITY_QUOTA_SOURCE.into(),
        Value::String(normalize_antigravity_quota_source(saved.get(ANTIGRAVITY_QUOTA_SOURCE)).into()),
    );
}

/// Write hook (`Settings::write_json`): every non-secret provider setting by
/// its upstream key (credentials never enter the map; account records go to
/// the credential store instead).
pub fn write_json(settings: &Settings, out: &mut Map<String, Value>) {
    for (key, value) in &settings.limits_provider_settings {
        if store_only(key) {
            continue;
        }
        let value = if key == "mimoManagedAccounts" { public_mimo_accounts(value) } else { value.clone() };
        out.insert(key.clone(), value);
    }
}

/// A boolean from the provider map with its upstream default.
pub fn flag(map: &Map<String, Value>, key: &str) -> bool {
    let default = BOOL_KEYS.iter().find(|(k, _)| *k == key).map(|(_, d)| *d).unwrap_or(false);
    map.get(key).and_then(Value::as_bool).unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn defaults_and_round_trip() {
        let mut settings = Settings::default();
        load_into(&mut settings, &json!({ "showLimitSource": "on", "antigravityQuotaSource": "OAuth" }));
        let map = &settings.limits_provider_settings;
        assert!(flag(map, "showLimitSource"));
        assert!(flag(map, "claudePrepaidBalanceEnabled"));
        assert!(!flag(map, "maskLimitAccountEmails"));
        assert_eq!(map["antigravityQuotaSource"], "oauth");
        settings.limits_provider_settings.insert("openrouterAccountSlots".into(), json!([{ "id": "a" }]));
        let mut out = Map::new();
        write_json(&settings, &mut out);
        assert_eq!(out["showLimitSource"], true);
        assert!(!out.contains_key("openrouterAccountSlots"));
    }
}
