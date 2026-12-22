//! Paged all-time project rollups — upstream `src/shared/projectPages.js`.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::json::now_ms;
use tm_sync::delta::json_bytes as json_len;

pub const MAX_PROJECT_PAGES: usize = 32;
/// `FIXED_RANGE_PAGE_BYTES` (512 KiB of rows per page).
pub const PAGE_BYTES: usize = 512 * 1024;
const STAGE_TTL_MS: i64 = 300_000;

pub fn valid_project_revision(revision: Option<&Value>) -> bool {
    revision
        .and_then(Value::as_str)
        .is_some_and(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// `projectSnapshotMatches` against a device's stored meta.
pub fn project_snapshot_matches(device: Option<&serde_json::Map<String, Value>>, revision: Option<&str>) -> bool {
    let (Some(device), Some(revision)) = (device, revision) else { return false };
    device.get("projectsEnabled") != Some(&Value::Bool(false))
        && device.get("allTimeProjectsOmitted") == Some(&Value::Bool(true))
        && device.get("allTimeProjectsRevision").and_then(Value::as_str) == Some(revision)
}

/// A published rollup: `{ revision, pageCount, pages }`.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectSnapshot {
    pub revision: String,
    pub pages: Vec<Vec<Value>>,
}

impl ProjectSnapshot {
    pub fn to_value(&self) -> Value {
        json!({"revision": self.revision, "pageCount": self.pages.len(), "pages": self.pages})
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        let revision = value.get("revision")?.as_str()?.to_string();
        let pages = value.get("pages")?.as_array()?.iter().map(|p| p.as_array().cloned().unwrap_or_default()).collect();
        Some(Self { revision, pages })
    }
}

/// `expandProjectPage`: a page sent as changes against the published page.
pub fn expand_project_page(
    payload: &Value,
    base_revision: Option<&str>,
    base_rows: Option<&Vec<Value>>,
) -> Option<Value> {
    if !crate::json::truthy(payload.get("baseRevision")) {
        return Some(payload.clone());
    }
    let changes = payload.get("changes")?.as_array()?;
    if payload.get("baseRevision").and_then(Value::as_str) != base_revision {
        return None;
    }
    let base_rows = base_rows?;
    let mut updates: Vec<(Value, Value)> = Vec::new();
    for change in changes {
        let pair = change.as_array().filter(|c| c.len() == 2)?;
        if updates.iter().any(|(k, _)| *k == pair[0]) {
            return None;
        }
        updates.push((pair[0].clone(), pair[1].clone()));
    }
    let rows: Vec<Value> = base_rows
        .iter()
        .map(|row| {
            let key = row.get(0).cloned().unwrap_or(Value::Null);
            match updates.iter().position(|(k, _)| *k == key) {
                Some(i) => {
                    let (_, value) = updates.remove(i);
                    json!([key, value])
                }
                None => row.clone(),
            }
        })
        .collect();
    if !updates.is_empty() {
        return None;
    }
    let mut out = payload.clone();
    out["rows"] = Value::Array(rows);
    Some(out)
}

struct Staged {
    revision: String,
    page_count: usize,
    updated_at: i64,
    pages: Vec<Vec<Value>>,
    last_key: String,
}

/// Result of accepting one page.
pub struct PageResult {
    pub status: u16,
    pub complete: bool,
    pub snapshot: Option<ProjectSnapshot>,
}

fn status(code: u16) -> PageResult {
    PageResult { status: code, complete: false, snapshot: None }
}

#[derive(Default)]
pub struct ProjectUploads {
    pending: HashMap<String, Staged>,
}

impl ProjectUploads {
    pub fn discard(&mut self, device_id: &str) {
        self.pending.remove(device_id);
    }

    pub fn accept(
        &mut self,
        device_id: &str,
        payload: &Value,
        device: Option<&serde_json::Map<String, Value>>,
        published: Option<&ProjectSnapshot>,
    ) -> PageResult {
        let revision = payload.get("revision");
        let page = payload.get("page").and_then(Value::as_u64).map(|p| p as usize);
        let page_count = payload.get("pageCount").and_then(Value::as_u64).map(|p| p as usize);
        let rows = payload.get("rows").and_then(Value::as_array);
        let (true, Some(page), Some(page_count), Some(rows)) =
            (valid_project_revision(revision), page, page_count, rows)
        else {
            return status(400);
        };
        let revision = revision.and_then(Value::as_str).unwrap_or("").to_string();
        let rows_valid = rows.iter().all(|row| {
            row.as_array()
                .is_some_and(|r| r.len() == 2 && r[0].as_str().is_some_and(|k| !k.is_empty()) && r[1].is_object())
        });
        if !(1..=MAX_PROJECT_PAGES).contains(&page_count)
            || page >= page_count
            || rows.is_empty()
            || json_len(&Value::Array(rows.clone())) > PAGE_BYTES
            || !rows_valid
        {
            return status(400);
        }
        if !project_snapshot_matches(device, Some(&revision)) {
            return status(409);
        }
        if published.is_some_and(|p| project_snapshot_matches(device, Some(&p.revision))) {
            return PageResult { status: 200, complete: true, snapshot: None };
        }
        let now = now_ms();
        if page == 0 {
            self.pending.retain(|_, upload| now - upload.updated_at < STAGE_TTL_MS);
            if !self.pending.contains_key(device_id) && self.pending.len() >= 4 {
                return status(409);
            }
            self.pending.insert(
                device_id.to_string(),
                Staged {
                    revision: revision.clone(),
                    page_count,
                    updated_at: now,
                    pages: Vec::new(),
                    last_key: String::new(),
                },
            );
        }
        let Some(staged) = self.pending.get_mut(device_id) else { return status(409) };
        if staged.revision != revision
            || staged.page_count != page_count
            || staged.pages.len() != page
            || now - staged.updated_at >= STAGE_TTL_MS
        {
            return status(409);
        }
        let mut last_key = staged.last_key.clone();
        for row in rows {
            let key = row[0].as_str().unwrap_or("");
            if crate::json::js_cmp(key, &last_key) != std::cmp::Ordering::Greater {
                return status(400);
            }
            last_key = key.to_string();
        }
        staged.pages.push(rows.clone());
        staged.updated_at = now;
        staged.last_key = last_key;
        if staged.pages.len() < page_count {
            return PageResult { status: 200, complete: false, snapshot: None };
        }
        let staged = self.pending.remove(device_id).expect("staged upload");
        PageResult { status: 200, complete: true, snapshot: Some(ProjectSnapshot { revision, pages: staged.pages }) }
    }
}
