//! Device limits across devices — upstream `limits/core.js`
//! (`aggregateLimits`, `projectLimitPlanLabels`) and `usage.js`
//! (`mergeDeviceLimits`), on top of tm-core's typed limits model
//! (`normalizeLimitsSummary`, `isProviderStale`, `pickBetterProvider` and the
//! per-provider window policy).
//!
//! Shared by the Hub server and every client-side aggregation. Pure: no HTTP.
//! The provider-specific aggregation hooks (`providerPolicies.js`: keys,
//! collapse, freshness lanes, carried observations, `suppressCandidates`
//! and OpenCode's component merge) live in [`policies`].

use std::collections::HashSet;

use indexmap::IndexMap;
use serde_json::Value;
use tm_core::limits::model::{
    DEFAULT_LIMITS_REFRESH_MS, DeviceLimits, LimitProvider, LimitStatus, LimitsSummary, is_provider_stale,
    normalize_limits_summary,
};

pub mod policies;
use policies::{aggregate_key, collapse_key, configured, freshness_key, freshness_lane, pick_better_provider};

use crate::delta::js_string;

/// `GUI_SECRET_LIMIT_PROVIDERS`: providers whose credentials only the GUI holds.
const GUI_SECRET_LIMIT_PROVIDERS: [&str; 4] = ["copilot", "deepseek", "factory", "minimax"];

fn runtime_of(record: &Value) -> String {
    record.get("agentRuntime").map(js_string).unwrap_or_default().trim().to_string()
}

/// `shouldKeepExistingGuiSecretProvider`.
fn keep_existing_gui_secret(
    existing: &LimitProvider,
    incoming: &LimitProvider,
    existing_record: &Value,
    incoming_record: &Value,
) -> bool {
    if !GUI_SECRET_LIMIT_PROVIDERS.contains(&incoming.provider.as_str())
        || incoming.status != LimitStatus::NotConfigured
        || existing.account_key.is_empty()
        || matches!(existing.status, LimitStatus::NotConfigured | LimitStatus::Disabled)
    {
        return false;
    }
    let existing_runtime = runtime_of(existing_record);
    let incoming_runtime = runtime_of(incoming_record);
    // Managed Copilot profiles belong to the widget, even after headless usage
    // uploads replace the device-level runtime stamp.
    if incoming.provider == "copilot" && existing.source_detail == "managed" {
        return incoming_runtime == "headless-agent";
    }
    !existing_runtime.is_empty() && !incoming_runtime.is_empty() && existing_runtime != incoming_runtime
}

/// `mergeDeviceLimits(existingRecord, incomingRecord)`: a credential-less
/// runtime keeps the GUI-managed accounts it cannot observe itself.
pub fn merge_device_limits(existing_record: &Value, incoming_record: &Value) -> LimitsSummary {
    let existing = normalize_limits_summary(existing_record.get("limits").unwrap_or(&Value::Null));
    let mut incoming = normalize_limits_summary(incoming_record.get("limits").unwrap_or(&Value::Null));
    if incoming.providers.is_empty() {
        return incoming;
    }
    let accounts: HashSet<String> = incoming
        .providers
        .iter()
        .filter(|p| !p.account_key.is_empty())
        .map(|p| format!("{}:{}", p.provider, p.account_key))
        .collect();
    let mut retained_providers: Vec<String> = Vec::new();
    let mut providers = Vec::new();
    for provider in &incoming.providers {
        if GUI_SECRET_LIMIT_PROVIDERS.contains(&provider.provider.as_str())
            && provider.status == LimitStatus::NotConfigured
        {
            // Several placeholders for one provider must not each restore the accounts.
            if retained_providers.contains(&provider.provider) {
                continue;
            }
            let retained: Vec<LimitProvider> = existing
                .providers
                .iter()
                .filter(|e| {
                    e.provider == provider.provider
                        && !accounts.contains(&format!("{}:{}", e.provider, e.account_key))
                        && keep_existing_gui_secret(e, provider, existing_record, incoming_record)
                })
                .cloned()
                .collect();
            if retained.is_empty() {
                providers.push(provider.clone());
            } else {
                retained_providers.push(provider.provider.clone());
                providers.extend(retained);
            }
            continue;
        }
        providers.push(provider.clone());
    }
    // A credential-less runtime cannot revoke the signal for accounts it keeps.
    let mut multi = std::mem::take(&mut incoming.multi_account_providers);
    multi.extend(existing.multi_account_providers.iter().filter(|id| retained_providers.contains(id)).cloned());
    incoming.multi_account_providers = multi;
    incoming.providers = providers;
    normalize_limits_summary(&incoming.to_value())
}

