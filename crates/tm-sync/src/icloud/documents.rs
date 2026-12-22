//! Cloud document shapes and their validation at the read boundary: device
//! documents, deletion (tombstone) snapshots, subscription snapshots and the
//! local revision ledger. Ports the pure half of `icloudSync.js`.

use std::cmp::Ordering;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{
    CONTENT_FIXED_RANGES, ICLOUD_SCHEMA_VERSION, MAX_DELETIONS_PER_WRITER, MAX_DEVICE_ID_LENGTH, MAX_WRITER_ID_LENGTH,
    REVISION_LEDGER_SCHEMA_VERSION, SUBSCRIPTION_SCHEMA_VERSION, UPSTREAM_SYNC_VERSION_DIR,
};
use crate::aggregate::normalize_device_record;
use crate::interval::json_number;
use crate::payload::{PayloadOptions, sync_payload};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `String(value)` for an identifier (`null`/missing → empty).
fn id_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Array(_)) => String::new(),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// `cleanId(value, maxLength)`: trimmed, bounded, no control characters or
/// path separators; empty when invalid.
pub fn clean_id(value: Option<&Value>, max_length: usize) -> String {
    let raw = id_string(value);
    let id = raw.trim();
    if id.is_empty()
        || id.encode_utf16().count() > max_length
        || id.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}' || c == '/' || c == '\\')
    {
        return String::new();
    }
    id.to_string()
}

/// [`clean_id`] for a string.
pub fn clean_id_str(value: &str, max_length: usize) -> String {
    clean_id(Some(&Value::String(value.to_string())), max_length)
}

/// Lower-case hex SHA-256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// `idHash`: deterministic filename digest of a validated identifier.
pub fn id_hash(value: &str) -> String {
    sha256_hex(value.as_bytes())
}

/// `deviceFilenameForId`.
pub fn device_filename_for_id(device_id: &str) -> Option<String> {
    let id = clean_id_str(device_id, MAX_DEVICE_ID_LENGTH);
    (!id.is_empty()).then(|| format!("device-{}.json", id_hash(&id)))
}

/// `writerFilenameForId`.
pub fn writer_filename_for_id(writer_id: &str) -> Option<String> {
    let id = clean_id_str(writer_id, MAX_WRITER_ID_LENGTH);
    (!id.is_empty()).then(|| format!("writer-{}.json", id_hash(&id)))
}

fn hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `DEVICE_FILE_RE`.
pub fn is_known_device_filename(name: &str) -> bool {
    name.strip_prefix("device-").and_then(|r| r.strip_suffix(".json")).is_some_and(hex64)
}

/// `WRITER_FILE_RE`.
pub fn is_known_writer_filename(name: &str) -> bool {
    name.strip_prefix("writer-").and_then(|r| r.strip_suffix(".json")).is_some_and(hex64)
}

/// Whether `/^[a-f0-9]{64}$/` matches.
pub fn is_hash(value: &str) -> bool {
    hex64(value)
}

fn sensitive_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    let sep = |s: &str| [s.replace('_', ""), s.replace('_', "-"), s.to_string()];
    ["cookie", "password", "secret", "authorization", "credential"].iter().any(|w| k.contains(w))
        || ["api_key", "access_token", "refresh_token", "private_key"]
            .iter()
            .any(|w| sep(w).iter().any(|v| k.contains(v)))
}

/// `stripSensitive`: drop credential-shaped keys at every depth.
pub fn strip_sensitive(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(strip_sensitive).collect()),
        Value::Object(map) => Value::Object(
            map.iter().filter(|(k, _)| !sensitive_key(k)).map(|(k, v)| (k.clone(), strip_sensitive(v))).collect(),
        ),
        other => other.clone(),
    }
}

fn number_text(n: &serde_json::Number) -> String {
    match n.as_f64() {
        Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() <= MAX_SAFE_INTEGER => format!("{}", f as i64),
        _ => n.to_string(),
    }
}

