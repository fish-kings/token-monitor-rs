//! All-time project rollup pages (`/api/all-time-projects`).
//!
//! Ports upstream `src/shared/projectPages.js` (Hub staging:
//! `createProjectUploads`, `expandProjectPage`, `projectPageResponse`,
//! `projectSnapshotMatches`) and the pure half of
//! `src/shared/projectPageClient.js` (`projectPageUpload`,
//! `projectUploadPages`). The HTTP half is `client::project_pages`.

use std::collections::HashMap;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::fixed_range::FIXED_RANGE_PAGE_BYTES;
use crate::fixed_range_pages::encode_query;

/// `MAX_PROJECT_PAGES`.
pub const MAX_PROJECT_PAGES: usize = 32;
const STAGE_MS: i64 = 300_000;

/// `validProjectRevision`.
pub fn valid_project_revision(revision: Option<&Value>) -> bool {
    revision
        .and_then(Value::as_str)
        .is_some_and(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// A project snapshot to upload: sorted `[key, project]` rows and their hash.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectUpload {
    pub revision: String,
    pub rows: Vec<Value>,
}

/// `projectPageUpload(summary)`.
pub fn project_page_upload(summary: &Value) -> Option<ProjectUpload> {
    if summary.get("projectsEnabled") == Some(&Value::Bool(false)) {
        return None;
    }
    let projects = summary.get("allTime")?.get("projects")?.as_object()?;
    let mut rows: Vec<(&String, &Value)> = projects.iter().collect();
    rows.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    if rows.is_empty() {
        return None;
    }
    let rows: Vec<Value> = rows.into_iter().map(|(k, v)| json!([k, v])).collect();
    let revision = sha256_hex(&serde_json::to_string(&rows).unwrap_or_default());
    Some(ProjectUpload { revision, rows })
}

/// `projectPagesUrl(base, deviceId)`.
pub fn project_pages_url(base: &str, device_id: &str) -> String {
    format!("{}/api/all-time-projects?deviceId={}", base.trim_end_matches('/'), encode_query(device_id))
}

/// A row larger than a page, or a snapshot over [`MAX_PROJECT_PAGES`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectPagesTooLarge;

impl std::fmt::Display for ProjectPagesTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("project snapshot exceeds page budget")
    }
}

impl std::error::Error for ProjectPagesTooLarge {}

/// `projectUploadPages(upload)`: `{revision, page, pageCount, rows}` pages.
pub fn project_upload_pages(upload: &ProjectUpload) -> Result<Vec<Value>, ProjectPagesTooLarge> {
    let mut pages: Vec<Vec<Value>> = Vec::new();
    let mut page: Vec<Value> = Vec::new();
    let mut bytes = 2usize;
    for row in &upload.rows {
        let row_bytes = crate::delta::json_bytes(row);
        if row_bytes + 2 > FIXED_RANGE_PAGE_BYTES {
            return Err(ProjectPagesTooLarge);
        }
        if bytes + row_bytes + usize::from(!page.is_empty()) > FIXED_RANGE_PAGE_BYTES {
            pages.push(std::mem::take(&mut page));
            bytes = 2;
        }
        bytes += row_bytes + usize::from(!page.is_empty());
        page.push(row.clone());
    }
    pages.push(page);
    if pages.len() > MAX_PROJECT_PAGES {
        return Err(ProjectPagesTooLarge);
    }
    let count = pages.len();
    Ok(pages
        .into_iter()
        .enumerate()
        .map(|(i, rows)| json!({ "revision": upload.revision, "page": i, "pageCount": count, "rows": rows }))
        .collect())
}

/// `projectSnapshotMatches(device, snapshot)`.
pub fn project_snapshot_matches(device: Option<&Value>, snapshot: Option<&Value>) -> bool {
    let (Some(d), Some(s)) = (device, snapshot) else { return false };
    d.get("projectsEnabled") != Some(&Value::Bool(false))
        && d.get("allTimeProjectsOmitted").is_some_and(crate::delta::truthy)
        && d.get("allTimeProjectsRevision").is_some()
        && d.get("allTimeProjectsRevision") == s.get("revision")
}

