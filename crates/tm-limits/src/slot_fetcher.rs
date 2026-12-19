//! The generic multi-account fetcher (`limits/accountSlotFetcher.js`):
//! dispatches a provider's fetch once per account — discovered app
//! accounts, the default (environment/settings) account and every enabled
//! saved slot — each with nothing of any other account in reach, then
//! settles identities, aliases and retirements for the whole pass.
//!
//! Upstream's OpenRouter/Copilot legacy-import lanes, `fetchAccountSlotSnapshot`
//! and `accountSlotsForScope` hooks are provider-specific and are added with
//! those providers.

use std::collections::{BTreeSet, HashMap};

use serde_json::{Map, Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms};

use crate::Env;
use crate::account_slots::{
    AmbientAccount, Values, account_values_fingerprint, ambient_accounts, default_account_values,
    has_account_credential, saved_slots,
};
use crate::accounts::AccountDeclaration;
use crate::error::ProbeError;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions, SlotDispatch, SlotIdentity};

/// What a slot's fetch keeps of the environment: where shared data lives.
pub const SLOT_ENV_KEYS: [&str; 3] = ["TOKEN_MONITOR_SHARED_DIR", "APPDATA", "XDG_CONFIG_HOME"];

/// `slotEnv`.
pub fn slot_env(env: &Env) -> Env {
    SLOT_ENV_KEYS
        .iter()
        .filter_map(|k| env.get(*k).filter(|v| !v.is_empty()).map(|v| (k.to_string(), v.clone())))
        .collect()
}

fn s<'a>(row: &'a Value, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

fn aliases_of(row: &Value) -> Vec<String> {
    row.get("accountKeyAliases")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

fn is_removed(row: &Value) -> bool {
    row.get("removed") == Some(&Value::Bool(true))
}

/// `reportsKey`.
fn reports_key(row: &Value, key: &str) -> bool {
    s(row, "accountKey") == key || aliases_of(row).iter().any(|a| a == key)
}

#[derive(Debug, Clone)]
struct ScopeCheck {
    key: String,
    keyless: bool,
}

/// `scopeCheck`: a keyless answer is kept only for a key a local row holds.
fn scope_check(id: &str, options: &ProbeOptions, scope_key: &str) -> ScopeCheck {
    let held = options.previous_limits.iter().any(|r| {
        r.provider == id && (r.account_key == scope_key || r.account_key_aliases.iter().any(|a| a == scope_key))
    });
    ScopeCheck { key: scope_key.to_string(), keyless: held }
}

/// `answersScope`.
fn answers_scope(row: &Value, check: Option<&ScopeCheck>) -> bool {
    match check {
        None => true,
        Some(c) => {
            if s(row, "accountKey").is_empty() {
                c.keyless
            } else {
                reports_key(row, &c.key)
            }
        }
    }
}

/// One account of a dispatch (`SlotAccount`).
#[derive(Debug, Clone)]
struct SlotAccount {
    id: String,
    label: String,
    /// `None` for the default account.
    values: Option<Values>,
    provisional: String,
    known: bool,
    server_identity: bool,
    account_key: String,
    account_name: String,
    account_key_aliases: Vec<String>,
    discovery_status: Option<String>,
    fetch_deps: Value,
}

impl SlotAccount {
    fn namespace(&self) -> String {
        match &self.values {
            Some(_) => format!("slot:{}", self.id),
            None => "default".into(),
        }
    }

    fn discovered(&self) -> bool {
        self.id.starts_with("discovered-")
    }
}

struct Plan {
    accounts: Vec<SlotAccount>,
    scope_key: String,
    check: Option<ScopeCheck>,
    discovery_failed: bool,
}

struct Describe<'a> {
    id: &'a str,
    label: &'a str,
    values: Option<Values>,
    account_key: &'a str,
    account_key_aliases: &'a [String],
    account_name: &'a str,
    server_identity: bool,
}

fn identity_from_state(value: &Value) -> Option<SlotIdentity> {
    let key = value.get("accountKey")?.as_str()?.to_string();
    Some(SlotIdentity {
        account_key: key,
        account_key_aliases: aliases_of(value),
        account_name: s(value, "accountName").to_string(),
        account_email: s(value, "accountEmail").to_string(),
    })
}

