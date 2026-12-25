//! History identities (upstream `historyIdentity.js` and the id derivation
//! in `historyStore.js`): which account a provider row's history belongs to,
//! the hashed stream/account/source ids, alias adoption mappings, and the
//! record actions built from a limits snapshot.
//!
//! Ids are SHA-256 hex digests of `JSON.stringify` of small arrays, exactly
//! as upstream computes them, so a seeded upstream database keeps matching.

use serde_json::{Value, json};
use tm_core::limits::usage_items::window_key;
use tm_core::limits::util::{hash_key, sha256_hex, timestamp_ms};
use tm_core::limits::{LimitProvider, LimitStatus, LimitWindow, LimitsSummary};

use super::model::{Point, Reading, history_readings, is_money_metric, window_currency};

/// `hashKey('claude-cli', 'claude-cli')`: the CLI parser's unidentified
/// placeholder.
pub const CLAUDE_CLI_UNIDENTIFIED_KEY: &str = "sha256:09367c2f144ddb36c5b877f5fb5bb1267ce8676be252618cd642aa9dc8d1d78f";

/// `digest(value)`: SHA-256 hex of the JSON text.
pub fn digest(value: &Value) -> String {
    sha256_hex(&value.to_string())
}

fn digest_str(value: &str) -> String {
    digest(&Value::String(value.to_string()))
}

/// `historyIdentity.portableHistoryAccount`: a verified account key that is
/// not device-local.
pub fn has_portable_identity(p: &LimitProvider) -> bool {
    !p.account_key.is_empty()
        && !(p.provider == "antigravity" && p.account_email.is_empty())
        && !(p.provider == "kiro" && p.source == "cli" && p.account_email.is_empty())
        && !(p.provider == "claude" && p.source == "cli" && p.account_key == CLAUDE_CLI_UNIDENTIFIED_KEY)
}

/// `historyAccountKey(provider)`.
pub fn history_account_key(p: &LimitProvider) -> String {
    let anonymous = !has_portable_identity(p);
    let account =
        if p.account_key.is_empty() { json!([p.account_email, p.account_name]) } else { json!(p.account_key) };
    let mut parts = vec![json!(p.provider), json!(p.adapter_id), account, json!(p.region), json!(p.workspace_kind)];
    if p.provider == "muse" {
        parts.push(json!(p.source));
    }
    if anonymous {
        parts.extend([json!("unverified"), json!(p.source_device_id), json!(p.source_detail)]);
    }
    Value::Array(parts).to_string()
}

/// `historyRowKey(provider)`: the key the UI uses to name a row's history.
pub fn history_row_key(p: &LimitProvider) -> String {
    json!([history_account_key(p), p.source_detail, p.source_device_id]).to_string()
}

/// `historyStore.portableHistoryAccount`: as above, but a Claude CLI key
/// derived only from an organization label is not an account.
pub fn portable_history_account(p: &LimitProvider) -> bool {
    let organization_only = p.provider == "claude"
        && p.source == "cli"
        && p.account_email.is_empty()
        && !p.account_name.is_empty()
        && p.account_key == hash_key(&["claude-cli", &p.account_name]);
    has_portable_identity(p) && !organization_only
}

fn history_scope(scope: &str, p: &LimitProvider) -> String {
    if portable_history_account(p) { "account-v2".into() } else { scope.into() }
}

/// `accountId(scope, provider)`.
pub fn account_id(scope: &str, p: &LimitProvider) -> String {
    digest(&json!([history_scope(scope, p), history_account_key(p)]))
}

/// `windowId(scope, provider, window, reading, legacy)`.
pub fn window_id(scope: &str, p: &LimitProvider, window: &LimitWindow, unit: &str, legacy: bool) -> String {
    let scope = if legacy { scope.to_string() } else { history_scope(scope, p) };
    let mut identity = vec![json!(scope), json!(history_account_key(p)), json!(window_key(window)), json!(unit)];
    if is_money_metric(window) && unit == "pp" {
        identity.push(json!(window_currency(window)));
    }
    digest(&Value::Array(identity))
}

/// `identityVariants(provider)`: the row itself plus one per retired
/// account-key alias (OpenCode's aliases are live identities: none).
pub fn identity_variants(p: &LimitProvider) -> Vec<LimitProvider> {
    let mut out = vec![p.clone()];
    if p.provider == "opencode" {
        return out;
    }
    let mut seen = Vec::<String>::new();
    for alias in &p.account_key_aliases {
        let key = alias.trim().to_string();
        if key.is_empty() || key == p.account_key || seen.contains(&key) {
            continue;
        }
        seen.push(key.clone());
        out.push(LimitProvider { account_key: key, account_key_aliases: Vec::new(), ..p.clone() });
    }
    out
}

/// Where a legacy stream's observation sources map in the adopted stream.
#[derive(Debug, Clone, PartialEq)]
pub struct AliasSource {
    pub id: String,
    /// `digest(old scope)`: compose backend provenance with the saved source.
    pub scope: Option<String>,
    /// The same portable account's earlier key: keep sources unchanged.
    pub keep: bool,
}

