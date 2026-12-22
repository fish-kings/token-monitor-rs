//! Client-side fixed-range page building (the pure half of upstream
//! `src/shared/fixedRangeClient.js`): `fixedRangeUploadPages`,
//! `fixedRangeDeltaPages`, `withFixedRangeIndexDelta`,
//! `fixedRangeRequestBodies`, `dailyRangeRequestBodies` and the
//! `/api/fixed-ranges` URL. The HTTP half is `client::fixed_ranges`.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::delta::{MAX_UPLOAD_BYTES, stats_patch};
use crate::fixed_range::{
    DetailRow, FIXED_RANGE_PAGE_BYTES, MAX_DAILY_RANGE_PAGES, MAX_FIXED_RANGE_PAGES, RowTooLarge,
    encode_fixed_range_snapshot, fixed_range_row_key, page_json,
};

fn body(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// `encodeURIComponent` for a query value.
pub fn encode_query(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `fixedRangeUrl(hubUrl, deviceId)`.
pub fn fixed_range_url(hub_url: &str, device_id: &str) -> String {
    format!("{}/api/fixed-ranges?deviceId={}", hub_url.trim_end_matches('/'), encode_query(device_id))
}

/// `fixedRangeUploadPages(record, options)`: one upload request per page
/// (page 0 carries the index). `revision` is the new publication id.
pub fn fixed_range_upload_pages(
    record: &Value,
    sync_session_titles: bool,
    session_title_sync_generation: Option<i64>,
    revision: &str,
) -> Result<Vec<Value>, RowTooLarge> {
    let snap = encode_fixed_range_snapshot(record, FIXED_RANGE_PAGE_BYTES, sync_session_titles)?;
    let daily = record.get("dailySessionPeriods").is_some_and(crate::delta::truthy);
    let max = if daily { MAX_DAILY_RANGE_PAGES } else { MAX_FIXED_RANGE_PAGES };
    if snap.ranges.is_empty() || snap.pages.len() > max {
        return Ok(Vec::new());
    }
    let total = snap.pages.len();
    let empty: Vec<Vec<DetailRow>> = vec![Vec::new()];
    let pages = if total > 0 { &snap.pages } else { &empty };
    Ok(pages
        .iter()
        .enumerate()
        .map(|(page, rows)| {
            let mut p = Map::new();
            p.insert("observedAt".into(), record.get("updatedAt").cloned().unwrap_or(Value::Null));
            p.insert("revision".into(), json!(revision));
            p.insert("page".into(), json!(page));
            p.insert("rows".into(), page_json(rows));
            if sync_session_titles && let Some(g) = session_title_sync_generation {
                p.insert("sessionTitleSyncGeneration".into(), json!(g));
            }
            if page == 0 {
                p.insert("ranges".into(), Value::Object(snap.ranges.clone()));
                p.insert("totalPages".into(), json!(total));
            }
            Value::Object(p)
        })
        .collect())
}

fn rows_of(page: &Value) -> Vec<Value> {
    page.get("rows").and_then(Value::as_array).cloned().unwrap_or_default()
}

fn detail(row: &Value) -> Option<DetailRow> {
    let a = row.as_array().filter(|a| a.len() == 4)?;
    Some((a[0].as_str()?.into(), a[1].as_str()?.into(), a[2].as_str()?.into(), a[3].clone()))
}

/// `fixedRangeDeltaPages(previous, next)`.
pub fn fixed_range_delta_pages(previous: &[Value], next: &[Value]) -> Vec<Value> {
    let (Some(base), Some(index)) = (previous.first(), next.first()) else { return next.to_vec() };
    if base.get("sessionTitleSyncGeneration") != index.get("sessionTitleSyncGeneration") {
        return next.to_vec();
    }
    next.iter()
        .map(|page| {
            let rows = rows_of(page);
            let Some(name) = rows.first().and_then(|r| r.get(0)).and_then(Value::as_str) else { return page.clone() };
            let Some(old) = base.get("ranges").and_then(|r| r.get(name)) else { return page.clone() };
            let first = index["ranges"][name]["firstPage"].as_u64().unwrap_or(0);
            let offset = page["page"].as_u64().unwrap_or(0).saturating_sub(first);
            if offset >= old["pageCount"].as_u64().unwrap_or(0) {
                return page.clone();
            }
            let base_page = old["firstPage"].as_u64().unwrap_or(0) + offset;
            let base_rows = previous.get(base_page as usize).map(rows_of).unwrap_or_default();
            let mut old_rows: Vec<(String, Value)> =
                base_rows.iter().filter_map(|r| detail(r).map(|d| (fixed_range_row_key(&d), r.clone()))).collect();
            let mut upsert = Vec::new();
            for row in &rows {
                let Some(d) = detail(row) else { continue };
                let key = fixed_range_row_key(&d);
                match old_rows.iter().position(|(k, _)| *k == key) {
                    Some(pos) => {
                        if body(&old_rows[pos].1) != body(row) {
                            upsert.push(row.clone());
                        }
                        old_rows.remove(pos);
                    }
                    None => upsert.push(row.clone()),
                }
            }
            let mut delta = page.clone();
            if let Some(m) = delta.as_object_mut() {
                m.shift_remove("rows");
            }
            delta["delta"] = json!({ "baseRevision": base["revision"], "basePage": base_page, "upsert": upsert,
                "remove": old_rows.into_iter().map(|(k, _)| k).collect::<Vec<_>>() });
            if body(&delta).len() < body(page).len() { delta } else { page.clone() }
        })
        .collect()
}

/// `withFixedRangeIndexDelta(pages, previous)`.
pub fn with_fixed_range_index_delta(pages: &[Value], previous: &[Value]) -> Vec<Value> {
    let (Some(base), Some(first)) = (previous.first(), pages.first()) else { return pages.to_vec() };
    if base.get("sessionTitleSyncGeneration") != first.get("sessionTitleSyncGeneration") {
        return pages.to_vec();
    }
    let patch = stats_patch(base.get("ranges").unwrap_or(&Value::Null), first.get("ranges").unwrap_or(&Value::Null));
    let mut candidate = first.clone();
    if let Some(m) = candidate.as_object_mut() {
        m.shift_remove("ranges");
    }
    let len = patch.len();
    candidate["indexDelta"] = json!({ "baseRevision": base["revision"], "patch": patch });
    if len <= 20000 && body(&candidate).len() < body(first).len() {
        let mut out = vec![candidate];
        out.extend_from_slice(&pages[1..]);
        out
    } else {
        pages.to_vec()
    }
}

/// `fixedRangeRequestBodies(pages, maxBytes)`.
pub fn fixed_range_request_bodies(pages: &[Value], max_bytes: usize) -> Vec<String> {
    let (prefix, suffix) = ("{\"pages\":[", "]}");
    let mut out = Vec::new();
    let mut batch: Vec<String> = Vec::new();
    let mut bytes = prefix.len() + suffix.len();
    let flush = |batch: &mut Vec<String>, out: &mut Vec<String>| {
        if batch.len() == 1 {
            out.push(batch.remove(0));
        } else if !batch.is_empty() {
            out.push(format!("{prefix}{}{suffix}", batch.join(",")));
            batch.clear();
        }
    };
    for page in pages {
        let b = body(page);
        if !batch.is_empty() && bytes + 1 + b.len() > max_bytes {
            flush(&mut batch, &mut out);
            bytes = prefix.len() + suffix.len();
        }
        bytes += b.len() + usize::from(!batch.is_empty());
        batch.push(b);
    }
    flush(&mut batch, &mut out);
    out
}

/// `dailyRangeRequestBodies(pages)`.
pub fn daily_range_request_bodies(pages: &[Value]) -> Vec<String> {
    let Some(first_page) = pages.first() else { return Vec::new() };
    let revision = first_page.get("revision").cloned();
    let observed = first_page.get("observedAt").cloned();
    let generation = first_page.get("sessionTitleSyncGeneration").cloned();
    let base_revision = pages.iter().find_map(|p| p.get("delta")).and_then(|d| d.get("baseRevision")).cloned();
    let prefix = |first: u64| {
        let mut head = Map::new();
        for (k, v) in [("revision", &revision), ("observedAt", &observed), ("sessionTitleSyncGeneration", &generation)]
        {
            if let Some(v) = v {
                head.insert(k.into(), v.clone());
            }
        }
        head.insert("firstPage".into(), json!(first));
        if let Some(b) = &base_revision {
            head.insert("baseRevision".into(), b.clone());
        }
        let s = body(&Value::Object(head));
        format!("{},\"pages\":[", &s[..s.len() - 1])
    };
    let suffix = "]}";
    let mut out = Vec::new();
    let mut first = 0u64;
    let mut bodies: Vec<String> = Vec::new();
    let mut length = prefix(first).len() + suffix.len();
    for page in pages {
        let number = page.get("page").and_then(Value::as_u64).unwrap_or(0);
        let mut entry = page.clone();
        if let Some(m) = entry.as_object_mut() {
            for k in ["page", "revision", "observedAt", "sessionTitleSyncGeneration"] {
                m.shift_remove(k);
            }
        }
        let delta = entry.get("delta");
        let unchanged = entry.get("ranges").is_none()
            && entry.get("indexDelta").is_none()
            && delta.is_some_and(|d| {
                d.get("baseRevision") == base_revision.as_ref()
                    && d["upsert"].as_array().is_some_and(Vec::is_empty)
                    && d["remove"].as_array().is_some_and(Vec::is_empty)
            });
        let b = if unchanged { body(&entry["delta"]["basePage"]) } else { body(&entry) };
        if !bodies.is_empty() && length + 1 + b.len() > MAX_UPLOAD_BYTES {
            out.push(format!("{}{}{suffix}", prefix(first), bodies.join(",")));
            first = number;
            bodies.clear();
            length = prefix(first).len() + suffix.len();
        }
        length += b.len() + usize::from(!bodies.is_empty());
        bodies.push(b);
    }
    if !bodies.is_empty() {
        out.push(format!("{}{}{suffix}", prefix(first), bodies.join(",")));
    }
    out
}

/// Per-page rows keyed by page number (fetch side helper).
pub type PageRows = HashMap<u64, Vec<Value>>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delta::apply_stats_patch;
    use crate::fixed_range_uploads::{FixedRangeUploads, PublishedSnapshot, StagedPage};
    use crate::test_fixtures::device;

    #[test]
    fn upload_pages_carry_the_index_on_page_zero() {
        let d = device();
        let pages = fixed_range_upload_pages(&d, false, None, "0123456789abcdef-0001").expect("pages");
        assert!(pages[0].get("ranges").is_some());
        assert_eq!(pages[0]["totalPages"], pages.len());
        assert!(pages.iter().skip(1).all(|p| p.get("ranges").is_none()));
        assert_eq!(fixed_range_url("http://h/", "a b"), "http://h/api/fixed-ranges?deviceId=a%20b");
    }

    #[test]
    fn deltas_round_trip_through_the_hub_stage() {
        let d = device();
        let before = fixed_range_upload_pages(&d, false, None, "0123456789abcdef-0001").expect("before");
        let mut changed = d.clone();
        changed["nativeRanges"]["week"]["sessions"]["codex:s0"]["totalTokens"] = json!(5);
        changed["nativeRanges"]["week"]["totalTokens"] = json!(204);
        let after = fixed_range_upload_pages(&changed, false, None, "0123456789abcdef-0002").expect("after");
        let deltas = with_fixed_range_index_delta(&fixed_range_delta_pages(&before, &after), &before);
        assert!(deltas.iter().any(|p| p.get("delta").is_some()));
        assert!(deltas[0].get("indexDelta").is_some());
        let index = apply_stats_patch(&before[0]["ranges"], &deltas[0]["indexDelta"]["patch"]).expect("index");
        assert_eq!(index, after[0]["ranges"]);

        // Publish `before`, then send the delta pages.
        let mut uploads = FixedRangeUploads::new();
        let mut snapshot = None;
        for p in &before {
            let out = uploads.accept("dev", p, Some(&d), false, None, 0);
            assert_eq!(out.status, 200, "{out:?}");
            snapshot = out.snapshot.or(snapshot);
        }
        let snap = snapshot.expect("published");
        let rows: Vec<Vec<DetailRow>> =
            snap.pages.iter().map(|p| if let StagedPage::Rows(r) = p { r.clone() } else { Vec::new() }).collect();
        let published = PublishedSnapshot {
            observed_at: Some(snap.observed_at.clone()),
            revision: Some(snap.revision.clone()),
            ranges: snap.ranges.clone(),
            page_count: Some(rows.len()),
            pages: Some(rows),
            ..Default::default()
        };
        let mut done = None;
        for p in &deltas {
            let out = uploads.accept("dev", p, Some(&d), false, Some(&published), 0);
            assert_eq!(out.status, 200, "{out:?}");
            done = out.snapshot.or(done);
        }
        assert_eq!(done.expect("republished").ranges, after[0]["ranges"].as_object().cloned().expect("ranges"));
    }

    #[test]
    fn request_bodies_batch_within_budget() {
        let pages: Vec<Value> = (0..5).map(|i| json!({ "page": i, "rows": ["x".repeat(40)] })).collect();
        let bodies = fixed_range_request_bodies(&pages, 150);
        assert!(bodies.len() > 1);
        assert!(bodies.iter().all(|b| b.len() <= 150 || !b.starts_with("{\"pages\"")));
        let daily = daily_range_request_bodies(&[
            json!({ "page": 0, "revision": "r", "observedAt": "t", "ranges": {}, "rows": [] }),
            json!({ "page": 1, "revision": "r", "observedAt": "t", "delta": { "baseRevision": "b", "basePage": 3, "upsert": [], "remove": [] } }),
        ]);
        assert_eq!(daily.len(), 1);
        let parsed: Value = serde_json::from_str(&daily[0]).expect("json");
        assert_eq!(parsed["firstPage"], 0);
        assert_eq!(parsed["baseRevision"], "b");
        assert_eq!(parsed["pages"][1], 3);
    }
}
