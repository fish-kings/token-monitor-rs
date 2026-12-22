//! Archived client usage: untracking a client keeps its past usage.
//!
//! Port of upstream `src/shared/usage/clientUsageArchive.js`
//! (`captureArchivedClientUsage`, `applyArchivedClientUsage`,
//! `pruneArchivedClientUsage`, the merged-snapshot residue / net-out rules for
//! client-identity splits) and the transform step of `usageTransform.js`
//! (`projectSummary` applies it before the session archive) plus
//! `main.js` `updateArchivedClientUsage`.
//!
//! The archive keeps upstream's `archivedClientUsage` JSON shape
//! (`{ version: 1, clients: { <id>: { client, capturedAt, day, month,
//! clientIdentityGeneration?, periods: { today, month, allTime } } } }`).
//! The rewrite stores it in `rs-archived-client-usage.json`; a missing file
//! is seeded read-only from the installed app's `settings.json`
//! `archivedClientUsage`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Local, SecondsFormat, TimeZone};
use serde_json::{Map, Value, json};
use tm_core::UsageSummary;
use tm_core::archive::{session_from_json, session_to_json};
use tm_core::history::normalize_model_for_client;
use tm_core::usage::{Period, Session, Totals, normalize_client_name};

use crate::daily_archive::{CLIENT_IDENTITY_GENERATION, CLIENT_IDENTITY_SPLITS};
use crate::runtime::{CollectorHook, TickInfo};

pub const FILE_NAME: &str = "rs-archived-client-usage.json";
const PERIODS: [&str; 3] = ["today", "month", "allTime"];

/// One archived period (`archivedPeriod`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArchivedPeriod {
    pub total_tokens: u64,
    pub cost_usd: f64,
    pub models: BTreeMap<String, u64>,
    pub model_costs: BTreeMap<String, f64>,
    pub sessions: BTreeMap<String, Session>,
}

impl ArchivedPeriod {
    /// `hasUsage`.
    pub fn has_usage(&self) -> bool {
        self.total_tokens > 0
            || self.cost_usd > 0.0
            || self.sessions.values().any(|s| s.totals.tokens > 0 || s.totals.cost_usd > 0.0)
    }

    fn from_json(value: Option<&Value>, client: &str) -> Self {
        let v = value.cloned().unwrap_or(Value::Null);
        let mut sessions = BTreeMap::new();
        if let Some(map) = v.get("sessions").and_then(Value::as_object) {
            for (key, raw) in map {
                if let Some(s) = session_from_json(raw, Some(key)) {
                    sessions.insert(key.clone(), s);
                }
            }
        }
        Self {
            total_tokens: num(v.get("totalTokens")).max(0.0).round() as u64,
            cost_usd: num(v.get("costUsd")),
            models: model_map(v.get("models"), client).into_iter().map(|(k, x)| (k, x.round() as u64)).collect(),
            model_costs: model_map(v.get("modelCosts"), client),
            sessions,
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "totalTokens": self.total_tokens,
            "costUsd": self.cost_usd,
            "models": self.models,
            "modelCosts": self.model_costs,
            "sessions": self.sessions.iter().map(|(k, s)| (k.clone(), session_to_json(s))).collect::<Map<String, Value>>(),
        })
    }
}

fn num(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()).unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse().ok().filter(|x: &f64| x.is_finite()).unwrap_or(0.0),
        _ => 0.0,
    }
}

/// `normalizedModelMap`.
fn model_map(value: Option<&Value>, client: &str) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    for (model, v) in value.and_then(Value::as_object).into_iter().flatten() {
        let key = normalize_model_for_client(model, client);
        let x = num(Some(v));
        if !key.is_empty() && x > 0.0 {
            *out.entry(key).or_insert(0.0) += x;
        }
    }
    out
}

/// One archived client.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchivedClient {
    pub client: String,
    pub captured_at: String,
    pub day: String,
    pub month: String,
    pub generation: Option<f64>,
    pub periods: [ArchivedPeriod; 3],
}

