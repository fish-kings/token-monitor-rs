//! Saved account slots, discovered (ambient) accounts and the default
//! account (`limits/accountSlots.js`, `ambientAccounts.js`,
//! `ownerAccountSlots.js`).
//!
//! Slot records live in the provider settings under `<id>AccountSlots`;
//! discovered-account controls under `<id>AmbientAccounts`; the default
//! account's position under `<id>DefaultAccountIdentity`. Values are
//! form-shaped credentials and never leave the main process.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use tm_core::limits::model::{
    LimitProvider, normalize_account_email, normalize_account_label, normalize_account_name, normalize_limit_provider,
};
use tm_core::limits::util::{hash_key, normalize_iso};

use crate::Env;
use crate::accounts::{AccountDeclaration, FieldKind};

/// Form-shaped account values (credential fields by settings key).
pub type Values = BTreeMap<String, String>;

/// Upstream caps a provider at 21 saved slots.
pub const MAX_ACCOUNT_SLOTS: usize = 21;

/// A saved account (`AccountSlot`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AccountSlot {
    /// Main-only provider metadata and complete credential record
    /// (`accountSlotOwner` providers only).
    pub owner: Option<Value>,
    pub id: String,
    /// The user's local name for the account.
    pub label: String,
    pub local_label: Option<String>,
    pub enabled: bool,
    pub values: Values,
    pub account_key: String,
    /// Public provider name, separate from a user label or identity key.
    pub account_name: String,
    pub account_key_aliases: Vec<String>,
    /// Whether `account_key` was proven to be a server account identity.
    pub server_identity: bool,
    pub created_at: String,
    pub updated_at: String,
}

fn valid_slot_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn unique_trimmed(values: Option<&Value>, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(Value::Array(list)) = values {
        for v in list {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                && !out.iter().any(|o| o == s)
            {
                out.push(s.to_string());
            }
        }
    }
    out.truncate(max);
    out
}

/// `normalizeAccountSlots`.
pub fn normalize_account_slots(decl: &AccountDeclaration, input: Option<&Value>) -> Vec<AccountSlot> {
    let Some(Value::Array(records)) = input else { return Vec::new() };
    let keys = decl.form_keys();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for record in records {
        let Some(id) = record.get("id").and_then(Value::as_str) else { continue };
        if !valid_slot_id(id) || !seen.insert(id.to_string()) {
            continue;
        }
        let Some(values) = record.get("values").filter(|v| tm_core::limits::model::truthy(v)) else { continue };
        if out.len() >= MAX_ACCOUNT_SLOTS {
            continue;
        }
        let values: Values = keys
            .iter()
            .filter_map(|k| values.get(*k).and_then(Value::as_str).map(|v| (k.to_string(), v.to_string())))
            .collect();
        let str_of = |key: &str| record.get(key).and_then(Value::as_str).unwrap_or("");
        let iso_of = |key: &str| {
            record.get(key).filter(|v| v.is_string()).and_then(|v| normalize_iso(Some(v))).unwrap_or_default()
        };
        out.push(AccountSlot {
            owner: if decl.account_slot_owner { record.get("owner").filter(|o| o.is_object()).cloned() } else { None },
            id: id.to_string(),
            label: normalize_account_label(str_of("label")),
            local_label: record.get("localLabel").and_then(Value::as_str).map(normalize_account_label),
            enabled: record.get("enabled") != Some(&Value::Bool(false)),
            values,
            account_key: str_of("accountKey").trim().to_string(),
            account_name: normalize_account_name(str_of("accountName")),
            account_key_aliases: unique_trimmed(record.get("accountKeyAliases"), 8),
            server_identity: record.get("serverIdentity") == Some(&Value::Bool(true)),
            created_at: iso_of("createdAt"),
            updated_at: iso_of("updatedAt"),
        });
    }
    out
}

/// The slots saved for `decl` in `settings`.
pub fn saved_slots(decl: &AccountDeclaration, settings: &Map<String, Value>) -> Vec<AccountSlot> {
    normalize_account_slots(decl, settings.get(&decl.account_slot_key()))
}

