//! M8d live token rate: `renderer/tokenRatePresentation.js` (tracker,
//! history, chart, tooltip rows, boost controller), `liveRate/
//! desktopLiveRates.mts` (the shared desktop projection) and
//! `renderer/liveRateCard.js` (`describe` + the card in [`card`]).
//!
//! Three owners read it, as upstream:
//! - the display trackers (`observeDisplayLiveTokenRates`, renderer
//!   `app.js`): tray, floating bubble and the notch's custom layout;
//! - the notch summary trackers (`notchDataFor`, `main.js`);
//! - the desktop projection (`updateDesktopLiveRate`, `main.js`): edge dock
//!   cell/card, notch panel reading, the main window's footer reading and
//!   the Dashboard's Velocity card.

pub mod card;
pub mod desktop;
pub mod footer;
pub mod tracker;

use std::cell::RefCell;

use serde_json::{Value, json};

use crate::app::{DataState, TokenMonitor};
use crate::i18n::{t, t_with};
use crate::native::tray_layout::{self, LiveRates, RateSample};
use desktop::{Demand, DesktopLiveRates, Projected, Projection, Reading};
use tracker::{GroupTracker, Sample, TooltipEntry};

/// The stats shape the selectors read (`{ periods: { today }, devices }`),
/// with only what the live rate needs.
pub struct RateInput {
    pub stats: Option<Value>,
    pub device_id: String,
    pub hub_mode: &'static str,
    /// `state.mode`: `local` | `sync`.
    pub mode: &'static str,
    pub hub_url: String,
    pub clients: String,
}

/// The counters part of a period (`timedTokens`, …, `modelThroughput`).
fn period_counters(period: &tm_core::usage::Period) -> Value {
    let mut p = json!({
        "timedTokens": period.timed_tokens,
        "timedOutputTokens": period.timed_output_tokens,
        "timedDurationMs": period.timed_duration_ms,
    });
    if !period.model_throughput_unknown {
        p["modelThroughput"] = tm_core::usage::throughput_map_to_json(&period.model_throughput);
    }
    p
}

/// `composeLocalOnlySummary(record)` as the live rate reads it: upstream
/// aggregates the local record (`aggregateDevices([localDevice], 0)`), so
/// the local device row is present (never stale) next to the aggregate.
/// Without it a Hub client / host / iCloud setting whose sync is not
/// running (e.g. client mode with no Hub URL) selects no period at all and
/// every rate surface stays empty.
fn local_only_stats(today: Value, device_id: &str, hostname: Option<String>, clients: &[String]) -> Value {
    let mut devices = Vec::new();
    if !device_id.trim().is_empty() {
        let mut device = json!({
            "deviceId": device_id,
            "stale": false,
            "trackedClients": clients,
            "periods": { "today": today.clone() },
        });
        if let Some(hostname) = hostname {
            device["hostname"] = json!(hostname);
        }
        devices.push(device);
    }
    json!({ "periods": { "today": today }, "devices": devices })
}

/// Only the fields the live rate reads from a synced device row.
fn device_counters(device: &Value) -> Value {
    let mut d = serde_json::Map::new();
    for key in ["deviceId", "displayName", "hostname", "stale", "trackedClients"] {
        if let Some(v) = device.get(key) {
            d.insert(key.into(), v.clone());
        }
    }
    if let Some(today) = device.pointer("/periods/today") {
        d.insert("periods".into(), json!({ "today": today_counters(today) }));
    }
    Value::Object(d)
}

fn today_counters(today: &Value) -> Value {
    if !today.is_object() {
        return today.clone();
    }
    let mut p = serde_json::Map::new();
    for key in ["timedTokens", "timedOutputTokens", "timedDurationMs", "modelThroughput", "capabilities"] {
        if let Some(v) = today.get(key) {
            p.insert(key.into(), v.clone());
        }
    }
    Value::Object(p)
}

