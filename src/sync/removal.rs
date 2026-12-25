//! Removing a device from the shared sync (`devices:delete` →
//! `deleteDeviceFromCurrentSync`) in client, host and iCloud mode.
//!
//! The eligibility check reads the sync backend afresh: the rows on screen may
//! be minutes old, and a device that came back meanwhile must stay. As
//! upstream, a failed removal only releases the button; the reason goes to the
//! log.

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};
use tm_sync::client::{HubEndpoint, SharedTransport, default_transport, delete_device, fetch_stats};
use tm_sync::interval::DEFAULT_STALE_AFTER_MS;

use super::{Runtime, SyncEvent, compose_local_sync_stats};
use crate::app::TokenMonitor;
use crate::settings::sync::HubMode;
use crate::views::devices::now_ms;

/// Where the removal goes.
#[derive(Clone)]
pub(super) enum Target {
    Hub { endpoint: HubEndpoint, transport: SharedTransport },
    Host(Arc<tm_hub::HubHandle>),
    Icloud(tm_sync::icloud::IcloudSyncRuntime),
}

impl Target {
    /// `fetchStats()`: what the backend holds now. Blocks.
    pub(super) fn read_stats(&self) -> Result<Value, String> {
        match self {
            Target::Hub { endpoint, transport } => fetch_stats(transport.as_ref(), endpoint).map_err(|e| e.to_string()),
            Target::Host(handle) => Ok(handle.get_stats()),
            Target::Icloud(runtime) => runtime.stats().ok_or_else(|| "icloud_unavailable".into()),
        }
    }

    /// Blocks. `Err` is `error.code || error.message`.
    pub(super) fn delete(&self, id: &str) -> Result<(), String> {
        match self {
            Target::Hub { endpoint, transport } => {
                delete_device(transport.as_ref(), endpoint, id).map_err(|e| e.to_string())
            }
            Target::Host(handle) => handle.delete_device(id).map_err(|e| e.to_string()),
            Target::Icloud(runtime) => {
                runtime.delete_device(id).map(|_| ()).map_err(|e| if e.code.is_empty() { e.message } else { e.code })
            }
        }
    }
}

/// Only a known, stale, remote device may go.
pub(super) fn check_eligible(devices: &[Value], id: &str, local_id: &str) -> Result<(), &'static str> {
    if id.is_empty() {
        return Err("invalid_device_id");
    }
    if id == local_id {
        return Err("local_device_delete_not_allowed");
    }
    match devices.iter().find(|d| d["deviceId"].as_str() == Some(id)) {
        None => Err("device_not_found"),
        Some(device) if device["stale"] != Value::Bool(true) => Err("device_not_stale"),
        Some(_) => Ok(()),
    }
}