impl ArchivedClient {
    fn is_pre_split(&self) -> bool {
        self.generation.is_none_or(|g| g < CLIENT_IDENTITY_GENERATION)
    }
}

/// The whole archive.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClientUsageArchive {
    pub clients: BTreeMap<String, ArchivedClient>,
}

fn local_day<Tz: TimeZone>(at: &DateTime<Tz>) -> String {
    at.with_timezone(&Local).format("%Y-%m-%d").to_string()
}

fn local_month<Tz: TimeZone>(at: &DateTime<Tz>) -> String {
    at.with_timezone(&Local).format("%Y-%m").to_string()
}

fn iso(at: &DateTime<Local>) -> String {
    at.with_timezone(&chrono::Utc).to_rfc3339_opts(SecondsFormat::Millis, true)
}

impl ClientUsageArchive {
    /// `normalizeArchivedClientUsage`.
    pub fn from_json(value: &Value) -> Self {
        let source = value.get("clients").filter(|c| c.is_object()).unwrap_or(value);
        let mut clients = BTreeMap::new();
        for (key, raw) in source.as_object().into_iter().flatten() {
            if !raw.is_object() {
                continue;
            }
            let raw_client = raw.get("client").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(key);
            let Some(client) = normalize_client_name(raw_client) else { continue };
            let captured = raw
                .get("capturedAt")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.with_timezone(&Local))
                .unwrap_or_else(Local::now);
            let text = |k: &str| raw.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
            let periods = PERIODS.map(|p| {
                ArchivedPeriod::from_json(raw.get("periods").and_then(|ps| ps.get(p)).or_else(|| raw.get(p)), &client)
            });
            if !periods.iter().any(ArchivedPeriod::has_usage) {
                continue;
            }
            clients.insert(
                client.clone(),
                ArchivedClient {
                    captured_at: iso(&captured),
                    day: text("day").unwrap_or_else(|| local_day(&captured)),
                    month: text("month").unwrap_or_else(|| local_month(&captured)),
                    generation: raw.get("clientIdentityGeneration").map(|g| num(Some(g))),
                    periods,
                    client,
                },
            );
        }
        Self { clients }
    }

    pub fn to_json(&self) -> Value {
        let clients: Map<String, Value> = self
            .clients
            .iter()
            .map(|(id, e)| {
                let mut o = json!({
                    "client": e.client,
                    "capturedAt": e.captured_at,
                    "day": e.day,
                    "month": e.month,
                    "periods": PERIODS.iter().zip(&e.periods).map(|(p, x)| (p.to_string(), x.to_json())).collect::<Map<String, Value>>(),
                });
                if let Some(g) = e.generation {
                    o["clientIdentityGeneration"] = json!(g as i64);
                }
                (id.clone(), o)
            })
            .collect();
        json!({ "version": 1, "clients": clients })
    }
}

fn client_set(clients: &[String]) -> BTreeSet<String> {
    clients.iter().filter_map(|c| normalize_client_name(c)).collect()
}

/// `clientUsageFromPeriod`.
fn client_usage_from_period(period: Option<&Period>, client: &str, ledger_keys: &BTreeSet<String>) -> ArchivedPeriod {
    let Some(p) = period else { return ArchivedPeriod::default() };
    let t = p.clients.get(client).cloned().unwrap_or_default();
    let cm = p.client_models.get(client);
    let mut out = ArchivedPeriod {
        total_tokens: t.tokens,
        cost_usd: t.cost_usd,
        models: cm
            .into_iter()
            .flatten()
            .filter(|(_, x)| x.tokens > 0)
            .map(|(m, x)| (normalize_model_for_client(m, client), x.tokens))
            .collect(),
        model_costs: cm
            .into_iter()
            .flatten()
            .filter(|(_, x)| x.cost_usd > 0.0)
            .map(|(m, x)| (normalize_model_for_client(m, client), x.cost_usd))
            .collect(),
        sessions: p.sessions.iter().filter(|(_, s)| s.client == client).map(|(k, s)| (k.clone(), s.clone())).collect(),
    };
    // The Dots ledger retains its own requests (`archivedPeriod`).
    for key in ledger_keys {
        if let Some(s) = out.sessions.remove(key) {
            out.total_tokens = out.total_tokens.saturating_sub(s.totals.tokens);
            out.cost_usd = (out.cost_usd - s.totals.cost_usd).max(0.0);
            for (m, x) in &s.models {
                let name = normalize_model_for_client(m, client);
                if let Some(v) = out.models.get_mut(&name) {
                    *v = v.saturating_sub(x.tokens);
                }
                if let Some(v) = out.model_costs.get_mut(&name) {
                    *v = (*v - x.cost_usd).max(0.0);
                }
            }
            out.models.retain(|_, v| *v > 0);
            out.model_costs.retain(|_, v| *v > 0.0);
        }
    }
    out
}

