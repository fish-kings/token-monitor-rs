//! The rewrite's own credential store (upstream `src/shared/credentialStore.js`)
//! plus read-only helpers for the CLI credential sources providers read.
//!
//! Manually entered keys and cookies live in one versioned JSON document
//! (`{ version: 1, revision, credentials: { providers: { <id>: { <field>,
//! accounts: { <id>: { <field> } } } } }, migrations }` — upstream's
//! `credentials.json` layout), stored as a single item in the OS keychain
//! under service [`KEYRING_SERVICE`] (`Token Monitor RS`). Where no keychain
//! is available it is kept in a private `rs-credentials.json` (0600, opened
//! without following symlinks, atomic fsynced writes). Upstream's file and
//! keychain entries are never read or written.
//!
//! UI code reads only [`CredentialStore::presence`] / [`CredentialStore::is_present`]
//! and the [`CredentialStore::revision`] counter; raw reads return
//! [`Secret`]/[`SecretJson`], which never print their value.

mod backend;
mod commands;
mod fsutil;
mod secret;
pub mod sources;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Result, anyhow, bail};
use serde_json::{Map, Value, json};

pub use backend::{
    BackendKind, CREDENTIALS_FILE_NAME, CredentialBackend, FileBackend, KEYRING_ACCOUNT, KEYRING_SERVICE,
    KeychainBackend, MemoryBackend,
};
pub use commands::{CredentialVerdict, ProbeRevisions, credential_verdict};
pub use fsutil::{ReadOptions, read_regular_file_no_follow, write_private_json_atomic};
pub use secret::{Secret, SecretJson};

/// `CREDENTIALS_VERSION`.
pub const CREDENTIALS_VERSION: u64 = 1;

/// `safeDynamicKey`: a trimmed, non-empty key that cannot touch a JS
/// prototype (kept so documents stay valid for the upstream layout).
pub fn safe_dynamic_key(value: &str) -> Option<String> {
    let key = value.trim();
    if key.is_empty() || matches!(key, "__proto__" | "prototype" | "constructor") {
        return None;
    }
    Some(key.to_string())
}

/// `credentialValuePresent`: a non-empty string, array or object.
pub fn credential_value_present(value: &Value) -> bool {
    match value {
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => false,
    }
}

/// A location inside `credentials` (upstream's `storePath`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CredentialPath(Vec<String>);

impl CredentialPath {
    /// Arbitrary segments; `None` when any segment is unsafe.
    pub fn new<S: AsRef<str>>(segments: &[S]) -> Option<Self> {
        if segments.is_empty() {
            return None;
        }
        segments.iter().map(|s| safe_dynamic_key(s.as_ref())).collect::<Option<Vec<_>>>().map(CredentialPath)
    }

    /// `['providers', provider, field]` — a provider's fixed credential lane.
    pub fn provider_field(provider: &str, field: &str) -> Option<Self> {
        Self::new(&["providers", provider, field])
    }

    /// `['providers', provider, 'accounts', id, field]` — a saved account slot.
    pub fn account_field(provider: &str, account_id: &str, field: &str) -> Option<Self> {
        Self::new(&["providers", provider, "accounts", account_id, field])
    }

    /// `['providers', provider, 'accounts', id]` — the whole account record.
    pub fn account(provider: &str, account_id: &str) -> Option<Self> {
        Self::new(&["providers", provider, "accounts", account_id])
    }

    pub fn segments(&self) -> &[String] {
        &self.0
    }

    /// `providers.deepseek.apiKey` (paths only, never values).
    pub fn dotted(&self) -> String {
        self.0.join(".")
    }
}

/// A value to store.
#[derive(Debug, Clone, PartialEq)]
pub enum CredentialValue {
    Text(Secret),
    Json(SecretJson),
}

impl CredentialValue {
    fn to_json(&self) -> Value {
        match self {
            CredentialValue::Text(s) => Value::String(s.expose().to_string()),
            CredentialValue::Json(j) => j.expose().clone(),
        }
    }
}

