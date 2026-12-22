//! Private sync-content identities and title-cleanup journals.
//!
//! Ports upstream `src/electron/syncContentCredentials.js`
//! (`createSyncContentCredentialQueue`). The records hold the Hub URL and
//! shared secret, so they live only in the rewrite's own credential store
//! (`tm_limits` [`CredentialStore`]: keychain service `Token Monitor RS` or
//! `rs-credentials.json`) under `credentials.hub`, never in preferences and
//! never in upstream's store. Preferences keep only random ids.

use std::sync::Mutex;

use serde_json::{Map, Value, json};
use tm_limits::credentials::{CredentialPath, CredentialStore, SecretJson};

use super::content_runtime::{destination_binding, same_destination};
use crate::content::valid_title_owner;

/// The `credentials.hub` subtree.
pub trait HubCredentials: Send + Sync {
    fn read_hub(&self) -> anyhow::Result<Value>;
    fn write_hub(&self, hub: &Value) -> anyhow::Result<()>;
}

fn hub_path() -> CredentialPath {
    CredentialPath::new(&["hub"]).expect("static path")
}

impl HubCredentials for CredentialStore {
    fn read_hub(&self) -> anyhow::Result<Value> {
        Ok(self.read_json(&hub_path())?.map(|s| s.expose().clone()).unwrap_or_else(|| json!({})))
    }

    fn write_hub(&self, hub: &Value) -> anyhow::Result<()> {
        if hub.as_object().is_some_and(Map::is_empty) {
            self.remove(&hub_path())?;
        } else {
            self.write_json(&hub_path(), &SecretJson::new(hub.clone()))?;
        }
        Ok(())
    }
}

/// An in-memory store (tests, ephemeral sessions).
#[derive(Default)]
pub struct MemoryHubCredentials {
    hub: Mutex<Value>,
    pub fail_writes: Mutex<bool>,
}

impl HubCredentials for MemoryHubCredentials {
    fn read_hub(&self) -> anyhow::Result<Value> {
        Ok(self.hub.lock().map_err(|_| anyhow::anyhow!("poisoned"))?.clone())
            .map(|v| if v.is_null() { json!({}) } else { v })
    }

    fn write_hub(&self, hub: &Value) -> anyhow::Result<()> {
        if *self.fail_writes.lock().map_err(|_| anyhow::anyhow!("poisoned"))? {
            anyhow::bail!("write failed");
        }
        *self.hub.lock().map_err(|_| anyhow::anyhow!("poisoned"))? = hub.clone();
        Ok(())
    }
}

/// A v4 UUID in lowercase (`opaque`).
pub fn opaque(value: &str) -> bool {
    valid_title_owner(Some(&json!(value)))
}

