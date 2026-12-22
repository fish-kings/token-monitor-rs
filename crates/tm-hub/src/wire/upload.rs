//! Ephemeral, bounded wire baselines for `POST /api/ingest/delta` —
//! upstream `src/shared/uploadDelta.js` (`createUploadBaselines`).

use indexmap::IndexMap;
use serde_json::{Value, json};

use super::patch::apply_stats_patch;
use super::protocol::MAX_JSON_BODY_BYTES;

pub const MAX_UPLOAD_BYTES: usize = MAX_JSON_BODY_BYTES;

/// An upload rejection: `(error code, HTTP status)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadError {
    pub code: &'static str,
    pub status: u16,
}

fn error(code: &'static str, status: u16) -> UploadError {
    UploadError { code, status }
}

struct Entry {
    body: String,
    revision: String,
}

pub struct UploadBaselines {
    entries: IndexMap<String, Entry>,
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
        Self { entries: IndexMap::new(), bytes: 0, max_entries, max_bytes }
    }

    pub fn forget(&mut self, device_id: &str) {
        if let Some(previous) = self.entries.shift_remove(device_id) {
            self.bytes -= previous.body.len();
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    /// Stores the accepted wire payload and returns the `upload` response
    /// field, or `None` when it is too large to keep.
    pub fn commit(&mut self, device_id: &str, payload: &Value) -> Option<Value> {
        self.forget(device_id);
        let body = payload.to_string();
        let size = body.len();
        if size > MAX_UPLOAD_BYTES || size > self.max_bytes || self.max_entries < 1 {
            return None;
        }
        while self.entries.len() >= self.max_entries || self.bytes + size > self.max_bytes {
            let Some(oldest) = self.entries.keys().next().cloned() else { break };
            self.forget(&oldest);
        }
        let revision = uuid::Uuid::new_v4().to_string();
        self.entries.insert(device_id.to_string(), Entry { body, revision: revision.clone() });
        self.bytes += size;
        Some(json!({"version": 1, "revision": revision}))
    }

    /// Reconstructs the full payload from a delta envelope.
    pub fn prepare(&self, payload: &Value) -> Result<Value, UploadError> {
        let device_id = payload.get("deviceId").and_then(Value::as_str).filter(|s| !s.is_empty());
        let base = payload.get("baseRevision").and_then(Value::as_str);
        let patch = payload.get("patch").filter(|p| p.as_array().is_some_and(|a| a.len() <= 20000));
        let (Some(device_id), Some(base), Some(patch)) = (device_id, base, patch) else {
            return Err(error("invalid_upload_delta", 400));
        };
        if payload.to_string().len() > MAX_UPLOAD_BYTES {
            return Err(error("payload_too_large", 413));
        }
        let previous = self.entries.get(device_id).filter(|e| e.revision == base);
        let Some(previous) = previous else { return Err(error("upload_baseline_mismatch", 409)) };
        let base_value: Value = serde_json::from_str(&previous.body).map_err(|_| error("invalid_upload_delta", 400))?;
        let next = apply_stats_patch(&base_value, patch).map_err(|_| error("invalid_upload_delta", 400))?;
        let id = next
            .get("deviceId")
            .filter(|v| super::json::truthy(Some(v)))
            .or_else(|| next.get("id"))
            .map(|v| super::json::js_string(Some(v)))
            .unwrap_or_default();
        if !next.is_object() || id != device_id {
            return Err(error("invalid_upload_delta", 400));
        }
        if next.to_string().len() > MAX_UPLOAD_BYTES {
            return Err(error("payload_too_large", 413));
        }
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_lifecycle() {
        let mut baselines = UploadBaselines::default();
        let upload = baselines.commit("d", &json!({"deviceId": "d", "today": {"totalTokens": 1}})).unwrap();
        let revision = upload["revision"].as_str().unwrap().to_string();
        let next = baselines
            .prepare(&json!({"deviceId": "d", "baseRevision": revision, "patch": [{"op": "replace", "path": "/today/totalTokens", "value": 2}]}))
            .unwrap();
        assert_eq!(next["today"]["totalTokens"], 2);
        let stale = baselines.prepare(&json!({"deviceId": "d", "baseRevision": "x", "patch": []}));
        assert_eq!(stale.unwrap_err().status, 409);
        let renamed = baselines.prepare(&json!({"deviceId": "d", "baseRevision": revision, "patch": [{"op": "replace", "path": "/deviceId", "value": "e"}]}));
        assert_eq!(renamed.unwrap_err().status, 400);
        baselines.forget("d");
        assert_eq!(baselines.prepare(&json!({"deviceId": "d", "baseRevision": revision, "patch": []})).unwrap_err().status, 409);
    }

    #[test]
    fn eviction_keeps_the_newest() {
        let mut baselines = UploadBaselines::new(2, usize::MAX);
        for id in ["a", "b", "c"] {
            baselines.commit(id, &json!({"deviceId": id}));
        }
        assert!(!baselines.entries.contains_key("a"));
        assert_eq!(baselines.entries.len(), 2);
    }
}