/// What a provider has stored, without any value: its fixed fields and its
/// account slots with their fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderPresence {
    pub revision: u64,
    pub fields: BTreeSet<String>,
    pub accounts: BTreeMap<String, BTreeSet<String>>,
}

impl ProviderPresence {
    pub fn has_field(&self, field: &str) -> bool {
        self.fields.contains(field)
    }
    pub fn has_account_field(&self, account: &str, field: &str) -> bool {
        self.accounts.get(account).is_some_and(|f| f.contains(field))
    }
}

struct Inner {
    backend: Box<dyn CredentialBackend>,
    /// Where the document moves when keychain writes fail.
    fallback: Option<FileBackend>,
    document: Option<Value>,
}

/// The credential store. Thread-safe; the document is cached after the
/// first read so the keychain is not asked again for every lookup.
pub struct CredentialStore {
    inner: Mutex<Inner>,
}

fn empty_document() -> Value {
    json!({ "version": CREDENTIALS_VERSION, "revision": 0, "credentials": {}, "migrations": {} })
}

/// `normalizeDocument`: a version-1 object with object `credentials` and
/// `migrations`; any other version is refused (never overwritten).
fn normalize_document(value: Value) -> Result<Value> {
    let Value::Object(mut map) = value else { bail!("Credential store must contain a JSON object") };
    if map.get("version").and_then(Value::as_u64) != Some(CREDENTIALS_VERSION) {
        bail!("Unsupported credential store version");
    }
    for key in ["credentials", "migrations"] {
        if !map.get(key).is_some_and(Value::is_object) {
            map.insert(key.into(), Value::Object(Map::new()));
        }
    }
    if !map.get("revision").is_some_and(Value::is_u64) {
        map.insert("revision".into(), json!(0));
    }
    Ok(Value::Object(map))
}

fn parse_document(text: Option<Secret>) -> Result<Value> {
    match text {
        None => Ok(empty_document()),
        Some(text) if text.expose().trim().is_empty() => Ok(empty_document()),
        Some(text) => {
            let value: Value =
                serde_json::from_str(text.expose()).map_err(|_| anyhow!("Credential store is not valid JSON"))?;
            normalize_document(value)
        }
    }
}

fn value_at<'a>(root: &'a Value, segments: &[String]) -> Option<&'a Value> {
    segments.iter().try_fold(root, |current, segment| current.as_object()?.get(segment))
}

fn set_value_at(root: &mut Value, segments: &[String], value: Value) {
    let mut current = root;
    for segment in &segments[..segments.len() - 1] {
        let map = current.as_object_mut().expect("credential tree nodes are objects");
        let entry = map.entry(segment.clone()).or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        current = entry;
    }
    current.as_object_mut().expect("object").insert(segments[segments.len() - 1].clone(), value);
}

/// `deleteValueAt`: remove the leaf, then every parent left empty.
fn delete_value_at(root: &mut Value, segments: &[String]) {
    fn walk(node: &mut Value, segments: &[String]) {
        let Some(map) = node.as_object_mut() else { return };
        if segments.len() == 1 {
            map.remove(&segments[0]);
            return;
        }
        if let Some(child) = map.get_mut(&segments[0]) {
            if !child.is_object() {
                return;
            }
            walk(child, &segments[1..]);
            if child.as_object().is_some_and(Map::is_empty) {
                map.remove(&segments[0]);
            }
        }
    }
    walk(root, segments);
}