impl TokenMonitor {
    /// `window.tokenMonitor.deleteDevice(deviceId)`, then `refreshStats()`.
    pub(crate) fn remove_sync_device(&mut self, device_id: String, cx: &mut Context<Self>) {
        let id = device_id.trim().to_string();
        let target = match &self.sync.runtime {
            Some(Runtime::Client { endpoint, .. }) => {
                Ok(Target::Hub { endpoint: endpoint.clone(), transport: default_transport() })
            }
            Some(Runtime::Host { handle, .. }) => Ok(Target::Host(handle.clone())),
            Some(Runtime::Icloud(started)) => Ok(Target::Icloud(started.runtime.clone())),
            None if crate::app::demo_mode_requested() => return self.remove_demo_device(&id, cx),
            None => Err(match self.sync.running {
                HubMode::Local => "not_shared",
                HubMode::Icloud => "icloud_unavailable",
                HubMode::Client | HubMode::Host => "device_not_found",
            }),
        };
        let target = match target {
            Ok(target) => target,
            Err(code) => {
                log_failure(code);
                self.settings_panel.sync.remove_confirm.reset();
                return cx.notify();
            }
        };
        if !self.sync.removing.insert(id.clone()) {
            return;
        }
        cx.notify();
        let generation = self.sync.generation;
        cx.spawn(async move |this, cx| {
            let background = cx.background_executor().clone();
            let removed = async {
                let backend = target.clone();
                let stats = background.spawn(async move { backend.read_stats() }).await?;
                this.update(cx, |this, _| this.check_removal(generation, &stats, &id))
                    .unwrap_or(Err("hub_changed"))
                    .map_err(String::from)?;
                let (backend, id) = (target.clone(), id.clone());
                background.spawn(async move { backend.delete(&id) }).await
            }
            .await;
            match removed {
                Err(reason) => log_failure(&reason),
                // `refreshStats()`; a push that lands meanwhile is newer.
                Ok(()) => {
                    let before = this.update(cx, |this, _| this.sync.stats_revision).ok();
                    match background.spawn(async move { target.read_stats() }).await {
                        Ok(stats) => {
                            let _ = this.update(cx, |this, cx| {
                                if this.sync.generation == generation && Some(this.sync.stats_revision) == before {
                                    this.handle_sync_event(SyncEvent::Stats(stats), cx);
                                }
                            });
                        }
                        Err(reason) => eprintln!("[refresh] getStats failed: {reason}"),
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                // A new connection started over with none.
                if this.sync.generation == generation {
                    this.sync.removing.remove(&id);
                    this.settings_panel.sync.remove_confirm.keep_if(|armed| armed != id);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The checks between the fresh read and the deletion.
    fn check_removal(&self, generation: u64, stats: &Value, id: &str) -> Result<(), &'static str> {
        if self.sync.generation != generation {
            return Err("hub_changed");
        }
        // The hosted Hub ingests this device itself.
        let local = self.sync.local_record.as_ref().filter(|_| self.sync.running == HubMode::Client);
        let stats = compose_local_sync_stats(stats, local, now_ms());
        let devices = stats["devices"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        check_eligible(devices, id, &self.local_device_id().unwrap_or_default())
    }

    /// Demo `local` fleet: drop it from the in-process aggregate.
    fn remove_demo_device(&mut self, id: &str, cx: &mut Context<Self>) {
        let local = self.local_device_id().unwrap_or_default();
        if check_eligible(self.sync.device_rows(), id, &local).is_ok()
            && let Some(stats) = self.sync.hub_stats.as_mut()
            && let Some(devices) = stats["devices"].as_array()
        {
            let records: Vec<Value> = devices.iter().filter(|d| d["deviceId"].as_str() != Some(id)).cloned().collect();
            let mut next = tm_sync::aggregate::aggregate_devices(&records, DEFAULT_STALE_AFTER_MS, now_ms());
            next["staleAfterMs"] = json!(DEFAULT_STALE_AFTER_MS);
            *stats = next;
            self.recompose_sync_stats();
        }
        self.settings_panel.sync.remove_confirm.reset();
        cx.notify();
    }
}

fn log_failure(reason: &str) {
    eprintln!("[sync] device removal failed: {reason}");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream `deviceDelete.test.js`: only a known, stale, remote device.
    #[::core::prelude::v1::test]
    fn only_a_known_stale_remote_device_is_eligible() {
        let devices = [
            json!({ "deviceId": "local", "stale": true }),
            json!({ "deviceId": "remote", "stale": true }),
            json!({ "deviceId": "active", "stale": false }),
            json!({ "deviceId": "unknown-status" }),
        ];
        let check = |id| check_eligible(&devices, id, "local");
        assert_eq!(check("remote"), Ok(()));
        assert_eq!(check(""), Err("invalid_device_id"));
        assert_eq!(check("local"), Err("local_device_delete_not_allowed"));
        assert_eq!(check("unknown"), Err("device_not_found"));
        assert_eq!(check("active"), Err("device_not_stale"));
        assert_eq!(check("unknown-status"), Err("device_not_stale"));
    }

    fn ids(stats: &Value) -> Vec<&str> {
        stats["devices"].as_array().unwrap().iter().filter_map(|d| d["deviceId"].as_str()).collect()
    }

    /// Loopback only: the same removal through HTTP and in-process.
    #[::core::prelude::v1::test]
    fn a_hub_removal_reads_the_hub_then_deletes_and_reports_failures() {
        let dir = std::env::temp_dir().join(format!("tm-rs-removal-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let handle = Arc::new(
            tm_hub::Hub::start(tm_hub::HubConfig {
                host: "127.0.0.1".into(),
                port: 0,
                secret: "fixture".into(),
                data_path: dir.join("hub.sqlite"),
                stale_after_ms: 1,
                ..tm_hub::HubConfig::default()
            })
            .unwrap(),
        );
        // `fresh` uploads every half hour, so it is not stale yet; the others are.
        for (id, interval) in [("over-http", 0), ("in-process", 0), ("fresh", 1_800_000)] {
            let at = super::super::iso(now_ms());
            let record = json!({ "deviceId": id, "updatedAt": at, "syncUploadIntervalMs": interval,
                "today": { "totalTokens": 1 }, "month": { "totalTokens": 1 }, "allTime": { "totalTokens": 1 } });
            handle.ingest(&record).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        let base = format!("http://127.0.0.1:{}", handle.local_addr().port());
        let client = |secret: &str| Target::Hub {
            endpoint: HubEndpoint::new(&base, Some(secret)),
            transport: default_transport(),
        };
        let (http, host) = (client("fixture"), Target::Host(handle.clone()));

        for (target, id) in [(&http, "over-http"), (&host, "in-process")] {
            let stats = target.read_stats().unwrap();
            let devices = stats["devices"].as_array().unwrap();
            assert_eq!(check_eligible(devices, id, "me"), Ok(()));
            assert_eq!(check_eligible(devices, "fresh", "me"), Err("device_not_stale"));
            target.delete(id).unwrap();
            assert!(!ids(&target.read_stats().unwrap()).contains(&id));
        }
        assert_eq!(ids(&handle.get_stats()), ["fresh"]);

        // A refused read or deletion is an error, not a success.
        let refused = client("wrong");
        assert_eq!(refused.read_stats().unwrap_err(), "Hub 401");
        assert_eq!(refused.delete("fresh").unwrap_err(), "DELETE 401");
        handle.stop().unwrap();
        assert!(http.read_stats().is_err() && http.delete("fresh").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