/// Demo mode only (`TOKEN_MONITOR_DEMO`): today's timing counters advance
/// every two seconds so the rate surfaces have something to show; device
/// `n` runs at `n + 1` times the base pace.
fn demo_counters(now: i64, pace: i64) -> Value {
    let tick = now / 2000;
    let out = |t: i64, k: i64| (t * k + (t % 5) * 6) * pace;
    let a =
        json!({ "timedTokens": out(tick, 3100), "timedOutputTokens": out(tick, 62), "timedDurationMs": tick * 1300 });
    let b =
        json!({ "timedTokens": out(tick, 1900), "timedOutputTokens": out(tick, 31), "timedDurationMs": tick * 700 });
    json!({
        "timedTokens": out(tick, 3100) + out(tick, 1900),
        "timedOutputTokens": out(tick, 62) + out(tick, 31),
        "timedDurationMs": tick * 2000,
        "modelThroughput": { "claude-sonnet-4-5": a, "gpt-5-codex": b },
    })
}

/// Demo mode only: the period's timing counters when the demo data has
/// none (tokens, output, duration).
pub(crate) fn demo_period_counters(now: i64) -> Option<(f64, f64, f64)> {
    let demo = crate::app::demo_mode_requested();
    let c = demo.then(|| demo_counters(now, 1))?;
    let n = |k: &str| c[k].as_f64().unwrap_or(0.0);
    Some((n("timedTokens"), n("timedOutputTokens"), n("timedDurationMs")))
}

fn overlay_demo(stats: &mut Value, now: i64) {
    stats["periods"]["today"] = demo_counters(now, 1);
    if let Some(devices) = stats.get_mut("devices").and_then(Value::as_array_mut) {
        for (i, device) in devices.iter_mut().enumerate() {
            device["periods"] = json!({ "today": demo_counters(now, i as i64 + 1) });
        }
    }
}

impl TokenMonitor {
    /// The live-rate view of the current stats (`electronPresentationStats`).
    pub(crate) fn live_rate_input(&self, now: i64) -> RateInput {
        let device_id = self.local_device_id().unwrap_or_default();
        let hub_mode = self.settings.sync.hub_mode.id();
        let demo = crate::app::demo_mode_requested() || matches!(self.data, DataState::Demo);
        let stats = if matches!(self.data, DataState::Loading) {
            None
        } else if let Some(stats) = self.sync.stats.as_ref() {
            let devices: Vec<Value> = stats
                .get("devices")
                .and_then(Value::as_array)
                .map(|list| list.iter().map(device_counters).collect())
                .unwrap_or_default();
            let today = stats.pointer("/periods/today").map(today_counters).unwrap_or(Value::Null);
            Some(json!({ "periods": { "today": today }, "devices": devices }))
        } else {
            let today = period_counters(&self.summary.today);
            let hostname = crate::views::devices::local_device().map(|d| d.hostname.clone());
            Some(local_only_stats(today, &device_id, hostname, &self.settings.collect.clients))
        };
        let mut stats = stats;
        if let Some(stats) = stats.as_mut().filter(|_| demo) {
            overlay_demo(stats, now);
        }
        RateInput {
            stats,
            device_id,
            hub_mode,
            mode: if self.sync.active() { "sync" } else { "local" },
            hub_url: self.settings.sync.hub_url.clone(),
            clients: self.settings.collect.clients.join(","),
        }
    }

    /// `liveTokenRateItemsForSurfaces([tray, bubble, notch custom])`.
    pub(crate) fn display_live_rate_items(&self) -> Vec<Value> {
        let s = &self.settings;
        let surfaces: [(bool, &str, &Value); 3] = [
            (s.window.show_tray_icon, s.window.tray_content.as_str(), &s.window.tray_custom_layout),
            (s.floating_bubble.enabled, s.floating_bubble.content.as_str(), &s.floating_bubble.custom_layout),
            (
                cfg!(target_os = "macos") && s.notch.enabled && s.notch.summary_mode == "custom",
                "custom",
                &s.notch.custom_layout,
            ),
        ];
        surfaces_items(&surfaces)
    }