impl CredentialStore {
    /// The production store for `data_dir`: the keychain item under
    /// [`KEYRING_SERVICE`] when the platform has one and it answers, else
    /// `rs-credentials.json`. Once the file exists (an earlier fallback) it
    /// stays the store, so credentials never split between the two.
    pub fn open(data_dir: &Path) -> Self {
        let file = FileBackend::in_dir(data_dir);
        if file.exists() || !KeychainBackend::platform_supported() {
            return Self::with_backend(Box::new(file), None);
        }
        let keychain = KeychainBackend::default_item();
        match keychain.load() {
            Ok(text) => {
                let store = Self::with_backend(Box::new(keychain), Some(file));
                if let Ok(document) = parse_document(text) {
                    store.inner.lock().unwrap().document = Some(document);
                }
                store
            }
            Err(_) => Self::with_backend(Box::new(file), None),
        }
    }

    /// An explicit backend, with an optional file to fall back to when its
    /// writes fail.
    pub fn with_backend(backend: Box<dyn CredentialBackend>, fallback: Option<FileBackend>) -> Self {
        CredentialStore { inner: Mutex::new(Inner { backend, fallback, document: None }) }
    }

    pub fn backend_kind(&self) -> BackendKind {
        self.inner.lock().unwrap().backend.kind()
    }

    fn with_document<T>(&self, f: impl FnOnce(&Value) -> T) -> Result<T> {
        let mut inner = self.inner.lock().unwrap();
        if inner.document.is_none() {
            let document = parse_document(inner.backend.load()?)?;
            inner.document = Some(document);
        }
        Ok(f(inner.document.as_ref().expect("loaded")))
    }

    /// Drop the cache; the next read goes to the backend again.
    pub fn reload(&self) {
        self.inner.lock().unwrap().document = None;
    }

    /// Apply `edit` to a copy of the document and persist it with the next
    /// revision. The cache changes only when the write succeeded.
    fn mutate(&self, edit: impl FnOnce(&mut Value)) -> Result<u64> {
        let mut inner = self.inner.lock().unwrap();
        let base = match inner.document.take() {
            Some(document) => document,
            None => parse_document(inner.backend.load()?)?,
        };
        let mut next = base.clone();
        let credentials = next.get_mut("credentials").expect("normalized");
        edit(credentials);
        let revision = base.get("revision").and_then(Value::as_u64).unwrap_or(0) + 1;
        next["revision"] = json!(revision);
        let text = Secret::new(serde_json::to_string(&next)?);
        let stored = inner.backend.store(&text);
        if let Err(error) = stored {
            let fallback_ok = match (inner.backend.kind(), inner.fallback.take()) {
                (BackendKind::Keychain, Some(file)) => match file.store(&text) {
                    Ok(()) => {
                        let _ = inner.backend.clear();
                        inner.backend = Box::new(file);
                        true
                    }
                    Err(_) => false,
                },
                (_, fallback) => {
                    inner.fallback = fallback;
                    false
                }
            };
            if !fallback_ok {
                inner.document = Some(base);
                return Err(error);
            }
        }
        inner.document = Some(next);
        Ok(revision)
    }

    /// The document revision; bumps on every successful write.
    pub fn revision(&self) -> Result<u64> {
        self.with_document(|d| d.get("revision").and_then(Value::as_u64).unwrap_or(0))
    }

    /// Whether a non-empty value is stored at `path` (presence read).
    pub fn is_present(&self, path: &CredentialPath) -> bool {
        self.with_document(|d| value_at(&d["credentials"], path.segments()).is_some_and(credential_value_present))
            .unwrap_or(false)
    }

    /// What `provider` has stored, as names only.
    pub fn presence(&self, provider: &str) -> Result<ProviderPresence> {
        self.with_document(|d| {
            let mut out = ProviderPresence {
                revision: d.get("revision").and_then(Value::as_u64).unwrap_or(0),
                ..Default::default()
            };
            let Some(record) = d["credentials"].get("providers").and_then(|p| p.get(provider)) else { return out };
            let Some(map) = record.as_object() else { return out };
            for (key, value) in map {
                if key == "accounts" {
                    for (id, account) in value.as_object().into_iter().flatten() {
                        let fields: BTreeSet<String> = account
                            .as_object()
                            .into_iter()
                            .flatten()
                            .filter(|(_, v)| credential_value_present(v))
                            .map(|(k, _)| k.clone())
                            .collect();
                        if !fields.is_empty() {
                            out.accounts.insert(id.clone(), fields);
                        }
                    }
                } else if credential_value_present(value) {
                    out.fields.insert(key.clone());
                }
            }
            out
        })
    }

