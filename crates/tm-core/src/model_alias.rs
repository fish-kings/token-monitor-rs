//! Model aliases: settings-defined (`modelAliases`) and inferred
//! (`modelAliasGrouping`) spellings of one model regroup model rows
//! everywhere usage is shown.
//!
//! Port of upstream `renderer/modelAliases.js` (`matchKey`, `modelLeaf`,
//! `normalizeModelAliases`, `normalizeModelAliasGrouping`,
//! `inferModelAliases`, `createModelAliasResolver`, `upsertModelAliasBatch`,
//! `modelAliasChoices`) and the projection half of
//! `electron/modelAliasPresentation.js` (`projectUsage`, the History row /
//! summary projection and `aliasPlan`), applied to the Rust period and
//! History types.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

use crate::UsageSummary;
use crate::history::{Bucket, History};
use crate::usage::{Period, Session, Totals};

pub const GROUPING_MODES: [&str; 3] = ["off", "duplicates", "prefix"];
const MAX_ALIASES: usize = 4096;
const MAX_DISCOVERED_MODELS: usize = 16384;
const MAX_MODEL_ID_LENGTH: usize = 256;

/// `matchKey`: lower-case, `._` and whitespace runs → `-`, trimmed dashes.
pub fn match_key(model: &str) -> String {
    let mut out = String::new();
    for c in model.trim().to_lowercase().chars() {
        let c = if c == '.' || c == '_' || c.is_whitespace() { '-' } else { c };
        if c == '-' && out.ends_with('-') {
            continue;
        }
        out.push(c);
    }
    out.trim_matches('-').to_string()
}

/// `modelLeaf`: the last `/` segment.
pub fn model_leaf(model: &str) -> String {
    let raw = model.trim();
    raw.split('/').rfind(|p| !p.is_empty()).unwrap_or(raw).to_string()
}

fn identity_key(model: &str) -> String {
    match_key(&model_leaf(model))
}

fn valid_pair(alias: &str, canonical: &str) -> bool {
    !alias.is_empty()
        && !canonical.is_empty()
        && alias.chars().count() <= MAX_MODEL_ID_LENGTH
        && canonical.chars().count() <= MAX_MODEL_ID_LENGTH
        && match_key(alias) != match_key(canonical)
}

/// `normalizeModelAliasGrouping` (default `off`).
pub fn normalize_grouping(value: &str) -> &'static str {
    let mode = value.trim().to_lowercase();
    GROUPING_MODES.iter().find(|m| **m == mode).copied().unwrap_or("off")
}

/// `normalizeModelAliases`: valid, de-duplicated `alias → canonical` pairs
/// in saved order.
pub fn normalize_aliases(value: &Value) -> Vec<(String, String)> {
    let Some(map) = value.as_object() else { return Vec::new() };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for (source, target) in map {
        let Some(target) = target.as_str() else { continue };
        let (alias, canonical) = (source.trim(), target.trim());
        let key = match_key(alias);
        if !valid_pair(alias, canonical) || seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        out.push((alias.to_string(), canonical.to_string()));
        if out.len() == MAX_ALIASES {
            break;
        }
    }
    out
}

fn discovered(model_ids: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for m in model_ids {
        let m = m.trim();
        if m.is_empty() || m.chars().count() > MAX_MODEL_ID_LENGTH || !seen.insert(m.to_string()) {
            continue;
        }
        out.push(m.to_string());
        if out.len() == MAX_DISCOVERED_MODELS {
            break;
        }
    }
    out
}

/// `compareCanonicalCandidates`' rank tuple.
fn rank(model: &str, identity: &str) -> (u8, u8, u8, u8, usize, String, String) {
    let leaf = model_leaf(model);
    (
        u8::from(identity_key(model) != identity),
        u8::from(model != leaf),
        u8::from(leaf != leaf.to_lowercase()),
        u8::from(leaf.contains(['.', '_']) || leaf.chars().any(char::is_whitespace)),
        leaf.encode_utf16().count(),
        leaf.to_lowercase(),
        leaf,
    )
}