/// `aggregateLimits(devices, staleAfterMs, nowMs)`: per-account best
/// observation (OpenCode accounts merged per Go/Zen component), then a
/// per-provider collapse of device-local identities with each provider's
/// `suppressCandidates`.
///
/// A setup-only row (`notConfigured`/`disabled` without a reading) belongs to
/// its reporting device: while another device holds a stale quota reading in
/// the same lane it neither replaces that reading nor counts as fresh.
pub fn aggregate_limits(devices: &[DeviceLimits], stale_after_ms: u64, now_ms: i64) -> LimitsSummary {
    let multi: HashSet<String> = devices.iter().flat_map(|d| d.limits.multi_account_providers.clone()).collect();
    let mut observations: Vec<LimitProvider> = Vec::new();
    let mut stale_quota_by_lane: IndexMap<String, Vec<LimitProvider>> = IndexMap::new();
    for device in devices {
        for provider in &device.limits.providers {
            let mut candidate = provider.clone();
            candidate.source_device_id = device.device_id.clone();
            candidate.stale = is_provider_stale(provider, &device.limits, device, stale_after_ms, now_ms);
            if candidate.stale
                && !candidate.source_device_id.is_empty()
                && candidate.has_quota_reading()
                && matches!(candidate.status, LimitStatus::Ok | LimitStatus::RateLimited)
            {
                stale_quota_by_lane.entry(freshness_lane(&candidate)).or_default().push(candidate.clone());
            }
            observations.push(candidate);
        }
    }
    let mut configured_providers: HashSet<String> = HashSet::new();
    let mut fresh_configured: HashSet<String> = HashSet::new();
    let mut fresh_observed: HashSet<String> = HashSet::new();
    let mut configured_lanes: HashSet<String> = HashSet::new();
    let mut candidates_by_key: IndexMap<String, Vec<LimitProvider>> = IndexMap::new();
    let mut opencode: Vec<LimitProvider> = Vec::new();
    for candidate in observations {
        let lane = freshness_lane(&candidate);
        let setup_only = matches!(candidate.status, LimitStatus::NotConfigured | LimitStatus::Disabled)
            && !candidate.has_quota_reading();
        let other_quota: Vec<&LimitProvider> = if setup_only && !candidate.source_device_id.is_empty() {
            stale_quota_by_lane
                .get(&lane)
                .into_iter()
                .flatten()
                .filter(|r| r.source_device_id != candidate.source_device_id)
                .collect()
        } else {
            Vec::new()
        };
        let key = aggregate_key(&candidate);
        if !other_quota.is_empty() {
            let multi_account = multi.contains(&candidate.provider);
            let ck = collapse_key(&candidate, multi_account);
            if candidate.account_key.is_empty()
                || other_quota.iter().any(|r| aggregate_key(r) == key || collapse_key(r, multi_account) == ck)
            {
                continue;
            }
        }
        let freshness = freshness_key(&candidate);
        let is_configured = configured(&candidate);
        if is_configured {
            configured_providers.insert(freshness.clone());
            configured_lanes.insert(lane);
        }
        if !candidate.stale && other_quota.is_empty() {
            fresh_observed.insert(freshness.clone());
            if is_configured {
                fresh_configured.insert(freshness);
            }
        }
        if candidate.provider == "opencode" && is_configured {
            opencode.push(candidate);
            continue;
        }
        candidates_by_key.entry(key).or_default().push(candidate);
    }
    let mut by_key: IndexMap<String, LimitProvider> = IndexMap::new();
    for (key, candidates) in candidates_by_key {
        let best = candidates.into_iter().fold(None, |best, candidate| {
            let multi_account = multi.contains(&candidate.provider);
            Some(pick_better_provider(best, candidate, multi_account))
        });
        if let Some(best) = best {
            by_key.insert(key, best);
        }
    }
    for group in policies::group_opencode_candidates(opencode) {
        if let Some(merged) = policies::merge_opencode_components(&group) {
            by_key.insert(aggregate_key(&merged), merged);
        }
    }
    // `suppressCandidates` per provider, over the first pass's rows.
    let rows: Vec<LimitProvider> = by_key.into_values().collect();
    let mut suppressed = vec![false; rows.len()];
    let mut seen_providers: Vec<&str> = Vec::new();
    for row in &rows {
        if seen_providers.contains(&row.provider.as_str()) {
            continue;
        }
        seen_providers.push(&row.provider);
        let indexes: Vec<usize> = (0..rows.len()).filter(|i| rows[*i].provider == row.provider).collect();
        let group: Vec<&LimitProvider> = indexes.iter().map(|i| &rows[*i]).collect();
        for hit in policies::suppress_candidates(&row.provider, &group, multi.contains(&row.provider)) {
            suppressed[indexes[hit]] = true;
        }
    }
    let mut by_provider: IndexMap<String, LimitProvider> = IndexMap::new();
    for (candidate, _) in rows.into_iter().zip(suppressed).filter(|(_, s)| !s) {
        let multi_account = multi.contains(&candidate.provider);
        let known_account =
            !candidate.account_key.is_empty() && (multi_account || policies::preserve_stale_account(&candidate));
        // A keyless row says nothing once its lane has a configured account.
        if multi_account && candidate.account_key.is_empty() && configured_lanes.contains(&freshness_lane(&candidate)) {
            continue;
        }
        let freshness = freshness_key(&candidate);
        let has_fresh = fresh_observed.contains(&freshness);
        if !known_account && candidate.stale && has_fresh {
            continue;
        }
        let configured_set = if has_fresh { &fresh_configured } else { &configured_providers };
        if !known_account && !configured(&candidate) && configured_set.contains(&freshness) {
            continue;
        }
        let ck = collapse_key(&candidate, multi_account);
        let current = by_provider.get(&ck).cloned();
        let best = pick_better_provider(current, candidate, multi_account);
        by_provider.insert(ck, best);
    }
    let label = |p: &LimitProvider| {
        [&p.account_email, &p.account_name, &p.account_label, &p.account_key]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_default()
    };
    let mut providers: Vec<LimitProvider> = by_provider.into_values().collect();
    providers.sort_by(|a, b| {
        tm_core::projects::locale_cmp(&a.provider, &b.provider)
            .then_with(|| tm_core::projects::locale_cmp(&label(a), &label(b)))
    });
    LimitsSummary {
        multi_account_providers: Vec::new(),
        updated_at: Some(crate::normalize::iso(now_ms)),
        refresh_ms: DEFAULT_LIMITS_REFRESH_MS,
        providers,
    }
}