    /// Raw read of a string credential.
    pub fn read(&self, path: &CredentialPath) -> Result<Option<Secret>> {
        self.with_document(|d| {
            value_at(&d["credentials"], path.segments())
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(Secret::new)
        })
    }

    /// Raw read of an object/array credential (OAuth objects, profiles).
    pub fn read_json(&self, path: &CredentialPath) -> Result<Option<SecretJson>> {
        self.with_document(|d| {
            value_at(&d["credentials"], path.segments())
                .filter(|v| (v.is_object() || v.is_array()) && credential_value_present(v))
                .cloned()
                .map(SecretJson::new)
        })
    }

    /// Store a string. An empty value stores nothing and returns `false`
    /// (upstream's `write*Credential`).
    pub fn write(&self, path: &CredentialPath, value: &Secret) -> Result<bool> {
        if value.is_empty() {
            return Ok(false);
        }
        self.apply(&[(path.clone(), Some(CredentialValue::Text(value.clone())))])?;
        Ok(true)
    }

    /// Store an object/array. Empty values store nothing and return `false`.
    pub fn write_json(&self, path: &CredentialPath, value: &SecretJson) -> Result<bool> {
        if !credential_value_present(value.expose()) {
            return Ok(false);
        }
        self.apply(&[(path.clone(), Some(CredentialValue::Json(value.clone())))])?;
        Ok(true)
    }

    /// Remove a value (and the parents it leaves empty). Returns whether
    /// nothing is stored there afterwards.
    pub fn remove(&self, path: &CredentialPath) -> Result<bool> {
        self.apply(&[(path.clone(), None)])?;
        Ok(!self.is_present(path))
    }

    /// Remove one saved account slot with all its fields.
    pub fn remove_account(&self, provider: &str, account_id: &str) -> Result<bool> {
        let path = CredentialPath::account(provider, account_id).ok_or_else(|| anyhow!("invalid account id"))?;
        self.remove(&path)
    }

    /// `replaceSettingsCredentials`: set every present value, delete every
    /// absent/empty one, in one write. Returns the new revision.
    pub fn apply(&self, changes: &[(CredentialPath, Option<CredentialValue>)]) -> Result<u64> {
        self.mutate(|credentials| {
            for (path, value) in changes {
                match value.as_ref().map(CredentialValue::to_json).filter(credential_value_present) {
                    Some(v) => set_value_at(credentials, path.segments(), v),
                    None => delete_value_at(credentials, path.segments()),
                }
            }
        })
    }

    /// Remove everything this store holds (the keychain item or the file).
    pub fn clear_all(&self) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        inner.backend.clear()?;
        inner.document = Some(empty_document());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn store() -> (CredentialStore, Arc<MemoryBackend>) {
        let backend = Arc::new(MemoryBackend::new());
        (CredentialStore::with_backend(Box::new(backend.clone()), None), backend)
    }

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("tm-cred-{name}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn paths_reject_unsafe_keys() {
        assert!(CredentialPath::account_field("claude", "__proto__", "cookie").is_none());
        assert!(CredentialPath::account_field("claude", "  ", "cookie").is_none());
        assert_eq!(
            CredentialPath::account_field("claude", " a1 ", "cookie").unwrap().dotted(),
            "providers.claude.accounts.a1.cookie"
        );
    }

