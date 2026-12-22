//! Hub-side staging of fixed-range uploads (`PUT /api/fixed-ranges`).
//!
//! Ports upstream `src/shared/fixedRangeUploads.js`: per-device staging of
//! one revision's pages while the published snapshot stays visible, page
//! and index deltas against the published revision, batched/daily request
//! bodies (`fixedRangeRequestPages`), replay checks, retired revisions and
//! the fixed-range observation clock carried through older ingests. Pure:
//! the Hub server owns persistence and passes the clock.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::delta::apply_stats_patch;
use crate::fixed_range::{
    DetailRow, MAX_DAILY_RANGE_PAGES, admit_fixed_range_index, admit_fixed_range_page, compare_fixed_range_rows,
    decode_fixed_range_period, fixed_range_row_key, page_json, ranges_match_device_day,
};

pub const MAX_STAGED_UPLOADS: usize = 4;
pub const STAGE_IDLE_MS: i64 = 5 * 60_000;
pub const MAX_REPLACEMENTS_PER_OBSERVATION: usize = 32;

fn ts(value: Option<&Value>) -> Option<i64> {
    let s = value?.as_str()?;
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp_millis())
}

/// `retireFixedRangeSnapshot`.
pub fn retire_fixed_range_snapshot(snapshot: &Value) -> Value {
    let mut retired = snapshot.get("retiredRevisions").and_then(Value::as_array).cloned().unwrap_or_default();
    retired.push(snapshot.get("revision").cloned().unwrap_or(Value::Null));
    json!({ "observedAt": snapshot.get("observedAt").cloned().unwrap_or(Value::Null), "revision": null,
        "pageCount": 0, "pages": [], "retiredRevisions": retired })
}

/// `rememberFixedRangeObservation(record, previous)`.
pub fn remember_fixed_range_observation(record: &mut Value, previous: Option<&Value>) {
    let Some(prev) = previous else { return };
    let latest = prev.get("fixedRangeObservedAt").filter(|v| !v.is_null()).or_else(|| prev.get("updatedAt"));
    let (Some(latest_time), incoming) = (ts(latest), ts(record.get("updatedAt"))) else { return };
    if incoming.is_none_or(|i| latest_time > i) {
        record["fixedRangeObservedAt"] = latest.cloned().unwrap_or(Value::Null);
    }
}

/// `hasCurrentFixedRangeObservation`.
pub fn has_current_fixed_range_observation(device: Option<&Value>) -> bool {
    device.is_some_and(|d| !d.get("fixedRangeObservedAt").is_some_and(crate::delta::truthy))
}

/// `withoutFixedRangeObservation`.
pub fn without_fixed_range_observation(device: &Value) -> Value {
    let mut d = device.clone();
    if let Some(m) = d.as_object_mut() {
        m.shift_remove("fixedRangeObservedAt");
    }
    d
}

fn row_from(value: &Value) -> Option<DetailRow> {
    let a = value.as_array().filter(|a| a.len() == 4)?;
    Some((a[0].as_str()?.into(), a[1].as_str()?.into(), a[2].as_str()?.into(), a[3].clone()))
}

/// `applyFixedRangePageDelta(delta, baseRows)`.
pub fn apply_fixed_range_page_delta(delta: &Value, base_rows: &[DetailRow]) -> Option<Vec<DetailRow>> {
    let upsert = delta.get("upsert")?.as_array()?;
    let remove = delta.get("remove")?.as_array()?;
    let mut rows: Vec<(String, DetailRow)> = base_rows.iter().map(|r| (fixed_range_row_key(r), r.clone())).collect();
    for key in remove {
        let key = key.as_str()?;
        let pos = rows.iter().position(|(k, _)| k == key)?;
        rows.remove(pos);
    }
    let mut added = HashSet::new();
    for row in upsert {
        let detail = row_from(row)?;
        let key = fixed_range_row_key(&detail);
        if !added.insert(key.clone()) {
            return None;
        }
        match rows.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = detail,
            None => rows.push((key, detail)),
        }
    }
    let mut out: Vec<DetailRow> = rows.into_iter().map(|(_, r)| r).collect();
    out.sort_by(compare_fixed_range_rows);
    Some(out)
}