/// `sessionIdFromKey`.
fn session_id_from_key(key: &str, session: &Session) -> String {
    if !session.session_id.trim().is_empty() {
        return session.session_id.trim().to_string();
    }
    key.split_once(':').map(|(_, id)| id).unwrap_or(key).trim().to_string()
}

/// `mergedSnapshotFor`: `(merged, split)` when `entry` is a pre-split
/// snapshot under a merged id.
fn merged_snapshot_for(client: &str, entry: &ArchivedClient) -> Option<(&'static str, &'static str)> {
    CLIENT_IDENTITY_SPLITS.iter().copied().find(|(m, _)| *m == client && entry.is_pre_split())
}

fn same_period_window(index: usize, old: &ArchivedClient, new_day: &str, new_month: &str) -> bool {
    match index {
        0 => old.day == new_day,
        1 => old.month == new_month,
        _ => true,
    }
}

/// `mergeResidueIntoPeriod`.
fn merge_residue(old: &ArchivedPeriod, new: &ArchivedPeriod) -> Option<ArchivedPeriod> {
    if old.sessions.is_empty() {
        return Some(old.clone());
    }
    let new_ids: BTreeSet<String> =
        new.sessions.iter().map(|(k, s)| session_id_from_key(k, s)).filter(|s| !s.is_empty()).collect();
    let mut sessions = new.sessions.clone();
    let mut matched_models: BTreeMap<String, f64> = BTreeMap::new();
    let mut matched_costs: BTreeMap<String, f64> = BTreeMap::new();
    let (mut matched_tokens, mut matched_cost, mut residue) = (0u64, 0.0, false);
    for (key, s) in &old.sessions {
        let id = session_id_from_key(key, s);
        if !id.is_empty() && new_ids.contains(&id) {
            matched_tokens += s.totals.tokens;
            matched_cost += s.totals.cost_usd;
            for (m, x) in &s.models {
                *matched_models.entry(m.clone()).or_default() += x.tokens as f64;
                *matched_costs.entry(m.clone()).or_default() += x.cost_usd;
            }
            continue;
        }
        sessions.insert(key.clone(), s.clone());
        residue = true;
    }
    if !residue {
        return None;
    }
    let mut models = new.models.clone();
    for (m, t) in &old.models {
        let carried = (*t as f64 - matched_models.get(m).copied().unwrap_or(0.0)).round().max(0.0) as u64;
        if carried > 0 {
            *models.entry(m.clone()).or_default() += carried;
        }
    }
    let mut model_costs = new.model_costs.clone();
    for (m, c) in &old.model_costs {
        let carried = (c - matched_costs.get(m).copied().unwrap_or(0.0)).max(0.0);
        if carried > 0.0 {
            *model_costs.entry(m.clone()).or_default() += carried;
        }
    }
    Some(ArchivedPeriod {
        total_tokens: new.total_tokens + old.total_tokens.saturating_sub(matched_tokens),
        cost_usd: new.cost_usd + (old.cost_usd - matched_cost).max(0.0),
        models,
        model_costs,
        sessions,
    })
}

