//! All-time project pages over HTTP (the transport half of upstream
//! `src/shared/projectPageClient.js`: `sendProjectPages`, `fetchProjectPages`).

use serde_json::{Map, Value, json};
use tm_limits::error::ProbeError;
use tm_limits::http::Transport;

use super::fixed_ranges::request;
use super::uploader::UPLOAD_TIMEOUT_MS;
use super::{json_body, send};
use crate::project_pages::{
    MAX_PROJECT_PAGES, ProjectUpload, project_pages_url, project_upload_pages, valid_project_revision,
    verify_project_rows,
};

fn body(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// `sendProjectPages(fetch, base, deviceId, upload, headers, previous)`.
pub fn send_project_pages(
    transport: &dyn Transport,
    base: &str,
    device_id: &str,
    upload: &ProjectUpload,
    headers: &[(String, String)],
    previous: Option<&ProjectUpload>,
) -> Result<(), ProbeError> {
    let url = project_pages_url(base, device_id);
    let mut headers: Vec<(String, String)> =
        headers.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("content-type")).cloned().collect();
    headers.push(("content-type".into(), "application/json".into()));
    let too_large = |e: crate::project_pages::ProjectPagesTooLarge| ProbeError::unavailable(e.to_string());
    let pages = project_upload_pages(upload).map_err(too_large)?;
    let old_pages = match previous {
        Some(p) => project_upload_pages(p).map_err(too_large)?,
        None => Vec::new(),
    };
    let attempt = |use_delta: bool| -> Result<bool, ProbeError> {
        for page in &pages {
            let mut text = body(page);
            let rows = page["rows"].as_array().cloned().unwrap_or_default();
            let index = page["page"].as_u64().unwrap_or(0) as usize;
            if let Some(old) = old_pages.get(index).and_then(|p| p["rows"].as_array()).filter(|_| use_delta)
                && old.len() == rows.len()
                && old.iter().zip(&rows).all(|(a, b)| a.get(0) == b.get(0))
            {
                {
                    let changes: Vec<Value> = rows
                        .iter()
                        .zip(old)
                        .filter(|(n, o)| body(&n[1]) != body(&o[1]))
                        .map(|(n, _)| n.clone())
                        .collect();
                    let delta = body(
                        &json!({ "revision": page["revision"], "page": page["page"], "pageCount": page["pageCount"],
                        "baseRevision": previous.map(|p| p.revision.clone()), "changes": changes }),
                    );
                    if delta.len() < text.len() {
                        text = delta;
                    }
                }
            }
            let response =
                send(transport, request(reqwest::Method::PUT, &url, &headers, Some(text)), UPLOAD_TIMEOUT_MS)?;
            if !response.ok() {
                if use_delta && response.status == 409 {
                    return Ok(false);
                }
                return Err(ProbeError::unavailable(format!("Hub returned {}", response.status)));
            }
            if json_body(&response).and_then(|b| b.get("complete").cloned()).is_some_and(|c| crate::delta::truthy(&c)) {
                return Ok(true);
            }
        }
        Err(ProbeError::unavailable("Hub did not publish the project snapshot"))
    };
    if !attempt(previous.is_some())? {
        attempt(false)?;
    }
    Ok(())
}

/// `fetchProjectPages(fetch, base, deviceId, revision, headers)`.
pub fn fetch_project_pages(
    transport: &dyn Transport,
    base: &str,
    device_id: &str,
    revision: &str,
    headers: &[(String, String)],
) -> Option<Map<String, Value>> {
    if !valid_project_revision(Some(&json!(revision))) {
        return None;
    }
    let url = project_pages_url(base, device_id);
    let get = |u: &str| {
        send(transport, request(reqwest::Method::GET, u, headers, None), UPLOAD_TIMEOUT_MS)
            .ok()
            .filter(|r| r.ok())
            .and_then(|r| json_body(&r))
    };
    let index = get(&url)?;
    let count =
        index.get("pageCount").and_then(Value::as_u64).filter(|c| (1..=MAX_PROJECT_PAGES as u64).contains(c))?;
    if index.get("revision").and_then(Value::as_str) != Some(revision) {
        return None;
    }
    let mut rows = Vec::new();
    for page in 0..count {
        let b = get(&format!("{url}&revision={revision}&page={page}"))?;
        rows.extend(b.get("rows")?.as_array()?.iter().cloned());
    }
    verify_project_rows(&rows, revision)
}

#[cfg(test)]
mod tests {
    use tm_limits::http::FixtureTransport;

    use super::*;
    use crate::project_pages::project_page_upload;

    #[test]
    fn sends_delta_pages_then_falls_back_on_conflict() {
        let t = FixtureTransport::new();
        let url = "http://hub/api/all-time-projects?deviceId=d";
        let projects = |tokens: u64| {
            json!({ "allTime": { "projects": { "a": { "tokens": tokens },
            "b": { "tokens": 5, "label": "x".repeat(300) }, "c": { "tokens": 6, "label": "y".repeat(300) } } } })
        };
        let old = project_page_upload(&projects(1)).expect("old");
        let new = project_page_upload(&projects(2)).expect("new");
        t.respond(url, Ok(tm_limits::http::Response::new(409, Vec::new(), Vec::new())));
        t.respond_json(url, 200, &json!({ "complete": true }));
        send_project_pages(t.as_ref(), "http://hub", "d", &new, &[], Some(&old)).expect("send");
        let bodies: Vec<Value> = t
            .requests
            .lock()
            .expect("lock")
            .iter()
            .map(|r| serde_json::from_slice(r.body.as_deref().unwrap_or(b"null")).expect("json"))
            .collect();
        assert_eq!(bodies[0]["baseRevision"], old.revision.as_str());
        assert_eq!(bodies[0]["changes"][0][1]["tokens"], 2);
        assert!(bodies[1].get("rows").is_some(), "full page after 409");
        // Fetch verifies the hash.
        let f = FixtureTransport::new();
        f.respond_json(url, 200, &json!({ "revision": new.revision, "pageCount": 1 }));
        f.respond_json(&format!("{url}&revision={}&page=0", new.revision), 200, &json!({ "rows": new.rows }));
        let rows = fetch_project_pages(f.as_ref(), "http://hub", "d", &new.revision, &[]).expect("rows");
        assert_eq!(rows["a"]["tokens"], 2);
    }
}