/// One adoption mapping: legacy stream ids that merge into `id`.
#[derive(Debug, Clone, PartialEq)]
pub struct Adoption {
    pub id: String,
    pub account: String,
    pub legacy: Vec<String>,
    pub sources: Vec<AliasSource>,
}

fn readings_for(window: &LimitWindow) -> Vec<String> {
    let (primary, raw) = history_readings(window);
    let mut units: Vec<String> = primary.iter().chain(raw.iter()).map(|r| r.unit.clone()).collect();
    if let Some(primary) = &primary
        && is_money_metric(window)
        && primary.unit != "pp"
    {
        units.push("pp".into());
    }
    units
}

/// `adoptions(scope, providers)`.
pub fn adoptions(scope: &str, providers: &[LimitProvider], legacy_scopes: &[String]) -> Vec<Adoption> {
    let mut mappings = Vec::new();
    let mut scopes = vec![scope.to_string()];
    for s in legacy_scopes {
        if !scopes.contains(s) {
            scopes.push(s.clone());
        }
    }
    for provider in providers {
        if !portable_history_account(provider) {
            continue;
        }
        for (index, identity) in identity_variants(provider).iter().enumerate() {
            let is_self = index == 0;
            for window in &provider.windows {
                for unit in readings_for(window) {
                    let mut legacy: Vec<String> =
                        scopes.iter().map(|old| window_id(old, identity, window, &unit, true)).collect();
                    let mut sources: Vec<AliasSource> = scopes
                        .iter()
                        .map(|old| AliasSource {
                            id: window_id(old, identity, window, &unit, true),
                            scope: Some(digest_str(old)),
                            keep: false,
                        })
                        .collect();
                    if !is_self {
                        let own = window_id(scope, identity, window, &unit, false);
                        legacy.push(own.clone());
                        sources.push(AliasSource { id: own, scope: None, keep: true });
                    }
                    mappings.push(Adoption {
                        id: window_id(scope, provider, window, &unit, false),
                        account: account_id(scope, provider),
                        legacy,
                        sources,
                    });
                }
            }
        }
    }
    mappings
}

/// The pre-portable ids of an action, for remembering interruptions of
/// streams not adopted yet.
#[derive(Debug, Clone, PartialEq)]
pub struct LegacyIds {
    pub account: String,
    pub source: String,
}

/// One window reading to record.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowPoint {
    pub id: String,
    pub point: Point,
}

/// One provider row of a snapshot, as the database records it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Action {
    pub account: String,
    pub source: String,
    pub legacy: Option<LegacyIds>,
    /// A failed or stale refresh: interrupts the account's streams.
    pub failed: bool,
    /// A successful full snapshot's time.
    pub snapshot_at: Option<i64>,
    pub windows: Vec<WindowPoint>,
}

fn reading_point(at: i64, reading: &Reading, reset: Option<i64>, interval: i64) -> Point {
    Point {
        at,
        value: reading.value,
        unit: reading.unit.clone(),
        balance: reading.balance,
        basis: reading.basis.clone(),
        reset,
        interval,
        ..Default::default()
    }
}

/// The record actions of a snapshot (the body of upstream `record`).
pub fn record_actions(scope: &str, limits: &LimitsSummary) -> Vec<Action> {
    let mut actions = Vec::new();
    // A model list has no quota to record.
    for provider in limits.providers.iter().filter(|p| !tm_core::limits::catalog::is_model_list(&p.provider)) {
        let account = account_id(scope, provider);
        let legacy_source = digest(&json!([provider.source_device_id, provider.source, provider.source_detail]));
        let portable = portable_history_account(provider);
        let source = if portable { digest(&json!([digest_str(scope), legacy_source])) } else { legacy_source.clone() };
        let legacy = portable.then(|| LegacyIds {
            account: digest(&json!([scope, history_account_key(provider)])),
            source: legacy_source.clone(),
        });
        if provider.status != LimitStatus::Ok || provider.stale {
            actions.push(Action { account, source, legacy, failed: true, ..Default::default() });
            continue;
        }
        let Some(at) = timestamp_ms(provider.updated_at.as_deref()) else { continue };
        let interval = (limits.refresh_ms as i64).max(0);
        let interval = if interval == 0 { 300_000 } else { interval }.max(60_000);
        let mut windows = Vec::new();
        for window in &provider.windows {
            let (primary, raw) = history_readings(window);
            if let Some(primary) = &primary
                && is_money_metric(window)
                && primary.unit != "pp"
            {
                windows.push(WindowPoint {
                    id: window_id(scope, provider, window, "pp", false),
                    point: Point { at, interval, missing: true, ..Default::default() },
                });
            }
            let reset = window.resets_at_ms();
            for reading in primary.iter().chain(raw.iter()) {
                windows.push(WindowPoint {
                    id: window_id(scope, provider, window, &reading.unit, false),
                    point: reading_point(at, reading, reset, interval),
                });
            }
        }
        actions.push(Action { account, source, legacy, snapshot_at: Some(at), windows, failed: false });
    }
    actions
}

