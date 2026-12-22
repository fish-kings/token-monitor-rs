//! Shared sync content: model aliases, custom pricing and limit account
//! presentation documents, plus the session-title policy.
//!
//! Ports the pure half of upstream `src/shared/syncContent.js`
//! (`normalizeSharedSyncValue`, `nextSharedSyncDocument`, title policy
//! helpers). The negotiator that talks to a Hub is in
//! `client::content`. Pure: shared with the Hub server.

use std::collections::HashSet;

use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

/// `SHARED_SYNC_KINDS`.
pub const SHARED_SYNC_KINDS: [&str; 3] = ["modelAliases", "customPricing", "limitAccountPresentation"];
const RATE_KEYS: [&str; 5] = ["inputPerM", "outputPerM", "cacheReadPerM", "cacheWritePerM", "cacheWrite1hPerM"];
const MAX_ENTRIES: usize = 4096;
const MAX_MODEL_LENGTH: usize = 256;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// A refused write (`error.code`: `bad_request`, `stale_write`,
/// `title_owner_changed`, or an internal exhaustion).
#[derive(Debug, Clone, PartialEq)]
pub struct ContentError {
    pub code: &'static str,
    pub message: String,
    /// `error.current` for `stale_write`.
    pub current: Option<Value>,
}

impl std::fmt::Display for ContentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ContentError {}

fn bad(message: impl Into<String>) -> ContentError {
    ContentError { code: "bad_request", message: message.into(), current: None }
}

fn internal(message: &str) -> ContentError {
    ContentError { code: "internal", message: message.into(), current: None }
}

fn only_keys<'a>(value: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>, ContentError> {
    match value.as_object() {
        Some(map) if map.keys().all(|k| keys.contains(&k.as_str())) => Ok(map),
        _ => Err(bad(format!("expected an object containing only {}", keys.join(", ")))),
    }
}

fn model_text(value: &Value) -> Result<String, ContentError> {
    match value.as_str().map(str::trim) {
        Some(t) if !t.is_empty() && t.encode_utf16().count() <= MAX_MODEL_LENGTH => Ok(t.to_string()),
        _ => Err(bad(format!("model names must be non-empty strings of at most {MAX_MODEL_LENGTH} characters"))),
    }
}

/// `aliasKey`.
pub fn alias_key(value: &str) -> String {
    let mut out = String::new();
    for c in value.to_lowercase().chars() {
        let c = if c == '.' || c == '_' || c.is_whitespace() { '-' } else { c };
        if c == '-' && out.ends_with('-') {
            continue;
        }
        out.push(c);
    }
    out.trim_matches('-').to_string()
}

fn is_email_name(raw: &str) -> bool {
    let Some((local, domain)) = raw.split_once('@') else { return false };
    let local_ok =
        !local.is_empty() && local.chars().all(|c| c.is_alphanumeric() || "!#$%&'*+/=?^_`{|}~.-".contains(c));
    let domain_ok = !domain.is_empty() && domain.chars().all(|c| c.is_alphanumeric() || c == '.' || c == '-');
    local_ok && domain_ok
}

fn has_url_scheme(raw: &str) -> bool {
    let lower: String = raw.nfkc().collect::<String>().to_lowercase();
    lower.match_indices("://").any(|(i, _)| {
        let head = &lower[..i];
        let scheme: String =
            head.chars().rev().take_while(|c| c.is_ascii_alphanumeric() || "+.-".contains(*c)).collect();
        scheme.chars().any(|c| c.is_ascii_alphabetic())
    })
}

/// `normalizeAccountDisplayName` (`limits/core.js`).
pub fn normalize_account_display_name(value: &str) -> String {
    let raw: String = value.trim().nfc().collect();
    if raw.is_empty() || raw.encode_utf16().count() > 256 || has_url_scheme(&raw) {
        return String::new();
    }
    if raw.contains('@') {
        return if is_email_name(&raw) && raw.chars().count() <= 64 { raw } else { String::new() };
    }
    let kept: String = raw.chars().filter(|c| c.is_alphanumeric() || " +._-".contains(*c) || is_mark(*c)).collect();
    let clean = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    if !clean.is_empty() && clean.chars().count() <= 32 { clean } else { String::new() }
}