/// `fixedRangeRequestPages(payload)`: the pages one request carries.
pub fn fixed_range_request_pages(payload: &Value) -> Option<Vec<Value>> {
    let Some(pages) = payload.get("pages") else { return Some(vec![payload.clone()]) };
    let max = MAX_DAILY_RANGE_PAGES as i64;
    if let Some(first) = payload.get("firstPage") {
        let list = pages.as_array().filter(|l| !l.is_empty())?;
        let first = first.as_i64().filter(|f| *f >= 0 && f + list.len() as i64 <= max)?;
        let base = payload.get("baseRevision").and_then(Value::as_str);
        let mut out = Vec::new();
        for (offset, entry) in list.iter().enumerate() {
            let mut entry = entry.clone();
            if let (Some(n), Some(base)) = (entry.as_i64().filter(|n| *n >= 0), base) {
                entry = json!({ "delta": { "baseRevision": base, "basePage": n, "upsert": [], "remove": [] } });
            }
            let map = entry.as_object_mut()?;
            map.insert("page".into(), json!(first + offset as i64));
            for k in ["revision", "observedAt", "sessionTitleSyncGeneration"] {
                match payload.get(k) {
                    Some(v) => map.insert(k.into(), v.clone()),
                    None => map.shift_remove(k),
                };
            }
            out.push(entry);
        }
        return Some(out);
    }
    let list = pages.as_array().filter(|l| l.len() >= 2 && l.len() as i64 <= max)?;
    let first = list[0].get("page").and_then(Value::as_i64).filter(|p| *p >= 0 && p + list.len() as i64 <= max)?;
    let same = |p: &Value, k: &str| p.get(k) == list[0].get(k);
    list.iter()
        .enumerate()
        .all(|(i, p)| {
            p.get("page").and_then(Value::as_i64) == Some(first + i as i64)
                && same(p, "revision")
                && same(p, "observedAt")
                && same(p, "sessionTitleSyncGeneration")
        })
        .then(|| list.clone())
}

/// A staged or published page: admitted rows, or a hash a whole-range
/// replay proved.
#[derive(Debug, Clone, PartialEq)]
pub enum StagedPage {
    Rows(Vec<DetailRow>),
    Hash(String),
}

/// The published snapshot `accept` compares against.
#[derive(Debug, Clone, Default)]
pub struct PublishedSnapshot {
    pub observed_at: Option<String>,
    pub revision: Option<String>,
    pub ranges: Map<String, Value>,
    pub page_count: Option<usize>,
    /// Every page's rows, when loaded.
    pub pages: Option<Vec<Vec<DetailRow>>>,
    /// The rows of the page this request replays (`baseRows`).
    pub base_rows: Option<Vec<DetailRow>>,
    /// The rows of `payload.page` for a same-revision replay (`rows`).
    pub rows: Option<Vec<DetailRow>>,
    pub page_hashes: Vec<String>,
    pub title_generation: Value,
    pub retired_revisions: Vec<String>,
}

/// A completed publication.
#[derive(Debug, Clone, PartialEq)]
pub struct FixedRangeSnapshot {
    pub observed_at: String,
    pub revision: String,
    pub ranges: Map<String, Value>,
    pub pages: Vec<StagedPage>,
    pub title_generation: Value,
    pub retired_revisions: Vec<String>,
}

/// `accept` result.
#[derive(Debug, Clone, PartialEq)]
pub struct AcceptOutcome {
    pub status: u16,
    pub complete: Option<bool>,
    pub needs_base_rows: bool,
    pub snapshot: Option<FixedRangeSnapshot>,
}

