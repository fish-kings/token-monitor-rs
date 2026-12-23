//! `renderer/tokenRatePresentation.js`: matched-counter live token rate.
//!
//! A period is cumulative, so its ratio is necessarily an average. Live rate
//! combines the matched counters from each model's latest active snapshot
//! delta (or the device delta when model attribution is unavailable):
//! durations come from the same tokscale performance entries as both token
//! numerators, never from watcher or wall time.

use serde_json::Value;

pub const TOKEN_RATE_BOOST_DOUBLING_MS: f64 = 520.0;
pub const TOKEN_RATE_HOLD_THRESHOLD_MS: f64 = 180.0;
pub const TOKEN_RATE_SETTLE_MS: f64 = 720.0;
pub const TOKEN_RATE_MAX_DISPLAY_RATE: f64 = 1e12;
pub const LIVE_RATE_MAX_POINTS: usize = 60;
pub const LIVE_RATE_HISTORY_MS: i64 = 5 * 60 * 1000;
/// `LIVE_TOKEN_RATE_ACTIVE_MS` / `LIVE_TOKEN_RATE_CLEAR_MS` (renderer/app.js).
pub const ACTIVE_MS: i64 = 8000;
pub const CLEAR_MS: i64 = 180_000;

pub fn positive_number(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 { value } else { 0.0 }
}

pub fn capped_token_rate(value: f64) -> f64 {
    if value.is_nan() || value <= 0.0 { 0.0 } else { value.min(TOKEN_RATE_MAX_DISPLAY_RATE) }
}

pub fn token_rate_boost_value(base_rate: f64, elapsed_ms: f64, max_rate: f64) -> f64 {
    let base = positive_number(base_rate);
    let cap = match positive_number(max_rate) {
        0.0 => TOKEN_RATE_MAX_DISPLAY_RATE,
        c => c,
    };
    if base == 0.0 {
        return 0.0;
    }
    if base >= cap {
        return cap;
    }
    let elapsed = if elapsed_ms.is_finite() { elapsed_ms.max(0.0) } else { 0.0 };
    let max_elapsed = TOKEN_RATE_BOOST_DOUBLING_MS * (cap / base).log2();
    let bounded = elapsed.min(max_elapsed);
    cap.min(base * 2f64.powf(bounded / TOKEN_RATE_BOOST_DOUBLING_MS))
}

pub fn token_rate_settle_value(from_rate: f64, to_rate: f64, elapsed_ms: f64, duration_ms: f64) -> f64 {
    let from = capped_token_rate(from_rate);
    let to = capped_token_rate(to_rate);
    let elapsed = if elapsed_ms.is_finite() { elapsed_ms.max(0.0) } else { 0.0 };
    let progress = if duration_ms.is_finite() && duration_ms > 0.0 {
        (elapsed / duration_ms).min(1.0)
    } else if duration_ms == 0.0 {
        1.0
    } else {
        (elapsed / TOKEN_RATE_SETTLE_MS).min(1.0)
    };
    let eased = 1.0 - (1.0 - progress).powi(3);
    capped_token_rate(from + (to - from) * eased)
}

/// The matched timing counters of a period or one model.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Counters {
    pub timed_tokens: f64,
    pub timed_output_tokens: f64,
    pub timed_duration_ms: f64,
}

impl Counters {
    pub fn new(timed_tokens: f64, timed_output_tokens: f64, timed_duration_ms: f64) -> Self {
        Self { timed_tokens, timed_output_tokens, timed_duration_ms }
    }
    fn fields(&self) -> [f64; 3] {
        [self.timed_tokens, self.timed_output_tokens, self.timed_duration_ms]
    }
    fn sub(&self, o: &Counters) -> Counters {
        Counters::new(
            self.timed_tokens - o.timed_tokens,
            self.timed_output_tokens - o.timed_output_tokens,
            self.timed_duration_ms - o.timed_duration_ms,
        )
    }
    fn add(&mut self, o: &Counters) {
        self.timed_tokens += o.timed_tokens;
        self.timed_output_tokens += o.timed_output_tokens;
        self.timed_duration_ms += o.timed_duration_ms;
    }
    fn all_zero(&self) -> bool {
        self.fields().iter().all(|v| *v == 0.0)
    }
}

/// `tokenRatePerSecond(period)`
pub fn token_rate_per_second(c: &Counters) -> f64 {
    let duration = positive_number(c.timed_duration_ms);
    let output = positive_number(c.timed_output_tokens);
    if duration == 0.0 || output == 0.0 {
        return 0.0;
    }
    capped_token_rate(output * 1000.0 / duration)
}

/// `tokenBurnPerMinute(period)`
pub fn token_burn_per_minute(c: &Counters) -> f64 {
    let duration = positive_number(c.timed_duration_ms);
    let timed = positive_number(c.timed_tokens);
    if duration == 0.0 || timed == 0.0 {
        return 0.0;
    }
    capped_token_rate(timed * 60000.0 / duration)
}

/// `Number(value)` for the JSON shapes a counter can take.
fn js_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() { Some(0.0) } else { t.parse::<f64>().ok() }
        }
        _ => None,
    }
}

/// `counter(value)` inside `usageCounters`.
fn counter(value: Option<&Value>) -> Option<f64> {
    match value {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(v) => js_number(v).filter(|n| n.is_finite() && *n >= 0.0),
    }
}

/// `usageCounters(period)`: all three counters, or none.
pub fn usage_counters(period: &Value) -> Option<Counters> {
    if period.pointer("/capabilities/throughput") == Some(&Value::Bool(false)) {
        return None;
    }
    Some(Counters::new(
        counter(period.get("timedTokens"))?,
        counter(period.get("timedOutputTokens"))?,
        counter(period.get("timedDurationMs"))?,
    ))
}

/// One period as the tracker reads it: its counters and, when the producer
/// attributes timing to models (`modelThroughput` present), the per-model
/// counters in their published order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RatePeriod {
    pub counters: Option<Counters>,
    pub models: Option<Vec<(String, Counters)>>,
}

