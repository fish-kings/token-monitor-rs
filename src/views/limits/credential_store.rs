//! Account records in the rewrite's own credential store (keychain service
//! `Token Monitor RS`, else `rs-credentials.json`): saved account slots,
//! named profiles and MiMo cookies, at upstream's `storePath`s
//! (`providers.<id>.accountSlots`, `providers.<id>.ambientAccounts`,
//! `providers.<id>.defaultAccountIdentity`, `providers.<id>.profiles`,
//! `providers.mimo.accounts.<id>.cookieHeader`). Upstream keeps the same
//! records in its `credentials.json` (`shared/credentialStore.js`
//! `settingsCredentials`), never in `settings.json`.
//!
//! Everything here runs off the UI thread (opening the store may ask the
//! keychain). Secret values never leave this module except into the
//! runtime's per-dispatch settings copy ([`resolve_stored`]); the settings
//! panel reads [`public_slots`] / [`public_profiles`] projections.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use tm_limits::Registry;
use tm_limits::account_slots::{MAX_ACCOUNT_SLOTS, Values, account_values_fingerprint, normalize_account_slots};
use tm_limits::accounts::{AccountDeclaration, FieldKind};
use tm_limits::credentials::{CredentialPath, CredentialStore, SecretJson};

use super::{credential_fields, credential_path, credential_store};

/// Upstream's segment for a provider id (`zaiteam` → `zaiTeam`).
fn segment(provider: &str) -> &str {
    if provider == "zaiteam" { "zaiTeam" } else { provider }
}

/// `['providers', id, 'accountSlots']` (`accountSlotField`).
pub(crate) fn slots_path(provider: &str) -> Option<CredentialPath> {
    CredentialPath::new(&["providers", segment(provider), "accountSlots"])
}

fn ambient_path(provider: &str) -> Option<CredentialPath> {
    CredentialPath::new(&["providers", segment(provider), "ambientAccounts"])
}

fn default_identity_path(provider: &str) -> Option<CredentialPath> {
    CredentialPath::new(&["providers", segment(provider), "defaultAccountIdentity"])
}

/// Where a `profiles` field lives: its declared `storePath`
/// (`minimaxApiProfiles` → `providers.minimax.profiles`), else upstream's
/// `providers.<id>.profiles`.
pub(crate) fn profiles_path(provider: &str, decl: &AccountDeclaration) -> Option<(String, CredentialPath)> {
    let field = decl.fields.iter().find(|f| f.kind == FieldKind::Profiles)?;
    let path = match field.store_path {
        Some(path) => CredentialPath::new(path),
        None => CredentialPath::new(&["providers", segment(provider), "profiles"]),
    }?;
    Some((field.key.to_string(), path))
}

/// `['providers', 'mimo', 'accounts', id, 'cookieHeader']`.
pub(crate) fn mimo_cookie_path(account_id: &str) -> Option<CredentialPath> {
    CredentialPath::account_field("mimo", account_id, "cookieHeader")
}

/// The secret form keys of a declaration (`secret ?? input !== 'select'`).
fn secret_keys(decl: &AccountDeclaration) -> Vec<&'static str> {
    decl.form_fields.iter().filter(|f| f.secret).map(|f| f.key).collect()
}