impl AcceptOutcome {
    fn status(status: u16) -> Self {
        AcceptOutcome { status, complete: None, needs_base_rows: false, snapshot: None }
    }

    fn ok(complete: bool) -> Self {
        AcceptOutcome { status: 200, complete: Some(complete), needs_base_rows: false, snapshot: None }
    }

    fn needs_base() -> Self {
        AcceptOutcome { needs_base_rows: true, ..Self::status(409) }
    }
}

#[derive(Debug, Clone)]
struct Stage {
    observed_at: String,
    revision: String,
    ranges: Map<String, Value>,
    total_pages: usize,
    pages: Vec<StagedPage>,
    title_generation: Value,
    projects_enabled: bool,
    expires_at: i64,
}

/// `createFixedRangeUploads()`.
#[derive(Debug, Default)]
pub struct FixedRangeUploads {
    stages: HashMap<String, Stage>,
}

fn valid_revision(r: &str) -> bool {
    (16..=64).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
}

impl FixedRangeUploads {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn discard(&mut self, device_id: &str) {
        self.stages.remove(device_id);
    }

    /// `accept(deviceId, payload, device, preserveSessionTitles, published)`.
    pub fn accept(
        &mut self,
        device_id: &str,
        payload: &Value,
        device: Option<&Value>,
        preserve_titles: bool,
        published: Option<&PublishedSnapshot>,
        now_ms: i64,
    ) -> AcceptOutcome {
        let revision = payload.get("revision").and_then(Value::as_str).filter(|r| valid_revision(r));
        let page_no = payload.get("page").and_then(Value::as_u64).map(|p| p as usize);
        let (Some(revision), Some(page_no)) = (revision, page_no) else { return AcceptOutcome::status(400) };
        let Some(device) = device else { return AcceptOutcome::status(409) };
        let today_key = device.get("periodWindows").and_then(|w| w.get("today")).filter(|t| t.is_object());
        if !has_current_fixed_range_observation(Some(device))
            || today_key.is_none()
            || device.get("updatedAt") != payload.get("observedAt")
        {
            return AcceptOutcome::status(409);
        }
        let observed_at = payload.get("observedAt").and_then(Value::as_str).unwrap_or_default().to_string();
        let Some(observation_time) = ts(payload.get("observedAt")) else { return AcceptOutcome::status(400) };
        let published_time = published.and_then(|p| p.observed_at.as_deref()).and_then(|o| ts(Some(&json!(o))));
        if published_time.is_some_and(|p| p > observation_time) {
            return AcceptOutcome::status(409);
        }
        let title_generation = if preserve_titles {
            payload.get("sessionTitleSyncGeneration").cloned().unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let projects_enabled = device.get("projectsEnabled") != Some(&Value::Bool(false));
        let mut ranges_input = payload.get("ranges").cloned();
        if let Some(index_delta) = payload.get("indexDelta") {
            let patch = index_delta.get("patch").and_then(Value::as_array);
            if page_no != 0 || ranges_input.is_some() || patch.is_none_or(|p| p.len() > 20000) {
                return AcceptOutcome::status(400);
            }
            let Some(p) = published.filter(|p| {
                p.revision.is_some()
                    && p.revision.as_deref() == index_delta.get("baseRevision").and_then(Value::as_str)
                    && p.title_generation == title_generation
            }) else {
                return AcceptOutcome::status(409);
            };
            match apply_stats_patch(&Value::Object(p.ranges.clone()), &index_delta["patch"]) {
                Ok(r) => ranges_input = Some(r),
                Err(_) => return AcceptOutcome::status(400),
            }
        }
        let mut rows_input = payload.get("rows").cloned();
        let mut base_hash: Option<String> = None;
        if let Some(delta) = payload.get("delta") {
            let base_page = delta.get("basePage").and_then(Value::as_u64).map(|b| b as usize);
            let base_rev = delta.get("baseRevision").and_then(Value::as_str);
            let (Some(base_page), Some(base_rev), true) = (base_page, base_rev, rows_input.is_none()) else {
                return AcceptOutcome::status(400);
            };
            let Some(p) =
                published.filter(|p| p.revision.as_deref() == Some(base_rev) && p.title_generation == title_generation)
            else {
                return AcceptOutcome::status(409);
            };
            let base_rows =
                p.pages.as_ref().and_then(|pages| pages.get(base_page).cloned()).or_else(|| p.base_rows.clone());
            match base_rows {
                Some(rows) => match apply_fixed_range_page_delta(delta, &rows) {
                    Some(r) => {
                        rows_input =
                            Some(Value::Array(r.iter().map(|row| json!([row.0, row.1, row.2, row.3])).collect()))
                    }
                    None => return AcceptOutcome::status(400),
                },
                None => {
                    if p.revision.as_deref() == Some(revision) || p.page_count.is_none_or(|c| base_page >= c) {
                        return AcceptOutcome::status(409);
                    }
                    base_hash = p.page_hashes.get(base_page).cloned();
                    let (Some(up), Some(rm)) =
                        (delta.get("upsert").and_then(Value::as_array), delta.get("remove").and_then(Value::as_array))
                    else {
                        return AcceptOutcome::status(400);
                    };
                    if base_hash.is_none() || !up.is_empty() || !rm.is_empty() {
                        return AcceptOutcome::needs_base();
                    }
                }
            }
        }
        let admit_page = |total: usize| -> Option<Vec<DetailRow>> {
            if total == 0 {
                return rows_input.as_ref().and_then(Value::as_array).filter(|r| r.is_empty()).map(|_| Vec::new());
            }
            admit_fixed_range_page(rows_input.as_ref()?, preserve_titles, projects_enabled)
        };
        let total_pages_field = payload.get("totalPages").and_then(Value::as_i64);
        let index_matches = |ranges: &Map<String, Value>, total: usize| {
            page_no != 0
                || (total_pages_field == Some(total as i64)
                    && ranges_input
                        .as_ref()
                        .and_then(|r| admit_fixed_range_index(r, total as i64))
                        .is_some_and(|admitted| &admitted == ranges))
        };
        if let Some(p) = published.filter(|p| p.revision.as_deref() == Some(revision)) {
            let page = admit_page(p.page_count.unwrap_or(0));
            let same_rows = page.is_some() && page == p.rows;
            if p.observed_at.as_deref() != Some(observed_at.as_str())
                || p.title_generation != title_generation
                || !index_matches(&p.ranges, p.page_count.unwrap_or(0))
                || !same_rows
            {
                return AcceptOutcome::status(409);
            }
            return AcceptOutcome::ok(true);
        }
        let retired: Vec<String> = match published {
            Some(p) if published_time == Some(observation_time) => {
                let mut r = p.retired_revisions.clone();
                r.extend(p.revision.clone());
                r
            }
            _ => Vec::new(),
        };
        if retired.iter().any(|r| r == revision) || retired.len() > MAX_REPLACEMENTS_PER_OBSERVATION {
            return AcceptOutcome::status(409);
        }
        self.stages.retain(|_, s| s.expires_at > now_ms);
        let mut stage = self.stages.get(device_id).cloned();
        if page_no == 0 && stage.as_ref().is_none_or(|s| s.revision != revision) {
            let total = total_pages_field.unwrap_or(-1);
            let ranges = ranges_input.as_ref().and_then(|r| admit_fixed_range_index(r, total));
            let today = today_key.and_then(|t| t.get("key")).and_then(Value::as_str).unwrap_or("");
            let Some(ranges) = ranges.filter(|r| ranges_match_device_day(r, today)) else {
                return AcceptOutcome::status(400);
            };
            if stage.is_none() && self.stages.len() >= MAX_STAGED_UPLOADS {
                return AcceptOutcome::status(429);
            }
            stage = Some(Stage {
                observed_at: observed_at.clone(),
                revision: revision.to_string(),
                ranges,
                total_pages: total as usize,
                pages: Vec::new(),
                title_generation: title_generation.clone(),
                projects_enabled,
                expires_at: 0,
            });
        }
        let Some(stage) = stage.filter(|s| {
            s.revision == revision
                && s.observed_at == observed_at
                && page_no <= s.pages.len()
                && s.title_generation == title_generation
                && s.projects_enabled == projects_enabled
        }) else {
            return AcceptOutcome::status(409);
        };
        let page = if let (Some(hash), Some(p)) = (&base_hash, published) {
            let base_page = payload["delta"]["basePage"].as_u64().unwrap_or(0);
            let name = stage.ranges.iter().find(|(_, r)| {
                r.get("firstPage").and_then(Value::as_u64) == Some(page_no as u64)
                    && r.get("pageCount") == Some(&json!(1))
            });
            let ok = name.is_some_and(|(name, after)| {
                p.ranges.get(name).is_some_and(|before| {
                    before.get("pageCount") == Some(&json!(1))
                        && before.get("firstPage").and_then(Value::as_u64) == Some(base_page)
                        && ["start", "end", "sessions", "projects"].iter().all(|k| before.get(*k) == after.get(*k))
                        && (projects_enabled || before.get("projects").is_none_or(|v| v.as_u64() == Some(0)))
                })
            });
            if !ok {
                return AcceptOutcome::needs_base();
            }
            Some(StagedPage::Hash(hash.clone()))
        } else {
            admit_page(stage.total_pages).map(StagedPage::Rows)
        };
        if page_no < stage.pages.len() {
            if !index_matches(&stage.ranges, stage.total_pages) || page.as_ref() != Some(&stage.pages[page_no]) {
                return AcceptOutcome::status(409);
            }
            return AcceptOutcome::ok(false);
        }
        let Some(page) = page else { return AcceptOutcome::status(400) };
        let mut pages = stage.pages.clone();
        if stage.total_pages != 0 {
            pages.push(page);
        }
        if pages.len() != stage.total_pages {
            self.stages.insert(device_id.to_string(), Stage { pages, expires_at: now_ms + STAGE_IDLE_MS, ..stage });
            return AcceptOutcome::ok(false);
        }
        for (name, entry) in &stage.ranges {
            let first = entry.get("firstPage").and_then(Value::as_u64).unwrap_or(0) as usize;
            let count = entry.get("pageCount").and_then(Value::as_u64).unwrap_or(0) as usize;
            let slice = &pages[first.min(pages.len())..(first + count).min(pages.len())];
            if slice.len() == 1 && matches!(slice[0], StagedPage::Hash(_)) {
                continue;
            }
            let rows: Option<Vec<Vec<DetailRow>>> =
                slice.iter().map(|p| if let StagedPage::Rows(r) = p { Some(r.clone()) } else { None }).collect();
            if rows.and_then(|rows| decode_fixed_range_period(&stage.ranges, &rows, name)).is_none() {
                return AcceptOutcome::status(400);
            }
        }
        self.stages.remove(device_id);
        AcceptOutcome {
            snapshot: Some(FixedRangeSnapshot {
                observed_at,
                revision: revision.to_string(),
                ranges: stage.ranges,
                pages,
                title_generation: stage.title_generation,
                retired_revisions: retired,
            }),
            ..AcceptOutcome::ok(true)
        }
    }
}

/// Rows as JSON for a stored page.
pub fn staged_page_json(page: &StagedPage) -> Value {
    match page {
        StagedPage::Rows(rows) => page_json(rows),
        StagedPage::Hash(h) => json!({ "hash": h }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::{device, upload_pages};

    const NOW: i64 = 1_786_000_000_000;

    #[test]
    fn stages_pages_and_publishes_on_the_last() {
        let device = device();
        let pages = upload_pages(&device, 1200);
        assert!(pages.len() > 1);
        let mut uploads = FixedRangeUploads::new();
        for (i, page) in pages.iter().enumerate() {
            let out = uploads.accept("dev", page, Some(&device), false, None, NOW);
            assert_eq!(out.status, 200, "page {i}: {out:?}");
            assert_eq!(out.complete, Some(i + 1 == pages.len()));
            if i + 1 == pages.len() {
                let snap = out.snapshot.expect("snapshot");
                assert_eq!(snap.pages.len(), pages.len());
            }
        }
        // A wrong observation clock or a skipped page is refused.
        let mut stale = pages[0].clone();
        stale["observedAt"] = json!("2026-08-13T09:00:00.000Z");
        assert_eq!(uploads.accept("dev", &stale, Some(&device), false, None, NOW).status, 409);
        let mut uploads = FixedRangeUploads::new();
        assert_eq!(uploads.accept("dev", &pages[1], Some(&device), false, None, NOW).status, 409);
        let mut bad = pages[0].clone();
        bad["revision"] = json!("x");
        assert_eq!(uploads.accept("dev", &bad, Some(&device), false, None, NOW).status, 400);
    }

    #[test]
    fn page_deltas_apply_against_published_rows() {
        let base = vec![
            ("week".to_string(), "sessions".to_string(), "codex:a".to_string(), json!({ "totalTokens": 1 })),
            ("week".to_string(), "sessions".to_string(), "codex:b".to_string(), json!({ "totalTokens": 2 })),
        ];
        let delta = json!({ "upsert": [["week", "sessions", "codex:c", { "totalTokens": 3 }]],
            "remove": [fixed_range_row_key(&base[0])] });
        let rows = apply_fixed_range_page_delta(&delta, &base).expect("delta");
        assert_eq!(rows.iter().map(|r| r.2.as_str()).collect::<Vec<_>>(), ["codex:b", "codex:c"]);
        assert!(apply_fixed_range_page_delta(&json!({ "upsert": [], "remove": ["missing"] }), &base).is_none());
    }

    #[test]
    fn request_page_batches() {
        let daily = json!({ "firstPage": 2, "revision": "r", "observedAt": "t", "baseRevision": "b", "pages": [5, { "rows": [] }] });
        let pages = fixed_range_request_pages(&daily).expect("daily");
        assert_eq!(pages[0]["delta"]["basePage"], 5);
        assert_eq!(pages[0]["page"], 2);
        assert_eq!(pages[1]["page"], 3);
        assert_eq!(pages[1]["revision"], "r");
        let batch = json!({ "pages": [{ "page": 0, "revision": "r" }, { "page": 1, "revision": "r" }] });
        assert_eq!(fixed_range_request_pages(&batch).map(|p| p.len()), Some(2));
        assert!(
            fixed_range_request_pages(
                &json!({ "pages": [{ "page": 0, "revision": "r" }, { "page": 2, "revision": "r" }] })
            )
            .is_none()
        );
        assert_eq!(fixed_range_request_pages(&json!({ "page": 0 })).map(|p| p.len()), Some(1));
    }

    #[test]
    fn observation_clock_helpers() {
        let mut record = json!({ "updatedAt": "2026-08-13T09:00:00.000Z" });
        remember_fixed_range_observation(&mut record, Some(&json!({ "updatedAt": "2026-08-13T10:00:00.000Z" })));
        assert_eq!(record["fixedRangeObservedAt"], "2026-08-13T10:00:00.000Z");
        assert!(!has_current_fixed_range_observation(Some(&record)));
        assert!(has_current_fixed_range_observation(Some(&without_fixed_range_observation(&record))));
        let retired =
            retire_fixed_range_snapshot(&json!({ "observedAt": "t", "revision": "r1", "retiredRevisions": ["r0"] }));
        assert_eq!(retired["retiredRevisions"], json!(["r0", "r1"]));
        assert_eq!(retired["revision"], Value::Null);
    }
}
