//! Fixed-range uploads and reads over HTTP (the transport half of upstream
//! `src/shared/fixedRangeClient.js`: `uploadFixedRangeVersion`,
//! `uploadFixedRanges`, `fetchFixedRange`).

use serde_json::Value;
use tm_limits::error::ProbeError;
use tm_limits::http::{Redirect, Request, Transport};

use super::uploader::UPLOAD_TIMEOUT_MS;
use super::{json_body, send};
use crate::fixed_range::{
    DetailRow, MAX_DAILY_RANGE_PAGES, MAX_FIXED_RANGE_PAGES, daily_range_keys, decode_fixed_range_period,
};
use crate::fixed_range_pages::{
    daily_range_request_bodies, fixed_range_delta_pages, fixed_range_request_bodies, fixed_range_upload_pages,
    fixed_range_url, with_fixed_range_index_delta,
};
use crate::normalize::merge_periods;

/// Statuses that end an upload without an error (the caller recovers).
const RECOVERABLE: [u16; 5] = [400, 404, 405, 409, 413];

/// Title options for the pages.
#[derive(Debug, Clone, Copy, Default)]
pub struct RangeTitleOptions {
    pub sync_session_titles: bool,
    pub session_title_sync_generation: Option<i64>,
}

pub(crate) fn request(
    method: reqwest::Method,
    url: &str,
    headers: &[(String, String)],
    body: Option<String>,
) -> Request {
    let mut r = Request { method, ..Request::get(url) }.redirect(Redirect::Error);
    for (k, v) in headers {
        r = r.header(k.clone(), v.clone());
    }
    if let Some(b) = body {
        r = r.body(b.into_bytes());
    }
    r
}

fn put_all(
    transport: &dyn Transport,
    url: &str,
    headers: &[(String, String)],
    bodies: &[String],
) -> Result<u16, ProbeError> {
    for body in bodies {
        let response =
            send(transport, request(reqwest::Method::PUT, url, headers, Some(body.clone())), UPLOAD_TIMEOUT_MS)?;
        if !response.ok() {
            if RECOVERABLE.contains(&response.status) {
                return Ok(response.status);
            }
            return Err(ProbeError::unavailable(format!("Fixed range upload failed ({})", response.status)));
        }
        if json_body(&response).and_then(|b| b.get("complete").cloned()) == Some(Value::Bool(true)) {
            return Ok(200);
        }
    }
    Ok(0)
}

/// `uploadFixedRangeVersion`: the committed pages (the next delta baseline),
/// or `None` when the Hub did not publish them.
#[allow(clippy::too_many_arguments)]
pub fn upload_fixed_range_version(
    transport: &dyn Transport,
    hub_url: &str,
    record: &Value,
    headers: &[(String, String)],
    options: RangeTitleOptions,
    previous: &[Value],
    batch_supported: bool,
    index_delta_supported: bool,
) -> Result<Option<Vec<Value>>, ProbeError> {
    let device_id = record.get("deviceId").map(crate::delta::js_string).unwrap_or_default();
    let url = fixed_range_url(hub_url, &device_id);
    let daily = record.get("dailySessionPeriods").is_some_and(crate::delta::truthy);
    let revision = uuid::Uuid::new_v4().to_string();
    let full = match fixed_range_upload_pages(
        record,
        options.sync_session_titles,
        options.session_title_sync_generation,
        &revision,
    ) {
        Ok(f) => f,
        Err(_) if daily => return Ok(None),
        Err(e) => return Err(ProbeError::unavailable(e.to_string())),
    };
    let row_pages = fixed_range_delta_pages(previous, &full);
    let pages = if index_delta_supported { with_fixed_range_index_delta(&row_pages, previous) } else { row_pages };
    let has_delta = pages.iter().any(|p| p.get("delta").is_some() || p.get("indexDelta").is_some());
    let bodies: Vec<String> = if batch_supported && daily {
        daily_range_request_bodies(&pages)
    } else if batch_supported && has_delta {
        fixed_range_request_bodies(&pages, crate::delta::MAX_UPLOAD_BYTES)
    } else {
        pages.iter().map(|p| serde_json::to_string(p).unwrap_or_default()).collect()
    };
    let status = put_all(transport, &url, headers, &bodies)?;
    if status == 200 {
        return Ok(Some(full));
    }
    if ![400, 409, 413].contains(&status) || !has_delta {
        return Ok(None);
    }
    // A new revision abandons pages staged before the baseline was rejected.
    let revision = uuid::Uuid::new_v4().to_string();
    let full: Vec<Value> = full
        .into_iter()
        .map(|mut p| {
            p["revision"] = Value::String(revision.clone());
            p
        })
        .collect();
    let bodies: Vec<String> = full.iter().map(|p| serde_json::to_string(p).unwrap_or_default()).collect();
    Ok((put_all(transport, &url, headers, &bodies)? == 200).then_some(full))
}

