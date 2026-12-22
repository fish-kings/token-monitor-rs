//! RFC 6902 stats patches and upload baselines.
//!
//! Ports upstream `src/shared/hubDelta.js` (`statsPatch`, `applyStatsPatch`,
//! `createStatsStreamReceiver`) and `src/shared/uploadDelta.js`
//! (`createUploadBaselines`). Pure: no HTTP, usable by the Hub server.

use std::collections::VecDeque;

use serde_json::{Map, Value, json};

/// `x-token-monitor-upload` request header.
pub const UPLOAD_HEADER: &str = "x-token-monitor-upload";
/// `UPLOAD_VERSION`.
pub const UPLOAD_VERSION: &str = "1";
/// `MAX_UPLOAD_BYTES` (also `MAX_JSON_BODY_BYTES`, `shared/http.js`).
pub const MAX_UPLOAD_BYTES: usize = 2 * 1024 * 1024;
/// `MAX_JSON_BODY_BYTES`.
pub const MAX_JSON_BODY_BYTES: usize = MAX_UPLOAD_BYTES;

/// `JSON.stringify` byte length (UTF-8).
pub fn json_bytes(value: &Value) -> usize {
    serde_json::to_string(value).map(|s| s.len()).unwrap_or(0)
}

fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// `statsPatch`: add/remove/replace only. Arrays of unchanged length are
/// compared by index; structural array edits replace the whole array.
/// Rows under `…/sessions` and `…/projects` are compared atomically.
pub fn stats_patch(previous: &Value, next: &Value) -> Vec<Value> {
    let mut patch = Vec::new();
    visit(previous, next, "", &mut patch);
    patch
}

fn visit(before: &Value, after: &Value, path: &str, patch: &mut Vec<Value>) {
    if before == after {
        return;
    }
    match (before, after) {
        (Value::Array(b), Value::Array(a)) => {
            if b.len() != a.len() {
                patch.push(json!({ "op": "replace", "path": path, "value": after }));
                return;
            }
            for (i, (bv, av)) in b.iter().zip(a).enumerate() {
                visit(bv, av, &format!("{path}/{i}"), patch);
            }
        }
        (Value::Object(b), Value::Object(a)) => {
            for key in b.keys() {
                if !a.contains_key(key) {
                    patch.push(json!({ "op": "remove", "path": format!("{path}/{}", escape(key)) }));
                }
            }
            let rows = path.ends_with("/sessions") || path.ends_with("/projects");
            for (key, value) in a {
                let child = format!("{path}/{}", escape(key));
                match b.get(key) {
                    None => patch.push(json!({ "op": "add", "path": child, "value": value })),
                    Some(prev) if prev == value => {}
                    Some(_) if rows => patch.push(json!({ "op": "replace", "path": child, "value": value })),
                    Some(prev) => visit(prev, value, &child, patch),
                }
            }
        }
        _ => patch.push(json!({ "op": "replace", "path": path, "value": after })),
    }
}

/// Why a patch failed (`Error.message` upstream).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchError(pub &'static str);

impl std::fmt::Display for PatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for PatchError {}

fn is_array_index(key: &str) -> bool {
    key == "0" || (!key.is_empty() && !key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit()))
}