/// `inferModelAliases`: `duplicates` folds spellings of one model that are
/// all present; `prefix` also strips a lone provider prefix.
pub fn infer_aliases(model_ids: &[String], grouping: &str) -> Vec<(String, String)> {
    let mode = normalize_grouping(grouping);
    if mode == "off" {
        return Vec::new();
    }
    let models = discovered(model_ids);
    if models.len() < if mode == "prefix" { 1 } else { 2 } {
        return Vec::new();
    }
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();
    for m in &models {
        let key = identity_key(m);
        if key.is_empty() {
            continue;
        }
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(m.clone());
    }
    let mut out = Vec::new();
    for identity in order {
        let group = &groups[&identity];
        if mode != "prefix" && group.len() < 2 {
            continue;
        }
        let mut sorted = group.clone();
        sorted.sort_by_key(|m| rank(m, &identity));
        let canonical = model_leaf(&sorted[0]);
        for m in group {
            if *m == canonical {
                continue;
            }
            out.push((m.clone(), canonical.clone()));
            if out.len() == MAX_ALIASES {
                return out;
            }
        }
    }
    out
}

/// `createModelAliasResolver` + `aliasPlan`: explicit aliases win, then
/// inferred ones (which explicit aliases may redirect).
#[derive(Debug, Clone, Default)]
pub struct AliasResolver {
    explicit: HashMap<String, String>,
    automatic: HashMap<String, String>,
}

impl AliasResolver {
    pub fn new(aliases: &[(String, String)], model_ids: &[String], grouping: &str) -> Self {
        let explicit = aliases.iter().map(|(a, c)| (match_key(a), c.clone())).collect();
        let automatic = infer_aliases(model_ids, grouping).into_iter().map(|(a, c)| (match_key(&a), c)).collect();
        Self { explicit, automatic }
    }

    /// From settings JSON (`modelAliases`, `modelAliasGrouping`) and the
    /// model ids present in the data.
    pub fn from_settings(aliases: &Value, grouping: &str, model_ids: &[String]) -> Self {
        let grouping = normalize_grouping(grouping);
        let ids: &[String] = if grouping == "off" { &[] } else { model_ids };
        Self::new(&normalize_aliases(aliases), ids, grouping)
    }

    /// `plan.active`.
    pub fn is_active(&self) -> bool {
        !self.explicit.is_empty() || !self.automatic.is_empty()
    }

    pub fn resolve(&self, model: &str) -> String {
        let key = match_key(model);
        if let Some(direct) = self.explicit.get(&key) {
            return direct.clone();
        }
        match self.automatic.get(&key) {
            None => model.to_string(),
            Some(inferred) => self.explicit.get(&match_key(inferred)).cloned().unwrap_or_else(|| inferred.clone()),
        }
    }
}

/// `upsertModelAliasBatch`: replace `sources` (and `previous`) with
/// `source → target`; `None` when invalid or over the cap.
pub fn upsert_alias_batch(
    value: &Value,
    sources: &[String],
    target: &str,
    previous: Option<&str>,
) -> Option<Vec<(String, String)>> {
    if sources.is_empty() || sources.len() > MAX_ALIASES {
        return None;
    }
    let canonical = target.trim();
    let mut replacements = Vec::new();
    let mut keys = BTreeSet::new();
    for source in sources {
        let alias = source.trim();
        let key = match_key(alias);
        if !valid_pair(alias, canonical) || !keys.insert(key) {
            return None;
        }
        replacements.push((alias.to_string(), canonical.to_string()));
    }
    let previous_key = previous.map(match_key).unwrap_or_default();
    let mut entries: Vec<(String, String)> = normalize_aliases(value)
        .into_iter()
        .filter(|(k, _)| {
            let n = match_key(k);
            !keys.contains(&n) && (previous_key.is_empty() || n != previous_key)
        })
        .collect();
    if entries.len() + replacements.len() > MAX_ALIASES {
        return None;
    }
    entries.extend(replacements);
    Some(entries)
}