/// `resolveConfigSnapshot`'s credential merge for one dispatch: fixed
/// credential fields, named profiles, saved account slots with their
/// discovered-account controls and default identity, and MiMo's cookies.
/// Only fills keys the settings copy does not already carry.
pub(crate) fn resolve_stored(registry: &Registry, scope_provider: &str, settings: &mut Map<String, Value>) {
    let Some(store) = credential_store() else { return };
    for provider in registry.iter() {
        let id = provider.id();
        if !scope_provider.is_empty() && scope_provider != id {
            continue;
        }
        let decl = provider.declaration();
        for key in credential_fields(provider) {
            let present = settings.get(key).and_then(Value::as_str).is_some_and(|v| !v.is_empty());
            if !present
                && let Some(path) = credential_path(id, key)
                && let Ok(Some(secret)) = store.read(&path)
            {
                settings.insert(key.into(), Value::String(secret.expose().to_string()));
            }
        }
        if let Some((key, path)) = profiles_path(id, decl)
            && let Ok(Some(profiles)) = store.read_json(&path)
        {
            settings.insert(key, profiles.into_inner());
        }
        if decl.account_slots {
            let stored = [
                (decl.account_slot_key(), slots_path(id)),
                (decl.ambient_accounts_key(), ambient_path(id)),
                (decl.default_identity_key(), default_identity_path(id)),
            ];
            for (key, path) in stored {
                if let Some(path) = path
                    && let Ok(Some(value)) = store.read_json(&path)
                {
                    settings.insert(key, value.into_inner());
                }
            }
        }
        if id == "mimo"
            && let Some(Value::Array(list)) = settings.get_mut("mimoManagedAccounts")
        {
            for account in list.iter_mut() {
                let Some(account_id) = account.get("id").and_then(Value::as_str).map(str::to_string) else { continue };
                if let Some(path) = mimo_cookie_path(&account_id)
                    && let Ok(Some(cookie)) = store.read(&path)
                {
                    account["cookieHeader"] = Value::String(cookie.expose().to_string());
                }
            }
        }
    }
}

/// The saved slot records of a provider (raw, with secret values).
pub(crate) fn read_slots(store: &CredentialStore, provider: &str) -> Vec<Value> {
    slots_path(provider)
        .and_then(|path| store.read_json(&path).ok().flatten())
        .and_then(|v| v.into_inner().as_array().cloned())
        .unwrap_or_default()
}

/// Persist the slot records (an empty list removes the entry).
pub(crate) fn write_slots(store: &CredentialStore, provider: &str, records: Vec<Value>) -> anyhow::Result<()> {
    let path = slots_path(provider).ok_or_else(|| anyhow::anyhow!("invalid provider"))?;
    if records.is_empty() {
        store.remove(&path)?;
    } else {
        store.write_json(&path, &SecretJson::new(Value::Array(records)))?;
    }
    Ok(())
}

/// One saved account as the settings panel sees it: no secret values, a
/// short fingerprint (`fingerprint.slice(7, 19)`) for the fallback name.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct PublicSlot {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub account_key: String,
    pub account_key_aliases: Vec<String>,
    pub account_name: String,
    /// The non-secret form values (selects, hosts, ids).
    pub form_values: BTreeMap<String, String>,
    pub fingerprint: String,
}

/// [`PublicSlot`]s of raw records, in saved order.
pub(crate) fn public_slots(decl: &AccountDeclaration, records: &[Value]) -> Vec<PublicSlot> {
    let secret = secret_keys(decl);
    normalize_account_slots(decl, Some(&Value::Array(records.to_vec())))
        .into_iter()
        .map(|slot| {
            let fingerprint = account_values_fingerprint(&slot.values);
            PublicSlot {
                id: slot.id,
                label: slot.local_label.unwrap_or(slot.label),
                enabled: slot.enabled,
                account_key: slot.account_key,
                account_key_aliases: slot.account_key_aliases,
                account_name: slot.account_name,
                form_values: slot.values.into_iter().filter(|(k, _)| !secret.contains(&k.as_str())).collect(),
                fingerprint: fingerprint.chars().skip(7).take(12).collect(),
            }
        })
        .collect()
}

/// The records with every secret value replaced, for the Limits view's
/// account order (`prefs.raw`), which only needs ids and identities.
pub(crate) fn redacted_records(decl: &AccountDeclaration, records: &[Value]) -> Value {
    let secret = secret_keys(decl);
    Value::Array(
        records
            .iter()
            .cloned()
            .map(|mut record| {
                if let Some(values) = record.get_mut("values").and_then(Value::as_object_mut) {
                    for key in &secret {
                        if values.contains_key(*key) {
                            values.insert((*key).to_string(), Value::String("•".into()));
                        }
                    }
                }
                record
            })
            .collect(),
    )
}

fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// `randomUUID()`.
pub(crate) fn random_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// Why an account was not saved (`accountSlotService.save`'s refusals).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SaveRefusal {
    /// A required field is empty (`credentialRequired`).
    Required,
    /// The same values are already saved (`duplicate`).
    Duplicate,
    /// Upstream caps a provider at 21 slots (`slotLimit`).
    SlotLimit,
    /// The slot being replaced is gone (`accountNotFound`).
    NotFound,
}

/// `accountSlotService.add` / `replace` on the raw records: validates the
/// draft (required fields, duplicates, the 21-slot cap) and returns the next
/// record list. Probing the draft first is left to the next refresh.
pub(crate) fn save_slot(
    decl: &AccountDeclaration,
    mut records: Vec<Value>,
    values: &Values,
    replacing: Option<&str>,
    label: &str,
) -> Result<Vec<Value>, SaveRefusal> {
    let values: Values = decl
        .form_fields
        .iter()
        .filter_map(|f| values.get(f.key).map(|v| (f.key.to_string(), v.trim().to_string())))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    let missing = decl.form_fields.iter().any(|f| f.required && !values.contains_key(f.key));
    let has_secret = decl.form_fields.iter().any(|f| f.secret && values.contains_key(f.key));
    if missing || !has_secret {
        return Err(SaveRefusal::Required);
    }
    let existing = normalize_account_slots(decl, Some(&Value::Array(records.clone())));
    let fingerprint = account_values_fingerprint(&values);
    if existing.iter().any(|s| Some(s.id.as_str()) != replacing && account_values_fingerprint(&s.values) == fingerprint)
    {
        return Err(SaveRefusal::Duplicate);
    }
    let now = now_iso();
    let values_json: Map<String, Value> = values.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    match replacing {
        Some(id) => {
            let record = records
                .iter_mut()
                .find(|r| r.get("id").and_then(Value::as_str) == Some(id))
                .ok_or(SaveRefusal::NotFound)?;
            record["values"] = Value::Object(values_json);
            record["updatedAt"] = json!(now);
            // New values can no longer prove the old server identity.
            record["serverIdentity"] = json!(false);
        }
        None => {
            if existing.len() >= MAX_ACCOUNT_SLOTS {
                return Err(SaveRefusal::SlotLimit);
            }
            records.push(json!({
                "id": random_id(),
                "label": tm_core::limits::model::normalize_account_label(label),
                "enabled": true,
                "values": values_json,
                "accountKey": "",
                "createdAt": now,
                "updatedAt": now,
            }));
        }
    }
    Ok(records)
}

/// Apply `edit` to the record with `id` (rename, pause) and stamp it.
pub(crate) fn edit_slot(records: &mut [Value], id: &str, edit: impl FnOnce(&mut Value)) -> bool {
    let Some(record) = records.iter_mut().find(|r| r.get("id").and_then(Value::as_str) == Some(id)) else {
        return false;
    };
    edit(record);
    record["updatedAt"] = json!(now_iso());
    true
}