    #[test]
    fn write_read_presence_and_revision() {
        let (store, backend) = store();
        assert_eq!(store.revision().unwrap(), 0);
        let key = CredentialPath::provider_field("deepseek", "apiKey").unwrap();
        assert!(!store.is_present(&key));
        assert!(!store.write(&key, &Secret::new("")).unwrap());
        assert!(store.write(&key, &Secret::new("sk-test-1")).unwrap());
        assert!(store.is_present(&key));
        assert_eq!(store.read(&key).unwrap().unwrap().expose(), "sk-test-1");
        assert_eq!(store.revision().unwrap(), 1);

        let slot = CredentialPath::account_field("claude", "acct-1", "cookie").unwrap();
        store.write(&slot, &Secret::new("sessionKey=x")).unwrap();
        let oauth = CredentialPath::account_field("antigravity", "a", "credentials").unwrap();
        store.write_json(&oauth, &SecretJson::new(json!({ "refreshToken": "r" }))).unwrap();
        assert!(store.read(&oauth).unwrap().is_none(), "objects are not strings");
        assert_eq!(store.read_json(&oauth).unwrap().unwrap().expose()["refreshToken"], "r");

        let presence = store.presence("claude").unwrap();
        assert!(presence.has_account_field("acct-1", "cookie"));
        assert_eq!(presence.revision, 3);
        assert!(format!("{presence:?}").contains("acct-1"));
        assert!(!format!("{presence:?}").contains("sessionKey"));

        // The persisted document keeps upstream's layout.
        let raw: Value = serde_json::from_str(backend.raw().unwrap().expose()).unwrap();
        assert_eq!(raw["version"], 1);
        assert_eq!(raw["credentials"]["providers"]["deepseek"]["apiKey"], "sk-test-1");

        // A fresh store over the same backend sees the same document.
        let again = CredentialStore::with_backend(Box::new(backend.clone()), None);
        assert_eq!(again.revision().unwrap(), 3);
        assert!(again.is_present(&slot));
    }

    #[test]
    fn remove_prunes_empty_parents() {
        let (store, backend) = store();
        let slot = CredentialPath::account_field("mimo", "m1", "cookieHeader").unwrap();
        store.write(&slot, &Secret::new("c=1")).unwrap();
        assert!(store.remove_account("mimo", "m1").unwrap());
        let raw: Value = serde_json::from_str(backend.raw().unwrap().expose()).unwrap();
        assert_eq!(raw["credentials"], json!({}));
        assert!(store.presence("mimo").unwrap().accounts.is_empty());
    }

    #[test]
    fn apply_sets_and_deletes_in_one_revision() {
        let (store, _) = store();
        let a = CredentialPath::provider_field("kimi", "apiKey").unwrap();
        let b = CredentialPath::provider_field("kimi", "webAccessToken").unwrap();
        store.write(&b, &Secret::new("old")).unwrap();
        let rev =
            store.apply(&[(a.clone(), Some(CredentialValue::Text(Secret::new("k")))), (b.clone(), None)]).unwrap();
        assert_eq!(rev, 2);
        assert!(store.is_present(&a));
        assert!(!store.is_present(&b));
        // Empty values delete.
        store.apply(&[(a.clone(), Some(CredentialValue::Text(Secret::new(""))))]).unwrap();
        assert!(!store.is_present(&a));
    }

    #[test]
    fn failed_write_keeps_previous_state() {
        let (store, backend) = store();
        let key = CredentialPath::provider_field("zai", "apiKey").unwrap();
        store.write(&key, &Secret::new("one")).unwrap();
        backend.set_fail_writes(true);
        assert!(store.write(&key, &Secret::new("two")).is_err());
        assert_eq!(store.read(&key).unwrap().unwrap().expose(), "one");
        assert_eq!(store.revision().unwrap(), 1);
    }