/// `captureArchivedClientUsage`: snapshot `clients` from the last record
/// (`summary`, collected at `collected_at`) at `now`. A window of the record
/// that already ended (a record from before midnight) archives as empty.
pub fn capture_archived_client_usage(
    archive: &ClientUsageArchive,
    summary: &UsageSummary,
    collected_at: DateTime<Local>,
    clients: &[String],
    ledger_keys: &BTreeSet<String>,
    now: DateTime<Local>,
) -> ClientUsageArchive {
    let mut archive = archive.clone();
    let day = local_day(&now);
    let month = local_month(&now);
    let ended = [local_day(&collected_at) != day, local_month(&collected_at) != month, false];
    for client in client_set(clients) {
        let periods: [ArchivedPeriod; 3] = std::array::from_fn(|i| {
            let p = [&summary.today, &summary.month, &summary.all_time][i];
            client_usage_from_period((!ended[i]).then_some(p), &client, ledger_keys)
        });
        if !periods.iter().any(ArchivedPeriod::has_usage) {
            continue;
        }
        let mut entry = ArchivedClient {
            client: client.clone(),
            captured_at: iso(&now),
            day: day.clone(),
            month: month.clone(),
            generation: Some(CLIENT_IDENTITY_GENERATION),
            periods,
        };
        if let Some(previous) = archive.clients.get(&client)
            && merged_snapshot_for(&client, previous).is_some()
        {
            let mut carries = false;
            for i in 0..3 {
                let old = &previous.periods[i];
                if !old.has_usage() || !same_period_window(i, previous, &day, &month) {
                    continue;
                }
                if let Some(merged) = merge_residue(old, &entry.periods[i]) {
                    entry.periods[i] = merged;
                    carries = true;
                }
            }
            if carries {
                entry.generation = None;
            }
        }
        archive.clients.insert(client, entry);
    }
    archive
}

/// `pruneArchivedClientUsage`: the live scan owns tracked ids again
/// (merged snapshots stay and net themselves out).
pub fn prune_archived_client_usage(archive: &ClientUsageArchive, active: &[String]) -> ClientUsageArchive {
    let mut archive = archive.clone();
    for client in client_set(active) {
        if archive.clients.get(&client).is_some_and(|e| merged_snapshot_for(&client, e).is_some()) {
            continue;
        }
        archive.clients.remove(&client);
    }
    archive
}

/// Live session ids per normalized client (`indexSessions`).
#[derive(Default)]
struct SessionIndex {
    raw_clients: BTreeSet<String>,
    ids: BTreeMap<String, BTreeSet<String>>,
}

impl SessionIndex {
    fn add(&mut self, sessions: &BTreeMap<String, Session>) {
        for (key, s) in sessions {
            if !s.client.is_empty() {
                self.raw_clients.insert(s.client.clone());
            }
            let raw = if s.client.is_empty() { key.split_once(':').map(|(c, _)| c).unwrap_or("") } else { &s.client };
            let client = normalize_client_name(raw).unwrap_or_default();
            let id = session_id_from_key(key, s);
            if !id.is_empty() {
                self.ids.entry(client).or_default().insert(id);
            }
        }
    }

    /// `liveSessionIdsForPair`.
    fn pair(&self, merged: &str, split: &str) -> BTreeSet<String> {
        let a = self.ids.get(merged).cloned().unwrap_or_default();
        if merged == split {
            return a;
        }
        let b = self.ids.get(split).cloned().unwrap_or_default();
        a.union(&b).cloned().collect()
    }
}