/// `modelAliasChoices`: every known model id and alias endpoint, sorted.
pub fn alias_choices(model_ids: &[String], value: &Value) -> Vec<String> {
    let mut all: Vec<String> = model_ids.to_vec();
    for (a, c) in normalize_aliases(value) {
        all.push(a);
        all.push(c);
    }
    let mut out = discovered(&all);
    out.sort();
    out
}

// ---------------------------------------------------------------- projection

fn add(target: &mut Totals, t: &Totals) {
    target.tokens += t.tokens;
    target.cost_usd += t.cost_usd;
    target.cache_read += t.cache_read;
    target.cache_write += t.cache_write;
    target.output += t.output;
    target.unpriced += t.unpriced;
}

/// `foldModelMap` over Totals.
fn fold(map: &mut BTreeMap<String, Totals>, r: &AliasResolver) {
    if !map.keys().any(|m| r.resolve(m) != *m) {
        return;
    }
    let mut out: BTreeMap<String, Totals> = BTreeMap::new();
    for (m, t) in std::mem::take(map) {
        add(out.entry(r.resolve(&m)).or_default(), &t);
    }
    *map = out;
}

/// `collectUsageModelIds` for one period.
pub fn period_model_ids(period: &Period, ids: &mut BTreeSet<String>) {
    let mut push = |m: &str| {
        let m = m.trim();
        if !m.is_empty() {
            ids.insert(m.to_string());
        }
    };
    period.models.keys().for_each(|m| push(m));
    period.client_models.values().flat_map(|m| m.keys()).for_each(|m| push(m));
    period.sessions.values().flat_map(|s| s.models.keys()).for_each(|m| push(m));
}

/// `collectHistoryModelIds`.
pub fn history_model_ids(history: &History, ids: &mut BTreeSet<String>) {
    for d in &history.daily {
        ids.extend(d.per_model.keys().filter(|m| !m.trim().is_empty()).map(|m| m.trim().to_string()));
    }
    for m in &history.monthly {
        ids.extend(m.per_model.keys().filter(|m| !m.trim().is_empty()).map(|m| m.trim().to_string()));
    }
    if !history.summary.favorite_model.trim().is_empty() {
        ids.insert(history.summary.favorite_model.trim().to_string());
    }
}

/// `projectUsage` for a session.
pub fn project_session(session: &mut Session, r: &AliasResolver) {
    fold(&mut session.models, r);
}

/// `projectUsage` for a period: models, client models and sessions regroup.
pub fn project_period(period: &mut Period, r: &AliasResolver) {
    fold(&mut period.models, r);
    for models in period.client_models.values_mut() {
        fold(models, r);
    }
    for s in period.sessions.values_mut() {
        project_session(s, r);
    }
}

/// `projectModelAliasStats` for the local summary: every period and native
/// range. Returns whether anything is aliased.
pub fn project_summary(summary: &mut UsageSummary, r: &AliasResolver) -> bool {
    if !r.is_active() {
        return false;
    }
    for p in [&mut summary.today, &mut summary.month, &mut summary.all_time] {
        project_period(p, r);
    }
    for p in summary.ranges.values_mut() {
        project_period(p, r);
    }
    true
}

/// The model ids of a summary (`collectStatsModelIds`).
pub fn summary_model_ids(summary: &UsageSummary) -> Vec<String> {
    let mut ids = BTreeSet::new();
    for p in [&summary.today, &summary.month, &summary.all_time] {
        period_model_ids(p, &mut ids);
    }
    for p in summary.ranges.values() {
        period_model_ids(p, &mut ids);
    }
    ids.into_iter().collect()
}