/// `aggregateLimits` JSON: every aggregated row carries `stale` (tm-core
/// omits `false`), and the summary carries only `updatedAt` and `providers`.
pub fn aggregate_limits_value(devices: &[DeviceLimits], stale_after_ms: u64, now_ms: i64) -> Value {
    let summary = aggregate_limits(devices, stale_after_ms, now_ms);
    let providers: Vec<Value> = summary
        .providers
        .iter()
        .map(|p| {
            let mut row = p.to_value();
            if row.get("stale").is_none() {
                row["stale"] = Value::Bool(false);
            }
            crate::record::js_normalize_numbers(&mut row);
            row
        })
        .collect();
    serde_json::json!({ "updatedAt": summary.updated_at, "providers": providers })
}

/// `projectLimitPlanLabels(snapshot, presentation)`: the shared Antigravity
/// plan labels, applied on read to the snapshot's and each device's limits.
pub fn project_limit_plan_labels(snapshot: &mut Value, presentation: Option<&Value>) {
    let Some(labels) = presentation.and_then(|p| p.pointer("/antigravity/planLabels")).and_then(Value::as_object)
    else {
        return;
    };
    let apply = |record: &mut Value| {
        for row in record.pointer_mut("/limits/providers").and_then(Value::as_array_mut).into_iter().flatten() {
            let s = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let key = s("accountKey");
            if s("provider") != "antigravity" || s("source") != "cli" || key.is_empty() {
                continue;
            }
            if let Some(label) = labels.get(&key) {
                row["planLabel"] = label.clone();
            }
        }
    };
    apply(snapshot);
    for device in snapshot.get_mut("devices").and_then(Value::as_array_mut).into_iter().flatten() {
        apply(device);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn device(id: &str, providers: Value) -> DeviceLimits {
        DeviceLimits {
            device_id: id.into(),
            limits: normalize_limits_summary(&json!({ "providers": providers })),
            stale: false,
            sync_upload_interval_ms: None,
        }
    }

    fn at(text: &str) -> i64 {
        crate::normalize::timestamp_ms(Some(&json!(text)))
    }

    #[test]
    fn freshest_reading_per_account_wins_and_keys_stay_apart() {
        let row = |key: &str, pct: i64, at: &str| json!({"provider": "codex", "accountKey": key, "status": "ok", "updatedAt": at, "windows": [{"kind": "weekly", "remainingPercent": pct}]});
        let a =
            device("mac", json!([row("p", 18, "2026-07-24T10:00:00.000Z"), row("t", 72, "2026-07-24T10:01:00.000Z")]));
        let b =
            device("desk", json!([row("p", 48, "2026-07-24T10:04:00.000Z"), row("t", 82, "2026-07-24T10:05:00.000Z")]));
        let summary = normalize_limits_summary(&json!({"multiAccountProviders": ["codex"]}));
        let (mut a, mut b) = (a, b);
        a.limits.multi_account_providers = summary.multi_account_providers.clone();
        b.limits.multi_account_providers = summary.multi_account_providers;
        let agg = aggregate_limits_value(&[a, b], 0, at("2026-07-24T10:06:00Z"));
        let rows = agg["providers"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r["sourceDeviceId"] == "desk" && r["stale"] == false));
    }

    #[test]
    fn setup_only_row_does_not_hide_another_devices_stale_quota() {
        let quota = device(
            "mac",
            json!([{"provider": "claude", "accountKey": "k", "status": "ok", "updatedAt": "2026-07-24T08:00:00.000Z",
                "windows": [{"kind": "weekly", "usedPercent": 40}]}]),
        );
        let setup = device(
            "desk",
            json!([{"provider": "claude", "status": "notConfigured", "updatedAt": "2026-07-24T10:05:00.000Z"}]),
        );
        let agg = aggregate_limits(&[quota, setup], 0, at("2026-07-24T10:06:00Z"));
        assert_eq!(agg.providers.len(), 1);
        assert_eq!(agg.providers[0].source_device_id, "mac");
        assert!(agg.providers[0].stale);
    }

    #[test]
    fn credential_less_runtime_keeps_gui_accounts() {
        let existing = json!({"agentRuntime": "electron-widget", "limits": {"providers": [
            {"provider": "deepseek", "accountKey": "acct", "status": "ok"}]}});
        let incoming = json!({"agentRuntime": "headless-agent", "limits": {"providers": [
            {"provider": "deepseek", "status": "notConfigured"}]}});
        let merged = merge_device_limits(&existing, &incoming);
        assert_eq!(merged.providers.len(), 1);
        assert_eq!(merged.providers[0].account_key, "acct");
        let same_runtime = json!({"agentRuntime": "electron-widget", "limits": incoming["limits"].clone()});
        assert_eq!(merge_device_limits(&existing, &same_runtime).providers[0].status, LimitStatus::NotConfigured);
    }

    #[test]
    fn plan_labels_project_onto_antigravity_cli_rows() {
        let mut snapshot = json!({"limits": {"providers": [{"provider": "antigravity", "source": "cli", "accountKey": "a"}]},
            "devices": [{"limits": {"providers": [{"provider": "antigravity", "source": "web", "accountKey": "a"}]}}]});
        project_limit_plan_labels(&mut snapshot, Some(&json!({"antigravity": {"planLabels": {"a": "Pro"}}})));
        assert_eq!(snapshot["limits"]["providers"][0]["planLabel"], "Pro");
        assert!(snapshot["devices"][0]["limits"]["providers"][0].get("planLabel").is_none());
    }

    fn keys_of(rows: &[Value], now: &str) -> Vec<String> {
        let devices: Vec<DeviceLimits> =
            rows.iter().enumerate().map(|(i, row)| device(&i.to_string(), json!([row]))).collect();
        let mut keys: Vec<String> =
            aggregate_limits(&devices, 0, at(now)).providers.into_iter().map(|p| p.account_key).collect();
        keys.sort();
        keys
    }

    #[test]
    fn minimax_drops_a_keyless_sentinel_once_a_keyed_identity_exists() {
        let api_key = format!("sha256:{}", "c".repeat(64));
        let rows = [
            json!({"provider": "minimax", "source": "api", "accountKey": api_key, "status": "ok", "region": "cn", "windows": []}),
            json!({"provider": "minimax", "status": "unavailable", "windows": []}),
        ];
        assert_eq!(keys_of(&rows, "2026-07-24T10:00:00Z"), [api_key]);
    }

    #[test]
    fn qoder_hides_only_a_uniquely_matched_cookie_alias() {
        let now = "2026-11-20T10:00:00.000Z";
        let base = json!({"provider": "qoder", "source": "web", "region": "global", "status": "ok", "updatedAt": now, "windows": []});
        let with = |extra: Value| {
            let mut row = base.clone();
            for (k, v) in extra.as_object().unwrap() {
                row[k] = v.clone();
            }
            row
        };
        let fallback = with(json!({"accountKey": "cookie"}));
        let portable =
            with(json!({"accountKey": "portable", "accountKeyPortable": true, "accountKeyAliases": ["cookie"]}));
        assert_eq!(keys_of(&[fallback.clone(), fallback.clone()], now), ["cookie"]);
        let cn = with(json!({"accountKey": "cookie", "region": "cn"}));
        assert_eq!(keys_of(&[fallback.clone(), cn], now), ["cookie", "cookie"]);
        assert_eq!(keys_of(&[fallback.clone(), portable.clone()], now), ["portable"]);
        let mut portable_cn = portable.clone();
        portable_cn["region"] = json!("cn");
        assert_eq!(keys_of(&[fallback.clone(), portable_cn], now), ["cookie", "portable"]);
        let mut another = portable.clone();
        another["accountKey"] = json!("another");
        assert_eq!(keys_of(&[fallback.clone(), portable.clone(), another], now), ["another", "cookie", "portable"]);
        let slot = "sha256:c325fbf2f2b9a182e7edbdf6f2163efde2b6b8c460a7c93bcc607c8cf31a5b52";
        let unresolved = with(json!({"accountKey": slot}));
        assert_eq!(keys_of(&[unresolved.clone(), unresolved.clone()], now), [slot, slot]);
        let mut claims = portable.clone();
        claims["accountKeyAliases"] = json!([slot]);
        assert_eq!(keys_of(&[unresolved, claims], now), ["portable", slot]);
    }

    #[test]
    fn qoder_retains_aliases_across_readings_of_one_account() {
        let now = "2026-11-20T10:00:00.000Z";
        let older = "2026-11-20T09:00:00.000Z";
        let row = |key: &str, extra: Value, at: &str| {
            let mut r = json!({"provider": "qoder", "source": "web", "region": "global", "status": "ok",
                "updatedAt": at, "windows": [], "accountKey": key});
            for (k, v) in extra.as_object().unwrap() {
                r[k] = v.clone();
            }
            r
        };
        let devices: Vec<DeviceLimits> = [
            row("portable", json!({"accountKeyPortable": true, "accountKeyAliases": ["cookie-1"]}), older),
            row("portable", json!({"accountKeyPortable": true, "accountKeyAliases": ["cookie-2"]}), now),
            row("cookie-1", json!({}), older),
        ]
        .iter()
        .enumerate()
        .map(|(i, r)| device(&i.to_string(), json!([r])))
        .collect();
        let providers = aggregate_limits(&devices, 0, at(now)).providers;
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].account_key, "portable");
        assert_eq!(providers[0].account_key_aliases, ["cookie-1", "cookie-2"]);
        assert_eq!(providers[0].source_device_id, "1");
    }

    #[test]
    fn opencode_merges_complementary_components_for_one_account() {
        let remote = device(
            "remote-device",
            json!([{"provider": "opencode", "accountKey": "sha256:shared", "webAccountKey": "sha256:shared",
                "status": "ok", "source": "web", "updatedAt": "2026-08-09T08:01:00.000Z",
                "windows": [{"kind": "session", "source": "local", "usedPercent": 40},
                    {"kind": "weekly", "source": "web", "usedPercent": 20}], "balanceUsd": 4}]),
        );
        let local = device(
            "local-device",
            json!([{"provider": "opencode", "accountKey": "sha256:shared", "webAccountKey": "sha256:shared",
                "status": "ok", "source": "web", "updatedAt": "2026-08-09T08:02:00.000Z",
                "windows": [{"kind": "weekly", "source": "web", "usedPercent": 10}], "balanceUsd": 5}]),
        );
        let agg = aggregate_limits(&[remote, local], 0, at("2026-08-09T08:03:00.000Z"));
        assert_eq!(agg.providers.len(), 1);
        let p = &agg.providers[0];
        assert_eq!(p.balance_usd, Some(5.0));
        let remaining = |kind: &str| {
            p.windows.iter().find(|w| w.kind.as_str() == kind).and_then(|w| w.remaining_percent).unwrap_or(-1.0)
        };
        assert_eq!(remaining("session"), 60.0);
        assert_eq!(remaining("weekly"), 90.0);
        assert_eq!(p.source, "local");
    }

    #[test]
    fn opencode_components_resolve_independently_of_device_order() {
        let newer = device(
            "newer-device",
            json!([{"provider": "opencode", "accountKey": "sha256:shared", "status": "ok", "source": "web",
                "updatedAt": "2026-08-09T08:02:00.000Z",
                "windows": [{"kind": "session", "source": "web", "usedPercent": 30},
                    {"kind": "weekly", "source": "web", "usedPercent": 40}]}]),
        );
        let older = device(
            "older-device",
            json!([{"provider": "opencode", "accountKey": "sha256:shared", "status": "ok", "source": "web",
                "updatedAt": "2026-08-09T08:01:00.000Z",
                "windows": [{"kind": "session", "source": "web", "usedPercent": 10},
                    {"kind": "weekly", "source": "web", "usedPercent": 20},
                    {"kind": "monthly", "source": "web", "usedPercent": 50}]}]),
        );
        let now = at("2026-08-09T08:03:00.000Z");
        let forward = aggregate_limits_value(&[newer.clone(), older.clone()], 0, now);
        let reverse = aggregate_limits_value(&[older, newer], 0, now);
        let used: Vec<(String, f64)> = forward["providers"][0]["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (w["kind"].as_str().unwrap().to_string(), w["usedPercent"].as_f64().unwrap()))
            .collect();
        assert_eq!(used, [("session".into(), 30.0), ("weekly".into(), 40.0), ("billing".into(), 50.0)]);
        assert_eq!(forward["providers"][0]["sourceDeviceId"], "newer-device");
        assert_eq!(forward, reverse);
    }
}