    /// `desktopLiveRateDemand()`
    pub(crate) fn desktop_live_rate_demand(&self) -> Demand {
        let s = &self.settings;
        if s.appearance.show_live_token_rate {
            return Demand::History;
        }
        let dock_items: &[Value] = if s.edge_dock.enabled { s.edge_dock.items.as_deref().unwrap_or(&[]) } else { &[] };
        // The notch panel's fixed readouts include `stat:liveRate`.
        let notch = s.notch.enabled && cfg!(target_os = "macos");
        let shows = notch
            || dock_items.iter().any(|item| {
                item.get("type").and_then(Value::as_str) == Some("stat")
                    && match item.get("metric").and_then(Value::as_str) {
                        Some("liveRate") => true,
                        Some("sessions") => item.get("cellDetail").and_then(Value::as_str) == Some("rate"),
                        _ => false,
                    }
            });
        if !shows {
            return Demand::None;
        }
        let chart = dock_items.iter().any(|item| {
            item.get("type").and_then(Value::as_str) == Some("stat")
                && item.get("metric").and_then(Value::as_str) == Some("liveRate")
        });
        if chart { Demand::History } else { Demand::Sample }
    }

    /// `updateDesktopLiveRate()`: project the shared desktop reading. Every
    /// reader calls this; equal snapshots keep the sample, so repeated
    /// accounting of the same stats is a no-op, as upstream's duplicate
    /// pushes are.
    pub(crate) fn desktop_live_rates(&self, now: i64) -> Projected {
        let input = self.live_rate_input(now);
        let dashboard_enabled = self.settings.dashboard.show_velocity && self.dashboard.open;
        let demand = self.desktop_live_rate_demand();
        let source = json!([input.mode, input.hub_mode, input.hub_url, input.device_id, input.clients]).to_string();
        let aliases = json!([self.settings.model_aliases, self.settings.model_alias_grouping]).to_string();
        let projection = Projection {
            stats: input.stats.as_ref().filter(|_| demand != Demand::None || dashboard_enabled),
            device_id: &input.device_id,
            hub_mode: input.hub_mode,
            source: &source,
            aliases: &aliases,
            accounting: true,
            desktop: demand,
            device_only: self.settings.appearance.live_token_rate_scope == "device",
            dashboard_enabled,
        };
        DESKTOP.with(|d| d.borrow_mut().project(&projection, now))
    }

    /// The desktop reading (`desktopLiveRate`).
    pub(crate) fn desktop_live_rate(&self, now: i64) -> Reading {
        self.desktop_live_rates(now).desktop
    }

    /// `toggleDockRateMode` / `toggleTokenRateMode`: flip tok/s ↔ TPM and save.
    pub(crate) fn toggle_token_rate_mode(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let a = &mut self.settings.appearance;
        a.token_rate_mode = if a.token_rate_mode == "burn" { "speed".into() } else { "burn".into() };
        self.save_settings();
        cx.notify();
    }

    /// `updateDesktopLiveRate()` on the main process's clock: account the
    /// current counters even while no surface repaints, and repaint the
    /// readers (footer, dock, notch, Dashboard) when the reading moves.
    pub(crate) fn tick_live_rates(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let now = chrono::Utc::now().timestamp_millis();
        let p = self.desktop_live_rates(now);
        let key = |r: &Reading| (r.sample.as_ref().map(|s| (s.revision, s.idle)), r.history.last().map(|h| h.at));
        let next = (key(&p.desktop), key(&p.dashboard.all), p.dashboard.devices.len());
        let changed = LAST_TICK.with(|last| last.replace(Some(next)) != Some(next));
        if changed {
            cx.notify();
        }
    }

    pub(crate) fn token_rate_burn(&self) -> bool {
        self.settings.appearance.token_rate_mode == "burn"
    }
}