fn identity_to_value(identity: &SlotIdentity) -> Value {
    json!({
        "accountKey": identity.account_key,
        "accountKeyAliases": identity.account_key_aliases,
        "accountName": identity.account_name,
        "accountEmail": identity.account_email,
    })
}

fn slot_accounts(provider: &dyn LimitsProvider, options: &ProbeOptions, ctx: &ProbeContext) -> Plan {
    let decl = provider.declaration();
    let id = decl.id;
    let previous_keys: BTreeSet<String> = options
        .previous_limits
        .iter()
        .filter(|r| r.provider == id && !r.account_key.is_empty())
        .map(|r| r.account_key.clone())
        .collect();
    let default_values = default_account_values(decl, &options.settings, &ctx.env);
    let describe = |d: Describe| -> SlotAccount {
        let ns = if d.values.is_some() { format!("slot:{}", d.id) } else { "default".into() };
        let provisional = hash_key(&[id, "account-slot", &ns]);
        let fp = account_values_fingerprint(d.values.as_ref().unwrap_or(&default_values));
        let identity = ctx
            .runtime_state
            .get(&format!("account-slot:{id}:{ns}:{fp}"))
            .and_then(|v| identity_from_state(&v))
            .or_else(|| {
                (!d.account_key.is_empty()).then(|| SlotIdentity {
                    account_key: d.account_key.to_string(),
                    account_key_aliases: d.account_key_aliases.to_vec(),
                    ..Default::default()
                })
            })
            .or_else(|| {
                previous_keys
                    .contains(&provisional)
                    .then(|| SlotIdentity { account_key: provisional.clone(), ..Default::default() })
            });
        let account_name = match &identity {
            Some(i) if !i.account_name.is_empty() => i.account_name.clone(),
            Some(i) if i.account_key == d.account_key => d.account_name.to_string(),
            _ => String::new(),
        };
        SlotAccount {
            id: d.id.to_string(),
            label: d.label.to_string(),
            values: d.values,
            known: identity.is_some(),
            server_identity: d.server_identity,
            account_name,
            account_key: identity.as_ref().map(|i| i.account_key.clone()).unwrap_or_else(|| provisional.clone()),
            account_key_aliases: identity.map(|i| i.account_key_aliases).unwrap_or_default(),
            provisional,
            discovery_status: None,
            fetch_deps: Value::Null,
        }
    };

    let slots = saved_slots(decl, &options.settings);
    let enabled: Vec<SlotAccount> = slots
        .iter()
        .filter(|s| s.enabled)
        .map(|s| {
            describe(Describe {
                id: &s.id,
                label: &s.label,
                values: Some(s.values.clone()),
                account_key: &s.account_key,
                account_key_aliases: &s.account_key_aliases,
                account_name: &s.account_name,
                server_identity: s.server_identity,
            })
        })
        .collect();
    let discovered = if decl.discovered_accounts {
        provider.discovered_accounts(&ctx.env, ctx).map_err(|_| ())
    } else {
        Ok(Vec::new())
    };
    let (ambient, discovery_failed) =
        ambient_accounts(decl, &options.settings, &ctx.env, Some(&options.previous_limits), discovered);
    let ambient: Vec<SlotAccount> = ambient
        .into_iter()
        .filter(|a| a.enabled)
        .map(|a: AmbientAccount| {
            let mut d = describe(Describe {
                id: &a.id,
                label: &a.label,
                values: Some(a.record.values.clone()),
                account_key: &a.account_key,
                account_key_aliases: &a.account_key_aliases,
                account_name: &a.account_name,
                server_identity: false,
            });
            d.discovery_status = a.discovery_status.clone();
            d.fetch_deps = a.record.fetch_deps.clone();
            d
        })
        .collect();
    let mut all = ambient;
    if has_account_credential(decl, &default_values) {
        all.push(describe(Describe {
            id: "environment",
            label: "",
            values: None,
            account_key: "",
            account_key_aliases: &[],
            account_name: "",
            server_identity: false,
        }));
    }
    all.extend(enabled);
    // A key one account moved away from may be another account's key now.
    let current: BTreeSet<String> = all.iter().map(|a| a.account_key.clone()).collect();
    let accounts: Vec<SlotAccount> = all
        .into_iter()
        .map(|mut a| {
            a.account_key_aliases.retain(|alias| !current.contains(alias));
            a
        })
        .collect();

    let scope_key = options
        .refresh_scope
        .as_ref()
        .filter(|s| s.provider == id && !s.account_key.is_empty())
        .map(|s| s.account_key.clone())
        .unwrap_or_default();
    if scope_key.is_empty() {
        return Plan { accounts, scope_key, check: None, discovery_failed };
    }
    let check = scope_check(id, options, &scope_key);
    if let Some(p) = accounts.iter().find(|a| a.provisional == scope_key) {
        let check = (!check.keyless).then_some(check);
        return Plan { accounts: vec![p.clone()], scope_key, check, discovery_failed: false };
    }
    if let Some(exact) = accounts.iter().find(|a| a.account_key == scope_key) {
        return Plan { accounts: vec![exact.clone()], scope_key, check: Some(check), discovery_failed: false };
    }
    if let Some(moved) = accounts.iter().find(|a| a.account_key_aliases.contains(&scope_key)) {
        let check = ScopeCheck { key: scope_key.clone(), keyless: false };
        return Plan { accounts: vec![moved.clone()], scope_key, check: Some(check), discovery_failed: false };
    }
    let unknown_default = accounts.into_iter().filter(|a| a.values.is_none() && !a.known).collect();
    Plan { accounts: unknown_default, scope_key, check: Some(check), discovery_failed: false }
}