/// Remembered controls and identity of one discovered account.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AmbientMeta {
    pub account_key: String,
    pub account_key_aliases: Vec<String>,
    pub account_name: String,
    pub account_email: String,
    pub label: String,
    pub source_name: String,
    pub enabled: bool,
    /// Persisted row position; `None` (or negative) is unpositioned.
    pub order: Option<f64>,
}

fn is_fingerprint(value: &str) -> bool {
    value.len() == 71
        && value.starts_with("sha256:")
        && value[7..].chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// `normalizeAmbientAccounts`: fingerprint → remembered metadata.
pub fn normalize_ambient_accounts(decl: &AccountDeclaration, input: Option<&Value>) -> BTreeMap<String, AmbientMeta> {
    let Some(Value::Object(map)) = input else { return BTreeMap::new() };
    map.iter()
        .filter(|(fp, v)| is_fingerprint(fp) && v.is_object())
        .map(|(fp, value)| {
            let mut probe = value.clone();
            if let Some(obj) = probe.as_object_mut() {
                obj.insert("provider".into(), json!(decl.id));
                obj.insert("accountLabel".into(), value.get("label").cloned().unwrap_or(Value::Null));
            }
            let identity = normalize_limit_provider(&probe);
            let source_name: String = value
                .get("sourceName")
                .and_then(Value::as_str)
                .map(|s| s.chars().take(120).collect())
                .unwrap_or_default();
            let meta = AmbientMeta {
                account_key: identity.as_ref().map(|i| i.account_key.clone()).unwrap_or_default(),
                account_key_aliases: identity.as_ref().map(|i| i.account_key_aliases.clone()).unwrap_or_default(),
                account_name: identity.as_ref().map(|i| i.account_name.clone()).unwrap_or_default(),
                account_email: identity.as_ref().map(|i| i.account_email.clone()).unwrap_or_default(),
                label: identity.as_ref().map(|i| i.account_label.clone()).unwrap_or_default(),
                source_name,
                enabled: value.get("enabled") != Some(&Value::Bool(false)),
                order: value.get("order").and_then(Value::as_f64).filter(|o| o.is_finite()),
            };
            (fp.clone(), meta)
        })
        .collect()
}

fn setting_text(settings: &Map<String, Value>, key: &str) -> String {
    match settings.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// `defaultAccountValues`: the default (environment/settings) account's
/// form-shaped values.
pub fn default_account_values(decl: &AccountDeclaration, settings: &Map<String, Value>, env: &Env) -> Values {
    let empty = Env::new();
    let env = if !decl.environment_when_saved && !saved_slots(decl, settings).is_empty() { &empty } else { env };
    decl.fields
        .iter()
        .filter(|f| f.config && matches!(f.kind, FieldKind::Credential | FieldKind::Setting))
        .map(|f| {
            let mut value = setting_text(settings, f.key);
            if value.is_empty()
                && let Some(resolve) = f.resolve
            {
                value = resolve(env);
            }
            if value.is_empty() {
                value = f
                    .env_fallback
                    .iter()
                    .filter_map(|k| env.get(*k))
                    .find(|v| !v.is_empty())
                    .cloned()
                    .unwrap_or_default();
            }
            if value.is_empty() {
                value = f.config_default.to_string();
            }
            (f.key.to_string(), value)
        })
        .collect()
}

/// `accountCredentialKey`: the authenticating key with a value, in the
/// provider's precedence.
pub fn account_credential_key(decl: &AccountDeclaration, values: &Values) -> Option<String> {
    let keys: Vec<&str> = if !decl.credential_choice.is_empty() {
        decl.credential_choice.clone()
    } else if !decl.account_credential_keys.is_empty() {
        decl.account_credential_keys.clone()
    } else {
        decl.status_credential.into_iter().collect()
    };
    keys.into_iter().find(|k| values.get(*k).is_some_and(|v| !v.is_empty())).map(str::to_string)
}

/// `hasAccountCredential`.
pub fn has_account_credential(decl: &AccountDeclaration, values: &Values) -> bool {
    account_credential_key(decl, values).is_some()
}

fn locale_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| b.cmp(a))
}

