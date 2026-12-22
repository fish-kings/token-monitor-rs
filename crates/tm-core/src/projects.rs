//! Projects: per-project usage rolled up from sessions, and the Projects
//! view rows.
//!
//! Port of upstream `projectRollupFromSessions` / `addProjectModels`
//! (`src/shared/usage.js`), `canonicalProjectKey` / `deterministicProjectLabel`
//! (`src/shared/projectKey.js`) and `projectRowsForPeriod` / `clientGradient`
//! (`src/electron/renderer/projectRows.js`).
//!
//! Labels are trimmed and NFC-normalized (`.trim().normalize('NFC')`), so a
//! decomposed macOS path and a composed one roll up into one project.
//!
//! Not ported: native project telemetry (`nativeProjects`) and paged All
//! Time project recovery for synced devices.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use unicode_normalization::UnicodeNormalization;

/// `String(label).trim().normalize('NFC')`.
pub fn nfc_label(label: &str) -> String {
    label.trim().nfc().collect()
}

use crate::catalog;
use crate::usage::{Session, normalize_client_name};

/// `projects.unknownTool`
pub const UNKNOWN_TOOL_LABEL: &str = "Unknown tool";
/// `projects.unknownModel`
pub const UNKNOWN_MODEL_LABEL: &str = "Unknown model";

/// One entry of `period.projects`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectRollup {
    pub label: String,
    pub tokens: u64,
    pub cost_usd: f64,
    pub unpriced_tokens: u64,
    /// Client → tokens.
    pub clients: BTreeMap<String, u64>,
    /// Model → tokens, capped at the session's total.
    pub models: BTreeMap<String, u64>,
}

/// `canonicalProjectKey`: trimmed, lower-cased label.
pub fn canonical_project_key(value: &str) -> String {
    nfc_label(value).to_lowercase().nfc().collect()
}

/// `deterministicProjectLabel`: the smaller of two non-empty labels.
pub fn deterministic_project_label(left: &str, right: &str) -> String {
    let (a, b) = (nfc_label(left), nfc_label(right));
    if a.is_empty() {
        return b;
    }
    if b.is_empty() {
        return a;
    }
    if a < b { a } else { b }
}

/// An approximation of `String.prototype.localeCompare` for ids and labels:
/// case-insensitive first, lowercase before uppercase on ties.
pub fn locale_cmp(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| b.cmp(a))
}

/// `isReasonixSyntheticSession`
fn is_reasonix_synthetic(key: &str, session: &Session) -> bool {
    let client = session.client.trim().to_lowercase();
    let id = session.session_id.trim().to_lowercase();
    let key = key.trim().to_lowercase();
    client == "reasonix"
        || client == "reasonix-stats"
        || id.starts_with("reasonix-stats:")
        || id.starts_with("reasonix:")
        || key.starts_with("reasonix:")
        || key.contains("reasonix-stats:")
}

/// `addProjectModels` / `addModelTokens`: add each model's tokens in name
/// order, never more than `limit` in total.
fn add_models<'a>(target: &mut BTreeMap<String, u64>, models: impl IntoIterator<Item = (&'a str, u64)>, limit: u64) {
    let mut entries: Vec<(&str, u64)> = models.into_iter().collect();
    entries.sort_by(|a, b| locale_cmp(a.0, b.0));
    let mut remaining = limit;
    for (model, value) in entries {
        if model.is_empty() || remaining == 0 {
            continue;
        }
        let tokens = remaining.min(value);
        if tokens == 0 {
            continue;
        }
        *target.entry(model.to_string()).or_default() += tokens;
        remaining -= tokens;
    }
}

/// `projectRollupFromSessions`: canonical project key → rollup.
pub fn project_rollup_from_sessions<'a>(
    sessions: impl IntoIterator<Item = (&'a String, &'a Session)>,
) -> BTreeMap<String, ProjectRollup> {
    let mut projects: BTreeMap<String, ProjectRollup> = BTreeMap::new();
    for (session_key, session) in sessions {
        if is_reasonix_synthetic(session_key, session) {
            continue;
        }
        let label = nfc_label(&session.project_label);
        let label = label.as_str();
        let key = canonical_project_key(label);
        if key.is_empty() {
            continue;
        }
        let project =
            projects.entry(key).or_insert_with(|| ProjectRollup { label: label.to_string(), ..Default::default() });
        project.label = deterministic_project_label(&project.label, label);
        let tokens = session.totals.tokens;
        project.tokens += tokens;
        project.cost_usd += session.totals.cost_usd;
        project.unpriced_tokens += session.totals.unpriced.min(tokens);
        add_models(&mut project.models, session.models.iter().map(|(m, t)| (m.as_str(), t.tokens)), tokens);
        if let Some(client) = normalize_client_name(&session.client)
            && tokens > 0
        {
            *project.clients.entry(client).or_default() += tokens;
        }
    }
    projects
}

/// `projectBreakdownMode`: what a project's bar and accordion are split by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShareBy {
    #[default]
    Tool,
    Model,
}