/// `accountSlotJobs`: how many sequential fetches one pass runs.
pub fn account_slot_jobs(provider: &dyn LimitsProvider, options: &ProbeOptions, ctx: &ProbeContext) -> usize {
    let decl = provider.declaration();
    if decl.discovered_accounts || !saved_slots(decl, &options.settings).is_empty() {
        slot_accounts(provider, options, ctx).accounts.len().max(1)
    } else {
        1
    }
}

fn required_secrets(decl: &AccountDeclaration) -> Vec<&'static str> {
    decl.form_fields.iter().filter(|f| f.required && f.secret).map(|f| f.key).collect()
}

fn status_row(id: &str, status: &str, account_key: Option<&str>) -> Value {
    let mut row = json!({ "provider": id, "status": status, "windows": [], "updatedAt": iso_from_ms(now_ms()) });
    if let Some(key) = account_key {
        row["accountKey"] = json!(key);
    }
    row
}

/// One account's raw fetch, with nothing of any other account in reach.
fn fetch_account(
    provider: &dyn LimitsProvider,
    account: &SlotAccount,
    owned: &BTreeSet<String>,
    options: &ProbeOptions,
    ctx: &ProbeContext,
) -> Vec<Value> {
    let decl = provider.declaration();
    let id = decl.id;
    let mut settings: Map<String, Value> = options.settings.clone();
    settings.remove(&decl.ambient_accounts_key());
    settings.remove(&decl.account_slot_key());
    if let Some(values) = &account.values {
        for field in &decl.fields {
            settings.insert(field.key.to_string(), json!(""));
        }
        for (k, v) in values {
            settings.insert(k.clone(), json!(v));
        }
    }
    let call = ProbeOptions {
        settings,
        previous_limits: options
            .previous_limits
            .iter()
            .filter(|r| r.provider == id && owned.contains(&r.account_key))
            .cloned()
            .collect(),
        refresh_scope: options.refresh_scope.clone(),
        device_id: options.device_id.clone(),
    };
    if let Some(status) = &account.discovery_status {
        return vec![status_row(id, status, Some(&account.account_key))];
    }
    if account.values.is_some() && required_secrets(decl).iter().any(|k| call.text(k).is_empty()) {
        return vec![status_row(id, "notConfigured", None)];
    }
    let mut call_ctx = if account.values.is_some() { ctx.with_env(slot_env(&ctx.env)) } else { ctx.clone() };
    call_ctx.slot = Some(SlotDispatch { id: account.id.clone(), values: account.values.clone() });
    if !account.fetch_deps.is_null() {
        call_ctx.fetch_deps = account.fetch_deps.clone();
    }
    match provider.fetch(&call, &call_ctx) {
        Ok(rows) => rows.into_iter().filter(|r| !r.is_null()).collect(),
        Err(error) => {
            ctx.note_failure(&error, "", "");
            vec![status_row(id, error.provider_status().as_str(), None)]
        }
    }
}