impl TokenMonitor {
    /// The Dashboard's Velocity card (`buildLiveVelocityModel` over
    /// `desktopLiveRates().dashboard`), for the selected device.
    pub(crate) fn dashboard_live_velocity(&self, burn: bool) -> Option<crate::dashboard::model_velocity::Velocity> {
        let now = chrono::Utc::now().timestamp_millis();
        let readings = self.desktop_live_rates(now).dashboard;
        Some(live_velocity_model(&readings, &self.dashboard.device, burn, now))
    }
}

/// `buildLiveVelocityModel({ sample, rateSamples, deviceRateSamples,
/// rateSamplesByDevice, selectedDeviceId, rateMode, now })`
pub fn live_velocity_model(
    readings: &desktop::DashboardReadings,
    selected: &str,
    burn: bool,
    now: i64,
) -> crate::dashboard::model_velocity::Velocity {
    use crate::dashboard::model_velocity::{Velocity, VelocityModel};
    let selected = selected.trim();
    let all = selected.is_empty() || selected == "all";
    let sample = readings.all.sample.as_ref();
    let direct = if all { None } else { readings.devices.get(selected) };
    let direct_sample = direct.and_then(|r| r.sample.as_ref());
    let matching: Vec<&tracker::DeviceModels> = if all {
        sample.map(|s| s.devices.iter().collect()).unwrap_or_default()
    } else if let Some(d) = direct_sample.filter(|d| !d.devices.is_empty()) {
        d.devices.iter().collect()
    } else {
        sample.map(|s| s.devices.iter().filter(|d| d.id == selected).collect()).unwrap_or_default()
    };
    let (mut speed, mut burn_val) = sample.map_or((0.0, 0.0), |s| (s.speed, s.burn));
    let mut has_sample = sample.is_some();
    let mut idle = sample.is_some_and(|s| s.idle);
    if !all {
        if let Some(d) = direct_sample {
            has_sample = true;
            idle = d.idle;
            (speed, burn_val) = (d.speed, d.burn);
        } else {
            (speed, burn_val) =
                matching.iter().flat_map(|d| d.models.iter()).fold((0.0, 0.0), |(s, b), m| (s + m.speed, b + m.burn));
            has_sample = sample.is_some() && !matching.is_empty();
        }
    }
    let pick = |s: f64, b: f64| if burn { b } else { s };
    // Fold duplicate models across devices; the model total leads.
    // (model, total, [(device, value)])
    type Folded = (String, f64, Vec<(String, f64)>);
    let mut folded: Vec<Folded> = Vec::new();
    for dev in &matching {
        for m in &dev.models {
            let value = pick(m.speed, m.burn);
            if m.model.is_empty() || value <= 0.0 {
                continue;
            }
            let index = match folded.iter().position(|(id, _, _)| *id == m.model) {
                Some(i) => i,
                None => {
                    folded.push((m.model.clone(), 0.0, Vec::new()));
                    folded.len() - 1
                }
            };
            let entry = &mut folded[index];
            entry.1 += value;
            let name = if dev.name.is_empty() { dev.id.clone() } else { dev.name.clone() };
            match entry.2.iter_mut().find(|(n, _)| *n == name) {
                Some(d) => d.1 += value,
                None => entry.2.push((name, value)),
            }
        }
    }
    let producing = matching.iter().filter(|d| d.models.iter().any(|m| pick(m.speed, m.burn) > 0.0)).count();
    let fleet = if all { sample.map_or(0, |s| s.device_count) } else { 0 };
    let multi_device = producing.max(fleet) > 1;
    folded.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let models = folded
        .into_iter()
        .map(|(id, value, mut devices)| {
            devices.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let device = multi_device.then(|| devices.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(" · "));
            VelocityModel { id, value, device }
        })
        .collect();
    // A selected device reads its own series (`rateSamplesByDevice`).
    let series: &[tracker::HistoryPoint] = match direct {
        _ if all => &readings.all.history,
        Some(r) => &r.history,
        None => &[],
    };
    let (points, _) = tracker::live_token_rate_chart(series, now, burn);
    Velocity {
        has_sample,
        idle,
        primary_value: if has_sample { pick(speed, burn_val) } else { 0.0 },
        secondary_value: has_sample.then(|| pick(burn_val, speed)),
        points: points.iter().map(|p| (p.x as f32, p.y as f32)).collect(),
        models,
    }
}