/// `projectPageResponse(snapshot, revision, page)`: `(status, body | page)`.
pub fn project_page_response(
    snapshot: Option<&Value>,
    revision: Option<&str>,
    page: Option<&str>,
) -> (u16, Option<Value>) {
    let Some(s) = snapshot else { return (404, None) };
    let Some(page) = page else {
        return (200, Some(json!({ "revision": s["revision"], "pageCount": s["pageCount"] })));
    };
    if revision != s.get("revision").and_then(Value::as_str) {
        return (409, None);
    }
    let valid = page == "0" || (!page.starts_with('0') && !page.is_empty() && page.bytes().all(|b| b.is_ascii_digit()));
    match page.parse::<u64>().ok().filter(|n| valid && *n < s["pageCount"].as_u64().unwrap_or(0)) {
        Some(n) => (200, Some(json!(n))),
        None => (404, None),
    }
}

/// `expandProjectPage(payload, baseRevision, baseRows)`.
pub fn expand_project_page(payload: &Value, base_revision: Option<&str>, base_rows: Option<&[Value]>) -> Option<Value> {
    let Some(base) = payload.get("baseRevision").filter(|b| crate::delta::truthy(b)) else {
        return Some(payload.clone());
    };
    let (Some(rows), Some(changes)) = (base_rows, payload.get("changes").and_then(Value::as_array)) else {
        return None;
    };
    if base.as_str() != base_revision {
        return None;
    }
    let mut updates: Vec<(Value, Value)> = Vec::new();
    for change in changes {
        let c = change.as_array().filter(|c| c.len() == 2)?;
        if updates.iter().any(|(k, _)| k == &c[0]) {
            return None;
        }
        updates.push((c[0].clone(), c[1].clone()));
    }
    let out: Vec<Value> = rows
        .iter()
        .map(|row| match updates.iter().position(|(k, _)| Some(k) == row.get(0)) {
            Some(pos) => {
                let (k, v) = updates.remove(pos);
                json!([k, v])
            }
            None => row.clone(),
        })
        .collect();
    if !updates.is_empty() {
        return None;
    }
    let mut p = payload.clone();
    p["rows"] = Value::Array(out);
    Some(p)
}

#[derive(Debug, Clone)]
struct ProjectStage {
    revision: String,
    page_count: usize,
    updated_at: i64,
    pages: Vec<Vec<Value>>,
    last_key: String,
}

/// `accept` result.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectAccept {
    pub status: u16,
    pub complete: Option<bool>,
    /// `{revision, pageCount, pages}` once every page has arrived.
    pub snapshot: Option<Value>,
}

/// `createProjectUploads()`.
#[derive(Debug, Default)]
pub struct ProjectUploads {
    pending: HashMap<String, ProjectStage>,
}

impl ProjectUploads {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn discard(&mut self, device_id: &str) {
        self.pending.remove(device_id);
    }

    pub fn accept(
        &mut self,
        device_id: &str,
        payload: &Value,
        device: Option<&Value>,
        published: Option<&Value>,
        now_ms: i64,
    ) -> ProjectAccept {
        let status = |s: u16| ProjectAccept { status: s, complete: None, snapshot: None };
        let page_count = payload.get("pageCount").and_then(Value::as_u64).map(|n| n as usize);
        let page = payload.get("page").and_then(Value::as_u64).map(|n| n as usize);
        let rows = payload.get("rows").and_then(Value::as_array);
        let ok = valid_project_revision(payload.get("revision"))
            && page_count.is_some_and(|c| (1..=MAX_PROJECT_PAGES).contains(&c))
            && page.zip(page_count).is_some_and(|(p, c)| p < c)
            && rows.is_some_and(|r| {
                !r.is_empty()
                    && crate::delta::json_bytes(&Value::Array(r.clone())) <= FIXED_RANGE_PAGE_BYTES
                    && r.iter().all(|row| {
                        row.as_array().is_some_and(|a| {
                            a.len() == 2 && a[0].as_str().is_some_and(|k| !k.is_empty()) && a[1].is_object()
                        })
                    })
            });
        if !ok {
            return status(400);
        }
        let (page, page_count, rows) = (page.unwrap_or(0), page_count.unwrap_or(0), rows.cloned().unwrap_or_default());
        let revision = payload["revision"].as_str().unwrap_or_default().to_string();
        if !project_snapshot_matches(device, Some(payload)) {
            return status(409);
        }
        if project_snapshot_matches(device, published) {
            return ProjectAccept { status: 200, complete: Some(true), snapshot: None };
        }
        if page == 0 {
            self.pending.retain(|_, u| now_ms - u.updated_at < STAGE_MS);
            if !self.pending.contains_key(device_id) && self.pending.len() >= 4 {
                return status(409);
            }
            self.pending.insert(
                device_id.into(),
                ProjectStage {
                    revision: revision.clone(),
                    page_count,
                    updated_at: now_ms,
                    pages: Vec::new(),
                    last_key: String::new(),
                },
            );
        }
        let Some(staged) = self.pending.get_mut(device_id).filter(|s| {
            s.revision == revision
                && s.page_count == page_count
                && s.pages.len() == page
                && now_ms - s.updated_at < STAGE_MS
        }) else {
            return status(409);
        };
        let mut last = staged.last_key.clone();
        for row in &rows {
            let key = row[0].as_str().unwrap_or_default();
            if key.encode_utf16().cmp(last.encode_utf16()) != std::cmp::Ordering::Greater {
                return status(400);
            }
            last = key.to_string();
        }
        staged.pages.push(rows);
        staged.updated_at = now_ms;
        staged.last_key = last;
        if staged.pages.len() < page_count {
            return ProjectAccept { status: 200, complete: Some(false), snapshot: None };
        }
        let staged = self.pending.remove(device_id).expect("staged");
        ProjectAccept {
            status: 200,
            complete: Some(true),
            snapshot: Some(json!({ "revision": revision, "pageCount": page_count, "pages": staged.pages })),
        }
    }
}