/// `accountValuesFingerprint`: `hashKey(JSON.stringify(sorted entries))`.
pub fn account_values_fingerprint(values: &Values) -> String {
    let mut entries: Vec<(&String, &String)> = values.iter().collect();
    entries.sort_by(|a, b| locale_cmp(a.0, b.0));
    let json = serde_json::to_string(&entries).unwrap_or_default();
    hash_key(&[&json])
}

/// Which list a row of [`order_account_rows`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowOrigin {
    Saved(usize),
    Ambient(usize),
    Environment,
}

/// `orderAccountRows`: saved array order fills the gaps between persisted
/// external row positions; unpositioned discoveries precede the environment.
pub fn order_account_rows(saved: usize, ambient: &[Option<f64>], environment: Option<Option<f64>>) -> Vec<RowOrigin> {
    let positioned_order = |o: Option<f64>| o.filter(|v| v.is_finite() && *v >= 0.0);
    let mut positioned: Vec<(RowOrigin, f64)> = ambient
        .iter()
        .enumerate()
        .filter_map(|(i, o)| positioned_order(*o).map(|v| (RowOrigin::Ambient(i), v)))
        .collect();
    if let Some(Some(v)) = environment.map(positioned_order) {
        positioned.push((RowOrigin::Environment, v));
    }
    positioned.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    let mut rows: Vec<RowOrigin> = ambient
        .iter()
        .enumerate()
        .filter(|(_, o)| positioned_order(**o).is_none())
        .map(|(i, _)| RowOrigin::Ambient(i))
        .collect();
    if environment.is_some() && !positioned.iter().any(|(r, _)| *r == RowOrigin::Environment) {
        rows.push(RowOrigin::Environment);
    }
    rows.extend((0..saved).map(RowOrigin::Saved));
    for (row, order) in positioned {
        let at = (order.floor() as usize).min(rows.len());
        rows.insert(at, row);
    }
    rows
}

/// One account a provider discovered locally (`DiscoveredAccount`).
/// `values` are in-memory credentials and are never persisted.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiscoveredAccount {
    pub values: Values,
    /// Fallback display name and sign-out location.
    pub source_name: String,
    pub account_key: String,
    pub account_key_aliases: Vec<String>,
    pub account_name: String,
    pub account_email: String,
    /// Provider-owned isolated dispatch dependencies.
    pub fetch_deps: Value,
    /// Preserve a combined pool fetch for an exact form-value match.
    pub combine_matching_credential: bool,
    pub combined_fetch_deps: Value,
}

/// A discovered account ready to dispatch (`ambientAccounts` output).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AmbientAccount {
    pub record: DiscoveredAccount,
    /// `discovered-<fingerprint>`.
    pub id: String,
    pub fingerprint: String,
    pub account_key: String,
    pub account_key_aliases: Vec<String>,
    pub account_name: String,
    pub account_email: String,
    pub label: String,
    pub enabled: bool,
    pub order: Option<f64>,
    /// Set when discovery failed and this is retained public metadata only.
    pub discovery_status: Option<String>,
}