/// `applyStatsPatch`: applies atomically (the input is untouched; a failed
/// patch returns an error and no partial result).
pub fn apply_stats_patch(stats: &Value, patch: &Value) -> Result<Value, PatchError> {
    let entries = patch.as_array().ok_or(PatchError("invalid_stats_patch"))?;
    let mut result = stats.clone();
    for entry in entries {
        let op = entry.get("op").and_then(Value::as_str).unwrap_or("");
        let path = entry.get("path").and_then(Value::as_str);
        if !matches!(op, "add" | "remove" | "replace")
            || path.is_none()
            || (op != "remove" && entry.as_object().is_none_or(|o| !o.contains_key("value")))
        {
            return Err(PatchError("invalid_stats_patch"));
        }
        let path = path.unwrap_or_default();
        let value = entry.get("value").cloned().unwrap_or(Value::Null);
        if path.is_empty() {
            if op == "remove" {
                return Err(PatchError("invalid_stats_patch_root"));
            }
            result = value;
            continue;
        }
        let bad_tilde = path.match_indices('~').any(|(i, _)| !matches!(path.as_bytes().get(i + 1), Some(b'0' | b'1')));
        if !path.starts_with('/') || bad_tilde {
            return Err(PatchError("invalid_stats_pointer"));
        }
        let keys: Vec<String> = path[1..].split('/').map(|k| k.replace("~1", "/").replace("~0", "~")).collect();
        if !(result.is_object() || result.is_array()) {
            return Err(PatchError("invalid_stats_patch_parent"));
        }
        let mut parent = &mut result;
        for key in &keys[..keys.len() - 1] {
            let child = match parent {
                Value::Object(map) => map.get_mut(key),
                Value::Array(list) => {
                    if is_array_index(key) {
                        key.parse::<usize>().ok().and_then(|i| list.get_mut(i))
                    } else {
                        None
                    }
                }
                _ => None,
            }
            .ok_or(PatchError("missing_stats_patch_parent"))?;
            if !(child.is_object() || child.is_array()) {
                return Err(PatchError("invalid_stats_patch_parent"));
            }
            parent = child;
        }
        let key = keys.last().map(String::as_str).unwrap_or_default();
        match parent {
            Value::Array(list) => {
                let index = if key == "-" {
                    Some(list.len())
                } else if is_array_index(key) {
                    key.parse::<usize>().ok()
                } else {
                    None
                };
                let index = index
                    .filter(|i| *i <= list.len() && (op == "add" || *i < list.len()))
                    .ok_or(PatchError("invalid_stats_patch_index"))?;
                match op {
                    "add" => list.insert(index, value),
                    "remove" => {
                        list.remove(index);
                    }
                    _ => list[index] = value,
                }
            }
            Value::Object(map) => {
                if op != "add" && !map.contains_key(key) {
                    return Err(PatchError("missing_stats_patch_target"));
                }
                if op == "remove" {
                    map.shift_remove(key);
                } else {
                    map.insert(key.to_string(), value);
                }
            }
            _ => return Err(PatchError("invalid_stats_patch_parent")),
        }
    }
    Ok(result)
}

fn safe_integer(value: Option<&Value>) -> Option<i64> {
    let v = value?;
    if let Some(i) = v.as_i64() {
        return (i.unsigned_abs() < (1u64 << 53)).then_some(i);
    }
    let f = v.as_f64()?;
    (f.fract() == 0.0 && f.abs() <= ((1u64 << 53) - 1) as f64).then_some(f as i64)
}

/// `createStatsStreamReceiver`: one connection's private baseline. A
/// dropped/reordered delta is an error (the caller reconnects for a full
/// snapshot instead of publishing mixed data).
#[derive(Debug, Default, Clone)]
pub struct StatsStreamReceiver {
    stats: Option<Value>,
    revision: Option<i64>,
}

impl StatsStreamReceiver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stats(&self) -> Option<&Value> {
        self.stats.as_ref()
    }

    pub fn revision(&self) -> Option<i64> {
        self.revision
    }

    /// `receive(event, data)`: `Ok(None)` for an event this receiver ignores.
    pub fn receive(&mut self, event: &str, data: &Value) -> Result<Option<&Value>, PatchError> {
        match event {
            "snapshot" | "stats" => {
                let stats = data.get("stats").filter(|s| s.is_object()).ok_or(PatchError("invalid_stats_snapshot"))?;
                self.stats = Some(stats.clone());
                self.revision = safe_integer(data.get("revision"));
            }
            "delta" => {
                let (Some(stats), Some(revision)) = (&self.stats, self.revision) else {
                    return Err(PatchError("stats_revision_mismatch"));
                };
                if safe_integer(data.get("baseRevision")) != Some(revision)
                    || safe_integer(data.get("revision")) != Some(revision + 1)
                {
                    return Err(PatchError("stats_revision_mismatch"));
                }
                let next = apply_stats_patch(stats, data.get("patch").unwrap_or(&Value::Null))?;
                if !next.is_object() {
                    return Err(PatchError("invalid_stats_snapshot"));
                }
                self.stats = Some(next);
                self.revision = Some(revision + 1);
            }
            "freshness" => {
                let Some(stats) = &self.stats else { return Err(PatchError("invalid_stats_freshness")) };
                if !data.get("stats").is_some_and(Value::is_object) {
                    return Err(PatchError("invalid_stats_freshness"));
                }
                let versioned = safe_integer(data.get("revision"));
                match (self.revision, versioned) {
                    (Some(_), None) => return Err(PatchError("stats_revision_mismatch")),
                    (None, Some(_)) => return Err(PatchError("stats_revision_mismatch")),
                    (Some(r), Some(v)) if safe_integer(data.get("baseRevision")) != Some(r) || v != r + 1 => {
                        return Err(PatchError("stats_revision_mismatch"));
                    }
                    _ => {}
                }
                self.stats = Some(crate::protocol::apply_freshness_event(stats, data));
                self.revision = versioned;
            }
            _ => return Ok(None),
        }
        Ok(self.stats.as_ref())
    }
}

