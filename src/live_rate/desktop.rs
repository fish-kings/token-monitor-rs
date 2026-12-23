//! `liveRate/desktopLiveRates.mts`: one tracker per requested scope, shared
//! across the widget, docks and Dashboard. The owner schedules a single
//! repaint against the same epoch clock (`expires_at`).

use std::collections::BTreeMap;

use serde_json::Value;

use super::tracker::{Entry, GroupTracker, History, HistoryPoint, Sample, is_shared_sync_mode, select_periods};

/// `{ sample, history }`
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    pub sample: Option<Sample>,
    pub history: Vec<HistoryPoint>,
}

/// `desktopLiveRateDemand()`: `none` | `sample` | `history`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Demand {
    #[default]
    None,
    Sample,
    History,
}

pub struct Projection<'a> {
    pub stats: Option<&'a Value>,
    pub device_id: &'a str,
    pub hub_mode: &'a str,
    pub source: &'a str,
    pub aliases: &'a str,
    pub accounting: bool,
    pub desktop: Demand,
    pub device_only: bool,
    pub dashboard_enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DashboardReadings {
    pub all: Reading,
    /// By device id (without the `device:` prefix).
    pub devices: BTreeMap<String, Reading>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Projected {
    pub expires_at: Option<i64>,
    pub desktop: Reading,
    pub dashboard: DashboardReadings,
}

struct Scope {
    tracker: GroupTracker,
    history: History,
    context: Option<String>,
}

impl Scope {
    fn new() -> Self {
        Self { tracker: GroupTracker::new(8000, 180_000), history: History::default(), context: None }
    }

    fn read(&mut self, request: &Request, context: &str, accounting: bool, aliases_changed: bool, now: i64) -> Reading {
        if self.context.as_deref() != Some(context) {
            self.context = Some(context.to_string());
            self.tracker.reset(&request.entries);
            self.history.reset();
        } else if accounting {
            let result = self.tracker.observe(&request.entries, now);
            if result.changed && result.sample.is_none() {
                self.history.reset();
            }
            if request.history_enabled {
                self.history.observe(result.sample.as_ref(), now);
            }
        } else if aliases_changed {
            // Keep the displayed reading while updating the next model-delta baseline.
            self.tracker.observe(&request.entries, now);
        }
        if !request.history_enabled {
            self.history.reset();
        }
        Reading { sample: self.tracker.sample(now), history: self.history.samples(now) }
    }
}

struct Request {
    entries: Vec<Entry>,
    history_enabled: bool,
}

/// `createDesktopLiveRates(now)`
#[derive(Default)]
pub struct DesktopLiveRates {
    scopes: Vec<(String, Scope)>,
    last_aliases: String,
}

impl DesktopLiveRates {
    pub fn project(&mut self, p: &Projection, now: i64) -> Projected {
        let mut requested: Vec<(String, Request)> = Vec::new();
        let set = |requested: &mut Vec<(String, Request)>, key: String, request: Request| match requested
            .iter_mut()
            .find(|(k, _)| *k == key)
        {
            Some(slot) => slot.1 = request,
            None => requested.push((key, request)),
        };
        let mut devices: Vec<String> = Vec::new();
        let mut local_scope: Option<String> = None;
        let mut all_scope: Option<String> = None;
        let mut desktop_scope: Option<String> = None;
        let sync = is_shared_sync_mode(p.hub_mode);
        if let Some(stats) = p.stats
            && (p.desktop != Demand::None || p.dashboard_enabled)
        {
            let local = select_periods(stats, p.device_id, p.hub_mode, false);
            let all = if sync && (p.dashboard_enabled || !p.device_only) {
                select_periods(stats, p.device_id, p.hub_mode, true)
            } else {
                local.clone()
            };
            local_scope = Some(local.source.clone());
            if p.dashboard_enabled {
                all_scope = Some(all.source.clone());
                set(
                    &mut requested,
                    all.source.clone(),
                    Request { entries: all.entries.clone(), history_enabled: true },
                );
                for entry in &all.entries {
                    if !devices.contains(&entry.id) {
                        devices.push(entry.id.clone());
                    }
                    set(
                        &mut requested,
                        entry.id.clone(),
                        Request { entries: vec![entry.clone()], history_enabled: true },
                    );
                }
                // The fleet can filter out a stale local device. Keep the dock's selection.
                if !devices.contains(&local.source) {
                    devices.push(local.source.clone());
                }
                set(
                    &mut requested,
                    local.source.clone(),
                    Request { entries: local.entries.clone(), history_enabled: true },
                );
            }
            if p.desktop != Demand::None {
                let selection = if p.device_only { &local } else { &all };
                desktop_scope = Some(selection.source.clone());
                if !requested.iter().any(|(k, _)| *k == selection.source) {
                    requested.push((
                        selection.source.clone(),
                        Request { entries: selection.entries.clone(), history_enabled: p.desktop == Demand::History },
                    ));
                }
            }
        }

        self.scopes.retain(|(key, _)| requested.iter().any(|(k, _)| k == key));
        let local_device = p
            .stats
            .and_then(|s| s.get("devices"))
            .and_then(Value::as_array)
            .and_then(|list| list.iter().find(|d| d.get("deviceId").and_then(Value::as_str) == Some(p.device_id)));
        let collected_clients = match local_device.and_then(|d| d.get("trackedClients")).and_then(Value::as_array) {
            Some(list) => {
                let mut names: Vec<String> = list
                    .iter()
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect();
                names.sort();
                names.join(",")
            }
            None => String::new(),
        };
        // Switching from aggregate counters to the local device needs a new baseline.
        let uses_aggregate_fallback =
            !sync && !local_device.and_then(|d| d.pointer("/periods/today")).is_some_and(|t| !t.is_null());
        let local_context = serde_json::json!([p.source, collected_clients, uses_aggregate_fallback]).to_string();
        let aliases_changed = p.aliases != self.last_aliases;
        self.last_aliases = p.aliases.to_string();

        let mut out = Projected::default();
        let mut expires_at = i64::MAX;
        for (key, request) in &requested {
            let index = match self.scopes.iter().position(|(k, _)| k == key) {
                Some(i) => i,
                None => {
                    self.scopes.push((key.clone(), Scope::new()));
                    self.scopes.len() - 1
                }
            };
            let state = &mut self.scopes[index].1;
            let is_device = devices.contains(key);
            let remote = is_device && Some(key) != local_scope.as_ref();
            let context = if remote { p.source } else { local_context.as_str() };
            let reading = state.read(request, context, p.accounting, aliases_changed, now);
            if Some(key) == desktop_scope.as_ref() {
                out.desktop = reading.clone();
            }
            if Some(key) == all_scope.as_ref() {
                out.dashboard.all = reading.clone();
            }
            if is_device {
                out.dashboard.devices.insert(key.strip_prefix("device:").unwrap_or(key).to_string(), reading);
            }
            for expiry in [state.tracker.next_expiry_at(now), state.history.next_expiry_at(now)].into_iter().flatten() {
                expires_at = expires_at.min(expiry);
            }
        }
        out.expires_at = (expires_at != i64::MAX).then_some(expires_at);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn periods(output: i64, duration: i64) -> Value {
        json!({ "today": { "timedTokens": output * 10, "timedOutputTokens": output, "timedDurationMs": duration } })
    }

    fn proj<'a>(stats: &'a Value) -> Projection<'a> {
        Projection {
            stats: Some(stats),
            device_id: "a",
            hub_mode: "local",
            source: "first",
            aliases: "",
            accounting: true,
            desktop: Demand::History,
            device_only: false,
            dashboard_enabled: false,
        }
    }

    #[::core::prelude::v1::test]
    fn icloud_shares_one_fleet_reading() {
        let mut d = DesktopLiveRates::default();
        let mut now = 1000;
        let publish = |d: &mut DesktopLiveRates, local: i64, remote: i64, device_only: bool, now: i64| {
            let stats = json!({ "devices": [
                { "deviceId": "a", "stale": true, "periods": periods(local, now) },
                { "deviceId": "b", "periods": periods(remote, now) }
            ] });
            let p = Projection {
                hub_mode: "icloud",
                dashboard_enabled: true,
                desktop: Demand::Sample,
                device_only,
                ..proj(&stats)
            };
            d.project(&p, now)
        };
        publish(&mut d, 100, 200, false, now);
        now += 1000;
        let r = publish(&mut d, 140, 260, false, now);
        assert_eq!(r.desktop, r.dashboard.all);
        assert_eq!(r.desktop.sample.as_ref().unwrap().speed, 60.0);
        assert_eq!(r.desktop.history.len(), 1);
        assert_eq!(r.dashboard.devices["a"].sample.as_ref().unwrap().speed, 40.0);
        let s = publish(&mut d, 140, 260, true, now);
        assert_eq!(s.desktop, s.dashboard.devices["a"]);
        assert_eq!(s.dashboard.all, r.dashboard.all);
    }

    #[::core::prelude::v1::test]
    fn expiry_follows_idle_clear_and_history() {
        let mut d = DesktopLiveRates::default();
        let mut now = 1_800_000_000_000;
        let stats = json!({ "periods": periods(140, 2000) });
        d.project(&proj(&json!({ "periods": periods(100, 1000) })), now);
        now += 1000;
        let at = now;
        let active = d.project(&proj(&stats), now);
        assert_eq!(active.expires_at, Some(at + 8000));
        assert_eq!(active.desktop.history, [HistoryPoint { at, speed: 40.0, burn: 24000.0 }]);
        now = active.expires_at.unwrap();
        let idle = d.project(&Projection { accounting: false, ..proj(&stats) }, now);
        assert!(idle.desktop.sample.as_ref().unwrap().idle);
        assert_eq!(idle.expires_at, Some(at + 180_000));
        now = idle.expires_at.unwrap();
        let cleared = d.project(&Projection { accounting: false, ..proj(&stats) }, now);
        assert!(cleared.desktop.sample.is_none());
        assert_eq!(cleared.desktop.history.len(), 1);
        assert_eq!(cleared.expires_at, Some(at + 300_001));
        now = cleared.expires_at.unwrap();
        let gone = d.project(&Projection { accounting: false, ..proj(&stats) }, now);
        assert!(gone.desktop.history.is_empty());
        assert_eq!(gone.expires_at, None);
    }

    #[::core::prelude::v1::test]
    fn device_replacing_the_aggregate_starts_fresh() {
        let mut d = DesktopLiveRates::default();
        let mut now = 1000;
        let publish = |d: &mut DesktopLiveRates, output: i64, has_device: bool, now: i64| {
            let current = periods(output, now);
            let devices = if has_device { json!([{ "deviceId": "a", "periods": current }]) } else { json!([]) };
            d.project(&proj(&json!({ "periods": current, "devices": devices })), now).desktop
        };
        publish(&mut d, 100, false, now);
        now += 1000;
        assert_eq!(publish(&mut d, 140, false, now).sample.unwrap().speed, 40.0);
        now += 1000;
        assert_eq!(publish(&mut d, 340, true, now), Reading::default());
        now += 1000;
        assert_eq!(publish(&mut d, 400, true, now).sample.unwrap().speed, 60.0);
    }

    #[::core::prelude::v1::test]
    fn dropping_demand_disposes_and_regression_clears() {
        let mut d = DesktopLiveRates::default();
        let mut now = 1000;
        d.project(&proj(&json!({ "periods": periods(100, now) })), now);
        now += 1000;
        let s = json!({ "periods": periods(140, now) });
        let previous = d.project(&proj(&s), now);
        let sample_only = d.project(&Projection { desktop: Demand::Sample, ..proj(&s) }, now);
        assert_eq!(sample_only.desktop.sample, previous.desktop.sample);
        assert!(sample_only.desktop.history.is_empty());
        assert_eq!(d.project(&Projection { desktop: Demand::None, ..proj(&s) }, now).expires_at, None);
        now += 1000;
        assert_eq!(d.project(&proj(&json!({ "periods": periods(200, now) })), now).desktop, Reading::default());

        let mut d = DesktopLiveRates::default();
        d.project(&proj(&json!({ "periods": periods(100, 1000) })), 2000);
        assert_eq!(d.project(&proj(&json!({ "periods": periods(140, 2000) })), 3000).desktop.history.len(), 1);
        let reset = d.project(&proj(&json!({ "periods": periods(5, 100) })), 4000);
        assert_eq!(reset.desktop, Reading::default());
        assert_eq!(reset.expires_at, None);
        assert_eq!(
            d.project(&proj(&json!({ "periods": periods(25, 1100) })), 5000).desktop.sample.unwrap().speed,
            20.0
        );
    }
}
