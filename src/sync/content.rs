//! Additional sync (upstream `syncContentRuntime.js` wired in `main.js`:
//! `getSyncContentRuntime`, `syncContentContext`, the
//! `getSyncContentStatus` / `configureSyncContent` IPC).
//!
//! One [`SyncContentRuntime`] per app run follows the current destination
//! (client Hub or the hosted Hub); its persisted preferences (random ids
//! only) live in the rewrite's `rs-sync-content.json`, and the cleanup
//! journals (which hold the Hub URL and secret) in the rewrite's credential
//! store. Model aliases (`modelAliases` + `modelAliasGrouping`) are shared
//! like upstream's `getLocalValue`/`applyLocalValue`: the app mirrors its
//! settings into [`Content::set_local_aliases`], and a Hub document the
//! runtime applies is queued for the UI thread ([`Content::take_applied`]).
//! Custom pricing (`customModelPricing`) is mirrored the same way
//! ([`Content::set_local_pricing`]); local edits of either shared group go
//! to the Hub first ([`Content::publish_patch`], `publishPatch`).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tm_limits::credentials::CredentialStore;
use tm_limits::http::Request;
use tm_sync::client::content_credentials::{HubCredentials, SyncContentCredentialQueue};
use tm_sync::client::content_runtime::{ConfigureOptions, SyncContentHost, SyncContentRuntime};
use tm_sync::client::{SharedTransport, json_body, send};

/// The rewrite's preferences file for sync content.
const STATE_FILE: &str = "rs-sync-content.json";
/// Request timeout for sync-content calls.
const REQUEST_TIMEOUT_MS: u64 = 10_000;

/// The rewrite's credential store as the `credentials.hub` subtree.
pub struct StaticStore(&'static CredentialStore);

impl HubCredentials for StaticStore {
    fn read_hub(&self) -> anyhow::Result<Value> {
        self.0.read_hub()
    }

    fn write_hub(&self, hub: &Value) -> anyhow::Result<()> {
        self.0.write_hub(hub)
    }
}

/// What the runtime asks of the app.
pub struct AppHost {
    context: Arc<Mutex<Value>>,
    /// `None` keeps preferences in memory (demo mode).
    state_path: Option<PathBuf>,
    memory: Mutex<Value>,
    transport: SharedTransport,
    /// `{modelAliases, modelAliasGrouping}` as the settings hold them.
    aliases: Arc<Mutex<Value>>,
    /// `customModelPricing` as the settings hold it.
    pricing: Arc<Mutex<Value>>,
    /// Shared documents applied by the runtime, for the UI thread.
    applied: Arc<Mutex<Vec<(String, Value)>>>,
}

impl SyncContentHost for AppHost {
    fn context(&self) -> Value {
        self.context.lock().map(|c| c.clone()).unwrap_or(Value::Null)
    }

    fn state(&self) -> anyhow::Result<Value> {
        match &self.state_path {
            Some(path) => match std::fs::read(path) {
                Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
                Err(e) => Err(e.into()),
            },
            None => Ok(self.memory.lock().map(|m| m.clone()).unwrap_or(Value::Null)),
        }
    }

    fn save_state(&self, state: &Value) -> anyhow::Result<()> {
        match &self.state_path {
            Some(path) => {
                let tmp = path.with_extension("json.tmp");
                std::fs::write(&tmp, serde_json::to_vec_pretty(state)?)?;
                std::fs::rename(&tmp, path)?;
                Ok(())
            }
            None => {
                *self.memory.lock().map_err(|_| anyhow::anyhow!("poisoned"))? = state.clone();
                Ok(())
            }
        }
    }

    fn local_value(&self, kind: &str) -> Value {
        match kind {
            "modelAliases" => self.aliases.lock().map(|a| a.clone()).unwrap_or(Value::Null),
            "customPricing" => self.pricing.lock().map(|p| p.clone()).unwrap_or(Value::Null),
            _ => Value::Null,
        }
    }

    fn apply_local_value(&self, kind: &str, value: Value) -> anyhow::Result<()> {
        match kind {
            "modelAliases" if value.is_object() => {
                *self.aliases.lock().map_err(|_| anyhow::anyhow!("poisoned"))? = value.clone();
            }
            "customPricing" if value.is_array() => {
                *self.pricing.lock().map_err(|_| anyhow::anyhow!("poisoned"))? = value.clone();
            }
            _ => anyhow::bail!("{kind} is not available in this build"),
        }
        self.applied.lock().map_err(|_| anyhow::anyhow!("poisoned"))?.push((kind.to_string(), value));
        Ok(())
    }

    fn request(&self, context: &Value, path: &str, method: &str, body: Option<&Value>) -> Option<(u16, Value)> {
        let base = context.get("url").and_then(Value::as_str)?.trim_end_matches('/');
        let mut request = Request::get(format!("{base}{path}"));
        request.method = method.parse().ok()?;
        request.timeout_ms = REQUEST_TIMEOUT_MS;
        if let Some(secret) = context.get("secret").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            request = request.header("authorization", format!("Bearer {secret}"));
        }
        if let Some(body) = body {
            request = request.json_body(body);
        }
        let response = send(self.transport.as_ref(), request, REQUEST_TIMEOUT_MS).ok()?;
        Some((response.status, json_body(&response).unwrap_or(Value::Null)))
    }

    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }
}