/// Verify fetched rows against their revision (`fetchProjectPages`' check).
pub fn verify_project_rows(rows: &[Value], revision: &str) -> Option<serde_json::Map<String, Value>> {
    if sha256_hex(&serde_json::to_string(rows).ok()?) != revision {
        return None;
    }
    Some(rows.iter().filter_map(|r| Some((r.get(0)?.as_str()?.to_string(), r.get(1)?.clone()))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary() -> Value {
        json!({ "allTime": { "projects": { "b": { "label": "B", "tokens": 2 }, "a": { "label": "A", "tokens": 1 } } } })
    }

    #[test]
    fn upload_is_sorted_and_hashed() {
        let up = project_page_upload(&summary()).expect("upload");
        assert_eq!(up.rows[0][0], "a");
        assert!(valid_project_revision(Some(&json!(up.revision))));
        assert!(
            project_page_upload(&json!({ "projectsEnabled": false, "allTime": { "projects": { "a": {} } } })).is_none()
        );
        let pages = project_upload_pages(&up).expect("pages");
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0]["pageCount"], 1);
        assert!(verify_project_rows(&up.rows, &up.revision).is_some());
        assert!(verify_project_rows(&up.rows[..1], &up.revision).is_none());
    }

    #[test]
    fn hub_staging_publishes_a_matching_snapshot() {
        let up = project_page_upload(&summary()).expect("upload");
        let page = project_upload_pages(&up).expect("pages").remove(0);
        let device = json!({ "allTimeProjectsOmitted": true, "allTimeProjectsRevision": up.revision });
        let mut uploads = ProjectUploads::new();
        let out = uploads.accept("d", &page, Some(&device), None, 0);
        assert_eq!((out.status, out.complete), (200, Some(true)));
        assert_eq!(out.snapshot.expect("snapshot")["pageCount"], 1);
        let other = json!({ "allTimeProjectsOmitted": true, "allTimeProjectsRevision": "0".repeat(64) });
        assert_eq!(uploads.accept("d", &page, Some(&other), None, 0).status, 409);
        assert_eq!(uploads.accept("d", &json!({ "revision": "x" }), Some(&device), None, 0).status, 400);
        let snap = json!({ "revision": up.revision, "pageCount": 1 });
        assert_eq!(project_page_response(Some(&snap), None, None).0, 200);
        assert_eq!(project_page_response(Some(&snap), Some("bad"), Some("0")).0, 409);
        assert_eq!(project_page_response(Some(&snap), Some(&up.revision), Some("0")), (200, Some(json!(0))));
        assert_eq!(project_page_response(Some(&snap), Some(&up.revision), Some("01")).0, 404);
    }

    #[test]
    fn delta_pages_expand_against_base_rows() {
        let base = vec![json!(["a", { "tokens": 1 }]), json!(["b", { "tokens": 2 }])];
        let payload = json!({ "revision": "r", "baseRevision": "old", "changes": [["b", { "tokens": 3 }]] });
        let expanded = expand_project_page(&payload, Some("old"), Some(&base)).expect("expand");
        assert_eq!(expanded["rows"][1], json!(["b", { "tokens": 3 }]));
        assert!(expand_project_page(&payload, Some("other"), Some(&base)).is_none());
        let unknown = json!({ "baseRevision": "old", "changes": [["z", {}]] });
        assert!(expand_project_page(&unknown, Some("old"), Some(&base)).is_none());
    }
}