/// One accordion line of a project row. `key: None` is the unattributed
/// remainder ("Unknown tool" / "Unknown model").
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectShare {
    pub key: Option<String>,
    pub name: String,
    pub value: u64,
    pub percent: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectRow {
    /// Canonical key.
    pub key: String,
    pub name: String,
    pub value: u64,
    pub cost: f64,
    pub unpriced_tokens: u64,
    pub clients: Vec<String>,
    /// Accordion rows, largest first.
    pub shares: Vec<ProjectShare>,
    /// Bar gradient stops: share key and position in percent
    /// (`clientGradient`). Empty means the project's own colour.
    pub gradient: Vec<(Option<String>, f64)>,
}

/// `projectRowsForPeriod` over a rollup (`period.projects`).
pub fn project_rows(projects: &BTreeMap<String, ProjectRollup>, share_by: ShareBy) -> Vec<ProjectRow> {
    struct Acc {
        key: String,
        name: String,
        value: u64,
        cost: f64,
        unpriced: u64,
        client_tokens: BTreeMap<String, u64>,
        model_tokens: BTreeMap<String, u64>,
    }
    // Keyed by canonical key, in first-seen order.
    let mut acc: Vec<Acc> = Vec::new();
    for (raw_key, entry) in projects {
        let label = nfc_label(if entry.label.trim().is_empty() { raw_key } else { &entry.label });
        let name = label.as_str();
        let key = canonical_project_key(if name.is_empty() { raw_key } else { name });
        if key.is_empty() || name.is_empty() {
            continue;
        }
        let index = match acc.iter().position(|p| p.key == key) {
            Some(i) => i,
            None => {
                acc.push(Acc {
                    key: key.clone(),
                    name: name.to_string(),
                    value: 0,
                    cost: 0.0,
                    unpriced: 0,
                    client_tokens: BTreeMap::new(),
                    model_tokens: BTreeMap::new(),
                });
                acc.len() - 1
            }
        };
        let project = &mut acc[index];
        project.name = deterministic_project_label(&project.name, name);
        project.value += entry.tokens;
        project.cost += entry.cost_usd;
        project.unpriced += entry.unpriced_tokens.min(entry.tokens);
        add_models(&mut project.model_tokens, entry.models.iter().map(|(m, v)| (m.as_str(), *v)), entry.tokens);
        for (client, tokens) in &entry.clients {
            if *tokens > 0 {
                *project.client_tokens.entry(client.clone()).or_default() += tokens;
            }
        }
    }

    let mut rows: Vec<ProjectRow> = acc
        .into_iter()
        .map(|project| {
            let shares_map = match share_by {
                ShareBy::Model => &project.model_tokens,
                ShareBy::Tool => &project.client_tokens,
            };
            let attributed: u64 = shares_map.values().sum();
            let mut bounded: Vec<(Option<String>, u64)> =
                shares_map.iter().map(|(k, v)| (Some(k.clone()), *v)).collect();
            if project.value > attributed {
                bounded.push((None, project.value - attributed));
            }
            let mut shares: Vec<ProjectShare> = bounded
                .iter()
                .filter(|(_, v)| *v > 0)
                .map(|(key, value)| ProjectShare {
                    name: match (key, share_by) {
                        (Some(k), ShareBy::Model) => k.clone(),
                        (Some(k), ShareBy::Tool) => catalog::client_label(k),
                        (None, ShareBy::Model) => crate::l10n::tr("projects.unknownModel", UNKNOWN_MODEL_LABEL, &[]),
                        (None, ShareBy::Tool) => crate::l10n::tr("projects.unknownTool", UNKNOWN_TOOL_LABEL, &[]),
                    },
                    key: key.clone(),
                    value: *value,
                    percent: if project.value > 0 { *value as f64 / project.value as f64 * 100.0 } else { 0.0 },
                })
                .collect();
            shares.sort_by(|a, b| b.value.cmp(&a.value).then_with(|| locale_cmp(&a.name, &b.name)));
            let mut clients: Vec<String> = project.client_tokens.keys().cloned().collect();
            clients.sort();
            ProjectRow {
                gradient: gradient_stops(&bounded),
                key: project.key,
                name: project.name,
                value: project.value,
                cost: project.cost,
                unpriced_tokens: project.unpriced,
                clients,
                shares,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.value.cmp(&a.value).then(b.cost.total_cmp(&a.cost)).then_with(|| locale_cmp(&a.name, &b.name))
    });
    rows
}

/// `clientGradient`: colour stops for a bar split by `shares`, with a short
/// blend (at most 1.5%) at each boundary.
pub fn gradient_stops(shares: &[(Option<String>, u64)]) -> Vec<(Option<String>, f64)> {
    let mut entries: Vec<(&Option<String>, u64)> =
        shares.iter().filter(|(_, v)| *v > 0).map(|(k, v)| (k, *v)).collect();
    entries.sort_by(|a, b| {
        b.1.cmp(&a.1).then_with(|| locale_cmp(a.0.as_deref().unwrap_or(""), b.0.as_deref().unwrap_or("")))
    });
    if entries.is_empty() {
        return Vec::new();
    }
    if entries.len() == 1 {
        return vec![(entries[0].0.clone(), 0.0), (entries[0].0.clone(), 100.0)];
    }
    let total: u64 = entries.iter().map(|e| e.1).sum();
    let mut stops = vec![(entries[0].0.clone(), 0.0)];
    let mut cumulative = 0.0;
    for i in 0..entries.len() - 1 {
        let current = entries[i].1 as f64 / total as f64 * 100.0;
        let next = entries[i + 1].1 as f64 / total as f64 * 100.0;
        cumulative += current;
        let blend = 1.5f64.min(current / 2.0).min(next / 2.0);
        stops.push((entries[i].0.clone(), (cumulative - blend).max(0.0)));
        stops.push((entries[i + 1].0.clone(), (cumulative + blend).min(100.0)));
    }
    stops.push((entries[entries.len() - 1].0.clone(), 100.0));
    stops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::Totals;

    fn session(client: &str, label: &str, tokens: u64, models: &[(&str, u64)]) -> Session {
        Session {
            client: client.into(),
            session_id: format!("{client}-{label}-{tokens}"),
            project_label: label.into(),
            totals: Totals { tokens, cost_usd: tokens as f64 / 1000.0, ..Default::default() },
            models: models.iter().map(|(m, t)| (m.to_string(), Totals { tokens: *t, ..Default::default() })).collect(),
            ..Default::default()
        }
    }

    fn sessions(list: Vec<Session>) -> BTreeMap<String, Session> {
        list.into_iter().enumerate().map(|(i, s)| (format!("k{i}"), s)).collect()
    }

    #[test]
    fn rolls_up_by_canonical_label() {
        let map = sessions(vec![
            session("claude", "Web", 100, &[("claude-x", 100)]),
            session("codex", " web ", 50, &[("gpt-5", 60)]),
            session("codex", "", 999, &[]),
            session("reasonix", "web", 999, &[]),
        ]);
        let rollup = project_rollup_from_sessions(&map);
        assert_eq!(rollup.len(), 1);
        let web = &rollup["web"];
        assert_eq!(web.label, "Web");
        assert_eq!(web.tokens, 150);
        assert_eq!(web.clients["claude"], 100);
        assert_eq!(web.clients["codex"], 50);
        // Model tokens are capped at the session total.
        assert_eq!(web.models["gpt-5"], 50);
        assert!((web.cost_usd - 0.15).abs() < 1e-9);
    }

    #[test]
    fn model_cap_follows_name_order() {
        let mut target = BTreeMap::new();
        add_models(&mut target, [("b", 80), ("a", 50)], 100);
        assert_eq!(target["a"], 50);
        assert_eq!(target["b"], 50);
    }

    #[test]
    fn rows_sorted_with_unknown_remainder() {
        let map = sessions(vec![
            session("claude", "alpha", 100, &[("claude-x", 60)]),
            session("", "alpha", 20, &[]),
            session("codex", "beta", 300, &[("gpt-5", 300)]),
        ]);
        let rollup = project_rollup_from_sessions(&map);
        let rows = project_rows(&rollup, ShareBy::Tool);
        assert_eq!(rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["beta", "alpha"]);
        let alpha = &rows[1];
        assert_eq!(alpha.value, 120);
        assert_eq!(alpha.shares.len(), 2);
        assert_eq!(alpha.shares[0].name, "Claude");
        assert_eq!(alpha.shares[1].key, None);
        assert_eq!(alpha.shares[1].name, UNKNOWN_TOOL_LABEL);
        assert_eq!(alpha.shares[1].value, 20);

        let rows = project_rows(&rollup, ShareBy::Model);
        let alpha = &rows[1];
        assert_eq!(alpha.shares[0].name, "claude-x");
        assert_eq!(alpha.shares[1].name, UNKNOWN_MODEL_LABEL);
        assert_eq!(alpha.shares[1].value, 60);
        assert!((alpha.shares[1].percent - 50.0).abs() < 1e-9);
    }

    #[test]
    fn gradient_blends_boundaries() {
        let stops = gradient_stops(&[(Some("a".into()), 75), (Some("b".into()), 25)]);
        assert_eq!(
            stops,
            vec![
                (Some("a".into()), 0.0),
                (Some("a".into()), 73.5),
                (Some("b".into()), 76.5),
                (Some("b".into()), 100.0)
            ]
        );
        let single = gradient_stops(&[(None, 5)]);
        assert_eq!(single, vec![(None, 0.0), (None, 100.0)]);
        assert!(gradient_stops(&[]).is_empty());
    }

    #[test]
    fn labels_are_deterministic() {
        assert_eq!(deterministic_project_label("web", "Web"), "Web");
        assert_eq!(deterministic_project_label("", "x"), "x");
        assert_eq!(nfc_label(" Cafe\u{301} "), "Caf\u{e9}");
        assert_eq!(canonical_project_key("  My App "), "my app");
    }
}