/// `stableSerialize` (and `fixedRangePageHash`'s key-sorting replacer):
/// JSON with object keys sorted at every depth.
pub fn stable_serialize(value: &Value) -> String {
    match value {
        Value::Array(items) => format!("[{}]", items.iter().map(stable_serialize).collect::<Vec<_>>().join(",")),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), stable_serialize(&map[k])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Number(n) => number_text(n),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// `semanticDeviceFingerprint`: ignores the top-level freshness fields only.
pub fn semantic_device_fingerprint(record: &Value) -> String {
    let mut semantic = record.clone();
    if let Some(map) = semantic.as_object_mut() {
        map.shift_remove("updatedAt");
        map.shift_remove("receivedAt");
    }
    sha256_hex(stable_serialize(&semantic).as_bytes())
}

/// `fixedRangePageHash`.
pub fn fixed_range_page_hash(rows: &Value) -> String {
    sha256_hex(stable_serialize(rows).as_bytes())
}

/// `toWireRecord`: normalize, flatten periods, reduce to the sync payload and
/// strip credential-shaped fields.
pub fn to_wire_record(record: &Value, now_ms: i64) -> Option<Value> {
    if !record.is_object() {
        return None;
    }
    let normalized = normalize_device_record(record, now_ms);
    let mut summary = normalized.as_object()?.clone();
    let periods = summary.shift_remove("periods").unwrap_or(Value::Null);
    for name in ["today", "month", "allTime"] {
        summary.insert(name.into(), periods.get(name).cloned().unwrap_or(Value::Null));
    }
    Some(strip_sensitive(&sync_payload(&Value::Object(summary), &PayloadOptions::default())))
}

fn safe_int(value: Option<&Value>, min: f64) -> Option<u64> {
    let n = json_number(value);
    (n.is_finite() && n.fract() == 0.0 && n >= min && n <= MAX_SAFE_INTEGER).then_some(n as u64)
}

/// Which namespace a cloud document lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Namespace {
    /// The rewrite's own `rs-sync-v1` (read/write).
    Rs,
    /// Upstream's `sync-v1` (read-only peers).
    Upstream,
}

/// A validated device document (`validDeviceDocument`).
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceDocument {
    pub device_id: String,
    pub revision: u64,
    pub updated_at: String,
    pub fixed_ranges: bool,
    pub content_fixed_ranges: bool,
    /// The normalized record (`periods` form).
    pub record: Value,
}

impl DeviceDocument {
    /// The normalized document as JSON.
    pub fn to_json(&self) -> Value {
        json!({ "schemaVersion": ICLOUD_SCHEMA_VERSION, "kind": "device", "deviceId": self.device_id,
            "revision": self.revision, "updatedAt": self.updated_at, "fixedRanges": self.fixed_ranges,
            "contentFixedRanges": self.content_fixed_ranges, "record": self.record })
    }
}

/// `validDeviceDocument(document, expectedFilename)`.
pub fn valid_device_document(document: &Value, expected_filename: &str, now_ms: i64) -> Option<DeviceDocument> {
    let doc = document.as_object()?;
    if doc.get("schemaVersion") != Some(&json!(ICLOUD_SCHEMA_VERSION)) || doc.get("kind") != Some(&json!("device")) {
        return None;
    }
    let device_id = clean_id(doc.get("deviceId"), MAX_DEVICE_ID_LENGTH);
    if device_id.is_empty() || device_filename_for_id(&device_id).as_deref() != Some(expected_filename) {
        return None;
    }
    let revision = safe_int(doc.get("revision"), 1.0)?;
    let raw = doc.get("record").filter(|r| r.is_object())?;
    // Re-apply the boundary scrub on reads as well as writes.
    let record = normalize_device_record(&strip_sensitive(raw), now_ms);
    if record.get("deviceId").and_then(Value::as_str) != Some(device_id.as_str()) {
        return None;
    }
    let updated_at = [doc.get("updatedAt"), record.get("updatedAt")]
        .into_iter()
        .flatten()
        .find(|v| crate::delta::truthy(v))
        .map(crate::delta::js_string)
        .unwrap_or_default();
    let fixed = doc.get("fixedRanges");
    Some(DeviceDocument {
        device_id,
        revision,
        updated_at,
        fixed_ranges: fixed == Some(&Value::Bool(true)) || fixed == Some(&json!(CONTENT_FIXED_RANGES)),
        content_fixed_ranges: fixed == Some(&json!(CONTENT_FIXED_RANGES)),
        record,
    })
}

/// A writer's revision (`{counter, writerId}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterRevision {
    pub counter: u64,
    pub writer_id: String,
}