type TickKey = (Option<(u64, bool)>, Option<i64>);
/// The desktop reading's identity at the last live-rate tick.
pub(crate) type TickState = Option<(TickKey, TickKey, usize)>;

/// The reading's identity at the last tick (`tick_live_rates`), so a
/// surface can tell a moved reading from a repaint without projecting.
pub(crate) fn last_tick() -> TickState {
    LAST_TICK.with(|t| t.get())
}

thread_local! {
    static DESKTOP: RefCell<DesktopLiveRates> = RefCell::new(DesktopLiveRates::default());
    static LAST_TICK: std::cell::Cell<Option<(TickKey, TickKey, usize)>> = const { std::cell::Cell::new(None) };
}

/// `liveTokenRateItemsForSurfaces(surfaces)`
pub fn surfaces_items(surfaces: &[(bool, &str, &Value)]) -> Vec<Value> {
    surfaces
        .iter()
        .flat_map(|(enabled, content, layout)| {
            if !enabled {
                return Vec::new();
            }
            match *content {
                "liveTokenRate" => vec![json!({ "metric": "liveTokenRate", "rateMode": "speed", "rateScope": "all" })],
                "custom" => tray_layout::live_token_rate_items(Some(layout)),
                _ => Vec::new(),
            }
        })
        .collect()
}

fn item_scope(item: &Value) -> &'static str {
    if item.get("rateScope").and_then(Value::as_str) == Some("device") { "device" } else { "all" }
}

/// Per-scope group trackers keyed by a context string: the renderer's
/// display trackers (`observeDisplayLiveTokenRates`) or, with `notch`, the
/// notch summary's (`notchDataFor`).
#[derive(Default)]
pub struct ScopedRates {
    notch: bool,
    trackers: Vec<(&'static str, String, GroupTracker)>,
}

impl ScopedRates {
    pub fn notch() -> Self {
        Self { notch: true, trackers: Vec::new() }
    }