/// `netOutLiveUsage`.
fn net_out_live_usage(
    usage: &ArchivedPeriod,
    live: &Period,
    pair: (&str, &str),
    live_ids: &BTreeSet<String>,
) -> ArchivedPeriod {
    let shrink = |models: &mut BTreeMap<String, u64>, costs: &mut BTreeMap<String, f64>, m: &str, t: &Totals| {
        if let Some(v) = models.get_mut(m) {
            *v = v.saturating_sub(t.tokens);
        }
        if let Some(v) = costs.get_mut(m) {
            *v = (*v - t.cost_usd).max(0.0);
        }
        models.retain(|_, v| *v > 0);
        costs.retain(|_, v| *v > 0.0);
    };
    if usage.sessions.is_empty() || live_ids.is_empty() {
        let (mut tokens, mut cost) = (0u64, 0.0);
        let mut out = usage.clone();
        for id in [pair.0, pair.1] {
            if let Some(t) = live.clients.get(id) {
                tokens += t.tokens;
                cost += t.cost_usd;
            }
            for (m, t) in live.client_models.get(id).into_iter().flatten() {
                shrink(&mut out.models, &mut out.model_costs, m, t);
            }
            if pair.0 == pair.1 {
                break;
            }
        }
        if tokens == 0 && cost == 0.0 {
            return usage.clone();
        }
        out.total_tokens = out.total_tokens.saturating_sub(tokens);
        out.cost_usd = (out.cost_usd - cost).max(0.0);
        return out;
    }
    let mut out = usage.clone();
    out.sessions.clear();
    let (mut removed_t, mut removed_c, mut matched) = (0u64, 0.0, false);
    for (key, s) in &usage.sessions {
        let id = session_id_from_key(key, s);
        if !id.is_empty() && live_ids.contains(&id) {
            matched = true;
            removed_t += s.totals.tokens;
            removed_c += s.totals.cost_usd;
            for (m, t) in &s.models {
                shrink(&mut out.models, &mut out.model_costs, m, t);
            }
            continue;
        }
        out.sessions.insert(key.clone(), s.clone());
    }
    if !matched {
        return usage.clone();
    }
    out.total_tokens = out.total_tokens.saturating_sub(removed_t);
    out.cost_usd = (out.cost_usd - removed_c).max(0.0);
    out
}

/// `addClientUsage` + `addSessionBreakdown`: the archived client adds to
/// the period totals, its client/model rows and the cache split its sessions
/// carry.
fn add_client_usage(period: &mut Period, client: &str, usage: &ArchivedPeriod) {
    period.totals.tokens += usage.total_tokens;
    period.totals.cost_usd += usage.cost_usd;
    let row = period.clients.entry(client.to_string()).or_default();
    row.tokens += usage.total_tokens;
    row.cost_usd += usage.cost_usd;
    for (m, t) in &usage.models {
        period.models.entry(m.clone()).or_default().tokens += t;
        period.client_models.entry(client.into()).or_default().entry(m.clone()).or_default().tokens += t;
    }
    for (m, c) in &usage.model_costs {
        period.models.entry(m.clone()).or_default().cost_usd += c;
        period.client_models.entry(client.into()).or_default().entry(m.clone()).or_default().cost_usd += c;
    }
    for (key, s) in &usage.sessions {
        let mut s = s.clone();
        s.archived = true;
        let t = &s.totals;
        period.totals.cache_read += t.cache_read;
        period.totals.cache_write += t.cache_write;
        period.totals.output += t.output;
        let row = period.clients.entry(client.to_string()).or_default();
        row.cache_read += t.cache_read;
        row.cache_write += t.cache_write;
        row.output += t.output;
        let models: Vec<(&String, &Totals)> = s.models.iter().filter(|(_, m)| m.tokens > 0).collect();
        for (m, x) in &models {
            let (cr, cw, ou) = if models.len() == 1 {
                let cr = x.tokens.min(t.cache_read);
                let cw = (x.tokens - cr).min(t.cache_write);
                (cr, cw, (x.tokens - cr - cw).min(t.output))
            } else {
                (x.cache_read, x.cache_write, x.output)
            };
            let target = period.models.entry((*m).clone()).or_default();
            target.cache_read += cr;
            target.cache_write += cw;
            target.output += ou;
            let cm = period.client_models.entry(client.into()).or_default().entry((*m).clone()).or_default();
            cm.cache_read += cr;
            cm.cache_write += cw;
            cm.output += ou;
        }
        period.sessions.insert(key.clone(), s);
    }
    period.clients.retain(|_, t| t.tokens > 0 || t.cost_usd > 0.0);
}