impl WriterRevision {
    pub fn to_json(&self) -> Value {
        json!({ "counter": self.counter, "writerId": self.writer_id })
    }
}

/// `compareSubscriptionRevision`: counter, then writer id.
pub fn compare_revision(left: Option<&WriterRevision>, right: Option<&WriterRevision>) -> Ordering {
    let counter = |r: Option<&WriterRevision>| r.map_or(0, |r| r.counter);
    let writer = |r: Option<&WriterRevision>| r.map_or(String::new(), |r| r.writer_id.clone());
    counter(left).cmp(&counter(right)).then_with(|| writer(left).cmp(&writer(right)))
}

/// `revisionToken`: `"<counter>:<writerId>"`.
pub fn revision_token(revision: Option<&WriterRevision>) -> String {
    match revision {
        Some(r) if r.counter >= 1 && !r.writer_id.is_empty() => format!("{}:{}", r.counter, r.writer_id),
        _ => String::new(),
    }
}

fn writer_revision(doc: &Map<String, Value>, expected_filename: &str) -> Option<(String, WriterRevision)> {
    let writer_id = clean_id(doc.get("writerId"), MAX_WRITER_ID_LENGTH);
    if writer_id.is_empty() || writer_filename_for_id(&writer_id).as_deref() != Some(expected_filename) {
        return None;
    }
    let revision = doc.get("revision");
    let counter = safe_int(revision.and_then(|r| r.get("counter")), 1.0)?;
    if id_string(revision.and_then(|r| r.get("writerId"))) != writer_id {
        return None;
    }
    Some((writer_id.clone(), WriterRevision { counter, writer_id }))
}

/// One tombstone target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionTarget {
    pub device_id: String,
    pub revision: u64,
    /// The target lives in upstream's namespace. Serialized as the rewrite-only
    /// field `"namespace": "sync-v1"`; upstream documents never carry it.
    pub namespace: Namespace,
}

impl DeletionTarget {
    pub fn to_json(&self) -> Value {
        let mut value = json!({ "targetDeviceId": self.device_id, "targetDeviceRevision": self.revision });
        if self.namespace == Namespace::Upstream {
            value["namespace"] = json!(UPSTREAM_SYNC_VERSION_DIR);
        }
        value
    }
}

/// Serialize a deletion list.
pub fn deletions_json(entries: &[DeletionTarget]) -> Value {
    Value::Array(entries.iter().map(DeletionTarget::to_json).collect())
}

/// Sort targets by namespace, then device id.
pub fn sort_deletions(entries: &mut [DeletionTarget]) {
    entries.sort_by(|a, b| a.device_id.cmp(&b.device_id).then(a.namespace.cmp(&b.namespace)));
}

/// `validDeletionTargets`. `source` is the namespace of the containing
/// document: upstream documents only ever target upstream records.
pub fn valid_deletion_targets(entries: Option<&Value>, source: Namespace) -> Option<Vec<DeletionTarget>> {
    let list = entries?.as_array()?;
    if list.len() > MAX_DELETIONS_PER_WRITER {
        return None;
    }
    let mut out: Vec<DeletionTarget> = Vec::new();
    for entry in list {
        let device_id = clean_id(entry.get("targetDeviceId"), MAX_DEVICE_ID_LENGTH);
        let revision = safe_int(entry.get("targetDeviceRevision"), 0.0);
        let namespace = match source {
            Namespace::Upstream => Namespace::Upstream,
            Namespace::Rs if entry.get("namespace") == Some(&json!(UPSTREAM_SYNC_VERSION_DIR)) => Namespace::Upstream,
            Namespace::Rs => Namespace::Rs,
        };
        let revision = revision?;
        if device_id.is_empty() || out.iter().any(|e| e.device_id == device_id && e.namespace == namespace) {
            return None;
        }
        out.push(DeletionTarget { device_id, revision, namespace });
    }
    sort_deletions(&mut out);
    Some(out)
}

/// A validated device deletion snapshot (`validDeletionDocument`).
#[derive(Debug, Clone, PartialEq)]
pub struct DeletionDocument {
    pub writer_id: String,
    pub revision: WriterRevision,
    pub updated_at: String,
    pub deletions: Vec<DeletionTarget>,
}