/// A window to query: its stream id and the presentation key.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryWindow {
    pub id: String,
    /// `limitWindowKey`, or `[key, currency]` for money windows.
    pub key: String,
    pub window: LimitWindow,
    pub provider: String,
    pub unit: String,
    pub balance: bool,
}

/// The windows of a provider row that have a history reading.
pub fn query_windows(scope: &str, provider: &LimitProvider) -> Vec<QueryWindow> {
    provider
        .windows
        .iter()
        .filter_map(|window| {
            let reading = history_readings(window).0?;
            let key = if is_money_metric(window) {
                json!([window_key(window), window_currency(window)]).to_string()
            } else {
                window_key(window)
            };
            Some(QueryWindow {
                id: window_id(scope, provider, window, &reading.unit, false),
                key,
                window: window.clone(),
                provider: provider.provider.clone(),
                unit: reading.unit,
                balance: reading.balance,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::limits::normalize_limit_provider;

    fn provider(value: Value) -> LimitProvider {
        normalize_limit_provider(&value).unwrap()
    }

    #[test]
    fn model_lists_leave_no_history() {
        let limits = tm_core::limits::demo::demo_limits_summary(1_700_000_000_000);
        let mut quota = limits.clone();
        quota.providers.retain(|p| p.provider != tm_core::limits::catalog::OPENCODE_FREE);
        assert_eq!(record_actions("local", &limits).len(), quota.providers.len());
        assert_eq!(limits.providers.len(), quota.providers.len() + 1);
    }

    #[test]
    fn account_keys_follow_upstream() {
        let p = provider(json!({ "provider": "codex", "accountKey": "k1", "status": "ok" }));
        assert!(has_portable_identity(&p));
        assert_eq!(history_account_key(&p), r#"["codex","","k1","",""]"#);
        let mut anon = provider(json!({ "provider": "codex", "accountEmail": "a@b.c", "status": "ok" }));
        anon.source_detail = "x".into();
        assert_eq!(history_account_key(&anon), r#"["codex","",["a@b.c",""],"","","unverified","","x"]"#);
        assert_eq!(history_row_key(&p), r#"["[\"codex\",\"\",\"k1\",\"\",\"\"]","",""]"#);
    }

    #[test]
    fn claude_cli_placeholder_and_organization_keys_stay_scoped() {
        let placeholder = provider(json!({
            "provider": "claude", "source": "cli", "accountKey": CLAUDE_CLI_UNIDENTIFIED_KEY, "status": "ok"
        }));
        assert!(!portable_history_account(&placeholder));
        let org = provider(json!({
            "provider": "claude", "source": "cli", "accountName": "Acme",
            "accountKey": hash_key(&["claude-cli", "Acme"]), "status": "ok"
        }));
        assert!(has_portable_identity(&org));
        assert!(!portable_history_account(&org));
        assert_ne!(account_id("local|none", &org), account_id("client|https://hub", &org));
        let verified =
            provider(json!({ "provider": "claude", "source": "oauth", "accountKey": "acct", "status": "ok" }));
        assert_eq!(account_id("local|none", &verified), account_id("client|https://hub", &verified));
    }

    #[test]
    fn digest_matches_js_json() {
        // sha256('["a","b"]') — JSON.stringify(['a','b']).
        assert_eq!(digest(&json!(["a", "b"])), sha256_hex("[\"a\",\"b\"]"));
    }

    #[test]
    fn record_actions_and_adoptions() {
        let limits = tm_core::limits::normalize_limits_summary(&json!({
            "refreshMs": 120000,
            "providers": [{
                "provider": "codex", "accountKey": "k1", "status": "ok", "updatedAt": "2026-06-15T10:00:00Z",
                "accountKeyAliases": ["old"],
                "windows": [
                    { "kind": "weekly", "usedPercent": 30, "resetsAt": "2026-06-20T00:00:00Z" },
                    { "kind": "billing", "metric": "credits", "remaining": 5, "currency": "USD", "showMeter": false }
                ]
            }, { "provider": "zai", "status": "error" }]
        }));
        let actions = record_actions("local|none", &limits);
        assert_eq!(actions.len(), 2);
        let ok = &actions[0];
        assert_eq!(ok.windows.len(), 3, "weekly pp, credits pp-missing, credits USD");
        assert!(ok.windows[1].point.missing);
        assert_eq!(ok.windows[0].point.interval, 120_000);
        assert!(ok.legacy.is_some());
        assert!(actions[1].failed);

        let maps = adoptions("local|none", &limits.providers, &["client|none".into()]);
        // Two variants (self + alias) × three readings.
        assert_eq!(maps.len(), 6);
        assert!(maps.iter().all(|m| m.id != m.legacy[0]));
        assert!(maps[3].sources.iter().any(|s| s.keep));
        let q = query_windows("local|none", &limits.providers[0]);
        assert_eq!(q.len(), 2);
        assert_eq!(q[1].key, format!("[{},\"USD\"]", serde_json::to_string(&window_key(&q[1].window)).unwrap()));
    }
}