/// `ambientAccounts`: discovered accounts merged with their remembered
/// identity and user controls. `discovered` is `Err` when discovery failed
/// (an unreadable app store does not prove sign-out). Returns the accounts
/// and whether discovery failed.
pub fn ambient_accounts(
    decl: &AccountDeclaration,
    settings: &Map<String, Value>,
    env: &Env,
    previous_limits: Option<&[LimitProvider]>,
    discovered: Result<Vec<DiscoveredAccount>, ()>,
) -> (Vec<AmbientAccount>, bool) {
    let metadata = normalize_ambient_accounts(decl, settings.get(&decl.ambient_accounts_key()));
    let discovered = match discovered {
        Ok(list) => list,
        Err(()) => {
            let held: Option<BTreeSet<&str>> = previous_limits.map(|rows| {
                rows.iter()
                    .filter(|r| r.provider == decl.id && !r.account_key.is_empty())
                    .map(|r| r.account_key.as_str())
                    .collect()
            });
            let known = metadata
                .iter()
                .filter(|(_, item)| {
                    held.as_ref().is_none_or(|held| {
                        held.contains(item.account_key.as_str())
                            || item.account_key_aliases.iter().any(|k| held.contains(k.as_str()))
                    })
                })
                .map(|(fp, item)| AmbientAccount {
                    record: DiscoveredAccount::default(),
                    id: format!("discovered-{fp}"),
                    fingerprint: fp.clone(),
                    account_key: item.account_key.clone(),
                    account_key_aliases: item.account_key_aliases.clone(),
                    account_name: item.account_name.clone(),
                    account_email: item.account_email.clone(),
                    label: item.label.clone(),
                    enabled: item.enabled,
                    order: item.order,
                    discovery_status: Some("unavailable".into()),
                })
                .collect();
            return (known, true);
        }
    };
    let saved: Vec<AccountSlot> = saved_slots(decl, settings).into_iter().filter(|s| s.enabled).collect();
    let accounts = discovered
        .into_iter()
        .map(|mut record| {
            if record.combine_matching_credential {
                let default_values = default_account_values(decl, settings, env);
                let fp = account_values_fingerprint(&record.values);
                if saved
                    .iter()
                    .map(|s| &s.values)
                    .chain(std::iter::once(&default_values))
                    .any(|v| account_values_fingerprint(v) == fp)
                {
                    record.fetch_deps = record.combined_fetch_deps.clone();
                }
            }
            let fingerprint = account_values_fingerprint(&record.values);
            let remembered = metadata.get(&fingerprint);
            let account_key = remembered
                .map(|r| r.account_key.clone())
                .filter(|k| !k.is_empty())
                .or_else(|| Some(record.account_key.clone()).filter(|k| !k.is_empty()))
                .unwrap_or_else(|| hash_key(&[decl.id, "discovered", &fingerprint]));
            let mut aliases: Vec<String> = Vec::new();
            let extra = (!record.account_key.is_empty() && record.account_key != account_key)
                .then(|| record.account_key.clone());
            for a in remembered
                .map(|r| r.account_key_aliases.clone())
                .unwrap_or_default()
                .into_iter()
                .chain(record.account_key_aliases.iter().cloned())
                .chain(extra)
            {
                if !aliases.contains(&a) {
                    aliases.push(a);
                }
            }
            let skip = aliases.len().saturating_sub(8);
            let aliases: Vec<String> = aliases.into_iter().skip(skip).collect();
            let controls = remembered.cloned().or_else(|| {
                metadata
                    .values()
                    .find(|m| m.account_key == account_key || m.account_key_aliases.contains(&account_key))
                    .cloned()
            });
            AmbientAccount {
                id: format!("discovered-{fingerprint}"),
                account_name: if record.account_name.is_empty() {
                    remembered.map(|r| r.account_name.clone()).unwrap_or_default()
                } else {
                    record.account_name.clone()
                },
                account_email: if record.account_email.is_empty() {
                    remembered.map(|r| r.account_email.clone()).unwrap_or_default()
                } else {
                    record.account_email.clone()
                },
                fingerprint,
                account_key,
                account_key_aliases: aliases,
                label: controls.as_ref().map(|c| c.label.clone()).unwrap_or_default(),
                enabled: controls.as_ref().is_none_or(|c| c.enabled),
                order: controls.as_ref().and_then(|c| c.order),
                discovery_status: None,
                record,
            }
        })
        .collect();
    (accounts, false)
}