impl RatePeriod {
    pub fn from_value(period: &Value) -> Self {
        let models = match period.get("modelThroughput") {
            // `period?.modelThroughput ? modelCounters(period) : null`
            Some(v) if js_truthy(v) => Some(
                v.as_object()
                    .map(|m| m.iter().filter_map(|(k, c)| Some((k.clone(), usage_counters(c)?))).collect())
                    .unwrap_or_default(),
            ),
            _ => None,
        };
        Self { counters: usage_counters(period), models }
    }
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelRate {
    pub model: String,
    pub speed: f64,
    pub burn: f64,
}

/// One device's sample (`createLiveTokenRateTracker().getSample()`).
#[derive(Debug, Clone, PartialEq)]
pub struct TrackerSample {
    pub speed: f64,
    pub burn: f64,
    pub sampled_at: i64,
    pub expires_at: i64,
    pub revision: u64,
    pub models: Vec<ModelRate>,
    pub delta: Counters,
}

#[derive(Debug, Clone, PartialEq)]
struct Part {
    counters: Counters,
    speed: f64,
    burn: f64,
    sampled_at: i64,
    independent: bool,
}

impl Part {
    fn new(counters: Counters, sampled_at: i64, independent: bool) -> Self {
        Self {
            counters,
            speed: token_rate_per_second(&counters),
            burn: token_burn_per_minute(&counters),
            sampled_at,
            independent,
        }
    }
}

/// `createLiveTokenRateTracker({ activeMs })`. Equal snapshots keep the
/// last sample (limits-only and final-after-preview pushes are common); any
/// regression is a new baseline boundary such as midnight or
/// reconfiguration.
#[derive(Debug, Clone)]
pub struct LiveTokenRateTracker {
    lifetime: i64,
    baseline: Option<Counters>,
    model_baseline: Option<Vec<(String, Counters)>>,
    model_samples: Vec<(String, Part)>,
    unattributed: Option<Part>,
    sample: Option<TrackerSample>,
    revision: u64,
}

impl LiveTokenRateTracker {
    pub fn new(active_ms: i64) -> Self {
        assert!(active_ms > 0, "activeMs must be a positive number");
        Self {
            lifetime: active_ms,
            baseline: None,
            model_baseline: None,
            model_samples: Vec::new(),
            unattributed: None,
            sample: None,
            revision: 0,
        }
    }

    fn clear_samples(&mut self) {
        self.model_samples.clear();
        self.unattributed = None;
        self.sample = None;
    }

    fn sample_at(&self, timestamp: i64) -> Option<TrackerSample> {
        let active_models: Vec<(&String, &Part)> = self
            .model_samples
            .iter()
            .filter(|(_, p)| timestamp < p.sampled_at + self.lifetime)
            .map(|(m, p)| (m, p))
            .collect();
        let active_unattributed = self.unattributed.as_ref().filter(|p| timestamp < p.sampled_at + self.lifetime);
        let parts: Vec<&Part> = active_models.iter().map(|(_, p)| *p).chain(active_unattributed).collect();
        if parts.is_empty() {
            return None;
        }
        let mut delta = Counters::default();
        for part in &parts {
            delta.add(&part.counters);
        }
        Some(TrackerSample {
            speed: token_rate_per_second(&delta),
            burn: token_burn_per_minute(&delta),
            sampled_at: parts.iter().map(|p| p.sampled_at).max().unwrap_or(0),
            expires_at: parts.iter().map(|p| p.sampled_at + self.lifetime).min().unwrap_or(0),
            revision: self.revision,
            models: active_models
                .iter()
                .map(|(model, p)| ModelRate { model: (*model).clone(), speed: p.speed, burn: p.burn })
                .collect(),
            delta,
        })
    }

    pub fn reset(&mut self, period: Option<&RatePeriod>) {
        self.baseline = period.and_then(|p| p.counters);
        self.model_baseline = period.and_then(|p| p.models.clone());
        self.clear_samples();
    }

    /// `observe(period)`. Returns the current sample; a new delta yields a
    /// sample with a new `revision`, a duplicate the previous one.
    pub fn observe(&mut self, period: &RatePeriod, now: i64) -> Option<TrackerSample> {
        let current = period.counters;
        let models = period.models.clone();
        let previous_models = std::mem::replace(&mut self.model_baseline, models.clone());
        let Some(current) = current else {
            self.baseline = None;
            self.clear_samples();
            return None;
        };
        let Some(baseline) = self.baseline else {
            self.baseline = Some(current);
            return None;
        };
        let step = current.sub(&baseline);
        self.baseline = Some(current);
        if step.fields().iter().any(|v| *v < 0.0) {
            self.clear_samples();
            return None;
        }
        if step.timed_duration_ms <= 0.0 {
            return self.sample.clone();
        }

        let sampled_at = now;
        let mut next_models: Vec<(String, Part)> = Vec::new();
        let mut attributed = Counters::default();
        let lookup = |list: &[(String, Counters)], key: &str| list.iter().find(|(k, _)| k == key).map(|(_, c)| *c);
        let mut consistent = match (&models, &previous_models) {
            (Some(models), Some(previous)) => previous.iter().all(|(model, prev)| {
                lookup(models, model).is_some_and(|cur| cur.fields().iter().zip(prev.fields()).all(|(c, p)| *c >= p))
            }),
            _ => false,
        };
        if consistent && let (Some(models), Some(previous)) = (&models, &previous_models) {
            for (model, counters) in models {
                let prev = lookup(previous, model).unwrap_or_default();
                let change = counters.sub(&prev);
                // A renamed/retroactively attributed model may appear with
                // historical counters. All model deltas together must stay
                // within this snapshot's delta.
                let out_of_range = change.fields().iter().zip(step.fields()).any(|(c, s)| *c < 0.0 || *c > s);
                if out_of_range {
                    consistent = false;
                    break;
                }
                if change.timed_duration_ms > 0.0 {
                    attributed.add(&change);
                    next_models.push((model.clone(), Part::new(change, sampled_at, false)));
                } else if change.all_zero() {
                    if let Some((_, retained)) = self.model_samples.iter().find(|(k, _)| k == model)
                        && sampled_at < retained.sampled_at + self.lifetime
                    {
                        next_models.push((model.clone(), retained.clone()));
                    }
                } else {
                    consistent = false;
                    break;
                }
            }
        }
        let remainder = step.sub(&attributed);
        if consistent
            && remainder.fields().iter().all(|v| *v >= 0.0)
            && (remainder.timed_duration_ms > 0.0
                || (remainder.timed_tokens == 0.0 && remainder.timed_output_tokens == 0.0))
        {
            self.model_samples = next_models;
            if remainder.timed_duration_ms > 0.0 {
                self.unattributed = Some(Part::new(remainder, sampled_at, true));
            } else if !self.unattributed.as_ref().is_some_and(|u| u.independent)
                || self.unattributed.as_ref().is_some_and(|u| sampled_at >= u.sampled_at + self.lifetime)
            {
                // Only a consistent remainder is disjoint from the retained
                // model samples. A fallback after re-attribution may include
                // those same models.
                self.unattributed = None;
            }
        } else {
            self.model_samples.clear();
            self.unattributed = Some(Part::new(step, sampled_at, false));
        }
        self.revision += 1;
        self.sample = self.sample_at(sampled_at);
        self.sample.clone()
    }