fn row_key_of(provider: &dyn LimitsProvider, row: &Value) -> String {
    provider.account_slot_row_key(row).unwrap_or_else(|| s(row, "accountKey").to_string())
}

/// `createAccountSlotFetcher(entry)(options, deps)`.
pub fn fetch_account_slots(
    provider: &dyn LimitsProvider,
    options: &ProbeOptions,
    ctx: &ProbeContext,
) -> Result<Vec<Value>, ProbeError> {
    let decl = provider.declaration();
    let id = decl.id;
    if !decl.discovered_accounts && saved_slots(decl, &options.settings).is_empty() {
        let dispatched = default_account_values(decl, &options.settings, &ctx.env);
        let rows = provider.fetch(options, ctx)?;
        if let Some(hook) = &ctx.on_slot_resolved
            && !ctx.cancel.is_cancelled()
        {
            for row in &rows {
                let key = s(row, "accountKey");
                if !key.is_empty()
                    && !is_removed(row)
                    && !provider.account_slot_is_secondary(row, &dispatched, &ctx.env)
                {
                    let identity = SlotIdentity {
                        account_key: key.to_string(),
                        account_key_aliases: aliases_of(row),
                        ..Default::default()
                    };
                    hook(id, "environment", &identity, &dispatched);
                }
            }
        }
        let Some(scope_key) = options
            .refresh_scope
            .as_ref()
            .filter(|s| s.provider == id)
            .and_then(|s| (!s.account_key.is_empty()).then(|| s.account_key.clone()))
        else {
            return Ok(rows);
        };
        let check = scope_check(id, options, &scope_key);
        return Ok(rows
            .into_iter()
            .filter(|r| !r.is_null() && !is_removed(r) && answers_scope(r, Some(&check)))
            .collect());
    }
    Ok(collect(provider, options, ctx))
}

struct Answer {
    account: SlotAccount,
    values: Values,
    row: Value,
    account_key: String,
    moved: bool,
    secondary: bool,
}

