//! Shared test fixtures.

use serde_json::{Value, json};

/// A device whose native ranges describe 2026-08-13, with enough sessions
/// to span several small pages.
pub fn device() -> Value {
    let sessions: serde_json::Map<String, Value> = (0..12)
        .map(|i| {
            (
                format!("codex:s{i}"),
                json!({ "client": "codex", "sessionId": format!("s{i}"), "totalTokens": 10 + i,
                "lastUsedAt": "2026-08-13T09:00:00.000Z", "models": { "gpt-5": 10 + i } }),
            )
        })
        .collect();
    let total: i64 = (0..12).map(|i| 10 + i).sum();
    json!({
        "deviceId": "dev", "updatedAt": "2026-08-13T10:00:00.000Z",
        "periodWindows": { "today": { "key": "2026-08-13", "endsAt": "2026-08-14T00:00:00.000Z" } },
        "nativeRangeWindows": {
            "yesterday": { "start": "2026-08-12", "end": "2026-08-12" },
            "week": { "start": "2026-08-10", "end": "2026-08-13" },
            "last7": { "start": "2026-08-07", "end": "2026-08-13" },
            "last30": { "start": "2026-07-15", "end": "2026-08-13" }
        },
        "nativeRanges": {
            "yesterday": { "totalTokens": 0 },
            "week": { "totalTokens": total, "sessions": sessions },
            "last7": { "totalTokens": total },
            "last30": { "totalTokens": total }
        }
    })
}

/// Upload pages for [`device`] split at `page_bytes`.
pub fn upload_pages(device: &Value, page_bytes: usize) -> Vec<Value> {
    let snap = crate::fixed_range::encode_fixed_range_snapshot(device, page_bytes, false).expect("encode");
    let total = snap.pages.len();
    snap.pages
        .iter()
        .enumerate()
        .map(|(i, rows)| {
            let mut p = json!({ "observedAt": device["updatedAt"], "revision": "0123456789abcdef-0000",
                "page": i, "rows": crate::fixed_range::page_json(rows) });
            if i == 0 {
                p["ranges"] = Value::Object(snap.ranges.clone());
                p["totalPages"] = json!(total);
            }
            p
        })
        .collect()
}