/// `\p{M}`: any combining mark (General_Category = Mark).
fn is_mark(c: char) -> bool {
    unicode_normalization::char::is_combining_mark(c)
}

fn js_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn normalize_presentation(value: &Value) -> Result<Value, ContentError> {
    let ids: Vec<&str> = tm_core::limits::catalog::provider_ids().collect();
    let map = value.as_object().filter(|m| m.len() <= ids.len()).ok_or_else(|| bad("invalid account presentation"))?;
    let valid_key = |k: &str| !k.is_empty() && k.encode_utf16().count() <= 256 && k.trim() == k;
    let mut entries: Vec<(&String, &Value)> = map.iter().collect();
    entries.sort_by(|a, b| js_cmp(a.0, b.0));
    let mut out = Map::new();
    for (id, group) in entries {
        if !ids.contains(&id.as_str()) {
            return Err(bad("unknown provider"));
        }
        let allowed: &[&str] =
            if id == "antigravity" { &["labels", "order", "planLabels"] } else { &["labels", "order"] };
        let g = only_keys(group, allowed)?;
        let order =
            g.get("order").and_then(Value::as_array).ok_or_else(|| bad("invalid account presentation order"))?;
        let keys: Vec<&str> = order.iter().filter_map(Value::as_str).collect();
        if order.len() > 200
            || keys.len() != order.len()
            || !keys.iter().all(|k| valid_key(k))
            || keys.iter().collect::<HashSet<_>>().len() != keys.len()
        {
            return Err(bad("invalid account presentation order"));
        }
        let normalize_labels = |labels: Option<&Value>, plan: bool| -> Result<Map<String, Value>, ContentError> {
            let labels = labels
                .and_then(Value::as_object)
                .filter(|l| l.len() <= 200)
                .ok_or_else(|| bad("invalid account presentation labels"))?;
            labels
                .iter()
                .map(|(key, label)| {
                    let text = label.as_str().filter(|l| valid_key(key) && l.encode_utf16().count() <= 256);
                    let text = text.ok_or_else(|| bad("invalid account label"))?;
                    let clean = if plan {
                        tm_core::limits::model::normalize_limit_provider(
                            &json!({ "provider": id, "accountLabel": text }),
                        )
                        .map(|p| p.account_label)
                        .unwrap_or_default()
                    } else {
                        normalize_account_display_name(text)
                    };
                    if !text.trim().is_empty() && clean.is_empty() {
                        return Err(bad("invalid account label"));
                    }
                    Ok((key.clone(), Value::String(clean)))
                })
                .collect()
        };
        let labels = normalize_labels(g.get("labels"), false)?;
        let plan = if g.contains_key("planLabels") { normalize_labels(g.get("planLabels"), true)? } else { Map::new() };
        let mut entry = json!({ "labels": labels, "order": order });
        if !plan.is_empty() {
            entry["planLabels"] = Value::Object(plan);
        }
        out.insert(id.clone(), entry);
    }
    Ok(Value::Object(out))
}

