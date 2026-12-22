//! Shared sync content on the Hub — the server half of upstream
//! `src/shared/syncContent.js`: shared settings groups (model aliases,
//! custom pricing, account presentation) and session-title policies.

use serde_json::{Map, Value, json};

use crate::wire::json::{now_iso, safe_integer};

pub const SHARED_SYNC_KINDS: [&str; 3] = ["modelAliases", "customPricing", "limitAccountPresentation"];
const RATE_KEYS: [&str; 5] = ["inputPerM", "outputPerM", "cacheReadPerM", "cacheWritePerM", "cacheWrite1hPerM"];
const MAX_ENTRIES: usize = 4096;
const MAX_MODEL_LENGTH: usize = 256;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// A rejected shared-content operation.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentError {
    /// `400 bad_request`
    BadRequest(String),
    /// `409 stale_write` with the current document.
    Stale(Value),
    /// `403` with the error code.
    Forbidden(&'static str, String),
}

fn bad(message: impl Into<String>) -> ContentError {
    ContentError::BadRequest(message.into())
}

fn js_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn only_keys<'a>(value: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>, ContentError> {
    match value.as_object() {
        Some(o) if o.keys().all(|k| keys.contains(&k.as_str())) => Ok(o),
        _ => Err(bad(format!("expected an object containing only {}", keys.join(", ")))),
    }
}

fn model_text(value: Option<&Value>) -> Result<String, ContentError> {
    match value.and_then(Value::as_str).map(str::trim) {
        Some(t) if !t.is_empty() && js_len(t) <= MAX_MODEL_LENGTH => Ok(t.to_string()),
        _ => Err(bad(format!("model names must be non-empty strings of at most {MAX_MODEL_LENGTH} characters"))),
    }
}

fn alias_key(value: &str) -> String {
    let lower = value.to_lowercase();
    let mut out = String::new();
    for c in lower.chars() {
        let c = if c == '.' || c == '_' || c.is_whitespace() { '-' } else { c };
        if c == '-' && out.ends_with('-') {
            continue;
        }
        out.push(c);
    }
    out.trim_matches('-').to_string()
}

fn by_key(a: &str, b: &str) -> std::cmp::Ordering {
    crate::wire::json::js_cmp(a, b)
}

/// `normalizeAccountDisplayName`
fn normalize_account_display_name(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let raw: String = value.trim().nfc().collect();
    let nfkc: String = raw.nfkc().collect();
    if raw.is_empty() || js_len(&raw) > 256 || has_scheme_link(&nfkc) {
        return String::new();
    }
    if raw.contains('@') {
        let valid = match raw.split_once('@') {
            Some((local, domain)) => {
                !local.is_empty()
                    && !domain.is_empty()
                    && local.chars().all(|c| c.is_alphanumeric() || "!#$%&'*+/=?^_`{|}~.-".contains(c))
                    && domain.chars().all(|c| c.is_alphanumeric() || ".-".contains(c))
            }
            None => false,
        };
        return if valid && raw.chars().count() <= 64 { raw } else { String::new() };
    }
    let kept: String = raw.chars().filter(|c| c.is_alphanumeric() || " +._-".contains(*c) || is_mark(*c)).collect();
    let clean = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    if !clean.is_empty() && clean.chars().count() <= 32 { clean } else { String::new() }
}

fn is_mark(c: char) -> bool {
    use unicode_normalization::char::is_combining_mark;
    is_combining_mark(c)
}

fn has_scheme_link(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.match_indices("://").any(|(i, _)| {
        let head = &lower[..i];
        let scheme: String =
            head.chars().rev().take_while(|c| c.is_ascii_alphanumeric() || "+.-".contains(*c)).collect();
        scheme.chars().last().is_some_and(|c| c.is_ascii_lowercase())
    })
}