impl DeletionDocument {
    pub fn to_json(&self) -> Value {
        json!({ "schemaVersion": ICLOUD_SCHEMA_VERSION, "kind": "device-deletions", "writerId": self.writer_id,
            "revision": self.revision.to_json(), "updatedAt": self.updated_at,
            "deletions": deletions_json(&self.deletions) })
    }
}

/// `validDeletionDocument(document, expectedFilename)`.
pub fn valid_deletion_document(
    document: &Value,
    expected_filename: &str,
    source: Namespace,
) -> Option<DeletionDocument> {
    let doc = document.as_object()?;
    if doc.get("schemaVersion") != Some(&json!(ICLOUD_SCHEMA_VERSION))
        || doc.get("kind") != Some(&json!("device-deletions"))
    {
        return None;
    }
    let (writer_id, revision) = writer_revision(doc, expected_filename)?;
    let deletions = valid_deletion_targets(doc.get("deletions"), source)?;
    let updated_at = doc.get("updatedAt").and_then(Value::as_str).unwrap_or_default().to_string();
    Some(DeletionDocument { writer_id, revision, updated_at, deletions })
}

/// Normalizes one subscription entry (`normalizeSubscription`); `None`
/// rejects the snapshot. The full subscription model arrives with M8.
pub type SubscriptionNormalizer = fn(&Value) -> Option<Value>;

/// The default normalizer: an object with a clean `id`, credential-shaped
/// keys removed, otherwise kept verbatim.
pub fn default_subscription_normalizer(entry: &Value) -> Option<Value> {
    entry.as_object()?;
    let id = clean_id(entry.get("id"), 512);
    if id.is_empty() {
        return None;
    }
    let mut out = strip_sensitive(entry);
    out["id"] = json!(id);
    Some(out)
}

/// A validated subscription snapshot (`validSubscriptionDocument`).
#[derive(Debug, Clone, PartialEq)]
pub struct SubscriptionDocument {
    pub schema_version: u64,
    pub writer_id: String,
    pub revision: WriterRevision,
    pub updated_at: String,
    pub subscriptions: Vec<Value>,
}

impl SubscriptionDocument {
    pub fn to_json(&self) -> Value {
        json!({ "schemaVersion": self.schema_version, "kind": "subscriptions", "writerId": self.writer_id,
            "revision": self.revision.to_json(), "updatedAt": self.updated_at, "subscriptions": self.subscriptions })
    }
}

/// `compareSubscriptionDocuments`: schema version, then revision.
pub fn compare_subscription_documents(
    left: Option<&SubscriptionDocument>,
    right: Option<&SubscriptionDocument>,
) -> Ordering {
    let version = |d: Option<&SubscriptionDocument>| d.map_or(0, |d| d.schema_version);
    version(left)
        .cmp(&version(right))
        .then_with(|| compare_revision(left.map(|d| &d.revision), right.map(|d| &d.revision)))
}

/// `validSubscriptionDocument(document, expectedFilename)`.
pub fn valid_subscription_document(
    document: &Value,
    expected_filename: &str,
    normalize: SubscriptionNormalizer,
) -> Option<SubscriptionDocument> {
    let doc = document.as_object()?;
    let schema_version = doc.get("schemaVersion").and_then(Value::as_u64)?;
    if ![ICLOUD_SCHEMA_VERSION, SUBSCRIPTION_SCHEMA_VERSION].contains(&schema_version)
        || doc.get("kind") != Some(&json!("subscriptions"))
    {
        return None;
    }
    let (writer_id, revision) = writer_revision(doc, expected_filename)?;
    let updated_at = doc.get("updatedAt").and_then(Value::as_str).filter(|s| !s.trim().is_empty())?.to_string();
    let mut subscriptions: Vec<Value> = Vec::new();
    for entry in doc.get("subscriptions")?.as_array()? {
        if !entry.is_object() || clean_id(entry.get("id"), 512).is_empty() {
            return None;
        }
        let normalized = normalize(entry)?;
        let id = normalized.get("id").cloned();
        if subscriptions.iter().any(|s| s.get("id") == id.as_ref()) {
            return None;
        }
        subscriptions.push(normalized);
    }
    Some(SubscriptionDocument { schema_version, writer_id, revision, updated_at, subscriptions })
}