fn add_bucket(target: &mut Bucket, b: &Bucket) {
    target.tokens += b.tokens;
    target.cost += b.cost;
    target.messages += b.messages;
    target.unpriced += b.unpriced;
    target.cache_read += b.cache_read;
    target.cache_write += b.cache_write;
    target.output += b.output;
    target.unclassified += b.unclassified;
}

fn fold_buckets(map: &mut BTreeMap<String, Bucket>, r: &AliasResolver) {
    if !map.keys().any(|m| r.resolve(m) != *m) {
        return;
    }
    let mut out: BTreeMap<String, Bucket> = BTreeMap::new();
    for (m, b) in std::mem::take(map) {
        add_bucket(out.entry(r.resolve(&m)).or_default(), &b);
    }
    *map = out;
}

/// `favoriteModel` of grouped per-model totals (first max wins).
fn grouped_leader<'a>(rows: impl Iterator<Item = &'a BTreeMap<String, Bucket>>) -> Option<String> {
    let mut totals: BTreeMap<String, u64> = BTreeMap::new();
    for row in rows {
        for (m, b) in row {
            *totals.entry(m.clone()).or_default() += b.tokens;
        }
    }
    let mut best: Option<(String, u64)> = None;
    for (m, t) in totals {
        if best.as_ref().is_none_or(|(_, bt)| t > *bt) {
            best = Some((m, t));
        }
    }
    best.map(|(m, _)| m)
}

/// `projectModelAliasHistory` (`aggregate` semantics): per-model buckets
/// regroup and the favourite model is recomputed from the grouped days.
pub fn project_history(history: &mut History, r: &AliasResolver) -> bool {
    if !r.is_active() {
        return false;
    }
    for d in &mut history.daily {
        fold_buckets(&mut d.per_model, r);
    }
    for m in &mut history.monthly {
        fold_buckets(&mut m.per_model, r);
    }
    let original = history.summary.favorite_model.clone();
    if !original.is_empty() {
        history.summary.favorite_model =
            grouped_leader(history.daily.iter().map(|d| &d.per_model)).unwrap_or_else(|| r.resolve(&original));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_and_leaves() {
        assert_eq!(match_key(" Claude_Sonnet.4  5 "), "claude-sonnet-4-5");
        assert_eq!(model_leaf("anthropic/claude-x"), "claude-x");
        assert_eq!(normalize_grouping("PREFIX"), "prefix");
        assert_eq!(normalize_grouping("x"), "off");
    }

    #[test]
    fn duplicates_and_prefix_inference() {
        let ids = vec![
            "anthropic/claude-sonnet-4.5".to_string(),
            "claude-sonnet-4-5".to_string(),
            "openai/gpt-5".to_string(),
        ];
        let dup = infer_aliases(&ids, "duplicates");
        assert_eq!(dup, vec![("anthropic/claude-sonnet-4.5".to_string(), "claude-sonnet-4-5".to_string())]);
        let prefix = infer_aliases(&ids, "prefix");
        assert!(prefix.contains(&("openai/gpt-5".to_string(), "gpt-5".to_string())));
    }

    #[test]
    fn explicit_aliases_win_and_regroup_periods() {
        let aliases = json!({ "gpt-5-cc": "gpt-5", "bad": "BAD" });
        assert_eq!(normalize_aliases(&aliases).len(), 1);
        let r = AliasResolver::from_settings(&aliases, "off", &[]);
        assert_eq!(r.resolve("GPT_5-cc"), "gpt-5");
        let mut p = crate::usage::period_from_report(&json!({ "entries": [
            { "client": "codex", "model": "gpt-5-cc", "input": 10 },
            { "client": "codex", "model": "gpt-5", "input": 5 }
        ]}));
        project_period(&mut p, &r);
        assert_eq!(p.models.len(), 1);
        assert_eq!(p.models["gpt-5"].tokens, 15);
        assert_eq!(p.client_models["codex"]["gpt-5"].tokens, 15);
        let batch = upsert_alias_batch(&aliases, &["x".into()], "y", None).unwrap();
        assert_eq!(batch.len(), 2);
    }
}