/// `onAccountSlotResolved`: write a slot's resolved identity back to its
/// record while the record still holds the values that were probed.
pub(crate) fn slot_resolved_hook(registry: std::sync::Arc<Registry>) -> tm_limits::provider::SlotResolvedHook {
    std::sync::Arc::new(move |provider, slot_id, identity, values| {
        let Some(store) = credential_store() else { return };
        let Some(decl) = registry.get(provider).map(|p| p.declaration().clone()) else { return };
        let mut records = read_slots(store, provider);
        let slots = normalize_account_slots(&decl, Some(&Value::Array(records.clone())));
        let Some(slot) = slots.iter().find(|s| s.id == slot_id) else { return };
        if account_values_fingerprint(&slot.values) != account_values_fingerprint(values)
            || identity.account_key.is_empty()
        {
            return;
        }
        let same = slot.account_key == identity.account_key && slot.account_name == identity.account_name;
        if same {
            return;
        }
        let previous = slot.account_key.clone();
        edit_slot(&mut records, slot_id, |record| {
            record["accountKey"] = json!(identity.account_key);
            if !identity.account_name.is_empty() {
                record["accountName"] = json!(identity.account_name);
            }
            let mut aliases: Vec<String> = identity.account_key_aliases.clone();
            if !previous.is_empty() && previous != identity.account_key && !aliases.contains(&previous) {
                aliases.push(previous.clone());
            }
            aliases.truncate(8);
            record["accountKeyAliases"] = json!(aliases);
        });
        let _ = write_slots(store, provider, records);
    })
}

/// `migrateAccountSlots` for one provider: a credential saved in the fixed
/// lane (`providers.<id>.<field>`) becomes the provider's first saved
/// account, then the fixed lane is cleared. Returns whether anything moved.
pub(crate) fn migrate_fixed_lane(store: &CredentialStore, decl: &AccountDeclaration) -> anyhow::Result<bool> {
    if !decl.account_slots || decl.account_slot_owner || decl.form_fields.is_empty() {
        return Ok(false);
    }
    let mut values = Values::new();
    let mut paths = Vec::new();
    for field in &decl.form_fields {
        let Some(path) = credential_path(decl.id, field.key) else { continue };
        if let Ok(Some(secret)) = store.read(&path)
            && !secret.is_empty()
        {
            values.insert(field.key.to_string(), secret.expose().to_string());
            paths.push(path);
        }
    }
    if !decl.form_fields.iter().any(|f| f.secret && values.contains_key(f.key)) {
        return Ok(false);
    }
    let records = read_slots(store, decl.id);
    let next = match save_slot(decl, records, &values, None, "") {
        Ok(next) => next,
        Err(SaveRefusal::Duplicate) => read_slots(store, decl.id),
        Err(_) => return Ok(false),
    };
    write_slots(store, decl.id, next)?;
    for path in paths {
        store.remove(&path)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl() -> AccountDeclaration {
        tm_limits::Registry::builtin().get("openrouter").unwrap().declaration().clone()
    }

    #[::core::prelude::v1::test]
    fn save_validates_and_dedupes() {
        let decl = decl();
        let mut values = Values::new();
        assert_eq!(save_slot(&decl, Vec::new(), &values, None, ""), Err(SaveRefusal::Required));
        values.insert("openrouterApiKey".into(), " sk-or-1 ".into());
        let records = save_slot(&decl, Vec::new(), &values, None, "Work").unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["values"]["openrouterApiKey"], "sk-or-1");
        assert_eq!(save_slot(&decl, records.clone(), &values, None, ""), Err(SaveRefusal::Duplicate));
        let public = public_slots(&decl, &records);
        assert_eq!(public[0].label, "Work");
        assert!(public[0].form_values.is_empty());
        let redacted = redacted_records(&decl, &records);
        assert_eq!(redacted[0]["values"]["openrouterApiKey"], "•");
        let id = public[0].id.clone();
        let mut records = records;
        assert!(edit_slot(&mut records, &id, |r| r["enabled"] = json!(false)));
        assert!(!public_slots(&decl, &records)[0].enabled);
    }

    #[::core::prelude::v1::test]
    fn minimax_profiles_use_the_declared_store_path() {
        let registry = tm_limits::Registry::builtin();
        let decl = registry.get("minimax").unwrap().declaration();
        let (key, path) = profiles_path("minimax", decl).unwrap();
        assert_eq!((key.as_str(), path.dotted().as_str()), ("minimaxApiProfiles", "providers.minimax.profiles"));
        let decl = registry.get("opencode").unwrap().declaration();
        assert_eq!(profiles_path("opencode", decl).unwrap().1.dotted(), "providers.opencode.profiles");
    }
}