/// `normalizeSharedSyncValue`: refuses malformed replacements.
pub fn normalize_shared_sync_value(kind: &str, value: &Value) -> Result<Value, ContentError> {
    match kind {
        "limitAccountPresentation" => normalize_presentation(value),
        "modelAliases" => {
            let map = only_keys(value, &["modelAliases", "modelAliasGrouping"])?;
            let aliases = map.get("modelAliases").and_then(Value::as_object);
            let grouping = map.get("modelAliasGrouping").and_then(Value::as_str);
            let (Some(aliases), Some(grouping)) =
                (aliases, grouping.filter(|g| ["off", "duplicates", "prefix"].contains(g)))
            else {
                return Err(bad("modelAliases must be a map and modelAliasGrouping must be off, duplicates or prefix"));
            };
            if aliases.len() > MAX_ENTRIES {
                return Err(bad("too many model aliases"));
            }
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for (source, target) in aliases {
                let alias = model_text(&Value::String(source.clone()))?;
                let canonical = model_text(target)?;
                let key = alias_key(&alias);
                if key.is_empty() || key == alias_key(&canonical) || !seen.insert(key) {
                    return Err(bad("duplicate or self-referencing model alias"));
                }
                out.push((alias, Value::String(canonical)));
            }
            out.sort_by(|a, b| js_cmp(&a.0, &b.0));
            Ok(json!({ "modelAliases": out.into_iter().collect::<Map<_, _>>(), "modelAliasGrouping": grouping }))
        }
        "customPricing" => {
            let list = value.as_array().filter(|l| l.len() <= MAX_ENTRIES);
            let list = list.ok_or_else(|| bad("customPricing must be a bounded array"))?;
            let mut keys = vec!["modelId"];
            keys.extend(RATE_KEYS);
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for raw in list {
                let raw = only_keys(raw, &keys)?;
                let model = model_text(raw.get("modelId").unwrap_or(&Value::Null))?;
                if !seen.insert(model.clone()) {
                    return Err(bad("duplicate custom pricing model"));
                }
                let mut entry = Map::new();
                entry.insert("modelId".into(), Value::String(model.clone()));
                for key in RATE_KEYS {
                    match raw.get(key) {
                        None | Some(Value::Null) => continue,
                        Some(Value::String(s)) if s.is_empty() => continue,
                        Some(Value::Number(n)) if n.as_f64().is_some_and(|f| f.is_finite() && f >= 0.0) => {
                            entry.insert(key.into(), Value::Number(n.clone()));
                        }
                        _ => return Err(bad(format!("invalid {key}"))),
                    }
                }
                if !entry.contains_key("inputPerM") && !entry.contains_key("outputPerM") {
                    return Err(bad("custom pricing needs an input or output rate"));
                }
                out.push((model, Value::Object(entry)));
            }
            out.sort_by(|a, b| js_cmp(&a.0, &b.0));
            Ok(Value::Array(out.into_iter().map(|(_, v)| v).collect()))
        }
        _ => Err(bad("unknown shared settings kind")),
    }
}

/// `emptySharedSyncDocument`.
pub fn empty_shared_sync_document() -> Value {
    json!({ "version": 1, "revision": 0, "updatedAt": "", "value": null })
}

fn safe_int(value: Option<&Value>) -> Option<i64> {
    let v = value?;
    v.as_i64()
        .or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
        .filter(|i| i.abs() <= MAX_SAFE_INTEGER)
}

/// `nextSharedSyncDocument(kind, stored, payload)` at ISO time `now`.
pub fn next_shared_sync_document(
    kind: &str,
    stored: &Value,
    payload: &Value,
    now: &str,
) -> Result<Value, ContentError> {
    let map = only_keys(payload, &["baseRevision", "value"])?;
    let base = safe_int(map.get("baseRevision")).filter(|b| *b >= 0);
    let base = base.ok_or_else(|| bad("baseRevision must be a non-negative integer"))?;
    let value = normalize_shared_sync_value(kind, map.get("value").unwrap_or(&Value::Null))?;
    let revision = safe_int(stored.get("revision")).unwrap_or(0);
    if base != revision {
        return Err(ContentError { code: "stale_write", message: "stale_write".into(), current: Some(stored.clone()) });
    }
    if revision >= MAX_SAFE_INTEGER {
        return Err(internal("shared settings revision exhausted"));
    }
    Ok(json!({ "version": 1, "revision": revision + 1, "updatedAt": now, "value": value }))
}

/// `syncContentCapability`: the `GET /api/sync/content` answer.
pub fn sync_content_capability(enabled: bool) -> Value {
    json!({ "ok": true, "version": 1, "sessionTitles": { "enabled": enabled, "scopedCleanup": true }, "sharedSettings": true })
}