pub type Runtime = SyncContentRuntime<AppHost, SyncContentCredentialQueue<StaticStore>>;

/// The shared runtime and the context it reads.
#[derive(Clone)]
pub struct Content {
    pub runtime: Arc<Mutex<Runtime>>,
    context: Arc<Mutex<Value>>,
    aliases: Arc<Mutex<Value>>,
    pricing: Arc<Mutex<Value>>,
    applied: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Content {
    /// Demo mode never touches the credential store or preferences on disk.
    pub fn new(demo: bool) -> Self {
        let context = Arc::new(Mutex::new(Value::Null));
        let aliases = Arc::new(Mutex::new(json!({ "modelAliases": {}, "modelAliasGrouping": "off" })));
        let applied = Arc::new(Mutex::new(Vec::new()));
        let pricing = Arc::new(Mutex::new(json!([])));
        let host = AppHost {
            context: context.clone(),
            state_path: (!demo).then(crate::settings::shared_data_dir).flatten().map(|d| d.join(STATE_FILE)),
            memory: Mutex::new(Value::Null),
            transport: tm_sync::client::default_transport(),
            aliases: aliases.clone(),
            pricing: pricing.clone(),
            applied: applied.clone(),
        };
        let store = (!demo).then(crate::views::limits::credential_store).flatten();
        let runtime = SyncContentRuntime::new(host, store.map(|s| SyncContentCredentialQueue::new(StaticStore(s))));
        Content { runtime: Arc::new(Mutex::new(runtime)), context, aliases, pricing, applied }
    }

    /// `getLocalValue('customPricing')`: mirror the settings.
    pub fn set_local_pricing(&self, pricing: &Value) {
        if let Ok(mut p) = self.pricing.lock() {
            *p = pricing.clone();
        }
    }

    /// `publishPatch(patch, base)`: push an edit of an enabled shared group
    /// (`modelAliases` / `modelAliasGrouping` / `customModelPricing`) before
    /// it is applied locally. Blocking; `Err(code)` (`conflict`,
    /// `hub_changed`, `unreachable`, …) keeps the local value unchanged.
    pub fn publish_patch(&self, patch: &Value, base: &Value) -> Result<(), String> {
        let mut runtime = self.lock();
        let before = runtime.status()["identity"].clone();
        runtime.publish_patch(patch, base).map_err(|e| e.code)?;
        if runtime.status()["identity"] != before {
            return Err("hub_changed".into());
        }
        Ok(())
    }

    /// `getLocalValue('modelAliases')`: mirror the settings.
    pub fn set_local_aliases(&self, aliases: &Value, grouping: &str) {
        if let Ok(mut a) = self.aliases.lock() {
            *a = json!({ "modelAliases": aliases, "modelAliasGrouping": grouping });
        }
    }

    /// Shared documents the runtime applied since the last call
    /// (`applyLocalValue`), oldest first.
    pub fn take_applied(&self) -> Vec<(String, Value)> {
        self.applied.lock().map(|mut a| std::mem::take(&mut *a)).unwrap_or_default()
    }

    /// `notifyStats(stats, {cached, localOverlay})`: catch up when the Hub's
    /// shared-document revisions moved. Blocking; true when it refreshed.
    pub fn notify_stats(&self, stats: &Value, cached: bool, local_overlay: bool) -> bool {
        self.lock().notify_stats(stats, cached, local_overlay)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Runtime> {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `syncContentContext()` changed: `{mode, url, secret, deviceId}` or
    /// `null` outside client/host mode. Blocking (cleanup journals).
    pub fn set_context(&self, next: Value) -> Value {
        let mut runtime = self.lock();
        let _ = runtime.before_destination_change(&next);
        if let Ok(mut c) = self.context.lock() {
            *c = next;
        }
        runtime.invalidate()
    }

    /// `getSyncContentStatus(refreshServer)`. Blocking.
    pub fn status(&self, refresh: bool) -> Value {
        let mut runtime = self.lock();
        if refresh { runtime.refresh() } else { runtime.status() }
    }

    /// `configureSyncContent({kind, enabled, identity, confirmed})`. Blocking.
    pub fn configure(&self, kind: &str, enabled: bool, identity: &str, confirmed: bool) -> Value {
        let options = ConfigureOptions {
            kind: kind.into(),
            enabled,
            identity: identity.into(),
            confirmed,
            ..ConfigureOptions::default()
        };
        self.lock().configure(&options)
    }

    /// `retrySyncContentCleanup()`. Blocking.
    pub fn retry_cleanup(&self) -> Value {
        self.lock().retry_cleanup()
    }

    /// `prepareUpload()`: whether this upload may carry session titles.
    pub fn upload_permission(&self) -> (bool, Option<i64>) {
        let permission = self.lock().prepare_upload();
        (permission.sync_session_titles, permission.session_title_sync_generation)
    }

    /// The hosted Hub's receiver permission changed.
    pub fn receiver_permission_changed(&self, enabled: bool) {
        self.lock().receiver_permission_changed(enabled);
    }
}

/// `syncContentContext()` for a destination.
pub fn context(mode: &str, url: &str, secret: Option<&str>, device_id: &str) -> Value {
    json!({ "mode": mode, "url": url, "secret": secret.unwrap_or(""), "deviceId": device_id })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_sync::client::content_runtime::SyncContentHost;

    #[::core::prelude::v1::test]
    fn model_aliases_mirror_settings_and_queue_applied_documents() {
        let content = Content::new(true);
        content.set_local_aliases(&json!({ "gpt5": "gpt-5" }), "prefix");
        let runtime = content.lock();
        let host = runtime.host();
        assert_eq!(host.local_value("modelAliases")["modelAliasGrouping"], "prefix");
        assert_eq!(host.local_value("customPricing"), json!([]));
        assert!(host.apply_local_value("customPricing", json!({})).is_err());
        host.apply_local_value("customPricing", json!([{ "modelId": "m", "inputPerM": 1 }])).unwrap();
        assert_eq!(host.local_value("customPricing")[0]["modelId"], "m");
        let remote = json!({ "modelAliases": { "c4": "claude-4" }, "modelAliasGrouping": "off" });
        host.apply_local_value("modelAliases", remote.clone()).unwrap();
        assert_eq!(host.local_value("modelAliases"), remote);
        drop(runtime);
        let applied = content.take_applied();
        assert_eq!(applied.len(), 2);
        assert_eq!(applied[1], ("modelAliases".to_string(), remote));
        assert!(content.take_applied().is_empty());
    }
}