// ---------------------------------------------------------------------------
// Upload baselines (server side of `POST /api/ingest/delta`)
// ---------------------------------------------------------------------------

/// `uploadError(code, status)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadError {
    pub code: &'static str,
    pub status: u16,
}

impl std::fmt::Display for UploadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code)
    }
}

impl std::error::Error for UploadError {}

fn upload_error(code: &'static str, status: u16) -> UploadError {
    UploadError { code, status }
}

struct BaselineEntry {
    device_id: String,
    body: String,
    revision: String,
}

/// `createUploadBaselines`: ephemeral, bounded wire baselines per device.
/// Eviction or restart needs no journal: the sender recovers with a full
/// ingest.
pub struct UploadBaselines {
    entries: VecDeque<BaselineEntry>,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for UploadBaselines {
    fn default() -> Self {
        Self::new(32, 16 * MAX_UPLOAD_BYTES)
    }
}

impl UploadBaselines {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        UploadBaselines { entries: VecDeque::new(), bytes: 0, max_entries, max_bytes }
    }

    pub fn forget(&mut self, device_id: &str) {
        if let Some(pos) = self.entries.iter().position(|e| e.device_id == device_id)
            && let Some(entry) = self.entries.remove(pos)
        {
            self.bytes -= entry.body.len();
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    /// `commit`: the ACK's `upload` object (`{version: 1, revision}`), or
    /// `None` when the payload is too large to keep.
    pub fn commit(&mut self, device_id: &str, payload: &Value) -> Option<Value> {
        self.forget(device_id);
        let body = serde_json::to_string(payload).ok()?;
        let size = body.len();
        if size > MAX_UPLOAD_BYTES || size > self.max_bytes || self.max_entries < 1 {
            return None;
        }
        while self.entries.len() >= self.max_entries || self.bytes + size > self.max_bytes {
            let Some(oldest) = self.entries.pop_front() else { break };
            self.bytes -= oldest.body.len();
        }
        let revision = uuid::Uuid::new_v4().to_string();
        self.entries.push_back(BaselineEntry { device_id: device_id.to_string(), body, revision: revision.clone() });
        self.bytes += size;
        Some(json!({ "version": 1, "revision": revision }))
    }

    /// `prepare`: the full record a delta upload reconstructs.
    pub fn prepare(&self, payload: &Value) -> Result<Value, UploadError> {
        let device_id = payload.get("deviceId").and_then(Value::as_str).filter(|s| !s.is_empty());
        let base = payload.get("baseRevision").and_then(Value::as_str);
        let patch = payload.get("patch").and_then(Value::as_array);
        let (Some(device_id), Some(base), Some(patch_list)) = (device_id, base, patch) else {
            return Err(upload_error("invalid_upload_delta", 400));
        };
        if patch_list.len() > 20000 {
            return Err(upload_error("invalid_upload_delta", 400));
        }
        if json_bytes(payload) > MAX_UPLOAD_BYTES {
            return Err(upload_error("payload_too_large", 413));
        }
        let previous = self
            .entries
            .iter()
            .find(|e| e.device_id == device_id)
            .filter(|e| e.revision == base)
            .ok_or(upload_error("upload_baseline_mismatch", 409))?;
        let baseline: Value =
            serde_json::from_str(&previous.body).map_err(|_| upload_error("invalid_upload_delta", 400))?;
        let next =
            apply_stats_patch(&baseline, &payload["patch"]).map_err(|_| upload_error("invalid_upload_delta", 400))?;
        let id =
            next.get("deviceId").filter(|v| truthy(v)).or_else(|| next.get("id")).map(js_string).unwrap_or_default();
        if !next.is_object() || id != device_id {
            return Err(upload_error("invalid_upload_delta", 400));
        }
        if json_bytes(&next) > MAX_UPLOAD_BYTES {
            return Err(upload_error("payload_too_large", 413));
        }
        Ok(next)
    }
}

/// JS truthiness for a JSON value.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `String(value || '')`.
pub fn js_string(value: &Value) -> String {
    if !truthy(value) {
        return String::new();
    }
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(_) => "true".into(),
        Value::Array(_) => String::new(),
        Value::Object(_) => "[object Object]".into(),
        Value::Null => String::new(),
    }
}

/// `JSON.parse(JSON.stringify(map))` helper for building objects.
pub fn object(pairs: impl IntoIterator<Item = (String, Value)>) -> Value {
    Value::Object(pairs.into_iter().collect::<Map<String, Value>>())
}

#[cfg(test)]
mod tests;