    #[test]
    fn unsupported_documents_are_refused_not_overwritten() {
        let backend = Arc::new(MemoryBackend::new());
        backend.store(&Secret::new(r#"{"version":2,"credentials":{}}"#)).unwrap();
        let store = CredentialStore::with_backend(Box::new(backend.clone()), None);
        assert!(store.revision().is_err());
        let key = CredentialPath::provider_field("zai", "apiKey").unwrap();
        assert!(store.write(&key, &Secret::new("x")).is_err());
        assert!(backend.raw().unwrap().expose().contains("\"version\":2"));
    }

    #[test]
    fn file_backend_is_private_and_round_trips() {
        let dir = TempDir::new("file");
        let store = CredentialStore::with_backend(Box::new(FileBackend::in_dir(&dir.0)), None);
        let key = CredentialPath::provider_field("openrouter", "apiKey").unwrap();
        store.write(&key, &Secret::new("or-key")).unwrap();
        let path = dir.0.join(CREDENTIALS_FILE_NAME);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let reopened = CredentialStore::with_backend(Box::new(FileBackend::new(&path)), None);
        assert_eq!(reopened.read(&key).unwrap().unwrap().expose(), "or-key");
        // `open` sticks with an existing fallback file.
        let opened = CredentialStore::open(&dir.0);
        assert_eq!(opened.backend_kind(), BackendKind::File);
        assert!(opened.is_present(&key));
    }

    #[cfg(unix)]
    #[test]
    fn file_backend_refuses_symlinks() {
        let dir = TempDir::new("link");
        let target = dir.0.join("target.json");
        std::fs::write(&target, r#"{"version":1,"credentials":{}}"#).unwrap();
        let link = dir.0.join(CREDENTIALS_FILE_NAME);
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let store = CredentialStore::with_backend(Box::new(FileBackend::new(&link)), None);
        assert!(store.revision().is_err());
    }

    /// A failing primary falls back to the file when it is a keychain.
    struct FailingKeychain;
    impl CredentialBackend for FailingKeychain {
        fn kind(&self) -> BackendKind {
            BackendKind::Keychain
        }
        fn load(&self) -> Result<Option<Secret>> {
            Ok(None)
        }
        fn store(&self, _: &Secret) -> Result<()> {
            Err(anyhow!("too large"))
        }
        fn clear(&self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn keychain_write_failure_moves_to_the_file() {
        let dir = TempDir::new("fallback");
        let store = CredentialStore::with_backend(Box::new(FailingKeychain), Some(FileBackend::in_dir(&dir.0)));
        let key = CredentialPath::provider_field("claude", "webCookie").unwrap();
        assert!(store.write(&key, &Secret::new("sessionKey=abc")).unwrap());
        assert_eq!(store.backend_kind(), BackendKind::File);
        assert!(dir.0.join(CREDENTIALS_FILE_NAME).exists());
        assert_eq!(store.read(&key).unwrap().unwrap().expose(), "sessionKey=abc");
    }

    /// Exercises the real keychain under a throwaway service, deleted
    /// afterwards. Opt-in: `TM_TEST_KEYCHAIN=1 cargo test -p tm-limits`.
    #[test]
    fn real_keychain_round_trip_under_test_service() {
        if std::env::var("TM_TEST_KEYCHAIN").ok().as_deref() != Some("1") || !KeychainBackend::platform_supported() {
            return;
        }
        let service = format!("Token Monitor RS Test {}", std::process::id());
        let backend = KeychainBackend::new(&service, KEYRING_ACCOUNT);
        let store = CredentialStore::with_backend(Box::new(KeychainBackend::new(&service, KEYRING_ACCOUNT)), None);
        let key = CredentialPath::provider_field("test", "apiKey").unwrap();
        store.write(&key, &Secret::new("not-a-real-key")).unwrap();
        let fresh = CredentialStore::with_backend(Box::new(KeychainBackend::new(&service, KEYRING_ACCOUNT)), None);
        let ok = fresh.read(&key).unwrap().map(|s| s.expose() == "not-a-real-key");
        backend.clear().unwrap();
        assert_eq!(ok, Some(true));
        assert!(backend.load().unwrap().is_none());
    }
}