/// `configuredMultiAccountProviders` for one provider: more than one
/// enabled account between saved slots, new discoveries and the default.
pub fn has_multiple_accounts(
    decl: &AccountDeclaration,
    settings: &Map<String, Value>,
    env: &Env,
    discovered: Result<Vec<DiscoveredAccount>, ()>,
) -> bool {
    if !decl.account_slots {
        return false;
    }
    let ambient_meta = settings.get(&decl.ambient_accounts_key());
    let enabled_slots: Vec<AccountSlot> = saved_slots(decl, settings).into_iter().filter(|s| s.enabled).collect();
    let values = default_account_values(decl, settings, env);
    let default_counts = has_account_credential(decl, &values);
    let discovered_count = match discovered {
        Err(()) => ambient_meta
            .and_then(Value::as_object)
            .map(|m| m.values().filter(|v| v.get("enabled") != Some(&Value::Bool(false))).count())
            .unwrap_or(0),
        Ok(records) => {
            struct Owner {
                fp: String,
                key: String,
                aliases: Vec<String>,
            }
            let mut owners: Vec<Owner> = enabled_slots
                .iter()
                .map(|s| Owner {
                    fp: account_values_fingerprint(&s.values),
                    key: s.account_key.clone(),
                    aliases: s.account_key_aliases.clone(),
                })
                .collect();
            if let Some(key) = account_credential_key(decl, &values) {
                owners.push(Owner {
                    fp: account_values_fingerprint(&values),
                    key: hash_key(&[decl.id, values.get(&key).map(String::as_str).unwrap_or("")]),
                    aliases: Vec::new(),
                });
            }
            let remembered_of = |fp: &str| ambient_meta.and_then(|m| m.get(fp));
            let mut count = 0;
            for record in records {
                let fp = account_values_fingerprint(&record.values);
                let remembered = remembered_of(&fp);
                if remembered.and_then(|r| r.get("enabled")) == Some(&Value::Bool(false)) {
                    continue;
                }
                let account_key = remembered
                    .and_then(|r| r.get("accountKey"))
                    .and_then(Value::as_str)
                    .filter(|k| !k.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| record.account_key.clone());
                let mut aliases: Vec<String> = remembered
                    .and_then(|r| r.get("accountKeyAliases"))
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                aliases.extend(record.account_key_aliases.iter().cloned());
                if !record.account_key.is_empty() && record.account_key != account_key {
                    aliases.push(record.account_key.clone());
                }
                let duplicate = owners.iter().any(|o| {
                    o.fp == fp
                        || (!o.key.is_empty()
                            && (o.key == account_key || aliases.contains(&o.key) || o.aliases.contains(&account_key)))
                });
                if duplicate {
                    continue;
                }
                owners.push(Owner { fp, key: account_key, aliases });
                count += 1;
            }
            count
        }
    };
    enabled_slots.len() + discovered_count + usize::from(default_counts) > 1
}

/// `ownerSlotAccounts`: main-only projection of `accountSlotOwner` slots
/// (owner metadata plus identity, controls and the credential record).
pub fn owner_slot_accounts(settings: &Map<String, Value>, provider: &str) -> Vec<Value> {
    let Some(Value::Array(slots)) = settings.get(&format!("{provider}AccountSlots")) else { return Vec::new() };
    slots
        .iter()
        .filter(|s| s.get("owner").is_some_and(|o| !o.is_null()))
        .map(|slot| {
            let owner = &slot["owner"];
            let mut out = owner.get("metadata").and_then(Value::as_object).cloned().unwrap_or_default();
            out.insert("id".into(), slot.get("id").cloned().unwrap_or(Value::Null));
            out.insert("enabled".into(), json!(slot.get("enabled") != Some(&Value::Bool(false))));
            out.insert("accountKey".into(), slot.get("accountKey").cloned().unwrap_or(Value::Null));
            out.insert("accountKeyAliases".into(), slot.get("accountKeyAliases").cloned().unwrap_or(json!([])));
            out.insert("credentials".into(), owner.get("credential").cloned().unwrap_or(Value::Null));
            Value::Object(out)
        })
        .collect()
}

/// `mergedOwnerAccounts`: owner slots, then legacy accounts not already
/// saved as a slot.
pub fn merged_owner_accounts(settings: &Map<String, Value>, provider: &str, legacy: &[Value]) -> Vec<Value> {
    let saved = owner_slot_accounts(settings, provider);
    let mut out = saved.clone();
    out.extend(legacy.iter().filter(|a| !saved.iter().any(|s| s.get("id") == a.get("id"))).cloned());
    out
}