    /// `getSample()` (the stored sample) or `getSample(timestamp)`.
    pub fn sample(&self) -> Option<&TrackerSample> {
        self.sample.as_ref()
    }

    pub fn sample_at_time(&self, timestamp: i64) -> Option<TrackerSample> {
        self.sample_at(timestamp)
    }

    /// `value(mode)`
    #[cfg(test)]
    pub fn value(&self, burn: bool) -> Option<f64> {
        self.sample.as_ref().map(|s| if burn { s.burn } else { s.speed })
    }
}

/// A device's active models in a fleet sample.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceModels {
    pub id: String,
    pub name: String,
    pub models: Vec<ModelRate>,
}

/// `createLiveTokenRateGroupTracker().getSample()`
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub speed: f64,
    pub burn: f64,
    pub sampled_at: i64,
    pub devices: Vec<DeviceModels>,
    pub device_count: usize,
    pub revision: u64,
    pub expires_at: i64,
    pub idle: bool,
}

impl Sample {
    pub fn value(&self, burn: bool) -> f64 {
        if burn { self.burn } else { self.speed }
    }
}

/// One selected period (`{ id, name, period }`).
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub period: RatePeriod,
}

#[derive(Debug, Clone)]
struct Held {
    id: String,
    name: String,
    tracker: LiveTokenRateTracker,
}

/// `createLiveTokenRateGroupTracker({ activeMs, clearMs })`. Hub devices
/// publish independently, so one matched-counter tracker per device; only
/// samples that are still live add up.
#[derive(Debug, Clone)]
pub struct GroupTracker {
    lifetime: i64,
    clear_after: i64,
    trackers: Vec<Held>,
    revision: u64,
    last_display: Option<Sample>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Observed {
    pub changed: bool,
    pub sample: Option<Sample>,
}

impl Default for GroupTracker {
    fn default() -> Self {
        Self::new(ACTIVE_MS, CLEAR_MS)
    }
}

impl GroupTracker {
    pub fn new(active_ms: i64, clear_ms: i64) -> Self {
        assert!(active_ms > 0, "activeMs must be a positive number");
        assert!(clear_ms > active_ms, "clearMs must be greater than activeMs");
        Self { lifetime: active_ms, clear_after: clear_ms, trackers: Vec::new(), revision: 0, last_display: None }
    }

    fn normalized(entries: &[Entry]) -> Vec<Entry> {
        let mut out: Vec<Entry> = Vec::new();
        for entry in entries {
            let id = entry.id.trim();
            if id.is_empty() || out.iter().any(|e| e.id == id) {
                continue;
            }
            let name = if entry.name.is_empty() { id.to_string() } else { entry.name.clone() };
            out.push(Entry { id: id.to_string(), name, period: entry.period.clone() });
        }
        out
    }

    pub fn reset(&mut self, entries: &[Entry]) {
        self.trackers.clear();
        self.last_display = None;
        for entry in Self::normalized(entries) {
            let mut tracker = LiveTokenRateTracker::new(self.lifetime);
            tracker.reset(Some(&entry.period));
            self.trackers.push(Held { id: entry.id, name: entry.name, tracker });
        }
    }

    pub fn observe(&mut self, entries: &[Entry], now: i64) -> Observed {
        let next = Self::normalized(entries);
        let mut changed = false;
        let mut fresh = false;
        let mut invalidated = false;
        self.trackers.retain(|held| {
            if next.iter().any(|e| e.id == held.id) {
                return true;
            }
            if held.tracker.sample().is_some() {
                changed = true;
            }
            false
        });
        for entry in next {
            let Some(held) = self.trackers.iter_mut().find(|h| h.id == entry.id) else {
                let mut tracker = LiveTokenRateTracker::new(self.lifetime);
                tracker.reset(Some(&entry.period));
                self.trackers.push(Held { id: entry.id, name: entry.name, tracker });
                continue;
            };
            held.name = entry.name;
            let previous = held.tracker.sample().map(|s| s.revision);
            let sample = held.tracker.observe(&entry.period, now).map(|s| s.revision);
            if sample == previous {
                continue;
            }
            changed = true;
            if sample.is_some() {
                fresh = true;
            } else if previous.is_some() {
                invalidated = true;
            }
        }
        if invalidated {
            self.last_display = None;
        }
        if fresh {
            self.revision += 1;
        }
        Observed { changed, sample: self.sample(now) }
    }