/// `syncSessionTitlesEnabled` for an env/config value.
pub fn sync_session_titles_enabled(value: &Value) -> bool {
    match value {
        Value::Bool(b) => *b,
        Value::Null => false,
        other => {
            let s = crate::delta::js_string(other).trim().to_lowercase();
            let s = if other.as_f64() == Some(0.0) { "0".into() } else { s };
            ["1", "true", "yes", "on"].contains(&s.as_str())
        }
    }
}

/// `normalizeTitlePolicy`.
pub fn normalize_title_policy(policy: Option<&Value>) -> Value {
    let enabled = policy.and_then(|p| p.get("enabled")) == Some(&Value::Bool(true));
    let generation = safe_int(policy.and_then(|p| p.get("generation"))).filter(|g| *g >= 0).unwrap_or(0);
    json!({ "enabled": enabled, "generation": generation })
}

/// `nextTitlePolicy`.
pub fn next_title_policy(policy: Option<&Value>, enabled: bool) -> Result<Value, ContentError> {
    let previous = normalize_title_policy(policy);
    if enabled && previous["enabled"] == true {
        return Ok(previous);
    }
    let generation = previous["generation"].as_i64().unwrap_or(0);
    if generation >= MAX_SAFE_INTEGER {
        return Err(internal("session title generation exhausted"));
    }
    Ok(json!({ "enabled": enabled, "generation": generation + 1 }))
}

/// `validTitleOwner`: a v4 UUID in lowercase.
pub fn valid_title_owner(value: Option<&Value>) -> bool {
    let Some(s) = value.and_then(Value::as_str) else { return false };
    let parts: Vec<&str> = s.split('-').collect();
    let hex = |p: &str, n: usize| p.len() == n && p.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    parts.len() == 5
        && hex(parts[0], 8)
        && hex(parts[1], 4)
        && hex(parts[2], 4)
        && parts[2].starts_with('4')
        && hex(parts[3], 4)
        && parts[3].starts_with(['8', '9', 'a', 'b'])
        && hex(parts[4], 12)
}

/// `suspendTitlePolicy`.
pub fn suspend_title_policy(policy: Option<&Value>) -> Result<Value, ContentError> {
    let mut next = next_title_policy(policy, false)?;
    if let Some(owner) = policy.and_then(|p| p.get("owner")).filter(|o| valid_title_owner(Some(o))) {
        next["owner"] = owner.clone();
    }
    Ok(next)
}

/// `parseTitlePolicyRequest`: `(enabled, owner, claim)`.
pub fn parse_title_policy_request(payload: &Value) -> Result<(bool, Option<String>, bool), ContentError> {
    let map = only_keys(payload, &["enabled", "owner", "claim"])?;
    let enabled = map.get("enabled").and_then(Value::as_bool);
    let owner = map.get("owner");
    let claim = map.get("claim");
    let invalid = || bad("invalid title policy");
    let enabled = enabled.ok_or_else(invalid)?;
    if owner.is_some() && !valid_title_owner(owner) {
        return Err(invalid());
    }
    if let Some(c) = claim
        && (c != &Value::Bool(true) || owner.is_none() || !enabled)
    {
        return Err(invalid());
    }
    Ok((enabled, owner.and_then(Value::as_str).map(String::from), claim.is_some()))
}

/// A parsed `PUT /api/sync/titles/:deviceId` body
/// ([`parse_title_policy_request`] as a struct).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitlePolicyRequest {
    pub enabled: bool,
    pub owner: Option<String>,
    pub claim: bool,
}

impl TitlePolicyRequest {
    /// `parseTitlePolicyRequest`.
    pub fn parse(payload: &Value) -> Result<Self, ContentError> {
        let (enabled, owner, claim) = parse_title_policy_request(payload)?;
        Ok(Self { enabled, owner, claim })
    }