/// Display normalizers re-exported for slot labels.
pub fn normalize_slot_email(value: &str) -> String {
    normalize_account_email(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{AccountField, AccountSource, FormField, SourceKind, SourceRelation};

    pub(crate) fn decl() -> AccountDeclaration {
        let mut d = AccountDeclaration::new(
            "openrouter",
            vec![AccountSource {
                id: "api",
                kind: SourceKind::ApiKey,
                relation: SourceRelation::Single,
                products: &["openrouter"],
            }],
        );
        d.fields = vec![AccountField::credential("openrouterApiKey").env_fallback(&["OPENROUTER_API_KEY"])];
        d.form_fields = vec![FormField { key: "openrouterApiKey", required: true, secret: true }];
        d.status_credential = Some("openrouterApiKey");
        d.account_slots = true;
        d
    }

    #[test]
    fn normalizes_slots() {
        let input = json!([
            { "id": "a", "label": "  Work  ", "values": { "openrouterApiKey": "k1", "other": "x" }, "accountKeyAliases": [" a ", "a", ""], "createdAt": "2026-01-01" },
            { "id": "a", "values": {} },
            { "id": "bad id", "values": {} },
            { "id": "b", "enabled": false },
            { "id": "c", "enabled": false, "values": {} }
        ]);
        let slots = normalize_account_slots(&decl(), Some(&input));
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].label, "Work");
        assert_eq!(slots[0].values.len(), 1);
        assert_eq!(slots[0].account_key_aliases, vec!["a".to_string()]);
        assert_eq!(slots[0].created_at, "2026-01-01T00:00:00.000Z");
        assert!(!slots[1].enabled);
    }

    #[test]
    fn default_values_and_fingerprint() {
        let env: Env = [("OPENROUTER_API_KEY".to_string(), "env-key".to_string())].into();
        let settings = Map::new();
        let values = default_account_values(&decl(), &settings, &env);
        assert_eq!(values.get("openrouterApiKey").map(String::as_str), Some("env-key"));
        assert!(has_account_credential(&decl(), &values));
        // JSON.stringify([["openrouterApiKey","env-key"]]) hashed with hashKey.
        assert_eq!(account_values_fingerprint(&values), hash_key(&["[[\"openrouterApiKey\",\"env-key\"]]"]));
    }

    #[test]
    fn row_order_honours_positions() {
        // ambient[0] unpositioned, ambient[1] at 0; environment unpositioned; 2 saved.
        let rows = order_account_rows(2, &[None, Some(0.0)], Some(None));
        assert_eq!(
            rows,
            vec![
                RowOrigin::Ambient(1),
                RowOrigin::Ambient(0),
                RowOrigin::Environment,
                RowOrigin::Saved(0),
                RowOrigin::Saved(1)
            ]
        );
        let rows = order_account_rows(1, &[], Some(Some(5.0)));
        assert_eq!(rows, vec![RowOrigin::Saved(0), RowOrigin::Environment]);
    }

    #[test]
    fn multi_account_counts_slots_and_default() {
        let env: Env = [("OPENROUTER_API_KEY".to_string(), "env-key".to_string())].into();
        let mut settings = Map::new();
        assert!(!has_multiple_accounts(&decl(), &settings, &env, Ok(vec![])));
        settings
            .insert("openrouterAccountSlots".into(), json!([{ "id": "s1", "values": { "openrouterApiKey": "k" } }]));
        assert!(has_multiple_accounts(&decl(), &settings, &env, Ok(vec![])));
    }

    #[test]
    fn ambient_accounts_merge_remembered_identity() {
        let d = decl();
        let record = DiscoveredAccount {
            values: [("openrouterApiKey".to_string(), "app".to_string())].into(),
            account_key: "derived".into(),
            ..Default::default()
        };
        let fp = account_values_fingerprint(&record.values);
        let mut settings = Map::new();
        settings.insert(
            "openrouterAmbientAccounts".into(),
            json!({ fp.clone(): { "accountKey": "server", "label": "Mine", "order": 2 } }),
        );
        let (accounts, failed) = ambient_accounts(&d, &settings, &Env::new(), None, Ok(vec![record]));
        assert!(!failed);
        assert_eq!(accounts[0].account_key, "server");
        assert_eq!(accounts[0].account_key_aliases, vec!["derived".to_string()]);
        assert_eq!((accounts[0].label.as_str(), accounts[0].order), ("Mine", Some(2.0)));
        let (retained, failed) = ambient_accounts(&d, &settings, &Env::new(), None, Err(()));
        assert!(failed);
        assert_eq!(retained[0].discovery_status.as_deref(), Some("unavailable"));
    }
}
