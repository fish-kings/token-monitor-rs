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
    /// `slot.source`: `""` for a saved account, `"discovered"` for one read
    /// from a local login, `"remote"` for another device's account.
    pub source: &'static str,
    /// The device a remote row comes from (`sourceDeviceId`).
    pub source_device_id: String,
    /// Where a discovered account was found (`sourceName`).
    pub source_name: String,
}

/// [`PublicSlot`]s of raw records, in saved order.
pub(crate) fn public_slots(decl: &AccountDeclaration, records: &[Value]) -> Vec<PublicSlot> {
    let secret = secret_keys(decl);
    normalize_account_slots(decl, Some(&Value::Array(records.to_vec())))
        .into_iter()
        .map(|slot| {
            // An owner slot (Claude Web) keeps its facts in `owner.metadata`
            // and has no form values to fingerprint (`fingerprint: id`).
            let meta = |k: &str| {
                slot.owner
                    .as_ref()
                    .and_then(|o| o.pointer(&format!("/metadata/{k}")))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string()
            };
            let fingerprint = if slot.owner.is_some() {
                tm_core::limits::util::hash_key(&[decl.id, "owner-slot", &slot.id])
            } else {
                account_values_fingerprint(&slot.values)
            };
            let mut form_values: BTreeMap<String, String> =
                slot.values.into_iter().filter(|(k, _)| !secret.contains(&k.as_str())).collect();
            let mut account_name = slot.account_name;
            if slot.owner.is_some() {
                if decl.id == "claude" {
                    form_values.insert("claudeWebOrganizationId".into(), meta("organizationId"));
                }
                if account_name.is_empty() {
                    account_name = ["accountEmail", "accountName", "accountLabel"]
                        .into_iter()
                        .map(meta)
                        .find(|v| !v.is_empty())
                        .unwrap_or_default();
                }
            }
            PublicSlot {
                id: slot.id,
                label: slot.local_label.unwrap_or(slot.label),
                enabled: slot.enabled,
                account_key: slot.account_key,
                account_key_aliases: slot.account_key_aliases,
                account_name,
                form_values,
                fingerprint: fingerprint.chars().skip(7).take(12).collect(),
                ..Default::default()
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
                if let Some(owner) = record.get_mut("owner").and_then(Value::as_object_mut)
                    && owner.get("credential").is_some_and(|c| !c.is_null())
                {
                    owner.insert("credential".into(), Value::String("•".into()));
                }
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
    /// A field's write-time normalizer refused what was pasted
    /// (`invalidFormat`, `credentialCommands.js:50–60`).
    InvalidFormat,
    /// The same values are already saved (`duplicate`).
    Duplicate,
    /// Upstream caps a provider at 21 slots (`slotLimit`).
    SlotLimit,
    /// The slot being replaced is gone (`accountNotFound`).
    NotFound,
    /// The provider rejected the draft (`credentialVerdict` = invalid),
    /// with the probe's status.
    Rejected(&'static str),
    /// A replacement proved a different server account (`differentAccount`).
    DifferentAccount,
}

/// What the save-time credential check proved (`saveCredential`'s probe).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct DraftProbe {
    pub status: String,
    pub account_key: String,
    pub account_name: String,
    pub account_key_aliases: Vec<String>,
    /// `serverAccountKey(provider.accountKey, candidate, aliases)`.
    pub proves_server: bool,
}

impl DraftProbe {
    pub(crate) fn verdict(&self) -> tm_limits::credentials::CredentialVerdict {
        tm_limits::credentials::credential_verdict(&self.status)
    }
}

/// `draftFor` / the slot service's draft: the form's values, trimmed; a
/// replacement keeps the account's own value for anything left blank.
pub(crate) fn draft_values(
    decl: &AccountDeclaration,
    records: &[Value],
    values: &Values,
    replacing: Option<&str>,
) -> Result<Values, SaveRefusal> {
    let old = replacing.and_then(|id| {
        normalize_account_slots(decl, Some(&Value::Array(records.to_vec()))).into_iter().find(|s| s.id == id)
    });
    if replacing.is_some() && old.is_none() {
        return Err(SaveRefusal::NotFound);
    }
    let mut draft = Values::new();
    for f in &decl.form_fields {
        let raw = values.get(f.key).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        // `normalizeAccountField`: a refusal, or a pasted secret with nothing
        // usable left, is `invalidFormat`.
        let typed = match raw {
            Some(raw) => {
                let normalized = tm_limits::accounts::normalize_account_field(f.key, &raw)
                    .map_err(|_| SaveRefusal::InvalidFormat)?;
                if f.secret && normalized.trim().is_empty() {
                    return Err(SaveRefusal::InvalidFormat);
                }
                Some(normalized).filter(|v| !v.is_empty())
            }
            None => None,
        };
        let kept = old.as_ref().and_then(|o| o.values.get(f.key).cloned());
        if let Some(v) = typed.or(kept) {
            draft.insert(f.key.to_string(), v);
        }
    }
    let missing = decl.form_fields.iter().any(|f| f.required && !draft.contains_key(f.key));
    let has_secret = decl.form_fields.iter().any(|f| f.secret && draft.contains_key(f.key));
    if missing || !has_secret { Err(SaveRefusal::Required) } else { Ok(draft) }
}

/// Upstream's 15 s save-time probe budget (`AbortSignal.timeout(15_000)`).
const DRAFT_PROBE_MS: u64 = 15_000;

/// `credentialCommands.saveCredential`'s check: the provider fetches with
/// the draft only (`deps.probe`, an empty env, every other credential of the
/// form blanked, no saved accounts), and the best row decides.
pub(crate) fn probe_draft(
    provider: &std::sync::Arc<dyn tm_limits::LimitsProvider>,
    base: &Map<String, Value>,
    draft: &Values,
) -> DraftProbe {
    let decl = provider.declaration();
    let mut settings = base.clone();
    for key in [decl.account_slot_key(), decl.ambient_accounts_key(), decl.default_identity_key()] {
        settings.remove(&key);
    }
    for field in &decl.form_fields {
        if field.secret && !draft.contains_key(field.key) {
            settings.insert(field.key.into(), Value::String(String::new()));
        }
    }
    for (key, value) in draft {
        settings.insert(key.clone(), Value::String(value.clone()));
    }
    let options = tm_limits::ProbeOptions { settings, ..Default::default() };
    let mut ctx = tm_limits::ProbeContext::with_http_client(
        std::sync::Arc::new(tm_limits::Env::new()),
        tm_limits::probe::CancelToken::new(),
        Some(std::time::Instant::now() + std::time::Duration::from_millis(DRAFT_PROBE_MS)),
        tm_limits::probe::ProbeObserver::new(),
    );
    ctx.credential_probe = true;
    ctx.reason = "credential-save".into();
    match provider.fetch(&options, &ctx) {
        Ok(rows) => {
            let rows: Vec<&Value> = rows.iter().filter(|r| r.get("removed") != Some(&Value::Bool(true))).collect();
            let status_of = |r: &&Value| r.get("status").and_then(Value::as_str).unwrap_or("").to_string();
            let row = rows
                .iter()
                .find(|r| status_of(r) == "ok")
                .or_else(|| rows.iter().find(|r| !matches!(status_of(r).as_str(), "unauthorized" | "notConfigured")))
                .or(rows.first())
                .copied();
            let Some(row) = row else { return DraftProbe { status: "unavailable".into(), ..Default::default() } };
            let text = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
            let account_key = text("accountKey");
            let aliases: Vec<String> = row
                .get("accountKeyAliases")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let proves_server = !account_key.is_empty()
                && decl.server_account_key
                && provider.proves_server_account(&account_key, draft, &aliases);
            DraftProbe {
                status: Some(text("status")).filter(|s| !s.is_empty()).unwrap_or_else(|| "unavailable".into()),
                account_key,
                account_name: text("accountName"),
                account_key_aliases: aliases,
                proves_server,
            }
        }
        Err(error) => DraftProbe {
            status: if error.status.is_empty() { "unavailable".into() } else { error.status },
            ..Default::default()
        },
    }
}

/// A save-time check outside the generic draft (`credentialProbeDeps()`):
/// the provider fetched with `settings` (and an account `scope`), an empty
/// env, the 15 s budget.
#[allow(clippy::result_large_err)] // tm-limits' `ProbeError`, as `ConfigResolver`.
pub(crate) fn probe_rows(
    provider: &std::sync::Arc<dyn tm_limits::LimitsProvider>,
    settings: Map<String, Value>,
    scope: Option<tm_core::limits::scope::RefreshScope>,
) -> Result<Vec<Value>, tm_limits::ProbeError> {
    let options = tm_limits::ProbeOptions { settings, refresh_scope: scope, ..Default::default() };
    let mut ctx = probe_context();
    ctx.credential_probe = true;
    ctx.reason = "credential-save".into();
    provider.fetch(&options, &ctx)
}

/// The probe context save-time checks use (no env, 15 s deadline).
pub(crate) fn probe_context() -> tm_limits::ProbeContext {
    tm_limits::ProbeContext::with_http_client(
        std::sync::Arc::new(tm_limits::Env::new()),
        tm_limits::probe::CancelToken::new(),
        Some(std::time::Instant::now() + std::time::Duration::from_millis(DRAFT_PROBE_MS)),
        tm_limits::probe::ProbeObserver::new(),
    )
}

/// The bounded status a refusal reports (`ok`/`unauthorized`/`notConfigured`/…).
pub(crate) fn rejected_status(status: &str) -> &'static str {
    match status {
        "unauthorized" => "unauthorized",
        "notConfigured" => "notConfigured",
        _ => "unavailable",
    }
}

/// `accountSlotService` `commitCredential` on the raw records: refuses
/// duplicates, the 21-slot cap and a replacement that proved a different
/// server account (unless `as_new`), and records the probe's identity.
pub(crate) fn save_slot(
    decl: &AccountDeclaration,
    mut records: Vec<Value>,
    values: &Values,
    replacing: Option<&str>,
    label: &str,
    probe: Option<&DraftProbe>,
) -> Result<Vec<Value>, SaveRefusal> {
    let values = draft_values(decl, &records, values, replacing)?;
    let existing = normalize_account_slots(decl, Some(&Value::Array(records.clone())));
    let fingerprint = account_values_fingerprint(&values);
    if existing.iter().any(|s| Some(s.id.as_str()) != replacing && account_values_fingerprint(&s.values) == fingerprint)
    {
        return Err(SaveRefusal::Duplicate);
    }
    let old = replacing.and_then(|id| existing.iter().find(|s| s.id == id));
    let key = probe
        .map(|p| p.account_key.clone())
        .filter(|k| !k.is_empty())
        .or_else(|| old.map(|o| o.account_key.clone()))
        .unwrap_or_default();
    let proven_now = probe.is_some_and(|p| p.proves_server);
    let old_proven = old.is_some_and(|o| !o.account_key.is_empty() && o.server_identity);
    if let Some(old) = old
        && old_proven
        && proven_now
        && key != old.account_key
        && !old.account_key_aliases.contains(&key)
    {
        return Err(SaveRefusal::DifferentAccount);
    }
    let now = now_iso();
    let values_json: Map<String, Value> = values.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    let account_name = probe
        .map(|p| p.account_name.clone())
        .filter(|n| !n.is_empty())
        .or_else(|| old.filter(|o| o.account_key == key).map(|o| o.account_name.clone()))
        .unwrap_or_default();
    let mut aliases: Vec<String> = old.map(|o| o.account_key_aliases.clone()).unwrap_or_default();
    if let Some(old) = old
        && !old.account_key.is_empty()
        && old.account_key != key
    {
        aliases.push(old.account_key.clone());
    }
    aliases.extend(probe.map(|p| p.account_key_aliases.clone()).unwrap_or_default());
    let mut unique: Vec<String> = Vec::new();
    for alias in aliases {
        if alias != key && !unique.contains(&alias) {
            unique.push(alias);
        }
    }
    let skip = unique.len().saturating_sub(8);
    let unique: Vec<String> = unique.into_iter().skip(skip).collect();
    let mut record = json!({
        "values": values_json,
        "accountKey": key,
        "accountKeyAliases": unique,
        "serverIdentity": proven_now || old_proven,
        "updatedAt": now,
    });
    if !account_name.is_empty() {
        record["accountName"] = json!(account_name);
    }
    match replacing {
        Some(id) => {
            let target = records
                .iter_mut()
                .find(|r| r.get("id").and_then(Value::as_str) == Some(id))
                .ok_or(SaveRefusal::NotFound)?;
            if let (Some(target), Some(fields)) = (target.as_object_mut(), record.as_object()) {
                for (k, v) in fields {
                    target.insert(k.clone(), v.clone());
                }
            }
        }
        None => {
            if existing.len() >= MAX_ACCOUNT_SLOTS {
                return Err(SaveRefusal::SlotLimit);
            }
            record["id"] = json!(random_id());
            record["label"] = json!(tm_core::limits::model::normalize_account_label(label));
            record["enabled"] = json!(true);
            record["createdAt"] = json!(now);
            records.push(record);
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

/// What a Claude Web check proved about a session (the Web row's identity).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ClaudeIdentity {
    pub account_key: String,
    pub account_email: String,
    pub account_name: String,
    pub account_label: String,
}

/// The owner record of a saved Claude Web account: its stored cookie.
pub(crate) fn claude_slot_cookie(records: &[Value], id: &str) -> Option<String> {
    records
        .iter()
        .find(|r| r.get("id").and_then(Value::as_str) == Some(id))
        .and_then(|r| r.pointer("/owner/credential"))
        .and_then(|c| match c {
            Value::String(s) => Some(s.clone()),
            Value::Object(_) => c.get("cookie").and_then(Value::as_str).map(str::to_string),
            _ => None,
        })
        .filter(|c| !c.is_empty())
}

/// `upsertClaudeManagedAccount` (`shared/providers/claude/webAccounts.js:24–41`)
/// committed as an owner slot (`ownerSlotPersistence.commit`,
/// `electron/limits/ownerSlotPersistence.js:40–57`): the account being
/// replaced, else the saved one with this cookie and organization, else the
/// one with this identity, else a new slot; any other slot with the same
/// identity is dropped. Slot shape: `values: {}`, `owner: { metadata,
/// credential }` (the cookie).
pub(crate) fn upsert_claude_slot(
    mut records: Vec<Value>,
    cookie: &str,
    organization_id: &str,
    identity: &ClaudeIdentity,
    replacing: Option<&str>,
    label: &str,
) -> Result<(Vec<Value>, String), SaveRefusal> {
    let id_of = |r: &Value| r.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let meta =
        |r: &Value, k: &str| r.pointer(&format!("/owner/metadata/{k}")).and_then(Value::as_str).map(str::to_string);
    if let Some(id) = replacing
        && !records.iter().any(|r| id_of(r) == id)
    {
        return Err(SaveRefusal::NotFound);
    }
    let same_cookie = records
        .iter()
        .find(|r| {
            meta(r, "organizationId").unwrap_or_default() == organization_id
                && claude_slot_cookie(std::slice::from_ref(r), &id_of(r)).as_deref() == Some(cookie)
        })
        .map(id_of);
    let target = replacing.map(str::to_string).or(same_cookie);
    let previous = target
        .as_ref()
        .and_then(|id| records.iter().find(|r| &id_of(r) == id))
        .or_else(|| {
            (!identity.account_key.is_empty())
                .then(|| records.iter().find(|r| meta(r, "accountKey").as_deref() == Some(&identity.account_key)))
                .flatten()
        })
        .cloned();
    if previous.is_none() && records.len() >= MAX_ACCOUNT_SLOTS {
        return Err(SaveRefusal::SlotLimit);
    }
    let now = now_iso();
    let id = previous.as_ref().map(id_of).unwrap_or_else(random_id);
    let mut metadata = json!({
        "id": id,
        "organizationId": organization_id,
        "accountKey": identity.account_key,
        "accountEmail": identity.account_email,
        "accountName": identity.account_name,
        "accountLabel": identity.account_label,
        "enabled": true,
        "addedAt": previous.as_ref().and_then(|p| meta(p, "addedAt")).unwrap_or_else(|| now.clone()),
        "updatedAt": now,
    });
    // The same organization keeps what the earlier check learned when this
    // one could not identify the session.
    if let Some(previous) = &previous
        && meta(previous, "organizationId").unwrap_or_default() == organization_id
        && (identity.account_key.is_empty()
            || meta(previous, "accountKey").as_deref() == Some(identity.account_key.as_str()))
    {
        for key in ["accountKey", "accountEmail", "accountName", "accountLabel"] {
            if metadata[key].as_str().is_none_or(str::is_empty) {
                metadata[key] = json!(meta(previous, key).unwrap_or_default());
            }
        }
    }
    let account_key = metadata["accountKey"].as_str().unwrap_or("").to_string();
    let mut record = previous.clone().unwrap_or_else(|| {
        json!({
            "id": id,
            "label": tm_core::limits::model::normalize_account_label(label),
            "createdAt": now,
            "accountKeyAliases": [],
        })
    });
    record["id"] = json!(id);
    record["enabled"] = json!(true);
    record["values"] = json!({});
    record["accountKey"] = json!(account_key);
    record["serverIdentity"] = json!(!account_key.is_empty());
    record["updatedAt"] = json!(now);
    record["owner"] = json!({ "metadata": metadata, "credential": cookie });
    match records.iter_mut().find(|r| id_of(r) == id) {
        Some(slot) => *slot = record,
        None => records.push(record),
    }
    if !account_key.is_empty() {
        records.retain(|r| id_of(r) == id || meta(r, "accountKey").as_deref() != Some(account_key.as_str()));
    }
    Ok((records, id))
}

/// `migrateOwnerSlots` for Claude (`electron/limits/accountSlotMigration.js:242–308`):
/// a Web cookie saved before multiple accounts becomes the owner slot
/// `legacy-web-cookie` (with the organization chosen for it), and the
/// fixed-lane copy is removed once the slot is written.
pub(crate) fn migrate_claude_legacy(store: &CredentialStore, organization_id: &str) -> anyhow::Result<bool> {
    let Some(path) = super::credential_path("claude", "claudeWebCookie") else { return Ok(false) };
    let Some(cookie) = store.read(&path)?.map(|s| s.expose().to_string()).filter(|c| !c.trim().is_empty()) else {
        return Ok(false);
    };
    let mut records = read_slots(store, "claude");
    if !records.iter().any(|r| r.get("id").and_then(Value::as_str) == Some("legacy-web-cookie")) {
        if records.len() >= MAX_ACCOUNT_SLOTS {
            return Ok(false);
        }
        let now = now_iso();
        records.push(json!({
            "id": "legacy-web-cookie",
            "label": "",
            "enabled": true,
            "values": {},
            "accountKey": "",
            "accountKeyAliases": [],
            "serverIdentity": false,
            "createdAt": now,
            "updatedAt": now,
            "owner": {
                "metadata": { "id": "legacy-web-cookie", "organizationId": organization_id, "enabled": true },
                "credential": cookie,
            },
        }));
        write_slots(store, "claude", records)?;
    }
    store.remove(&path)?;
    Ok(true)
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
    let next = match save_slot(decl, records, &values, None, "", None) {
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

/// A discovered (ambient) account as the settings panel sees it.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct PublicAmbient {
    /// `discovered-<fingerprint>`.
    pub id: String,
    pub fingerprint: String,
    pub account_key: String,
    pub account_key_aliases: Vec<String>,
    pub account_name: String,
    pub account_email: String,
    pub source_name: String,
    pub label: String,
    pub enabled: bool,
    pub order: Option<f64>,
}

/// The remembered discovered-account controls (raw map).
pub(crate) fn read_ambient(store: &CredentialStore, provider: &str) -> Map<String, Value> {
    ambient_path(provider)
        .and_then(|path| store.read_json(&path).ok().flatten())
        .and_then(|v| v.into_inner().as_object().cloned())
        .unwrap_or_default()
}

pub(crate) fn write_ambient(store: &CredentialStore, provider: &str, map: Map<String, Value>) -> anyhow::Result<()> {
    let path = ambient_path(provider).ok_or_else(|| anyhow::anyhow!("invalid provider"))?;
    if map.is_empty() {
        store.remove(&path)?;
    } else {
        store.write_json(&path, &SecretJson::new(Value::Object(map)))?;
    }
    Ok(())
}

/// `ambientAccounts(entry, settings, deps)`: what the provider discovers in
/// local logins (read only), merged with the remembered controls. Values
/// stay in this function; only public identity leaves it.
pub(crate) fn discover_ambient(
    provider: &std::sync::Arc<dyn tm_limits::LimitsProvider>,
    ambient: &Map<String, Value>,
    slots: &[Value],
) -> Vec<PublicAmbient> {
    let decl = provider.declaration();
    if !decl.discovered_accounts {
        return Vec::new();
    }
    let env = std::sync::Arc::new(tm_limits::process_env());
    let ctx = tm_limits::ProbeContext::with_http_client(
        env.clone(),
        tm_limits::probe::CancelToken::new(),
        Some(std::time::Instant::now() + std::time::Duration::from_millis(DRAFT_PROBE_MS)),
        tm_limits::probe::ProbeObserver::new(),
    );
    let mut settings = Map::new();
    settings.insert(decl.ambient_accounts_key(), Value::Object(ambient.clone()));
    settings.insert(decl.account_slot_key(), Value::Array(slots.to_vec()));
    let discovered = provider.discovered_accounts(&env, &ctx).map_err(|_| ());
    let (accounts, _) = tm_limits::account_slots::ambient_accounts(decl, &settings, &env, None, discovered);
    accounts
        .into_iter()
        .map(|a| PublicAmbient {
            id: a.id,
            fingerprint: a.fingerprint,
            account_key: a.account_key,
            account_key_aliases: a.account_key_aliases,
            account_name: a.account_name,
            account_email: a.account_email,
            source_name: a.record.source_name,
            label: a.label,
            enabled: a.enabled,
            order: a.order,
        })
        .collect()
}

/// `mutate(provider, 'discovered-…', 'rename' | 'enabled')`: one control
/// record per account (records left by an earlier token are dropped).
pub(crate) fn edit_ambient(
    map: &mut Map<String, Value>,
    account: &PublicAmbient,
    label: Option<&str>,
    enabled: Option<bool>,
) {
    let mut record = json!({
        "accountKey": account.account_key,
        "accountKeyAliases": account.account_key_aliases,
        "accountName": account.account_name,
        "accountEmail": account.account_email,
        "sourceName": account.source_name,
        "label": label.unwrap_or(&account.label),
        "enabled": enabled.unwrap_or(account.enabled),
    });
    if let Some(order) = account.order {
        record["order"] = json!(order);
    }
    let same = |item: &Value| {
        let key = item.get("accountKey").and_then(Value::as_str).unwrap_or("");
        !key.is_empty() && (key == account.account_key || account.account_key_aliases.iter().any(|a| a == key))
    };
    map.retain(|fp, item| fp == &account.fingerprint || !same(item));
    map.insert(account.fingerprint.clone(), record);
}

impl crate::app::TokenMonitor {
    /// Startup: project every provider's saved accounts and discovered-
    /// account controls (secrets redacted) into the Limits view's
    /// preferences, so the account order holds before Settings is opened.
    pub(crate) fn load_limit_account_records(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let task = cx.background_executor().spawn(async move {
            let store = credential_store()?;
            let registry = Registry::builtin();
            let mut out: Vec<(String, Value)> = Vec::new();
            for provider in registry.iter() {
                let decl = provider.declaration();
                if !decl.account_slots {
                    continue;
                }
                let records = read_slots(store, decl.id);
                if !records.is_empty() {
                    out.push((decl.account_slot_key(), redacted_records(decl, &records)));
                }
                let ambient = read_ambient(store, decl.id);
                if !ambient.is_empty() {
                    out.push((decl.ambient_accounts_key(), Value::Object(ambient)));
                }
            }
            Some(out)
        });
        cx.spawn(async move |this, cx| {
            let Some(records) = task.await else { return };
            let _ = this.update(cx, |this, cx| {
                for (key, value) in records {
                    this.limits.prefs = this.limits.prefs.with(&key, Some(value));
                }
                cx.notify();
            });
        })
        .detach();
    }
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
        assert_eq!(save_slot(&decl, Vec::new(), &values, None, "", None), Err(SaveRefusal::Required));
        values.insert("openrouterApiKey".into(), " sk-or-1 ".into());
        let records = save_slot(&decl, Vec::new(), &values, None, "Work", None).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["values"]["openrouterApiKey"], "sk-or-1");
        assert_eq!(save_slot(&decl, records.clone(), &values, None, "", None), Err(SaveRefusal::Duplicate));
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
    fn claude_web_accounts_are_owner_slots() {
        let decl = tm_limits::Registry::builtin().get("claude").unwrap().declaration().clone();
        let alice = ClaudeIdentity {
            account_key: "k-alice".into(),
            account_email: "alice@example.com".into(),
            ..Default::default()
        };
        let (records, a) = upsert_claude_slot(Vec::new(), "sessionKey=a", "org-1", &alice, None, "").unwrap();
        let bob = ClaudeIdentity { account_key: "k-bob".into(), ..Default::default() };
        let (records, b) = upsert_claude_slot(records, "sessionKey=b", "org-2", &bob, None, "").unwrap();
        assert_eq!(records.len(), 2);
        assert_ne!(a, b);
        assert_eq!(claude_slot_cookie(&records, &b).as_deref(), Some("sessionKey=b"));
        assert_eq!(records[1]["values"], json!({}));
        // The same session and organization updates its slot; so does the
        // same identity under a new cookie.
        let (records, again) = upsert_claude_slot(records, "sessionKey=a", "org-1", &alice, None, "").unwrap();
        assert_eq!((records.len(), again.as_str()), (2, a.as_str()));
        let (records, renewed) = upsert_claude_slot(records, "sessionKey=a2", "org-1", &alice, None, "").unwrap();
        assert_eq!((records.len(), renewed.as_str()), (2, a.as_str()));
        assert_eq!(claude_slot_cookie(&records, &a).as_deref(), Some("sessionKey=a2"));
        assert_eq!(upsert_claude_slot(records.clone(), "x", "", &bob, Some("gone"), ""), Err(SaveRefusal::NotFound));
        let public = public_slots(&decl, &records);
        assert_eq!(public.len(), 2);
        assert_eq!(public[0].account_name, "alice@example.com");
        assert_eq!(public[0].form_values["claudeWebOrganizationId"], "org-1");
        assert_ne!(public[0].fingerprint, public[1].fingerprint);
        let redacted = redacted_records(&decl, &records);
        assert_eq!(redacted[0]["owner"]["credential"], "•");
        // The runtime reads them as merged owner accounts.
        let mut settings = Map::new();
        settings.insert("claudeAccountSlots".into(), Value::Array(records));
        let accounts = tm_limits::account_slots::merged_owner_accounts(&settings, "claude", &[]);
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[1]["credentials"], "sessionKey=b");
        assert_eq!(accounts[1]["organizationId"], "org-2");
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

    #[::core::prelude::v1::test]
    fn probe_identity_is_recorded_and_guards_replacements() {
        let decl = decl();
        let mut values = Values::new();
        values.insert("openrouterApiKey".into(), "sk-or-1".into());
        let probe = DraftProbe {
            status: "ok".into(),
            account_key: "server-a".into(),
            account_name: "Alice".into(),
            proves_server: true,
            ..Default::default()
        };
        assert_eq!(probe.verdict(), tm_limits::credentials::CredentialVerdict::Valid);
        let records = save_slot(&decl, Vec::new(), &values, None, "", Some(&probe)).unwrap();
        assert_eq!(records[0]["accountKey"], "server-a");
        assert_eq!(records[0]["accountName"], "Alice");
        assert_eq!(records[0]["serverIdentity"], true);
        let id = records[0]["id"].as_str().unwrap().to_string();
        let mut other = Values::new();
        other.insert("openrouterApiKey".into(), "sk-or-2".into());
        let different = DraftProbe { account_key: "server-b".into(), ..probe.clone() };
        assert_eq!(
            save_slot(&decl, records.clone(), &other, Some(&id), "", Some(&different)),
            Err(SaveRefusal::DifferentAccount)
        );
        // A blank replacement field keeps the account's own value.
        let draft = draft_values(&decl, &records, &Values::new(), Some(&id)).unwrap();
        assert_eq!(draft["openrouterApiKey"], "sk-or-1");
        assert_eq!(rejected_status("unauthorized"), "unauthorized");
    }

    #[::core::prelude::v1::test]
    fn ambient_controls_keep_one_record_per_account() {
        let fp = format!("sha256:{}", "a".repeat(64));
        let account = PublicAmbient {
            id: format!("discovered-{fp}"),
            fingerprint: fp.clone(),
            account_key: "k1".into(),
            enabled: true,
            ..Default::default()
        };
        let mut map = Map::new();
        map.insert(format!("sha256:{}", "b".repeat(64)), json!({ "accountKey": "k1", "label": "old" }));
        edit_ambient(&mut map, &account, Some("Work"), Some(false));
        assert_eq!(map.len(), 1);
        assert_eq!(map[&fp]["label"], "Work");
        assert_eq!(map[&fp]["enabled"], false);
    }
}