/// `normalizeSharedSyncValue`: refuses malformed replacements.
pub fn normalize_shared_sync_value(kind: &str, value: &Value) -> Result<Value, ContentError> {
    match kind {
        "limitAccountPresentation" => {
            let groups =
                value.as_object().filter(|o| o.len() <= tm_core::limits::catalog::LIMIT_PROVIDER_CATALOG.len());
            let groups = groups.ok_or_else(|| bad("invalid account presentation"))?;
            let valid_key = |k: &Value| k.as_str().is_some_and(|k| !k.is_empty() && js_len(k) <= 256 && k.trim() == k);
            let mut entries: Vec<(&String, &Value)> = groups.iter().collect();
            entries.sort_by(|a, b| by_key(a.0, b.0));
            let mut out = Map::new();
            for (id, group) in entries {
                if !tm_core::limits::catalog::is_provider_id(id) {
                    return Err(bad("unknown provider"));
                }
                let allowed: &[&str] =
                    if id == "antigravity" { &["labels", "order", "planLabels"] } else { &["labels", "order"] };
                let g = only_keys(group, allowed)?;
                let order = g
                    .get("order")
                    .and_then(Value::as_array)
                    .ok_or_else(|| bad("invalid account presentation order"))?;
                let mut seen = std::collections::HashSet::new();
                if order.len() > 200 || !order.iter().all(valid_key) || !order.iter().all(|k| seen.insert(k.as_str())) {
                    return Err(bad("invalid account presentation order"));
                }
                let normalize_labels =
                    |labels: Option<&Value>, plan: bool| -> Result<Map<String, Value>, ContentError> {
                        let labels = labels
                            .and_then(Value::as_object)
                            .filter(|l| l.len() <= 200)
                            .ok_or_else(|| bad("invalid account presentation labels"))?;
                        let mut out = Map::new();
                        for (key, label) in labels {
                            let label_text = label.as_str().filter(|l| js_len(l) <= 256);
                            let (true, Some(label_text)) = (valid_key(&json!(key)), label_text) else {
                                return Err(bad("invalid account label"));
                            };
                            let clean = if plan {
                                tm_core::limits::model::normalize_account_label(label_text)
                            } else {
                                normalize_account_display_name(label_text)
                            };
                            if !label_text.trim().is_empty() && clean.is_empty() {
                                return Err(bad("invalid account label"));
                            }
                            out.insert(key.clone(), json!(clean));
                        }
                        Ok(out)
                    };
                let labels = normalize_labels(g.get("labels"), false)?;
                let plan_labels = if g.contains_key("planLabels") {
                    normalize_labels(g.get("planLabels"), true)?
                } else {
                    Map::new()
                };
                let mut entry = Map::new();
                entry.insert("labels".into(), Value::Object(labels));
                entry.insert("order".into(), Value::Array(order.clone()));
                if !plan_labels.is_empty() {
                    entry.insert("planLabels".into(), Value::Object(plan_labels));
                }
                out.insert(id.clone(), Value::Object(entry));
            }
            Ok(Value::Object(out))
        }
        "modelAliases" => {
            let o = only_keys(value, &["modelAliases", "modelAliasGrouping"])?;
            let aliases = o.get("modelAliases").and_then(Value::as_object);
            let grouping = o
                .get("modelAliasGrouping")
                .and_then(Value::as_str)
                .filter(|g| ["off", "duplicates", "prefix"].contains(g));
            let (Some(aliases), Some(grouping)) = (aliases, grouping) else {
                return Err(bad("modelAliases must be a map and modelAliasGrouping must be off, duplicates or prefix"));
            };
            if aliases.len() > MAX_ENTRIES {
                return Err(bad("too many model aliases"));
            }
            let mut seen = std::collections::HashSet::new();
            let mut entries = Vec::new();
            for (source, target) in aliases {
                let alias = model_text(Some(&json!(source)))?;
                let canonical = model_text(Some(target))?;
                let key = alias_key(&alias);
                if key.is_empty() || key == alias_key(&canonical) || !seen.insert(key) {
                    return Err(bad("duplicate or self-referencing model alias"));
                }
                entries.push((alias, canonical));
            }
            entries.sort_by(|a, b| by_key(&a.0, &b.0));
            let map: Map<String, Value> = entries.into_iter().map(|(a, c)| (a, json!(c))).collect();
            Ok(json!({"modelAliases": map, "modelAliasGrouping": grouping}))
        }
        "customPricing" => {
            let rows = value
                .as_array()
                .filter(|a| a.len() <= MAX_ENTRIES)
                .ok_or_else(|| bad("customPricing must be a bounded array"))?;
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            for raw in rows {
                let mut keys = vec!["modelId"];
                keys.extend(RATE_KEYS);
                let r = only_keys(raw, &keys)?;
                let model_id = model_text(r.get("modelId"))?;
                if !seen.insert(model_id.clone()) {
                    return Err(bad("duplicate custom pricing model"));
                }
                let mut entry = Map::new();
                entry.insert("modelId".into(), json!(model_id));
                for key in RATE_KEYS {
                    match r.get(key) {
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
                out.push(Value::Object(entry));
            }
            out.sort_by(|a, b| by_key(a["modelId"].as_str().unwrap_or(""), b["modelId"].as_str().unwrap_or("")));
            Ok(Value::Array(out))
        }
        _ => Err(bad("unknown shared settings kind")),
    }
}

/// `emptySharedSyncDocument`
pub fn empty_shared_sync_document() -> Value {
    json!({"version": 1, "revision": 0, "updatedAt": "", "value": null})
}

/// `nextSharedSyncDocument`: CAS on the integer revision.
pub fn next_shared_sync_document(kind: &str, stored: &Value, payload: &Value) -> Result<Value, ContentError> {
    let p = only_keys(payload, &["baseRevision", "value"])?;
    let base = safe_integer(p.get("baseRevision"))
        .filter(|b| *b >= 0)
        .ok_or_else(|| bad("baseRevision must be a non-negative integer"))?;
    let value = normalize_shared_sync_value(kind, p.get("value").unwrap_or(&Value::Null))?;
    let revision = stored.get("revision").and_then(Value::as_i64).unwrap_or(0);
    if base != revision {
        return Err(ContentError::Stale(stored.clone()));
    }
    if revision >= MAX_SAFE_INTEGER {
        return Err(bad("shared settings revision exhausted"));
    }
    Ok(json!({"version": 1, "revision": revision + 1, "updatedAt": now_iso(), "value": value}))
}

/// `syncContentCapability`
pub fn sync_content_capability(enabled: bool) -> Value {
    json!({"ok": true, "version": 1, "sessionTitles": {"enabled": enabled, "scopedCleanup": true}, "sharedSettings": true})
}

/// `syncSessionTitlesEnabled`
pub fn sync_session_titles_enabled(value: &str) -> bool {
    ["1", "true", "yes", "on"].contains(&value.trim().to_lowercase().as_str())
}

/// `normalizeTitlePolicy` → `(enabled, generation)`
pub fn normalize_title_policy(policy: Option<&Value>) -> (bool, i64) {
    let enabled = policy.and_then(|p| p.get("enabled")) == Some(&Value::Bool(true));
    let generation = safe_integer(policy.and_then(|p| p.get("generation"))).filter(|g| *g >= 0).unwrap_or(0);
    (enabled, generation)
}

fn policy(enabled: bool, generation: i64) -> Value {
    json!({"enabled": enabled, "generation": generation})
}

/// `nextTitlePolicy`
pub fn next_title_policy(previous: Option<&Value>, enabled: bool) -> Result<Value, ContentError> {
    let (was_enabled, generation) = normalize_title_policy(previous);
    if enabled && was_enabled {
        return Ok(policy(true, generation));
    }
    if generation >= MAX_SAFE_INTEGER {
        return Err(bad("session title generation exhausted"));
    }
    Ok(policy(enabled, generation + 1))
}

pub fn valid_title_owner(value: &str) -> bool {
    let parts: Vec<&str> = value.split('-').collect();
    let hex = |s: &str| s.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
    parts.len() == 5
        && parts.iter().zip([8, 4, 4, 4, 12]).all(|(p, l)| p.len() == l && hex(p))
        && parts[2].starts_with('4')
        && parts[3].starts_with(['8', '9', 'a', 'b'])
}

/// `suspendTitlePolicy`
pub fn suspend_title_policy(previous: &Value) -> Value {
    let mut next = next_title_policy(Some(previous), false).unwrap_or_else(|_| previous.clone());
    if let Some(owner) = previous.get("owner").and_then(Value::as_str).filter(|o| valid_title_owner(o)) {
        next["owner"] = json!(owner);
    }
    next
}

/// A parsed `PUT /api/sync/titles/:deviceId` body.
pub struct TitlePolicyRequest {
    pub enabled: bool,
    pub owner: Option<String>,
    pub claim: bool,
}

/// `parseTitlePolicyRequest`
pub fn parse_title_policy_request(payload: &Value) -> Result<TitlePolicyRequest, ContentError> {
    let p = only_keys(payload, &["enabled", "owner", "claim"])?;
    let invalid = || bad("invalid title policy");
    let enabled = p.get("enabled").and_then(Value::as_bool).ok_or_else(invalid)?;
    let owner = match p.get("owner") {
        None => None,
        Some(Value::String(o)) if valid_title_owner(o) => Some(o.clone()),
        Some(_) => return Err(invalid()),
    };
    let claim = match p.get("claim") {
        None => false,
        Some(Value::Bool(true)) if owner.is_some() && enabled => true,
        Some(_) => return Err(invalid()),
    };
    Ok(TitlePolicyRequest { enabled, owner, claim })
}

/// `updateTitlePolicy` → `(current, changed)`
pub fn update_title_policy(
    previous: Option<&Value>,
    request: &TitlePolicyRequest,
) -> Result<(Value, bool), ContentError> {
    let (was_enabled, generation) = normalize_title_policy(previous);
    let previous_owner = previous.and_then(|p| p.get("owner")).and_then(Value::as_str);
    let owner = request.owner.as_deref();
    if owner.is_some() && !request.enabled && previous_owner != owner {
        return Ok((policy(was_enabled, generation), false));
    }
    if owner.is_some() && request.enabled && !request.claim && previous_owner != owner {
        return Err(ContentError::Forbidden("title_owner_changed", "title policy ownership changed".into()));
    }
    if request.enabled && was_enabled && (owner.is_none() || previous_owner == owner) {
        return Ok((previous.cloned().unwrap_or_else(|| policy(was_enabled, generation)), false));
    }
    let mut next = next_title_policy(Some(&policy(false, generation)), request.enabled)?;
    if let (Some(owner), true) = (owner, request.enabled) {
        next["owner"] = json!(owner);
    }
    Ok((next, true))
}

/// `acceptsSessionTitles`
pub fn accepts_session_titles(server_enabled: bool, policy: Option<&Value>, generation: Option<&Value>) -> bool {
    let (enabled, current) = normalize_title_policy(policy);
    server_enabled && enabled && safe_integer(generation) == Some(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_documents_are_compare_and_swap() {
        let empty = empty_shared_sync_document();
        let value = json!({"modelAliases": {"b": "x", "a": "y"}, "modelAliasGrouping": "off"});
        let first =
            next_shared_sync_document("modelAliases", &empty, &json!({"baseRevision": 0, "value": value})).unwrap();
        assert_eq!(first["revision"], 1);
        assert_eq!(first["value"]["modelAliases"].as_object().unwrap().keys().next().unwrap(), "a");
        let stale = next_shared_sync_document("modelAliases", &first, &json!({"baseRevision": 0, "value": value}));
        assert!(matches!(stale, Err(ContentError::Stale(_))));
        let bad = next_shared_sync_document(
            "modelAliases",
            &first,
            &json!({"baseRevision": 1, "value": {"modelAliases": {"a": "a"}, "modelAliasGrouping": "off"}}),
        );
        assert!(matches!(bad, Err(ContentError::BadRequest(_))));
    }

    #[test]
    fn custom_pricing_keeps_zero_and_drops_unknown() {
        let value = normalize_shared_sync_value(
            "customPricing",
            &json!([{"modelId": " m ", "inputPerM": 0, "outputPerM": null, "cacheReadPerM": ""}]),
        )
        .unwrap();
        assert_eq!(value, json!([{"modelId": "m", "inputPerM": 0}]));
        assert!(normalize_shared_sync_value("customPricing", &json!([{"modelId": "m"}])).is_err());
        assert!(normalize_shared_sync_value("customPricing", &json!([{"modelId": "m", "inputPerM": -1}])).is_err());
    }

    #[test]
    fn title_policy_generations_and_owners() {
        let owner = "123e4567-e89b-42d3-a456-426614174000";
        let on = TitlePolicyRequest { enabled: true, owner: None, claim: false };
        let (first, changed) = update_title_policy(None, &on).unwrap();
        assert!(changed);
        assert_eq!(first["generation"], 1);
        let (same, changed) = update_title_policy(Some(&first), &on).unwrap();
        assert!(!changed);
        assert_eq!(same["generation"], 1);
        let claim = TitlePolicyRequest { enabled: true, owner: Some(owner.into()), claim: true };
        let (claimed, _) = update_title_policy(Some(&first), &claim).unwrap();
        assert_eq!(claimed["generation"], 2);
        let other = TitlePolicyRequest {
            enabled: true,
            owner: Some("123e4567-e89b-42d3-a456-426614174001".into()),
            claim: false,
        };
        assert!(matches!(update_title_policy(Some(&claimed), &other), Err(ContentError::Forbidden(..))));
        assert!(accepts_session_titles(true, Some(&claimed), Some(&json!(2))));
        assert!(!accepts_session_titles(false, Some(&claimed), Some(&json!(2))));
    }
}