    fn effective_scope(&self, scope: &'static str, hub_mode: &str) -> &'static str {
        if self.notch {
            scope
        } else if tracker::is_shared_sync_mode(hub_mode) && scope == "all" {
            "all"
        } else {
            "device"
        }
    }

    /// Observe the stats for every scope `items` request; returns whether
    /// any reading changed.
    pub fn observe(&mut self, input: &RateInput, items: &[Value], now: i64) -> bool {
        let Some(stats) = input.stats.as_ref().filter(|_| !items.is_empty()) else {
            let changed = !self.trackers.is_empty();
            self.trackers.clear();
            return changed;
        };
        let mut scopes: Vec<&'static str> = Vec::new();
        for item in items {
            let scope = self.effective_scope(item_scope(item), input.hub_mode);
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        let mut changed = false;
        for scope in &scopes {
            let selection = tracker::select_periods(stats, &input.device_id, input.hub_mode, *scope == "all");
            let context = if self.notch {
                [input.mode, input.hub_mode, &input.hub_url, &input.device_id, &selection.source].join("|")
            } else {
                [input.mode, input.hub_mode, &input.hub_url, &input.device_id, &input.clients, scope, &selection.source]
                    .join("|")
            };
            match self.trackers.iter_mut().find(|(s, _, _)| s == scope) {
                Some((_, held, tracker)) if *held == context => {
                    changed |= tracker.observe(&selection.entries, now).changed;
                }
                Some((_, held, tracker)) => {
                    *held = context;
                    tracker.reset(&selection.entries);
                    changed = true;
                }
                None => {
                    let mut tracker = GroupTracker::default();
                    tracker.reset(&selection.entries);
                    self.trackers.push((scope, context, tracker));
                    changed = true;
                }
            }
        }
        let before = self.trackers.len();
        self.trackers.retain(|(s, _, _)| scopes.contains(s));
        changed || before != self.trackers.len()
    }

    fn sample(&mut self, scope: &str, now: i64) -> Option<Sample> {
        self.trackers.iter_mut().find(|(s, _, _)| *s == scope).and_then(|(_, _, t)| t.sample(now))
    }

    /// `displayLiveTokenRateSamples()` / the notch's `liveTokenRates`.
    pub fn samples(&mut self, hub_mode: &str, now: i64) -> LiveRates {
        let device = self.sample("device", now).as_ref().map(rate_sample);
        let all = if self.notch || self.effective_scope("all", hub_mode) == "all" {
            self.sample("all", now).as_ref().map(rate_sample)
        } else {
            device
        };
        LiveRates { all, device }
    }
}

pub fn rate_sample(sample: &Sample) -> RateSample {
    RateSample { speed: Some(sample.speed), burn: Some(sample.burn), idle: sample.idle }
}

/// `liveRateCard.formatRate`
pub fn format_rate(value: f64) -> String {
    tray_layout::format_live_rate(value)
}

/// `liveRateCard.describe({ sample, mode })`
#[derive(Debug, Clone, PartialEq)]
pub struct Details {
    pub burn: bool,
    pub unit: String,
    pub has_sample: bool,
    pub live: bool,
    pub value: String,
    pub reading: String,
    pub secondary: String,
    pub entries: Vec<TooltipEntry>,
}

pub fn describe(sample: Option<&Sample>, burn: bool) -> Details {
    let unit = t(if burn { "edgeDock.rate.burnUnit" } else { "edgeDock.rate.speedUnit" }).to_string();
    let other_unit = t(if burn { "edgeDock.rate.speedUnit" } else { "edgeDock.rate.burnUnit" }).to_string();
    let has_sample = sample.is_some();
    let live = sample.is_some_and(|s| !s.idle);
    let value = sample.map_or("—".to_string(), |s| format_rate(s.value(burn)));
    let reading = format!("{value} {unit}");
    let mut secondary = Vec::new();
    if let Some(s) = sample {
        secondary.push(format!("≈ {} {other_unit}", format_rate(s.value(!burn))));
        if s.device_count > 1 && s.devices.len() < s.device_count {
            secondary.push(t_with("edgeDock.rate.devices", &[("count", &s.device_count.to_string())]).to_string());
        }
    }
    Details {
        burn,
        unit,
        has_sample,
        live,
        value,
        reading,
        secondary: secondary.join(" · "),
        entries: tracker::tooltip_entries(sample, burn, format_rate),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Client mode with no Hub running (no URL) still reads the local
    /// collection, as upstream's `composeLocalOnlySummary` device row does.
    #[::core::prelude::v1::test]
    fn local_only_stats_feed_shared_modes() {
        let today =
            |out: i64, ms: i64| json!({ "timedTokens": out * 10, "timedOutputTokens": out, "timedDurationMs": ms });
        let clients = vec!["claude".to_string()];
        for hub_mode in ["local", "client", "host", "icloud"] {
            let mut d = DesktopLiveRates::default();
            let project = |d: &mut DesktopLiveRates, stats: &Value, now: i64| {
                d.project(
                    &Projection {
                        stats: Some(stats),
                        device_id: "me",
                        hub_mode,
                        source: "s",
                        aliases: "",
                        accounting: true,
                        desktop: Demand::History,
                        device_only: false,
                        dashboard_enabled: true,
                    },
                    now,
                )
            };
            project(&mut d, &local_only_stats(today(100, 1000), "me", Some("mac".into()), &clients), 1000);
            let r = project(&mut d, &local_only_stats(today(140, 2000), "me", None, &clients), 2000);
            assert_eq!(r.desktop.sample.as_ref().map(|s| s.speed), Some(40.0), "{hub_mode}");
            assert_eq!(r.dashboard.all.sample.as_ref().map(|s| s.burn), Some(24000.0), "{hub_mode}");
            assert!(r.dashboard.devices["me"].sample.is_some(), "{hub_mode}");
        }
    }

    #[::core::prelude::v1::test]
    fn display_scopes_follow_sync_mode() {
        let stats =
            json!({ "periods": { "today": { "timedTokens": 10, "timedOutputTokens": 2, "timedDurationMs": 100 } } });
        let input = |hub_mode: &'static str, stats: Value| RateInput {
            stats: Some(stats),
            device_id: "me".into(),
            hub_mode,
            mode: "local",
            hub_url: String::new(),
            clients: String::new(),
        };
        let items = [json!({ "metric": "liveTokenRate", "rateScope": "all" })];
        let mut rates = ScopedRates::default();
        assert!(rates.observe(&input("local", stats), &items, 0));
        let next =
            json!({ "periods": { "today": { "timedTokens": 70, "timedOutputTokens": 14, "timedDurationMs": 700 } } });
        assert!(rates.observe(&input("local", next), &items, 100));
        let s = rates.samples("local", 100);
        assert_eq!(s.device.and_then(|d| d.speed), Some(20.0));
        assert_eq!(s.all, s.device, "local mode reads the device tracker for `all`");
        assert!(rates.observe(&input("local", json!({})), &[], 200));
        assert_eq!(rates.samples("local", 200), LiveRates::default());
    }

    #[::core::prelude::v1::test]
    fn describe_formats_both_units() {
        let s = Sample {
            speed: 42.4,
            burn: 9000.0,
            sampled_at: 0,
            devices: vec![],
            device_count: 3,
            revision: 1,
            expires_at: 0,
            idle: false,
        };
        let d = describe(Some(&s), false);
        assert_eq!(d.value, "42");
        assert!(d.live && d.has_sample);
        assert!(d.secondary.starts_with("≈ 9"));
        assert!(d.secondary.contains('3'));
        let none = describe(None, true);
        assert_eq!(none.value, "—");
        assert!(none.secondary.is_empty());
    }

    #[::core::prelude::v1::test]
    fn velocity_folds_models_across_devices() {
        use tracker::{DeviceModels, ModelRate};
        let model = |m: &str, speed: f64| ModelRate { model: m.into(), speed, burn: speed * 60.0 };
        let sample = Sample {
            speed: 30.0,
            burn: 1800.0,
            sampled_at: 0,
            devices: vec![
                DeviceModels {
                    id: "a".into(),
                    name: "Mac".into(),
                    models: vec![model("opus", 10.0), model("gpt", 5.0)],
                },
                DeviceModels { id: "b".into(), name: "PC".into(), models: vec![model("opus", 15.0)] },
            ],
            device_count: 2,
            revision: 1,
            expires_at: 0,
            idle: false,
        };
        let readings = desktop::DashboardReadings {
            all: desktop::Reading { sample: Some(sample), history: Vec::new() },
            devices: Default::default(),
        };
        let v = live_velocity_model(&readings, "all", false, 0);
        assert!(v.has_sample && !v.idle);
        assert_eq!((v.primary_value, v.secondary_value), (30.0, Some(1800.0)));
        assert_eq!(v.models[0].id, "opus");
        assert_eq!(v.models[0].value, 25.0);
        assert_eq!(v.models[0].device.as_deref(), Some("PC · Mac"));
        // A device without its own reading sums its models from the fleet sample.
        let b = live_velocity_model(&readings, "b", true, 0);
        assert_eq!(b.primary_value, 900.0);
        assert_eq!(b.models.len(), 1);
        assert_eq!(b.models[0].device, None, "one producing device needs no labels");
        assert!(!live_velocity_model(&readings, "zzz", false, 0).has_sample);
    }

    #[::core::prelude::v1::test]
    fn surfaces_request_rate_items() {
        let layout = tray_layout::live_token_rate_layout();
        let items = surfaces_items(&[(true, "liveTokenRate", &Value::Null), (false, "custom", &layout)]);
        assert_eq!(items.len(), 1);
        assert_eq!(item_scope(&items[0]), "all");
    }
}