/// `applyArchivedClientUsage`: add every archived, untracked client's
/// usage to the periods it was captured for.
pub fn apply_archived_client_usage(
    summary: &mut UsageSummary,
    archive: &ClientUsageArchive,
    active: &[String],
    now: DateTime<Local>,
) {
    let active = client_set(active);
    let today = local_day(&now);
    let month = local_month(&now);
    type Ordered<'a> = (&'a String, &'a ArchivedClient, Option<(&'static str, &'static str)>);
    let mut entries: Vec<Ordered<'_>> =
        archive.clients.iter().map(|(c, e)| (c, e, merged_snapshot_for(c, e))).collect();
    entries.sort_by_key(|(_, _, split)| split.is_some());
    let mut indexes: [Option<SessionIndex>; 3] = [None, None, None];
    for (client, entry, split) in entries {
        if active.contains(client) && split.is_none() {
            continue;
        }
        for (i, slot) in indexes.iter_mut().enumerate() {
            let usage = &entry.periods[i];
            let applies = match i {
                0 => entry.day == today,
                1 => entry.month == month,
                _ => true,
            };
            if !usage.has_usage() || !applies {
                continue;
            }
            let period = match i {
                0 => &mut summary.today,
                1 => &mut summary.month,
                _ => &mut summary.all_time,
            };
            let has_sessions = !usage.sessions.is_empty();
            if (split.is_some() || has_sessions) && slot.is_none() {
                let mut index = SessionIndex::default();
                index.add(&period.sessions);
                *slot = Some(index);
            }
            let pair = split.or_else(|| {
                (has_sessions && slot.as_ref().is_some_and(|x| x.raw_clients.contains(client.as_str())))
                    .then_some((client.as_str(), client.as_str()))
            });
            let effective = match pair {
                Some(p) => {
                    net_out_live_usage(usage, period, p, &slot.as_ref().map(|x| x.pair(p.0, p.1)).unwrap_or_default())
                }
                None => usage.clone(),
            };
            if !effective.has_usage() {
                continue;
            }
            add_client_usage(period, client, &effective);
            if let Some(index) = slot.as_mut() {
                index.add(&effective.sessions);
            }
        }
    }
}

/// The archive store (`rs-archived-client-usage.json`).
pub struct ClientArchiveStore {
    path: PathBuf,
    upstream_settings: Option<PathBuf>,
}

impl ClientArchiveStore {
    pub fn in_data_dir(dir: &Path) -> Self {
        Self { path: dir.join(FILE_NAME), upstream_settings: Some(dir.join("settings.json")) }
    }

    pub fn with_paths(path: PathBuf, upstream_settings: Option<PathBuf>) -> Self {
        Self { path, upstream_settings }
    }

    pub fn read(&self) -> ClientUsageArchive {
        let parse = |p: &Path| std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        if let Some(v) = parse(&self.path) {
            return ClientUsageArchive::from_json(&v);
        }
        // Read-only seed from the installed app's settings.
        self.upstream_settings
            .as_deref()
            .and_then(parse)
            .and_then(|s| s.get("archivedClientUsage").cloned())
            .map(|v| ClientUsageArchive::from_json(&v))
            .unwrap_or_default()
    }

    pub fn write(&self, archive: &ClientUsageArchive) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(&archive.to_json())?)?;
        std::fs::rename(tmp, &self.path)
    }

    /// `updateArchivedClientUsage`: tracked clients changed from `previous`
    /// to `next`. Prunes what is tracked again and snapshots the removed
    /// clients from the last collected record.
    pub fn update_tracked(
        &self,
        previous: &[String],
        next: &[String],
        last: Option<(&UsageSummary, DateTime<Local>)>,
    ) -> std::io::Result<ClientUsageArchive> {
        let next_set = client_set(next);
        let removed: Vec<String> = client_set(previous).into_iter().filter(|c| !next_set.contains(c)).collect();
        let mut archive = prune_archived_client_usage(&self.read(), next);
        if !removed.is_empty()
            && let Some((summary, at)) = last
        {
            archive = capture_archived_client_usage(&archive, summary, at, &removed, &BTreeSet::new(), Local::now());
        }
        self.write(&archive)?;
        Ok(archive)
    }
}