/// `uploadFixedRanges`.
pub fn upload_fixed_ranges(
    transport: &dyn Transport,
    hub_url: &str,
    record: &Value,
    headers: &[(String, String)],
    options: RangeTitleOptions,
) -> Result<bool, ProbeError> {
    Ok(upload_fixed_range_version(transport, hub_url, record, headers, options, &[], false, false)?.is_some())
}

fn rows(page: &[Value]) -> Option<Vec<DetailRow>> {
    page.iter()
        .map(|r| {
            let a = r.as_array().filter(|a| a.len() == 4)?;
            Some((a[0].as_str()?.into(), a[1].as_str()?.into(), a[2].as_str()?.into(), a[3].clone()))
        })
        .collect()
}

/// `fetchFixedRange(fetch, hubUrl, deviceId, name, window, headers, expectedRevision)`.
pub fn fetch_fixed_range(
    transport: &dyn Transport,
    hub_url: &str,
    device_id: &str,
    name: &str,
    window: (&str, &str),
    headers: &[(String, String)],
    expected_revision: Option<&str>,
) -> Option<Value> {
    let base = format!("{}&daily=1", fixed_range_url(hub_url, device_id));
    let get = |url: &str| {
        send(transport, request(reqwest::Method::GET, url, headers, None), UPLOAD_TIMEOUT_MS)
            .ok()
            .filter(|r| r.ok())
            .and_then(|r| json_body(&r))
    };
    let index = get(&base)?;
    let revision = index.get("revision").and_then(Value::as_str)?.to_string();
    if expected_revision.is_some_and(|e| e != revision) {
        return None;
    }
    let ranges = index.get("ranges").and_then(Value::as_object).cloned().unwrap_or_default();
    let daily = !ranges.contains_key(name);
    let names: Vec<String> = if daily { daily_range_keys(window.0, window.1) } else { vec![name.to_string()] };
    let max = if daily { MAX_DAILY_RANGE_PAGES } else { MAX_FIXED_RANGE_PAGES } as u64;
    let ok = !names.is_empty()
        && names.iter().all(|key| {
            let Some(r) = ranges.get(key) else { return false };
            let (start, end) = if daily { (key.as_str(), key.as_str()) } else { window };
            let first = r.get("firstPage").and_then(Value::as_u64);
            let count = r.get("pageCount").and_then(Value::as_u64);
            r.get("start").and_then(Value::as_str) == Some(start)
                && r.get("end").and_then(Value::as_str) == Some(end)
                && first.zip(count).is_some_and(|(f, c)| f + c <= max)
        });
    if !ok {
        return None;
    }
    let url = format!("{base}&revision={}", crate::fixed_range_pages::encode_query(&revision));
    let mut periods = Vec::new();
    for key in &names {
        let first = ranges[key]["firstPage"].as_u64().unwrap_or(0);
        let count = ranges[key]["pageCount"].as_u64().unwrap_or(0);
        let mut pages = Vec::new();
        for page in first..first + count {
            let body = get(&format!("{url}&page={page}"))?;
            pages.push(rows(body.get("rows")?.as_array()?)?);
        }
        periods.push(decode_fixed_range_period(&ranges, &pages, key)?);
    }
    if daily { Some(merge_periods(periods.iter())) } else { periods.pop() }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tm_limits::http::FixtureTransport;

    use super::*;
    use crate::test_fixtures::device;

    #[test]
    fn uploads_then_reads_back_a_range() {
        let d = device();
        let t = FixtureTransport::new();
        let url = fixed_range_url("http://hub", "dev");
        t.respond_json(&url, 200, &json!({ "complete": true }));
        let committed = upload_fixed_range_version(
            t.as_ref(),
            "http://hub",
            &d,
            &[],
            RangeTitleOptions::default(),
            &[],
            false,
            false,
        )
        .expect("upload")
        .expect("committed");
        let index = &committed[0];
        let revision = index["revision"].as_str().expect("rev").to_string();
        // Serve it back.
        let f = FixtureTransport::new();
        let base = format!("{url}&daily=1");
        f.respond_json(&base, 200, &json!({ "revision": revision, "ranges": index["ranges"] }));
        for p in &committed {
            f.respond_json(
                &format!("{base}&revision={revision}&page={}", p["page"]),
                200,
                &json!({ "rows": p["rows"] }),
            );
        }
        let week = fetch_fixed_range(f.as_ref(), "http://hub", "dev", "week", ("2026-08-10", "2026-08-13"), &[], None)
            .expect("week");
        assert_eq!(week["totalTokens"], d["nativeRanges"]["week"]["totalTokens"]);
        assert!(
            fetch_fixed_range(f.as_ref(), "http://hub", "dev", "week", ("2026-08-09", "2026-08-13"), &[], None)
                .is_none()
        );
        assert!(
            fetch_fixed_range(
                f.as_ref(),
                "http://hub",
                "dev",
                "week",
                ("2026-08-10", "2026-08-13"),
                &[],
                Some("other")
            )
            .is_none()
        );
    }
}