    /// `updateTitlePolicy(previous, request)`.
    pub fn apply(&self, previous: Option<&Value>) -> Result<(Value, bool), ContentError> {
        update_title_policy(previous, self.enabled, self.owner.as_deref(), self.claim)
    }
}

/// `updateTitlePolicy`: `(current, changed)`.
pub fn update_title_policy(
    previous: Option<&Value>,
    enabled: bool,
    owner: Option<&str>,
    claim: bool,
) -> Result<(Value, bool), ContentError> {
    let current = normalize_title_policy(previous);
    let prev_owner = previous.and_then(|p| p.get("owner")).and_then(Value::as_str);
    if owner.is_some() && !enabled && prev_owner != owner {
        return Ok((current, false));
    }
    if owner.is_some() && enabled && !claim && prev_owner != owner {
        return Err(ContentError {
            code: "title_owner_changed",
            message: "title policy ownership changed".into(),
            current: None,
        });
    }
    if enabled && current["enabled"] == true && (owner.is_none() || prev_owner == owner) {
        return Ok((previous.cloned().unwrap_or(current), false));
    }
    let mut disabled = current.clone();
    disabled["enabled"] = json!(false);
    let mut next = next_title_policy(Some(&disabled), enabled)?;
    if let (Some(owner), true) = (owner, enabled) {
        next["owner"] = json!(owner);
    }
    Ok((next, true))
}