fn collect(provider: &dyn LimitsProvider, options: &ProbeOptions, ctx: &ProbeContext) -> Vec<Value> {
    let decl = provider.declaration();
    let id = decl.id;
    let plan = slot_accounts(provider, options, ctx);
    let Plan { accounts, scope_key, check, discovery_failed } = plan;
    let default_values = default_account_values(decl, &options.settings, &ctx.env);
    let empty_env = Env::new();
    let mut answered: Vec<Answer> = Vec::new();
    let mut successful: HashMap<String, Vec<Value>> = HashMap::new();
    let mut complete = true;
    for account in &accounts {
        if ctx.cancel.is_cancelled() {
            complete = false;
            break;
        }
        let values = account.values.clone().unwrap_or_else(|| default_values.clone());
        let env: &Env = if account.values.is_some() { &empty_env } else { &ctx.env };
        let is_secondary = |row: &Value| provider.account_slot_is_secondary(row, &values, env);
        let fingerprint = account_values_fingerprint(&values);
        let mut owned: BTreeSet<String> = [account.account_key.clone(), account.provisional.clone()].into();
        owned.extend(account.account_key_aliases.iter().cloned());
        owned.extend(provider.account_slot_keys(&values));
        let raw = match successful.get(&fingerprint) {
            Some(rows) => rows.clone(),
            None => fetch_account(provider, account, &owned, options, ctx),
        };
        let mut answers: Vec<Value> = raw
            .into_iter()
            .filter(|row| {
                !is_removed(row)
                    && answers_scope(row, check.as_ref())
                    && !(!scope_key.is_empty() && check.is_none() && is_secondary(row))
            })
            .collect();
        if answers.iter().any(|r| s(r, "status") == "ok") {
            successful.insert(fingerprint, answers.clone());
        }
        if answers.is_empty() && check.as_ref().is_some_and(|c| !c.keyless) {
            continue;
        }
        if answers.is_empty() {
            answers.push(status_row(id, "unavailable", None));
        }
        for mut row in answers {
            if account.discovered() {
                row["sourceDetail"] = json!("app");
            }
            let account_key = if !scope_key.is_empty() {
                scope_key.clone()
            } else if !s(&row, "accountKey").is_empty() {
                s(&row, "accountKey").to_string()
            } else {
                account.account_key.clone()
            };
            let secondary = is_secondary(&row);
            let moved = account.known && account_key != account.account_key && !secondary;
            answered.push(Answer {
                account: account.clone(),
                values: values.clone(),
                row,
                account_key,
                moved,
                secondary,
            });
        }
    }
    if ctx.cancel.is_cancelled() {
        complete = false;
    }

    let live: BTreeSet<String> = answered.iter().map(|a| a.account_key.clone()).collect();
    let mut rows: Vec<Value> = Vec::new();
    let mut emitted: HashMap<String, usize> = HashMap::new();
    let mut labels: Vec<String> = Vec::new();
    for answer in &answered {
        let Answer { account, values, row, account_key, moved, secondary } = answer;
        let reported_all = aliases_of(row);
        let separate = *moved
            && account.values.is_some()
            && account.server_identity
            && decl.server_account_key
            && !account.account_key_aliases.contains(account_key)
            && provider.proves_server_account(account_key, account.values.as_ref().unwrap_or(values), &reported_all);
        let previous: BTreeSet<String> = if separate {
            std::iter::once(account.account_key.clone()).chain(account.account_key_aliases.iter().cloned()).collect()
        } else {
            BTreeSet::new()
        };
        let reported: Vec<String> = reported_all.into_iter().filter(|a| !previous.contains(a)).collect();
        let alias_env: &Env = if account.values.is_some() { &empty_env } else { &ctx.env };
        let aliases: Vec<String> = if *secondary {
            Vec::new()
        } else {
            let mut list: Vec<String> = Vec::new();
            let base = if separate { Vec::new() } else { account.account_key_aliases.clone() };
            let moved_key = (*moved && !separate).then(|| account.account_key.clone());
            for a in base.into_iter().chain(reported.iter().cloned()).chain(moved_key) {
                if !list.contains(&a) {
                    list.push(a);
                }
            }
            list.retain(|a| {
                !live.contains(a) && !provider.account_slot_is_secondary(&json!({ "accountKey": a }), values, alias_env)
            });
            let skip = list.len().saturating_sub(8);
            list.into_iter().skip(skip).collect()
        };
        if scope_key.is_empty() && complete && !*secondary {
            let ambient_aliases: Vec<String> = reported
                .iter()
                .filter(|alias| answered.iter().any(|o| o.account.discovered() && &o.account_key == *alias))
                .cloned()
                .collect();
            let mut identity_aliases = aliases.clone();
            for a in ambient_aliases {
                if !identity_aliases.contains(&a) {
                    identity_aliases.push(a);
                }
            }
            let identity = SlotIdentity {
                account_key: account_key.clone(),
                account_key_aliases: identity_aliases,
                account_name: s(row, "accountName").to_string(),
                account_email: s(row, "accountEmail").to_string(),
            };
            ctx.runtime_state.set(
                format!("account-slot:{id}:{}:{}", account.namespace(), account_values_fingerprint(values)),
                identity_to_value(&identity),
            );
            let changed = account.discovered()
                || !account.known
                || *moved
                || identity.account_key_aliases != account.account_key_aliases
                || (!identity.account_name.is_empty() && identity.account_name != account.account_name);
            if changed && let Some(hook) = &ctx.on_slot_resolved {
                hook(id, &account.id, &identity, values);
            }
        }
        let mut answer_row = row.clone();
        if let Some(obj) = answer_row.as_object_mut() {
            obj.remove("accountKeyAliases");
            if obj.get("accountKeyPortable").is_some_and(|v| v == &Value::Bool(true))
                && account_key != s(row, "accountKey")
            {
                obj.remove("accountKeyPortable");
            }
            if complete && scope_key.is_empty() && s(row, "status") == "ok" {
                ctx.runtime_state.set(format!("account-name:{id}:{account_key}"), json!(s(row, "accountName")));
            }
            if !account.label.is_empty() {
                obj.remove("accountName");
            }
            obj.insert("accountKey".into(), json!(account_key));
            if !aliases.is_empty() {
                obj.insert("accountKeyAliases".into(), json!(aliases));
            }
            if !account.label.is_empty() {
                obj.insert("accountName".into(), json!(account.label));
            }
        }
        let emit = answer_row;
        let mut keyed = row.clone();
        keyed["accountKey"] = json!(account_key);
        let row_key = row_key_of(provider, &keyed);
        let index = emitted.get(&row_key).copied().or_else(|| {
            rows.iter().position(|existing| {
                provider.account_slot_row_key(existing).is_none_or(|k| k == row_key)
                    && (reports_key(existing, account_key) || reports_key(row, s(existing, "accountKey")))
            })
        });
        match index {
            None => {
                emitted.insert(row_key, rows.len());
                rows.push(emit);
                labels.push(account.label.clone());
            }
            Some(i) => {
                let keep_new = s(&rows[i], "status") != "ok" && s(&emit, "status") == "ok";
                let (kept, dropped) = if keep_new { (emit, rows[i].clone()) } else { (rows[i].clone(), emit) };
                let kept_key = s(&kept, "accountKey").to_string();
                let mut kept_aliases: Vec<String> = Vec::new();
                let dropped_key = s(&dropped, "accountKey").to_string();
                for a in aliases_of(&kept)
                    .into_iter()
                    .chain((dropped_key != kept_key).then_some(dropped_key))
                    .chain(aliases_of(&dropped))
                {
                    if a != kept_key && !kept_aliases.contains(&a) {
                        kept_aliases.push(a);
                    }
                }
                let skip = kept_aliases.len().saturating_sub(8);
                let kept_aliases: Vec<String> = kept_aliases.into_iter().skip(skip).collect();
                if labels[i].is_empty() {
                    labels[i] = account.label.clone();
                }
                let mut merged = kept;
                if !kept_aliases.is_empty() {
                    merged["accountKeyAliases"] = json!(kept_aliases);
                }
                if !labels[i].is_empty() {
                    merged["accountName"] = json!(labels[i]);
                }
                rows[i] = merged;
            }
        }
    }

    let emitted_keys: BTreeSet<String> = rows.iter().map(|r| row_key_of(provider, r)).collect();
    if scope_key.is_empty() && complete {
        let previous_app: Vec<&tm_core::limits::LimitProvider> =
            options.previous_limits.iter().filter(|r| r.provider == id && r.source_detail == "app").collect();
        let unresolved_discovery = answered.iter().any(|a| {
            a.account.discovered()
                && s(&a.row, "status") != "ok"
                && !previous_app.iter().any(|r| {
                    r.account_key == a.account_key
                        && (r.status == tm_core::limits::LimitStatus::Ok || !r.windows.is_empty())
                })
        });
        let mut seen = BTreeSet::new();
        for previous in options.previous_limits.iter().filter(|r| r.provider == id && !r.account_key.is_empty()) {
            let prev_value = previous.to_value();
            let row_key = row_key_of(provider, &prev_value);
            if !seen.insert(row_key.clone()) {
                continue;
            }
            let app_reading = previous_app.iter().any(|r| row_key_of(provider, &r.to_value()) == row_key);
            if !emitted_keys.contains(&row_key) && !(app_reading && (discovery_failed || unresolved_discovery)) {
                let mut removal = json!({ "provider": id, "accountKey": previous.account_key, "removed": true });
                if !previous.region.is_empty() {
                    removal["region"] = json!(previous.region);
                }
                rows.push(removal);
            }
        }
    }
    rows
}