    /// `getSample()`: the live sum, else the retained reading dimmed until
    /// it is old enough to be genuinely unavailable.
    pub fn sample(&mut self, now: i64) -> Option<Sample> {
        let samples: Vec<(String, String, TrackerSample)> = self
            .trackers
            .iter()
            .filter_map(|h| Some((h.id.clone(), h.name.clone(), h.tracker.sample_at_time(now)?)))
            .collect();
        if !samples.is_empty() {
            let display = Sample {
                speed: capped_token_rate(samples.iter().map(|(_, _, s)| s.speed).sum()),
                burn: capped_token_rate(samples.iter().map(|(_, _, s)| s.burn).sum()),
                sampled_at: samples.iter().map(|(_, _, s)| s.sampled_at).max().unwrap_or(0),
                devices: samples
                    .iter()
                    .filter(|(_, _, s)| !s.models.is_empty())
                    .map(|(id, name, s)| DeviceModels { id: id.clone(), name: name.clone(), models: s.models.clone() })
                    .collect(),
                device_count: samples.len(),
                revision: self.revision,
                expires_at: 0,
                idle: false,
            };
            self.last_display = Some(display.clone());
            return Some(Sample {
                expires_at: samples.iter().map(|(_, _, s)| s.expires_at).min().unwrap_or(0),
                ..display
            });
        }
        let last = self.last_display.as_ref()?;
        let expires_at = last.sampled_at + self.clear_after;
        if now >= expires_at {
            return None;
        }
        Some(Sample { expires_at, idle: true, ..last.clone() })
    }

    /// `nextExpiryAt()`
    pub fn next_expiry_at(&mut self, now: i64) -> Option<i64> {
        self.sample(now).map(|s| s.expires_at).filter(|e| *e != 0)
    }
}

/// `{ at, speed, burn }`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HistoryPoint {
    pub at: i64,
    pub speed: f64,
    pub burn: f64,
}

impl HistoryPoint {
    pub fn value(&self, burn: bool) -> f64 {
        if burn { self.burn } else { self.speed }
    }
}

/// `createLiveTokenRateHistory()`: ephemeral display history fed only by
/// real matched-counter observations.
#[derive(Debug, Clone, Default)]
pub struct History {
    samples: Vec<HistoryPoint>,
    revision: Option<u64>,
}

impl History {
    pub fn samples(&mut self, now: i64) -> Vec<HistoryPoint> {
        let cutoff = now - LIVE_RATE_HISTORY_MS;
        self.samples.retain(|s| s.at >= cutoff);
        self.samples.clone()
    }

    pub fn observe(&mut self, sample: Option<&Sample>, now: i64) {
        self.samples(now);
        let Some(sample) = sample else { return };
        if sample.idle || Some(sample.revision) == self.revision {
            return;
        }
        self.revision = Some(sample.revision);
        let point = HistoryPoint { at: sample.sampled_at, speed: sample.speed, burn: sample.burn };
        match self.samples.last_mut() {
            Some(last) if last.at == point.at => *last = point,
            _ => self.samples.push(point),
        }
    }

    pub fn reset(&mut self) {
        self.samples.clear();
        self.revision = None;
    }

    pub fn next_expiry_at(&mut self, now: i64) -> Option<i64> {
        self.samples(now).first().map(|s| s.at + LIVE_RATE_HISTORY_MS + 1)
    }
}

/// A plotted point (`viewBox="-3 0 150 64"`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChartPoint {
    pub at: i64,
    pub x: f64,
    pub y: f64,
}

/// `liveTokenRateChart(samples, now, mode)`: the latest 60 readings of the
/// last five minutes, evenly spaced; a lone observation sits at the end.
pub fn live_token_rate_chart(samples: &[HistoryPoint], now: i64, burn: bool) -> (Vec<ChartPoint>, f64) {
    let visible: Vec<&HistoryPoint> =
        samples.iter().filter(|s| s.at >= now - LIVE_RATE_HISTORY_MS && s.at <= now).collect();
    let visible = &visible[visible.len().saturating_sub(LIVE_RATE_MAX_POINTS)..];
    let peak = visible.iter().map(|s| s.value(burn)).fold(1.0, f64::max);
    let n = visible.len();
    let points = visible
        .iter()
        .enumerate()
        .map(|(i, s)| ChartPoint {
            at: s.at,
            x: if n > 1 { i as f64 / (n - 1) as f64 * 144.0 } else { 144.0 },
            y: 58.0 - s.value(burn) / peak * 48.0,
        })
        .collect();
    (points, peak)
}

/// `isSharedSyncMode(hubMode)`
pub fn is_shared_sync_mode(hub_mode: &str) -> bool {
    matches!(hub_mode, "client" | "host" | "icloud")
}