/// `acceptsSessionTitles`.
pub fn accepts_session_titles(server_enabled: bool, policy: Option<&Value>, generation: Option<i64>) -> bool {
    let current = normalize_title_policy(policy);
    server_enabled && current["enabled"] == true && generation.is_some() && generation == current["generation"].as_i64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_aliases_are_validated_and_sorted() {
        let v = normalize_shared_sync_value(
            "modelAliases",
            &json!({ "modelAliases": { " zeta ": "gpt-5", "Alpha.Model": "claude-4" }, "modelAliasGrouping": "prefix" }),
        )
        .expect("aliases");
        let keys: Vec<&String> = v["modelAliases"].as_object().expect("map").keys().collect();
        assert_eq!(keys, ["Alpha.Model", "zeta"]);
        assert!(
            normalize_shared_sync_value(
                "modelAliases",
                &json!({ "modelAliases": { "gpt.5": "gpt-5" }, "modelAliasGrouping": "off" })
            )
            .is_err()
        );
        assert!(
            normalize_shared_sync_value("modelAliases", &json!({ "modelAliases": {}, "modelAliasGrouping": "x" }))
                .is_err()
        );
        assert!(
            normalize_shared_sync_value(
                "modelAliases",
                &json!({ "modelAliases": {}, "modelAliasGrouping": "off", "x": 1 })
            )
            .is_err()
        );
        assert_eq!(alias_key("  A_b..C  "), "a-b-c");
    }

    #[test]
    fn custom_pricing_rules() {
        let v = normalize_shared_sync_value(
            "customPricing",
            &json!([{ "modelId": "b", "inputPerM": 1, "outputPerM": "" }, { "modelId": "a", "outputPerM": 0 }]),
        )
        .expect("pricing");
        assert_eq!(v, json!([{ "modelId": "a", "outputPerM": 0 }, { "modelId": "b", "inputPerM": 1 }]));
        assert!(
            normalize_shared_sync_value("customPricing", &json!([{ "modelId": "a", "cacheReadPerM": 1 }])).is_err()
        );
        assert!(normalize_shared_sync_value("customPricing", &json!([{ "modelId": "a", "inputPerM": -1 }])).is_err());
        assert!(
            normalize_shared_sync_value(
                "customPricing",
                &json!([{ "modelId": "a", "inputPerM": 1 }, { "modelId": "a", "inputPerM": 2 }])
            )
            .is_err()
        );
        assert!(normalize_shared_sync_value("other", &json!(null)).is_err());
    }

    #[test]
    fn account_presentation_rules() {
        let v = normalize_shared_sync_value(
            "limitAccountPresentation",
            &json!({ "codex": { "labels": { "acc1": "Work  Account!" }, "order": ["acc1"] } }),
        )
        .expect("presentation");
        assert_eq!(v["codex"]["labels"]["acc1"], "Work Account");
        assert!(
            normalize_shared_sync_value("limitAccountPresentation", &json!({ "nope": { "labels": {}, "order": [] } }))
                .is_err()
        );
        assert!(
            normalize_shared_sync_value(
                "limitAccountPresentation",
                &json!({ "codex": { "labels": {}, "order": ["a", "a"] } })
            )
            .is_err()
        );
        assert!(
            normalize_shared_sync_value(
                "limitAccountPresentation",
                &json!({ "codex": { "labels": { "a": "https://x.y" }, "order": [] } })
            )
            .is_err()
        );
        assert_eq!(normalize_account_display_name("me@example.com"), "me@example.com");
    }

    #[test]
    fn documents_require_the_current_revision() {
        let stored = empty_shared_sync_document();
        let payload = json!({ "baseRevision": 0, "value": [] });
        let next =
            next_shared_sync_document("customPricing", &stored, &payload, "2026-01-01T00:00:00.000Z").expect("next");
        assert_eq!(next["revision"], 1);
        let err = next_shared_sync_document("customPricing", &next, &payload, "t").unwrap_err();
        assert_eq!(err.code, "stale_write");
        assert_eq!(err.current, Some(next));
        assert_eq!(
            next_shared_sync_document("customPricing", &stored, &json!({ "baseRevision": -1, "value": [] }), "t")
                .unwrap_err()
                .code,
            "bad_request"
        );
    }

    #[test]
    fn title_policy_generations() {
        assert_eq!(sync_content_capability(true)["sessionTitles"]["enabled"], true);
        assert!(sync_session_titles_enabled(&json!("YES")));
        assert!(!sync_session_titles_enabled(&json!(0)));
        let on = next_title_policy(None, true).expect("on");
        assert_eq!(on, json!({ "enabled": true, "generation": 1 }));
        assert_eq!(next_title_policy(Some(&on), true).expect("same"), on);
        assert_eq!(next_title_policy(Some(&on), false).expect("off")["generation"], 2);
        assert!(accepts_session_titles(true, Some(&on), Some(1)));
        assert!(!accepts_session_titles(true, Some(&on), Some(2)));
        assert!(!accepts_session_titles(false, Some(&on), Some(1)));
        let owner = "123e4567-e89b-42d3-a456-426614174000";
        assert!(valid_title_owner(Some(&json!(owner))));
        assert!(!valid_title_owner(Some(&json!("123e4567-e89b-12d3-a456-426614174000"))));
        let (claimed, changed) = update_title_policy(Some(&on), true, Some(owner), true).expect("claim");
        assert!(changed);
        assert_eq!(claimed["owner"], owner);
        assert_eq!(claimed["generation"], 2);
        assert_eq!(
            update_title_policy(Some(&claimed), true, Some("other"), false).unwrap_err().code,
            "title_owner_changed"
        );
        let (kept, changed) = update_title_policy(Some(&claimed), false, Some("other"), false).expect("foreign off");
        assert!(!changed);
        assert_eq!(kept["enabled"], true);
        assert_eq!(suspend_title_policy(Some(&claimed)).expect("suspend")["owner"], owner);
        assert_eq!(
            parse_title_policy_request(&json!({ "enabled": true, "owner": owner, "claim": true })).expect("req"),
            (true, Some(owner.into()), true)
        );
        assert!(parse_title_policy_request(&json!({ "enabled": false, "owner": owner, "claim": true })).is_err());
        let request =
            TitlePolicyRequest::parse(&json!({ "enabled": true, "owner": owner, "claim": true })).expect("req");
        assert_eq!(request.apply(Some(&on)).expect("apply"), (claimed, true));
        assert!(is_mark('\u{0903}'), "spacing marks are combining marks too");
    }
}