fn legacy(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn merge(binding: &Value, extra: &[(&str, Value)]) -> Value {
    let mut out = binding.clone();
    for (k, v) in extra {
        out[*k] = v.clone();
    }
    out
}

/// `createSyncContentCredentialQueue(getStore)`.
pub struct SyncContentCredentialQueue<C: HubCredentials> {
    store: C,
    cached_identity: Mutex<Option<Value>>,
}

impl<C: HubCredentials> SyncContentCredentialQueue<C> {
    pub fn new(store: C) -> Self {
        SyncContentCredentialQueue { store, cached_identity: Mutex::new(None) }
    }

    pub fn store(&self) -> &C {
        &self.store
    }

    /// `read()`: every cleanup journal, migrating legacy hash keys to random ids.
    pub fn read(&self) -> anyhow::Result<Vec<(String, Value)>> {
        let mut hub = self.store.read_hub()?;
        let mut records = hub.get("syncTitleCleanup").and_then(Value::as_object).cloned().unwrap_or_default();
        let mut rows = Vec::new();
        let mut changed = false;
        for (key, value) in records.clone() {
            let Some(binding) = destination_binding(&value) else { continue };
            if !opaque(&key) && !legacy(&key) {
                continue;
            }
            let mut identity = key.clone();
            if legacy(&key) {
                identity = uuid::Uuid::new_v4().to_string();
                records.insert(identity.clone(), merge(&value, &[("legacyIdentity", json!(key))]));
                records.shift_remove(&key);
                changed = true;
            }
            let mut row = merge(&binding, &[("identity", json!(identity))]);
            if valid_title_owner(value.get("owner")) {
                row["owner"] = value["owner"].clone();
            }
            if let Some(l) = records
                .get(&identity)
                .and_then(|r| r.get("legacyIdentity"))
                .and_then(Value::as_str)
                .filter(|l| legacy(l))
            {
                row["legacyIdentity"] = json!(l);
            }
            rows.push((identity, row));
        }
        if changed {
            hub["syncTitleCleanup"] = Value::Object(records);
            self.store.write_hub(&hub)?;
        }
        Ok(rows)
    }

    /// `resolveIdentity(context)`: the rotating active identity for a destination.
    pub fn resolve_identity(&self, context: &Value) -> anyhow::Result<String> {
        let Some(binding) = destination_binding(context) else { return Ok(String::new()) };
        if let Some(cached) = self.cached_identity.lock().map_err(|_| anyhow::anyhow!("poisoned"))?.as_ref()
            && same_destination(cached, &binding)
        {
            return Ok(cached["identity"].as_str().unwrap_or_default().to_string());
        }
        let mut hub = self.store.read_hub()?;
        if let Some(active) = hub.get("syncContentIdentity") {
            let id = active.get("identity").and_then(Value::as_str).unwrap_or_default();
            if opaque(id) && same_destination(active, &binding) {
                *self.cached_identity.lock().map_err(|_| anyhow::anyhow!("poisoned"))? = Some(active.clone());
                return Ok(id.to_string());
            }
        }
        let identity = uuid::Uuid::new_v4().to_string();
        let record = merge(&binding, &[("identity", json!(identity))]);
        hub["syncContentIdentity"] = record.clone();
        self.store.write_hub(&hub)?;
        *self.cached_identity.lock().map_err(|_| anyhow::anyhow!("poisoned"))? = Some(record);
        Ok(identity)
    }

    /// `resolvePresentationIdentity(context)`: stable across A → B → A.
    pub fn resolve_presentation_identity(&self, context: &Value) -> anyhow::Result<String> {
        let Some(binding) = destination_binding(context) else { return Ok(String::new()) };
        let mut hub = self.store.read_hub()?;
        let mut identities =
            hub.get("accountPresentationIdentities").and_then(Value::as_object).cloned().unwrap_or_default();
        for (identity, destination) in &identities {
            if opaque(identity) && same_destination(destination, &binding) {
                return Ok(identity.clone());
            }
        }
        let active = hub.get("syncContentIdentity");
        let active_id = active.and_then(|a| a.get("identity")).and_then(Value::as_str).unwrap_or_default();
        let identity = if opaque(active_id) && active.is_some_and(|a| same_destination(a, &binding)) {
            active_id.to_string()
        } else {
            uuid::Uuid::new_v4().to_string()
        };
        identities.insert(identity.clone(), binding);
        hub["accountPresentationIdentities"] = Value::Object(identities);
        self.store.write_hub(&hub)?;
        Ok(identity)
    }

    /// `save(context)`: persist a cleanup journal.
    pub fn save(&self, context: &Value) -> anyhow::Result<()> {
        let binding = destination_binding(context);
        let identity = context.get("identity").and_then(Value::as_str).filter(|i| opaque(i));
        let (Some(binding), Some(identity)) = (binding, identity) else { anyhow::bail!("Invalid cleanup context") };
        let mut hub = self.store.read_hub()?;
        let mut record = binding;
        if valid_title_owner(context.get("owner")) {
            record["owner"] = context["owner"].clone();
        }
        if !hub.get("syncTitleCleanup").is_some_and(Value::is_object) {
            hub["syncTitleCleanup"] = json!({});
        }
        hub["syncTitleCleanup"][identity] = record;
        self.store.write_hub(&hub)
    }

    /// `remove(identity)`.
    pub fn remove(&self, identity: &str) -> anyhow::Result<()> {
        let mut hub = self.store.read_hub()?;
        let removed =
            hub.get_mut("syncTitleCleanup").and_then(Value::as_object_mut).and_then(|m| m.shift_remove(identity));
        if removed.is_some() {
            self.store.write_hub(&hub)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(url: &str) -> Value {
        json!({ "mode": "client", "url": url, "secret": "pw", "deviceId": "mac" })
    }

    #[test]
    fn identities_rotate_per_destination_and_presentation_ids_return() {
        let q = SyncContentCredentialQueue::new(MemoryHubCredentials::default());
        let a = q.resolve_identity(&ctx("https://a.example/")).expect("a");
        assert!(opaque(&a));
        assert_eq!(q.resolve_identity(&ctx("https://a.example")).expect("a again"), a);
        let b = q.resolve_identity(&ctx("https://b.example")).expect("b");
        assert_ne!(a, b);
        assert_eq!(q.resolve_identity(&json!({ "mode": "off", "url": "x" })).expect("none"), "");
        let pa = q.resolve_presentation_identity(&ctx("https://a.example")).expect("pa");
        q.resolve_presentation_identity(&ctx("https://b.example")).expect("pb");
        assert_eq!(q.resolve_presentation_identity(&ctx("https://a.example")).expect("pa again"), pa);
    }

    #[test]
    fn journals_round_trip_and_migrate_legacy_keys() {
        let store = MemoryHubCredentials::default();
        let legacy_key = "a".repeat(64);
        store
            .write_hub(
                &json!({ "secret": "keep", "syncTitleCleanup": { legacy_key.clone(): ctx("https://a.example") } }),
            )
            .expect("seed");
        let q = SyncContentCredentialQueue::new(store);
        let rows = q.read().expect("read");
        assert_eq!(rows.len(), 1);
        assert!(opaque(&rows[0].0));
        assert_eq!(rows[0].1["legacyIdentity"], legacy_key.as_str());
        assert_eq!(q.store().read_hub().expect("hub")["secret"], "keep", "other hub credentials survive");
        let id = uuid::Uuid::new_v4().to_string();
        let owner = uuid::Uuid::new_v4().to_string();
        q.save(&merge(&ctx("https://b.example"), &[("identity", json!(id)), ("owner", json!(owner))])).expect("save");
        assert!(q.read().expect("read").iter().any(|(k, v)| k == &id && v["owner"] == owner.as_str()));
        q.remove(&id).expect("remove");
        assert!(!q.read().expect("read").iter().any(|(k, _)| k == &id));
        assert!(q.save(&ctx("https://b.example")).is_err(), "a journal needs an opaque identity");
    }
}