/// `deviceBreakdown.deviceLabel(device)`
pub fn device_label(device: &Value) -> String {
    for field in ["displayName", "deviceId", "hostname"] {
        let label = match device.get(field) {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        if !label.is_empty() {
            return label;
        }
    }
    "device".into()
}

/// `{ source, entries }`
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Selection {
    pub source: String,
    pub entries: Vec<Entry>,
}

fn id_string(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// `selectLiveTokenRatePeriods(stats, deviceId, hubMode, scope)`
pub fn select_periods(stats: &Value, device_id: &str, hub_mode: &str, all_scope: bool) -> Selection {
    let device_id = device_id.trim();
    let sync = is_shared_sync_mode(hub_mode);
    let devices: &[Value] = stats.get("devices").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    if sync && all_scope {
        return Selection {
            source: "devices:all".into(),
            entries: devices
                .iter()
                .filter(|d| d.get("stale") != Some(&Value::Bool(true)))
                .filter(|d| d.pointer("/periods/today").is_some_and(|p| p.is_object()))
                .map(|d| {
                    let id = match id_string(d.get("deviceId")) {
                        s if s.is_empty() => "unknown".to_string(),
                        s => s,
                    };
                    Entry {
                        id: format!("device:{id}"),
                        name: device_label(d),
                        period: RatePeriod::from_value(&d["periods"]["today"]),
                    }
                })
                .collect(),
        };
    }
    let local =
        (!device_id.is_empty()).then(|| devices.iter().find(|d| id_string(d.get("deviceId")) == device_id)).flatten();
    // Local mode owns the aggregate snapshot, so it remains a valid
    // same-device source while `devices` is empty. Sync mode stays strict.
    let local_period = local
        .and_then(|d| d.pointer("/periods/today"))
        .filter(|p| js_truthy(p))
        .or_else(|| (!sync).then(|| stats.pointer("/periods/today")).flatten().filter(|p| js_truthy(p)));
    if let Some(period) = local_period.filter(|p| p.is_object()) {
        let name =
            local.map(device_label).unwrap_or_else(|| device_label(&serde_json::json!({ "deviceId": device_id })));
        return Selection {
            source: format!("device:{device_id}"),
            entries: vec![Entry { id: format!("device:{device_id}"), name, period: RatePeriod::from_value(period) }],
        };
    }
    Selection {
        source: format!("device:{}", if device_id.is_empty() { "unavailable" } else { device_id }),
        entries: Vec::new(),
    }
}

/// A tooltip / card row: a device heading or `[model, reading]`.
#[derive(Debug, Clone, PartialEq)]
pub enum TooltipEntry {
    Device { full: String, separated: bool },
    Model(String, String),
}

/// `liveTokenRateTooltipEntries(sample, mode, formatRate)`
pub fn tooltip_entries(sample: Option<&Sample>, burn: bool, format: impl Fn(f64) -> String) -> Vec<TooltipEntry> {
    let unit = if burn { "TPM" } else { "tok/s" };
    let Some(sample) = sample else { return Vec::new() };
    let count = if sample.device_count > 0 { sample.device_count } else { sample.devices.len() };
    let grouped = count > 1;
    let mut entries = Vec::new();
    for device in &sample.devices {
        if device.models.is_empty() {
            continue;
        }
        if grouped {
            entries.push(TooltipEntry::Device { full: device.name.clone(), separated: !entries.is_empty() });
        }
        let mut models = device.models.clone();
        models.sort_by(|a, b| {
            let (x, y) = if burn { (b.burn, a.burn) } else { (b.speed, a.speed) };
            x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.model.cmp(&b.model))
        });
        entries.extend(models.into_iter().map(|m| {
            let reading = format!("{} {unit}", format(m.value(burn)));
            TooltipEntry::Model(m.model, reading)
        }));
    }
    entries
}

impl ModelRate {
    pub fn value(&self, burn: bool) -> f64 {
        if burn { self.burn } else { self.speed }
    }
}

/// `createTokenRateBoostController` state (`snapshot()`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BoostPhase {
    Boosting,
    Settling,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct BoostState {
    phase: BoostPhase,
    base_rate: f64,
    burn: bool,
    started_at: f64,
    settle_from: f64,
    settle_to: f64,
    settled_at: f64,
    settle_duration: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoostSnapshot {
    pub phase: BoostPhase,
    pub burn: bool,
    pub display_rate: f64,
    pub elapsed_ms: f64,
}

/// `createTokenRateBoostController`: a sustained hold on the title mark
/// accelerates the shown rate; release settles back to the real one. The
/// owner drives frames while [`BoostController::animating`] is true.
#[derive(Debug, Clone, Default)]
pub struct BoostController {
    state: Option<BoostState>,
    suppress_next_click: bool,
}

impl BoostController {
    pub fn snapshot(&self, now: f64) -> Option<BoostSnapshot> {
        let s = self.state?;
        let elapsed = (now - s.started_at).max(0.0);
        let display_rate = match s.phase {
            BoostPhase::Settling => {
                token_rate_settle_value(s.settle_from, s.settle_to, now - s.settled_at, s.settle_duration)
            }
            BoostPhase::Boosting => token_rate_boost_value(s.base_rate, elapsed, TOKEN_RATE_MAX_DISPLAY_RATE),
        };
        Some(BoostSnapshot { phase: s.phase, burn: s.burn, display_rate, elapsed_ms: elapsed })
    }

    /// One frame (`step()`): false once settling finished (state cleared).
    pub fn step(&mut self, now: f64) -> bool {
        let Some(s) = self.state else { return false };
        if s.phase == BoostPhase::Settling && now - s.settled_at >= s.settle_duration {
            self.state = None;
            return false;
        }
        true
    }

    /// `refresh()`: retarget settling to the latest real rate.
    pub fn refresh(&mut self, rate: f64, burn: bool, now: f64) -> bool {
        let Some(s) = self.state.filter(|s| s.phase == BoostPhase::Settling) else { return false };
        let elapsed = (now - s.settled_at).max(0.0);
        if elapsed >= s.settle_duration {
            return false;
        }
        let rate = capped_token_rate(rate);
        if burn != s.burn {
            self.state = None;
            self.suppress_next_click = false;
            return true;
        }
        if rate == s.settle_to {
            return false;
        }
        self.state = Some(BoostState {
            settle_from: token_rate_settle_value(s.settle_from, s.settle_to, elapsed, s.settle_duration),
            settle_to: rate,
            settled_at: now,
            settle_duration: s.settle_duration - elapsed,
            ..s
        });
        true
    }

    /// `start(event)` for a primary press.
    pub fn start(&mut self, rate: f64, burn: bool, can_start: bool, reduced_motion: bool, now: f64) -> bool {
        self.suppress_next_click = false;
        if !can_start || reduced_motion {
            return false;
        }
        if self.state.is_some_and(|s| s.phase != BoostPhase::Settling) {
            return false;
        }
        let rate = capped_token_rate(rate);
        if rate <= 0.0 {
            return false;
        }
        self.state = Some(BoostState {
            phase: BoostPhase::Boosting,
            base_rate: rate,
            burn,
            started_at: now,
            settle_from: 0.0,
            settle_to: 0.0,
            settled_at: 0.0,
            settle_duration: TOKEN_RATE_SETTLE_MS,
        });
        true
    }

    /// `release(event)`
    pub fn release(&mut self, rate: f64, now: f64) -> bool {
        let Some(s) = self.state.filter(|s| s.phase == BoostPhase::Boosting) else { return false };
        let elapsed = (now - s.started_at).max(0.0);
        if elapsed < TOKEN_RATE_HOLD_THRESHOLD_MS {
            self.state = None;
            return false;
        }
        self.state = Some(BoostState {
            phase: BoostPhase::Settling,
            settle_from: token_rate_boost_value(s.base_rate, elapsed, TOKEN_RATE_MAX_DISPLAY_RATE),
            settle_to: capped_token_rate(rate),
            settled_at: now,
            settle_duration: TOKEN_RATE_SETTLE_MS,
            ..s
        });
        self.suppress_next_click = true;
        true
    }

    /// `cancel(event, { preserveSettling, suppressClick })`
    pub fn cancel(&mut self, preserve_settling: bool, suppress_click: bool) -> bool {
        if preserve_settling && self.state.is_some_and(|s| s.phase == BoostPhase::Settling) {
            return false;
        }
        if self.state.is_none() {
            if !suppress_click {
                self.suppress_next_click = false;
            }
            return false;
        }
        self.state = None;
        self.suppress_next_click = suppress_click;
        true
    }

    /// `consumeClick()`
    pub fn consume_click(&mut self) -> bool {
        std::mem::take(&mut self.suppress_next_click)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(v: Value) -> RatePeriod {
        RatePeriod::from_value(&v)
    }

    fn model_period(models: Value) -> RatePeriod {
        let mut c = [0.0; 3];
        for e in models.as_object().unwrap().values() {
            for (i, f) in ["timedTokens", "timedOutputTokens", "timedDurationMs"].iter().enumerate() {
                c[i] += e[f].as_f64().unwrap();
            }
        }
        p(json!({ "timedTokens": c[0], "timedOutputTokens": c[1], "timedDurationMs": c[2], "modelThroughput": models }))
    }

    fn entry(id: &str, name: &str, period: RatePeriod) -> Entry {
        Entry { id: id.into(), name: name.into(), period }
    }

    #[::core::prelude::v1::test]
    fn rate_is_timed_output_per_second() {
        let c = Counters::new(600.0, 48.0, 1200.0);
        assert_eq!(token_rate_per_second(&c), 40.0);
        assert_eq!(token_burn_per_minute(&c), 30000.0);
        assert_eq!(token_rate_per_second(&Counters::default()), 0.0);
    }

    #[::core::prelude::v1::test]
    fn live_rate_from_one_snapshot_delta() {
        let mut t = LiveTokenRateTracker::new(8000);
        assert!(
            t.observe(&p(json!({ "timedTokens": 1000, "timedOutputTokens": 100, "timedDurationMs": 2000 })), 1000)
                .is_none()
        );
        let s = t
            .observe(&p(json!({ "timedTokens": 1600, "timedOutputTokens": 148, "timedDurationMs": 3200 })), 2500)
            .unwrap();
        assert_eq!((s.speed, s.burn, s.sampled_at), (40.0, 30000.0, 2500));
        assert_eq!(s.delta, Counters::new(600.0, 48.0, 1200.0));
        assert_eq!(t.value(true), Some(30000.0));
        // Duplicate snapshot keeps the sample.
        let d = t
            .observe(&p(json!({ "timedTokens": 1600, "timedOutputTokens": 148, "timedDurationMs": 3200 })), 5000)
            .unwrap();
        assert_eq!((d.sampled_at, d.revision), (2500, 1));
    }

    #[::core::prelude::v1::test]
    fn regression_and_incomplete_snapshots_reset() {
        let mut t = LiveTokenRateTracker::new(8000);
        t.observe(&p(json!({ "timedTokens": 100, "timedOutputTokens": 20, "timedDurationMs": 1000 })), 100);
        assert!(
            t.observe(&p(json!({ "timedTokens": 200, "timedOutputTokens": 40, "timedDurationMs": 1500 })), 100)
                .is_some()
        );
        assert!(
            t.observe(&p(json!({ "timedTokens": 5, "timedOutputTokens": 1, "timedDurationMs": 20 })), 100).is_none()
        );
        assert!(t.sample().is_none());
        assert!(
            t.observe(&p(json!({ "timedTokens": 5, "timedOutputTokens": 1, "timedDurationMs": 20 })), 100).is_none()
        );
        let r =
            t.observe(&p(json!({ "timedTokens": 65, "timedOutputTokens": 13, "timedDurationMs": 620 })), 100).unwrap();
        assert_eq!((r.speed, r.burn), (20.0, 6000.0));
        // Legacy (throughput: false) never seeds a baseline.
        let mut t = LiveTokenRateTracker::new(8000);
        let legacy = json!({ "capabilities": { "throughput": false }, "timedTokens": 0, "timedOutputTokens": 0, "timedDurationMs": 0 });
        assert!(t.observe(&p(legacy), 100).is_none());
        assert!(
            t.observe(&p(json!({ "timedTokens": 5000, "timedOutputTokens": 500, "timedDurationMs": 5000 })), 100)
                .is_none()
        );
        assert!(t.observe(&p(json!({ "totalTokens": 1000 })), 100).is_none());
    }

    #[::core::prelude::v1::test]
    fn group_sums_devices_then_dims_for_three_minutes() {
        let mut g = GroupTracker::default();
        let b = p(json!({ "timedTokens": 200, "timedOutputTokens": 20, "timedDurationMs": 1000 }));
        g.reset(&[
            entry("device:a", "", p(json!({ "timedTokens": 100, "timedOutputTokens": 10, "timedDurationMs": 100 }))),
            entry("device:b", "", b.clone()),
        ]);
        assert!(g.sample(0).is_none());
        let a1 = p(json!({ "timedTokens": 160, "timedOutputTokens": 22, "timedDurationMs": 700 }));
        let first = g.observe(&[entry("device:a", "", a1.clone()), entry("device:b", "", b)], 100);
        assert!(first.changed);
        let s = first.sample.unwrap();
        assert_eq!(
            (s.speed, s.burn, s.sampled_at, s.expires_at, s.device_count, s.revision),
            (20.0, 6000.0, 100, 8100, 1, 1)
        );
        let b1 = p(json!({ "timedTokens": 320, "timedOutputTokens": 50, "timedDurationMs": 2000 }));
        let s = g.observe(&[entry("device:a", "", a1), entry("device:b", "", b1)], 200).sample.unwrap();
        assert_eq!((s.speed, s.burn, s.expires_at, s.device_count, s.revision), (50.0, 13200.0, 8100, 2, 2));
        let s = g.sample(8100).unwrap();
        assert_eq!((s.speed, s.expires_at, s.idle), (30.0, 8200, false));
        let s = g.sample(8200).unwrap();
        assert_eq!((s.speed, s.expires_at, s.idle), (30.0, 180200, true));
        assert_eq!(g.next_expiry_at(8200), Some(180200));
        assert!(g.sample(180200).is_none());
        assert_eq!(g.next_expiry_at(180200), None);
    }

    #[::core::prelude::v1::test]
    fn removed_device_keeps_the_aggregate_dimmed() {
        let mut g = GroupTracker::default();
        g.reset(&[entry(
            "device:a",
            "",
            p(json!({ "timedTokens": 10, "timedOutputTokens": 2, "timedDurationMs": 100 })),
        )]);
        g.observe(
            &[entry("device:a", "", p(json!({ "timedTokens": 70, "timedOutputTokens": 14, "timedDurationMs": 700 })))],
            100,
        );
        let o = g.observe(&[], 200);
        assert!(o.changed);
        let s = o.sample.unwrap();
        assert_eq!((s.speed, s.expires_at, s.idle, s.revision), (20.0, 180100, true, 1));
    }

    #[::core::prelude::v1::test]
    fn model_rates_follow_device_expiry() {
        let mut g = GroupTracker::default();
        let base = model_period(json!({}));
        let a = model_period(
            json!({ "alpha": { "timedTokens": 100, "timedOutputTokens": 40, "timedDurationMs": 1000 }, "beta": { "timedTokens": 200, "timedOutputTokens": 20, "timedDurationMs": 2000 } }),
        );
        let b =
            model_period(json!({ "alpha": { "timedTokens": 50, "timedOutputTokens": 30, "timedDurationMs": 1000 } }));
        g.reset(&[entry("a", "", base.clone()), entry("b", "", base.clone())]);
        g.observe(&[entry("a", "", a.clone()), entry("b", "", base)], 100);
        let s = g.sample(100).unwrap();
        let rates: Vec<(String, f64, f64)> =
            s.devices[0].models.iter().map(|m| (m.model.clone(), m.speed, m.burn)).collect();
        assert_eq!(rates, [("alpha".into(), 40.0, 6000.0), ("beta".into(), 10.0, 6000.0)]);
        assert_eq!(s.speed, 20.0);
        g.observe(&[entry("a", "", a.clone()), entry("b", "", b.clone())], 200);
        assert_eq!(g.sample(200).unwrap().devices.len(), 2);
        let before = g.sample(200);
        let dup = g.observe(&[entry("a", "", a), entry("b", "", b)], 200);
        assert!(!dup.changed);
        assert_eq!(dup.sample, before);
        assert_eq!(g.sample(8100).unwrap().devices[0].models[0].speed, 30.0);
        assert!(g.sample(8200).unwrap().idle);
        assert!(g.sample(180200).is_none());
    }

    #[::core::prelude::v1::test]
    fn staggered_models_and_tooltips() {
        let mut g = GroupTracker::default();
        let gpt = json!({ "timedTokens": 100, "timedOutputTokens": 40, "timedDurationMs": 1000 });
        let gem = json!({ "timedTokens": 200, "timedOutputTokens": 20, "timedDurationMs": 2000 });
        g.reset(&[entry("device:local", "Local", model_period(json!({})))]);
        g.observe(&[entry("device:local", "Local", model_period(json!({ "gpt-5": gpt })))], 100);
        assert_eq!(g.sample(100).unwrap().speed, 40.0);
        g.observe(&[entry("device:local", "Local", model_period(json!({ "gpt-5": gpt, "gemini-3-flash": gem })))], 200);
        let s = g.sample(200).unwrap();
        assert_eq!((s.speed, s.burn), (20.0, 6000.0));
        assert_eq!(g.next_expiry_at(200), Some(8100));
        let entries = tooltip_entries(Some(&s), false, |v| v.to_string());
        assert_eq!(
            entries,
            [
                TooltipEntry::Model("gpt-5".into(), "40 tok/s".into()),
                TooltipEntry::Model("gemini-3-flash".into(), "10 tok/s".into())
            ]
        );
        let s = g.sample(8100).unwrap();
        assert_eq!((s.speed, s.idle), (10.0, false));
        assert_eq!(g.next_expiry_at(8100), Some(8200));
        assert!(g.sample(8200).unwrap().idle);
    }

    #[::core::prelude::v1::test]
    fn grouped_tooltips_separate_devices() {
        let mut g = GroupTracker::default();
        let base = model_period(json!({}));
        let a =
            model_period(json!({ "alpha": { "timedTokens": 100, "timedOutputTokens": 40, "timedDurationMs": 1000 } }));
        let b =
            model_period(json!({ "alpha": { "timedTokens": 100, "timedOutputTokens": 30, "timedDurationMs": 1000 } }));
        g.reset(&[entry("a", "MacBook", base.clone()), entry("b", "Desktop", base.clone())]);
        g.observe(&[entry("a", "MacBook", a.clone()), entry("b", "Desktop", base)], 100);
        g.observe(&[entry("a", "MacBook", a), entry("b", "Desktop", b)], 200);
        let s = g.sample(200).unwrap();
        assert_eq!(
            tooltip_entries(Some(&s), false, |v| v.to_string()),
            [
                TooltipEntry::Device { full: "MacBook".into(), separated: false },
                TooltipEntry::Model("alpha".into(), "40 tok/s".into()),
                TooltipEntry::Device { full: "Desktop".into(), separated: true },
                TooltipEntry::Model("alpha".into(), "30 tok/s".into()),
            ]
        );
        assert_eq!(s.speed, 70.0);
    }

    #[::core::prelude::v1::test]
    fn unattributed_remainder_expires_on_its_own() {
        let mut g = GroupTracker::default();
        let e = |period: RatePeriod| [entry("local", "", period)];
        g.reset(&e(model_period(json!({}))));
        g.observe(
            &e(p(
                json!({ "timedTokens": 100, "timedOutputTokens": 80, "timedDurationMs": 1000, "modelThroughput": {} }),
            )),
            100,
        );
        assert_eq!(g.sample(100).unwrap().speed, 80.0);
        let known = p(json!({ "timedTokens": 300, "timedOutputTokens": 100, "timedDurationMs": 3000,
            "modelThroughput": { "beta": { "timedTokens": 200, "timedOutputTokens": 20, "timedDurationMs": 2000 } } }));
        g.observe(&e(known.clone()), 200);
        assert_eq!(g.sample(200).unwrap().speed, 100.0 / 3.0);
        assert_eq!(g.next_expiry_at(200), Some(8100));
        assert!(!g.observe(&e(known), 8000).changed);
        assert_eq!(g.next_expiry_at(8000), Some(8100));
        assert_eq!(g.sample(8100).unwrap().speed, 10.0);
        assert!(g.sample(8200).unwrap().idle);
    }

    #[::core::prelude::v1::test]
    fn legacy_model_attribution_establishes_a_baseline() {
        let mut t = LiveTokenRateTracker::new(8000);
        t.reset(Some(&p(json!({ "timedTokens": 0, "timedOutputTokens": 0, "timedDurationMs": 0 }))));
        let first =
            model_period(json!({ "alpha": { "timedTokens": 100, "timedOutputTokens": 40, "timedDurationMs": 1000 } }));
        assert!(t.observe(&first, 100).unwrap().models.is_empty());
        let second =
            model_period(json!({ "alpha": { "timedTokens": 200, "timedOutputTokens": 60, "timedDurationMs": 2000 } }));
        assert_eq!(t.observe(&second, 100).unwrap().models[0].speed, 20.0);
        assert!(t.observe(&first, 100).is_none());
    }

    #[::core::prelude::v1::test]
    fn history_records_fresh_samples_only() {
        let mut h = History::default();
        let s = Sample {
            speed: 32.0,
            burn: 600_000.0,
            sampled_at: 1000,
            devices: vec![],
            device_count: 1,
            revision: 1,
            expires_at: 0,
            idle: false,
        };
        h.observe(Some(&s), 1000);
        h.observe(Some(&s), 2000);
        h.observe(Some(&Sample { idle: true, ..s.clone() }), 2000);
        h.observe(None, 2000);
        assert_eq!(h.samples(2000).len(), 1);
        assert_eq!(h.samples(181_000).len(), 1);
        assert!(h.samples(301_001).is_empty());
        h.observe(Some(&s), 1000);
        h.reset();
        h.observe(Some(&Sample { speed: 40.0, ..s }), 1000);
        assert_eq!(h.samples(1000)[0].speed, 40.0);
    }

    #[::core::prelude::v1::test]
    fn chart_spaces_points_and_caps_at_sixty() {
        let pts = [
            HistoryPoint { at: 1000, speed: 20.0, burn: 600.0 },
            HistoryPoint { at: 6000, speed: 40.0, burn: 1200.0 },
            HistoryPoint { at: 30000, speed: 10.0, burn: 300.0 },
        ];
        let (points, peak) = live_token_rate_chart(&pts, 301_000, false);
        assert_eq!(points.iter().map(|p| p.x).collect::<Vec<_>>(), [0.0, 72.0, 144.0]);
        assert_eq!(peak, 40.0);
        assert_eq!(live_token_rate_chart(&pts, 301_000, true).1, 1200.0);
        assert!(live_token_rate_chart(&pts, 331_001, false).0.is_empty());
        assert_eq!(live_token_rate_chart(&pts[2..], 301_000, false).0[0].x, 144.0);
        let many: Vec<HistoryPoint> = (0..70)
            .map(|i| HistoryPoint { at: i * 1000, speed: if i < 10 { 9999.0 } else { i as f64 }, burn: 0.0 })
            .collect();
        let (points, peak) = live_token_rate_chart(&many, 100_000, false);
        assert_eq!((points.len(), peak), (60, 69.0));
    }

    #[::core::prelude::v1::test]
    fn selects_hub_devices_or_this_device() {
        let stats = json!({
            "periods": { "today": { "timedTokens": 9000, "timedOutputTokens": 900, "timedDurationMs": 9000 } },
            "devices": [
                { "deviceId": "a", "displayName": "Mac", "periods": { "today": { "timedTokens": 1 } } },
                { "deviceId": "b", "hostname": "box", "periods": { "today": { "timedTokens": 2 } } },
                { "deviceId": "c", "stale": true, "periods": { "today": {} } }
            ]
        });
        let all = select_periods(&stats, "a", "client", true);
        assert_eq!(all.source, "devices:all");
        assert_eq!(
            all.entries.iter().map(|e| (e.id.as_str(), e.name.as_str())).collect::<Vec<_>>(),
            [("device:a", "Mac"), ("device:b", "b")]
        );
        let me = select_periods(&stats, "a", "icloud", false);
        assert_eq!((me.source.as_str(), me.entries.len()), ("device:a", 1));
        let local = select_periods(&json!({ "periods": stats["periods"].clone() }), "x", "local", true);
        assert_eq!((local.source.as_str(), local.entries[0].name.as_str()), ("device:x", "x"));
        assert!(
            select_periods(&json!({ "periods": stats["periods"].clone() }), "x", "client", false).entries.is_empty()
        );
        assert_eq!(select_periods(&json!({}), "", "local", false).source, "device:unavailable");
    }

    #[::core::prelude::v1::test]
    fn boost_accelerates_and_settles() {
        let mut b = BoostController::default();
        assert!(!b.start(0.0, false, true, false, 0.0));
        assert!(!b.start(100.0, false, true, true, 0.0));
        assert!(b.start(100.0, false, true, false, 0.0));
        assert_eq!(b.snapshot(520.0).unwrap().display_rate, 200.0);
        // Short click: cleared, the toggle still runs.
        let mut short = BoostController::default();
        short.start(100.0, false, true, false, 0.0);
        assert!(!short.release(100.0, 100.0));
        assert!(!short.consume_click());
        assert!(b.release(100.0, 1040.0));
        assert_eq!(b.snapshot(1040.0).unwrap().phase, BoostPhase::Settling);
        assert_eq!(b.snapshot(1040.0 + TOKEN_RATE_SETTLE_MS).unwrap().display_rate, 100.0);
        assert!(!b.step(1040.0 + TOKEN_RATE_SETTLE_MS));
        assert!(b.consume_click());
        assert!(!b.consume_click());
    }
}