/// The writer-private revision ledger (`icloud-revision-ledger`). It keeps
/// counters monotonic across restarts and this writer's complete deletion
/// targets, so a lost cloud snapshot cannot resurrect a deleted device.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RevisionLedger {
    pub devices: Map<String, Value>,
    pub subscription_counter: u64,
    pub published_subscription_counter: u64,
    pub pending_subscription_counter: u64,
    pub pending_subscription_document: Option<Value>,
    pub deletion_counter: u64,
    pub deletions: Vec<DeletionTarget>,
}

impl RevisionLedger {
    /// A device's last allocated revision.
    pub fn device_revision(&self, device_id: &str) -> u64 {
        self.devices.get(device_id).and_then(Value::as_u64).unwrap_or(0)
    }

    pub fn to_json(&self) -> Value {
        json!({ "schemaVersion": REVISION_LEDGER_SCHEMA_VERSION, "kind": "icloud-revision-ledger",
            "devices": self.devices, "subscriptionCounter": self.subscription_counter,
            "publishedSubscriptionCounter": self.published_subscription_counter,
            "pendingSubscriptionCounter": self.pending_subscription_counter,
            "pendingSubscriptionDocument": self.pending_subscription_document,
            "deletionCounter": self.deletion_counter, "deletions": deletions_json(&self.deletions) })
    }
}

fn counter(value: Option<&Value>) -> Option<u64> {
    match value {
        None | Some(Value::Null) => Some(0),
        v => safe_int(v, 0.0),
    }
}

/// `validRevisionLedger`.
pub fn valid_revision_ledger(document: &Value, normalize: SubscriptionNormalizer) -> Option<RevisionLedger> {
    let doc = document.as_object()?;
    if doc.get("schemaVersion") != Some(&json!(REVISION_LEDGER_SCHEMA_VERSION))
        || doc.get("kind") != Some(&json!("icloud-revision-ledger"))
    {
        return None;
    }
    let raw_devices = doc.get("devices")?.as_object()?;
    if raw_devices.len() > MAX_DELETIONS_PER_WRITER {
        return None;
    }
    let mut devices = Map::new();
    for (device_id, revision) in raw_devices {
        if clean_id_str(device_id, MAX_DEVICE_ID_LENGTH).is_empty() {
            return None;
        }
        devices.insert(device_id.clone(), json!(safe_int(Some(revision), 0.0)?));
    }
    let subscription_counter = counter(doc.get("subscriptionCounter"))?;
    let published_subscription_counter = counter(doc.get("publishedSubscriptionCounter"))?;
    let pending_subscription_counter = counter(doc.get("pendingSubscriptionCounter"))?;
    let deletion_counter = counter(doc.get("deletionCounter"))?;
    let pending_subscription_document = doc.get("pendingSubscriptionDocument").filter(|v| !v.is_null()).cloned();
    if published_subscription_counter > subscription_counter || pending_subscription_counter > subscription_counter {
        return None;
    }
    if let Some(pending) = &pending_subscription_document {
        let filename = writer_filename_for_id(&id_string(pending.get("writerId"))).unwrap_or_default();
        let valid = valid_subscription_document(pending, &filename, normalize)?;
        if pending_subscription_counter == 0 || valid.revision.counter != pending_subscription_counter {
            return None;
        }
    }
    let deletions = match doc.get("deletions") {
        None => Vec::new(),
        Some(v) => valid_deletion_targets(Some(v), Namespace::Rs)?,
    };
    Some(RevisionLedger {
        devices,
        subscription_counter,
        published_subscription_counter,
        pending_subscription_counter,
        pending_subscription_document,
        deletion_counter,
        deletions,
    })
}

/// Merge deletion targets keeping the highest revision per (namespace, id).
pub fn merge_deletions<'a>(lists: impl IntoIterator<Item = &'a DeletionTarget>) -> Vec<DeletionTarget> {
    let mut out: Vec<DeletionTarget> = Vec::new();
    for entry in lists {
        match out.iter_mut().find(|e| e.device_id == entry.device_id && e.namespace == entry.namespace) {
            Some(existing) => existing.revision = existing.revision.max(entry.revision),
            None => out.push(entry.clone()),
        }
    }
    sort_deletions(&mut out);
    out
}