/// Applies the archive to every published summary (`projectSummary`'s
/// first step). Register it before [`crate::hooks::SessionArchiveHook`].
pub struct ClientArchiveHook {
    store: ClientArchiveStore,
    tracked: Vec<String>,
    archive: Mutex<Option<ClientUsageArchive>>,
}

impl ClientArchiveHook {
    pub fn in_data_dir(dir: &Path, tracked: &[String]) -> Self {
        Self::new(ClientArchiveStore::in_data_dir(dir), tracked)
    }

    pub fn new(store: ClientArchiveStore, tracked: &[String]) -> Self {
        Self { store, tracked: tracked.to_vec(), archive: Mutex::new(None) }
    }

    fn apply(&self, summary: &mut UsageSummary) {
        let mut guard = self.archive.lock().unwrap_or_else(|e| e.into_inner());
        let archive = guard.get_or_insert_with(|| self.store.read());
        apply_archived_client_usage(summary, archive, &self.tracked, Local::now());
    }
}

impl CollectorHook for ClientArchiveHook {
    fn after_scan(&self, _tick: &TickInfo, summary: &mut UsageSummary) {
        self.apply(summary);
    }

    fn preview(&self, summary: &mut UsageSummary) {
        self.apply(summary);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::usage::period_from_report;

    fn summary(client: &str, sid: &str, tokens: u64) -> UsageSummary {
        let p = period_from_report(
            &json!({ "entries": [{ "client": client, "sessionId": sid, "model": "m", "input": tokens, "cacheRead": 0, "cost": 1.0 }] }),
        );
        UsageSummary { today: p.clone(), month: p.clone(), all_time: p, ..Default::default() }
    }

    #[test]
    fn untracked_client_keeps_its_usage() {
        let now = Local::now();
        let last = summary("gemini", "s1", 50);
        let archive = capture_archived_client_usage(
            &ClientUsageArchive::default(),
            &last,
            now,
            &["gemini".into()],
            &BTreeSet::new(),
            now,
        );
        assert_eq!(archive.clients["gemini"].generation, Some(2.0));
        let round = ClientUsageArchive::from_json(&archive.to_json());
        assert_eq!(round.clients["gemini"].periods[2].total_tokens, 50);
        let mut live = summary("claude", "c1", 10);
        apply_archived_client_usage(&mut live, &round, &["claude".into()], now);
        assert_eq!(live.all_time.totals.tokens, 60);
        assert_eq!(live.today.clients["gemini"].tokens, 50);
        assert!(live.all_time.sessions["gemini:s1"].archived);
        // Tracked again: skipped, then pruned.
        let mut tracked = summary("gemini", "s1", 70);
        apply_archived_client_usage(&mut tracked, &round, &["gemini".into()], now);
        assert_eq!(tracked.all_time.totals.tokens, 70);
        assert!(prune_archived_client_usage(&round, &["gemini".into()]).clients.is_empty());
    }

    #[test]
    fn merged_pi_snapshot_nets_out_live_sessions() {
        let now = Local::now();
        let mut snap = capture_archived_client_usage(
            &ClientUsageArchive::default(),
            &summary("pi", "a", 40),
            now,
            &["pi".into()],
            &BTreeSet::new(),
            now,
        );
        snap.clients.get_mut("pi").unwrap().generation = None; // pre-split
        let mut live = summary("omp", "a", 40);
        apply_archived_client_usage(&mut live, &snap, &["omp".into()], now);
        assert_eq!(live.all_time.totals.tokens, 40, "same session id is not counted twice");
        assert!(prune_archived_client_usage(&snap, &["pi".into()]).clients.contains_key("pi"));
    }

    #[test]
    fn stale_today_is_not_archived() {
        let now = Local::now();
        let yesterday = now - chrono::Duration::days(1);
        let a = capture_archived_client_usage(
            &ClientUsageArchive::default(),
            &summary("kimi", "k", 9),
            yesterday,
            &["kimi".into()],
            &BTreeSet::new(),
            now,
        );
        assert!(!a.clients["kimi"].periods[0].has_usage());
        assert!(a.clients["kimi"].periods[2].has_usage());
    }
}
