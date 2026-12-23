//! Pure Dashboard projections: upstream `shared/dashboardUsage.js`
//! (`computeTokenAnatomy`, `summarizeHeroActivity`), the row/ledger/trend
//! builders of `renderer/dashboard/dashboardModel.js` and the chart models of
//! `renderer/usageCharts.js` the Dashboard draws (`dailyBarsChart`,
//! `candleChart`, `dailyWindow`, `contribHeatmap`, `statsCards`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use tm_core::catalog;
use tm_core::history::{Bucket, Day, day_key_add_days};
use tm_core::usage::{Period, Totals};

/// `canonicalClientKey` / `usageCharts.CLIENT_ALIASES`.
pub fn canonical_client(id: &str) -> &str {
    if id == "antigravity-cli" { "antigravity" } else { id }
}

/// `clientDisplayLabel`
pub fn client_label(id: &str) -> String {
    if id.is_empty() {
        return String::new();
    }
    catalog::client_label(id)
}

// ------------------------------------------------------------ token anatomy

/// One `computeTokenAnatomy` segment.
#[derive(Debug, Clone, PartialEq)]
pub struct AnatomySegment {
    /// `cacheMiss` | `cacheRead` | `cacheWrite` | `output` | `unclassified`.
    pub key: &'static str,
    pub label_key: &'static str,
    pub tokens: u64,
    pub share: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Anatomy {
    pub total_tokens: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cache_miss: u64,
    pub output: u64,
    pub unclassified: u64,
    pub cache_hit_rate: Option<f64>,
    pub segments: Vec<AnatomySegment>,
}

/// The accounting fields `computeTokenAnatomy` reads.
#[derive(Debug, Clone, Copy, Default)]
pub struct AnatomyInput {
    pub total: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub unclassified: u64,
    /// `inputTokens` when the source reports it.
    pub input: Option<u64>,
}

impl AnatomyInput {
    pub fn from_totals(t: &Totals) -> Self {
        Self {
            total: t.tokens,
            cache_read: t.cache_read,
            cache_write: t.cache_write,
            output: t.output,
            ..Self::default()
        }
    }

    pub fn from_day(d: &Day) -> Self {
        Self {
            total: d.tokens,
            cache_read: d.cache_read,
            cache_write: d.cache_write,
            output: d.output,
            unclassified: d.unclassified,
            input: None,
        }
    }
}

/// `computeTokenAnatomy(periodData)`: Input excludes both cache categories;
/// unknown tokens stay separate.
pub fn compute_token_anatomy(input: Option<AnatomyInput>) -> Anatomy {
    let i = input.unwrap_or_default();
    let accounted = i.cache_read + i.cache_write + i.output + i.unclassified;
    let cache_miss = match i.input {
        Some(explicit) => explicit.saturating_sub(i.cache_read + i.cache_write),
        None => i.total.saturating_sub(accounted),
    };
    let denominator = if i.total > 0 {
        i.total as f64
    } else {
        (i.cache_read + i.cache_write + cache_miss + i.output + i.unclassified).max(1) as f64
    };
    let prompt = i.cache_read + i.cache_write + cache_miss;
    let cache_hit_rate = (prompt > 0).then(|| (i.cache_read as f64 / prompt as f64).clamp(0., 1.));
    let raw = [
        ("cacheMiss", "dashboard.anatomy.input", cache_miss),
        ("cacheRead", "dashboard.anatomy.cacheRead", i.cache_read),
        ("cacheWrite", "dashboard.anatomy.cacheWrite", i.cache_write),
        ("output", "dashboard.tooltip.output", i.output),
        ("unclassified", "dashboard.tooltip.unclassified", i.unclassified),
    ];
    Anatomy {
        total_tokens: i.total,
        cache_read: i.cache_read,
        cache_write: i.cache_write,
        cache_miss,
        output: i.output,
        unclassified: i.unclassified,
        cache_hit_rate,
        segments: raw
            .into_iter()
            .filter(|s| s.2 > 0)
            .map(|(key, label_key, tokens)| AnatomySegment {
                key,
                label_key,
                tokens,
                share: tokens as f64 / denominator,
            })
            .collect(),
    }
}

// ------------------------------------------------------------ hero activity

/// One `summarizeHeroActivity` source: a device's History and selection.
pub struct ActivitySource<'a> {
    pub daily: &'a [Day],
    /// `history.summary` (All Time).
    pub summary: Option<(u64, u64)>,
    /// Inclusive `(start, end)` day keys; `None` = no verified selection.
    pub range: Option<(String, String)>,
    pub empty: bool,
    /// The day the live usage belongs to, when Today has usage.
    pub live_usage_day: Option<String>,
}

/// `summarizeHeroActivity(sources, periodKey)` → `(activeTimeMs, messages)`.
/// History owns these metrics; each is `None` unless every row reports it.
pub fn summarize_hero_activity(sources: &[ActivitySource], period_key: &str) -> (Option<u64>, Option<u64>) {
    // Each row: Some((active, messages)) or None (an unknown device).
    let mut rows: Vec<Option<(u64, u64)>> = Vec::new();
    for source in sources {
        if period_key == "allTime" {
            match source.summary {
                Some(s) => rows.push(Some(s)),
                None if !source.empty => rows.push(None),
                None => {}
            }
            continue;
        }
        let selected: Vec<&Day> = match &source.range {
            Some((start, end)) => source
                .daily
                .iter()
                .filter(|d| d.date.as_str() >= start.as_str() && d.date.as_str() <= end.as_str())
                .collect(),
            None => Vec::new(),
        };
        if let (Some((start, end)), Some(live)) = (&source.range, &source.live_usage_day)
            && live >= start
            && live <= end
            && !selected.iter().any(|d| &d.date == live)
        {
            return (None, None);
        }
        if !selected.is_empty() {
            rows.extend(selected.iter().map(|d| Some((d.active_time_ms, d.messages))));
        } else if !source.empty {
            rows.push(None);
        }
    }
    if rows.is_empty() || rows.iter().any(Option::is_none) {
        return (None, None);
    }
    let active = rows.iter().flatten().map(|r| r.0).sum();
    let messages = rows.iter().flatten().map(|r| r.1).sum();
    (Some(active), Some(messages))
}

// ------------------------------------------------------------ rows

/// A `buildToolRows` / `buildModelRows` row.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageRow {
    pub id: String,
    pub label: String,
    pub tokens: u64,
    pub cost: f64,
    pub unpriced: u64,
    /// The model's vendor (model rows).
    pub vendor: Option<&'static str>,
    pub share: f64,
    pub rel_width: f64,
    /// Tool rows: models used, largest first.
    pub models: Vec<(String, u64)>,
    /// `sessionCount` from a complete session summary.
    pub session_count: Option<usize>,
}

fn finish_rows(mut rows: Vec<UsageRow>, total_tokens: u64) -> Vec<UsageRow> {
    rows.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.label.cmp(&b.label)));
    let max = rows.first().map(|r| r.tokens).filter(|t| *t > 0).unwrap_or(1) as f64;
    let sum = if total_tokens > 0 { total_tokens } else { rows.iter().map(|r| r.tokens).sum::<u64>().max(1) } as f64;
    for row in &mut rows {
        row.share = row.tokens as f64 / sum;
        row.rel_width = row.tokens as f64 / max;
    }
    rows
}

/// `buildToolRows(periodData, [], totalTokens)`
pub fn build_tool_rows(period: &Period, total_tokens: u64) -> Vec<UsageRow> {
    let mut map: BTreeMap<String, Totals> = BTreeMap::new();
    for (id, t) in &period.clients {
        let e = map.entry(canonical_client(id).to_string()).or_default();
        e.tokens += t.tokens;
        e.cost_usd += t.cost_usd;
        e.unpriced += t.unpriced;
    }
    let mut models_by_client: HashMap<String, BTreeMap<String, u64>> = HashMap::new();
    for (client, models) in &period.client_models {
        let totals = models_by_client.entry(canonical_client(client).to_string()).or_default();
        for (model, t) in models {
            *totals.entry(model.clone()).or_default() += t.tokens;
        }
    }
    let rows = map
        .into_iter()
        .filter(|(_, t)| t.tokens > 0 || t.cost_usd > 0.)
        .map(|(id, t)| {
            let mut models: Vec<(String, u64)> = models_by_client
                .get(&id)
                .map(|m| m.iter().filter(|(_, t)| **t > 0).map(|(k, v)| (k.clone(), *v)).collect())
                .unwrap_or_default();
            models.sort_by_key(|r| std::cmp::Reverse(r.1));
            UsageRow {
                label: client_label(&id),
                id,
                tokens: t.tokens,
                cost: t.cost_usd,
                unpriced: t.unpriced,
                vendor: None,
                share: 0.,
                rel_width: 0.,
                models,
                session_count: None,
            }
        })
        .collect();
    finish_rows(rows, total_tokens)
}

/// `buildModelRows(periodData, [], totalTokens)`
pub fn build_model_rows(period: &Period, total_tokens: u64) -> Vec<UsageRow> {
    let rows = period
        .models
        .iter()
        .filter(|(id, t)| !id.is_empty() && (t.tokens > 0 || t.cost_usd > 0.))
        .map(|(id, t)| UsageRow {
            id: id.clone(),
            label: id.clone(),
            tokens: t.tokens,
            cost: t.cost_usd.max(0.),
            unpriced: t.unpriced,
            vendor: tm_core::model_vendor::model_vendor_for(id),
            share: 0.,
            rel_width: 0.,
            models: Vec::new(),
            session_count: None,
        })
        .collect();
    finish_rows(rows, total_tokens)
}

// ------------------------------------------------------------ trends

/// `'client' | 'model'`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Axis {
    #[default]
    Client,
    Model,
}

/// `trendSeriesMap(row, axis)`: the client map folded through the alias.
pub fn trend_series_map(day: &Day, axis: Axis) -> BTreeMap<String, Bucket> {
    match axis {
        Axis::Model => day.per_model.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Axis::Client => {
            let mut out: BTreeMap<String, Bucket> = BTreeMap::new();
            for (k, v) in &day.per_client {
                let e = out.entry(canonical_client(k).to_string()).or_default();
                e.tokens += v.tokens;
                e.cost += v.cost;
                e.messages += v.messages;
                e.unpriced += v.unpriced;
                e.cache_read += v.cache_read;
                e.cache_write += v.cache_write;
                e.output += v.output;
                e.unclassified += v.unclassified;
            }
            out
        }
    }
}

/// A chart day: `dailyWindow` output (calendar-padded, `hasRecord`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChartDay {
    pub date: String,
    pub tokens: u64,
    pub cost: f64,
    pub unpriced: u64,
    pub has_record: bool,
    pub series: BTreeMap<String, Bucket>,
}

/// `filterTrendDaily(daily, axis, selected)` + the axis map, as chart rows.
pub fn filter_trend_daily(daily: &[Day], axis: Axis, selected: &BTreeSet<String>) -> Vec<ChartDay> {
    daily
        .iter()
        .map(|d| {
            let map = trend_series_map(d, axis);
            if selected.is_empty() {
                return ChartDay {
                    date: d.date.clone(),
                    tokens: d.tokens,
                    cost: d.cost,
                    unpriced: d.unpriced,
                    has_record: true,
                    series: map,
                };
            }
            let series: BTreeMap<String, Bucket> = map.into_iter().filter(|(k, _)| selected.contains(k)).collect();
            ChartDay {
                date: d.date.clone(),
                tokens: series.values().map(|b| b.tokens).sum(),
                cost: series.values().map(|b| b.cost).sum(),
                unpriced: series.values().map(|b| b.unpriced).sum(),
                has_record: true,
                series,
            }
        })
        .collect()
}

fn is_day_key(key: &str) -> bool {
    chrono::NaiveDate::parse_from_str(key, "%Y-%m-%d").is_ok() && key.len() == 10
}

/// `dailyWindow(daily, { days, todayKey })`: fill the calendar range through
/// today, marking gaps (`hasRecord: false`).
pub fn daily_window(rows: &[ChartDay], days: usize, today_key: &str) -> Vec<ChartDay> {
    let mut sorted: Vec<&ChartDay> = rows.iter().filter(|r| is_day_key(&r.date)).collect();
    sorted.sort_by(|a, b| a.date.cmp(&b.date));
    let Some(last) = sorted.last() else { return Vec::new() };
    let today = if is_day_key(today_key) { today_key.to_string() } else { last.date.clone() };
    let end = if last.date > today { last.date.clone() } else { today };
    let start = if days > 0 { day_key_add_days(&end, -(days as i64 - 1)) } else { sorted[0].date.clone() };
    let by_date: HashMap<&str, &ChartDay> = sorted.iter().map(|r| (r.date.as_str(), *r)).collect();
    let mut out = Vec::new();
    let mut key = start;
    while key <= end {
        match by_date.get(key.as_str()) {
            Some(row) => out.push(ChartDay { has_record: true, ..(*row).clone() }),
            None => out.push(ChartDay { date: key.clone(), ..ChartDay::default() }),
        }
        key = day_key_add_days(&key, 1);
    }
    out
}

/// Chart metric (`tokens` | `cost`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Metric {
    #[default]
    Tokens,
    Cost,
}

impl Metric {
    pub fn of_bucket(self, b: &Bucket) -> f64 {
        match self {
            Metric::Tokens => b.tokens as f64,
            Metric::Cost => b.cost,
        }
    }

    pub fn of_day(self, d: &ChartDay) -> f64 {
        match self {
            Metric::Tokens => d.tokens as f64,
            Metric::Cost => d.cost,
        }
    }
}

/// Plot padding (`padTop`, `padRight`, `padBottom`, `padLeft`).
#[derive(Debug, Clone, Copy)]
pub struct Pad {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BarSegment {
    pub key: String,
    pub value: f64,
    pub y: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub label: String,
    pub x: f32,
    pub width: f32,
    pub total: f64,
    pub segments: Vec<BarSegment>,
    pub has_record: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BarsModel {
    pub width: f32,
    pub height: f32,
    /// Plot `(x, y, w, h)`.
    pub plot: (f32, f32, f32, f32),
    pub max_total: f64,
    pub keys: Vec<String>,
    pub bars: Vec<Bar>,
}

/// `dailyBarsChart(series, { width, height, gap, metric, ...pad })`
pub fn daily_bars_chart(days: &[ChartDay], width: f32, height: f32, gap: f32, metric: Metric, pad: Pad) -> BarsModel {
    let mut key_totals: HashMap<&str, f64> = HashMap::new();
    for d in days {
        for (k, v) in &d.series {
            *key_totals.entry(k.as_str()).or_default() += metric.of_bucket(v);
        }
    }
    let mut keys: Vec<String> = key_totals.keys().map(|k| k.to_string()).collect();
    keys.sort_by(|a, b| key_totals[b.as_str()].total_cmp(&key_totals[a.as_str()]).then_with(|| a.cmp(b)));
    let totals: Vec<f64> = days.iter().map(|d| d.series.values().map(|v| metric.of_bucket(v)).sum()).collect();
    let max_total = totals.iter().copied().fold(1f64, f64::max);
    let inner_w = width - pad.left - pad.right;
    let inner_h = height - pad.top - pad.bottom;
    let slot = if days.is_empty() { inner_w } else { inner_w / days.len() as f32 };
    let bar_width = slot * (1. - gap);
    let bars = days
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let x = pad.left + i as f32 * slot + (slot - bar_width) / 2.;
            let mut cum = 0f32;
            let mut segments = Vec::new();
            for k in &keys {
                let Some(v) = d.series.get(k) else { continue };
                let value = metric.of_bucket(v);
                let h = inner_h * (value / max_total) as f32;
                cum += h;
                segments.push(BarSegment { key: k.clone(), value, y: pad.top + inner_h - cum, height: h });
            }
            Bar { label: d.date.clone(), x, width: bar_width, total: totals[i], segments, has_record: d.has_record }
        })
        .collect();
    BarsModel { width, height, plot: (pad.left, pad.top, inner_w, inner_h), max_total, keys, bars }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candle {
    pub key: String,
    pub end_key: String,
    pub days: usize,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub up: bool,
    pub has_record: bool,
    pub x: f32,
    pub width: f32,
    pub wick_x: f32,
    pub y_high: f32,
    pub y_low: f32,
    pub body_y: f32,
    pub body_height: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CandleModel {
    pub width: f32,
    pub height: f32,
    pub bucket_days: usize,
    pub plot: (f32, f32, f32, f32),
    pub max_val: f64,
    pub candles: Vec<Candle>,
}

fn days_between(a: &str, b: &str) -> i64 {
    let p = |k: &str| chrono::NaiveDate::parse_from_str(k, "%Y-%m-%d").ok();
    match (p(a), p(b)) {
        (Some(a), Some(b)) => (b - a).num_days(),
        _ => 0,
    }
}

/// `candleChart(daily, { width, height, gap, metric, bucketDays, ...pad })`:
/// buckets anchored to the latest day; OHLC from recorded days only.
pub fn candle_chart(
    days: &[ChartDay],
    width: f32,
    height: f32,
    gap: f32,
    metric: Metric,
    bucket_days: usize,
    pad: Pad,
) -> CandleModel {
    let mut list: Vec<(&str, f64, bool)> =
        days.iter().map(|d| (d.date.get(..10).unwrap_or(&d.date), metric.of_day(d), d.has_record)).collect();
    list.sort_by(|a, b| a.0.cmp(b.0));
    let bucket_days = bucket_days.max(1);
    struct Base {
        key: String,
        end_key: String,
        days: usize,
        has_record: bool,
        open: f64,
        close: f64,
        high: f64,
        low: f64,
    }
    let mut base: Vec<Base> = Vec::new();
    if let Some(last) = list.last().map(|d| d.0.to_string()) {
        let mut groups: BTreeMap<i64, Vec<(&str, f64, bool)>> = BTreeMap::new();
        for d in &list {
            let idx = days_between(d.0, &last).div_euclid(bucket_days as i64);
            groups.entry(idx).or_default().push(*d);
        }
        for (_, ds) in groups.into_iter().rev() {
            let recorded: Vec<f64> = ds.iter().filter(|d| d.2).map(|d| d.1).collect();
            let values = if recorded.is_empty() { vec![0.] } else { recorded.clone() };
            base.push(Base {
                key: ds[0].0.to_string(),
                end_key: ds[ds.len() - 1].0.to_string(),
                days: ds.len(),
                has_record: !recorded.is_empty(),
                open: values[0],
                close: values[values.len() - 1],
                high: values.iter().copied().fold(f64::MIN, f64::max),
                low: values.iter().copied().fold(f64::MAX, f64::min),
            });
        }
    }
    let max_val = base.iter().map(|c| c.high).fold(1f64, f64::max);
    let inner_w = width - pad.left - pad.right;
    let inner_h = height - pad.top - pad.bottom;
    let slot = if base.is_empty() { inner_w } else { inner_w / base.len() as f32 };
    let body_w = slot * (1. - gap);
    let y_of = |v: f64| pad.top + inner_h - inner_h * (v / max_val) as f32;
    let candles = base
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            let x = pad.left + i as f32 * slot + (slot - body_w) / 2.;
            let top = c.open.max(c.close);
            let bottom = c.open.min(c.close);
            let body_y = y_of(top);
            Candle {
                up: c.close >= c.open,
                x,
                width: body_w,
                wick_x: x + body_w / 2.,
                y_high: y_of(c.high),
                y_low: y_of(c.low),
                body_y,
                body_height: (y_of(bottom) - body_y).max(1.),
                key: c.key,
                end_key: c.end_key,
                days: c.days,
                open: c.open,
                high: c.high,
                low: c.low,
                close: c.close,
                has_record: c.has_record,
            }
        })
        .collect();
    CandleModel { width, height, bucket_days, plot: (pad.left, pad.top, inner_w, inner_h), max_val, candles }
}

// ------------------------------------------------------------ ledger

/// A `buildDailyLedger` top series.
#[derive(Debug, Clone, PartialEq)]
pub struct TopSeries {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LedgerRow {
    pub date: String,
    pub tokens: u64,
    pub cost: f64,
    pub unpriced: u64,
    pub top: Option<TopSeries>,
    pub delta_percent: Option<f64>,
}

/// `buildDailyLedger(daily, axis)`: newest first; the delta compares with
/// the previous calendar day only.
pub fn build_daily_ledger(daily: &[ChartDay], axis: Axis) -> Vec<LedgerRow> {
    let mut rows: Vec<&ChartDay> = daily.iter().collect();
    rows.sort_by(|a, b| b.date.cmp(&a.date));
    (0..rows.len())
        .map(|i| {
            let row = rows[i];
            let date = row.date.get(..10).unwrap_or(&row.date).to_string();
            let prev = rows.get(i + 1);
            let consecutive = prev.is_some_and(|p| p.date.get(..10) == Some(day_key_add_days(&date, -1).as_str()));
            let delta_percent = match prev {
                Some(p) if consecutive && p.tokens > 0 => {
                    Some((row.tokens as f64 - p.tokens as f64) / p.tokens as f64 * 100.)
                }
                _ => None,
            };
            // The series map is already folded for the client axis.
            let top = row
                .series
                .iter()
                .map(|(k, v)| (k, v.tokens))
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
                .filter(|(_, t)| *t > 0)
                .map(|(id, _)| TopSeries {
                    id: id.clone(),
                    label: if axis == Axis::Model { id.clone() } else { client_label(id) },
                });
            LedgerRow { date, tokens: row.tokens, cost: row.cost, unpriced: row.unpriced, top, delta_percent }
        })
        .collect()
}

// ------------------------------------------------------------ heatmap

#[derive(Debug, Clone, PartialEq)]
pub struct HeatCell {
    pub date: String,
    pub intensity: u8,
    pub tokens: u64,
    pub cost: f64,
    pub col: usize,
    pub row: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Heatmap {
    pub cells: Vec<HeatCell>,
    pub weeks: usize,
    /// `(col, YYYY-MM)` of each month's first day.
    pub month_labels: Vec<(usize, String)>,
}

fn weekday_sun(key: &str) -> usize {
    use chrono::Datelike;
    chrono::NaiveDate::parse_from_str(key, "%Y-%m-%d").map(|d| d.weekday().num_days_from_sunday() as usize).unwrap_or(0)
}

/// `heatmapIntensity(value, max)`
pub fn heat_intensity(value: f64, max: f64) -> u8 {
    if max <= 0. {
        return 0;
    }
    let r = value / max;
    if r >= 0.75 {
        4
    } else if r >= 0.5 {
        3
    } else if r >= 0.25 {
        2
    } else if r > 0. {
        1
    } else {
        0
    }
}

/// `contribHeatmap(computeHeatmapIntensities(daily), { startDate, endDate,
/// intensityKey })`: Sunday-started columns.
pub fn contrib_heatmap(daily: &[Day], start: &str, end: &str, cost: bool) -> Heatmap {
    let max_tokens = daily.iter().map(|d| d.tokens).max().unwrap_or(0) as f64;
    let max_cost = daily.iter().map(|d| d.cost).fold(0f64, f64::max);
    let by_date: HashMap<&str, &Day> = daily.iter().map(|d| (d.date.get(..10).unwrap_or(&d.date), d)).collect();
    let grid_start = day_key_add_days(start, -(weekday_sun(start) as i64));
    let mut cells = Vec::new();
    let mut month_labels = Vec::new();
    let mut key = grid_start.clone();
    while key.as_str() <= end {
        let days = days_between(&grid_start, &key).max(0) as usize;
        let col = days / 7;
        let row = weekday_sun(&key);
        if key.get(8..10) == Some("01") {
            month_labels.push((col, key[..7].to_string()));
        }
        let (tokens, cost_v) = by_date.get(key.as_str()).map(|d| (d.tokens, d.cost)).unwrap_or((0, 0.));
        let intensity = if cost { heat_intensity(cost_v, max_cost) } else { heat_intensity(tokens as f64, max_tokens) };
        cells.push(HeatCell { date: key.clone(), intensity, tokens, cost: cost_v, col, row });
        key = day_key_add_days(&key, 1);
    }
    let weeks = cells.last().map(|c| c.col + 1).unwrap_or(0);
    Heatmap { cells, weeks, month_labels }
}

/// `buildActivityInsights(daily, { metric, startDate, endDate })`: the
/// active days and daily averages the 2D footer reads.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Insights {
    pub active_days: usize,
    pub daily_avg_tokens: f64,
    pub daily_avg_cost: f64,
}

pub fn build_activity_insights(daily: &[Day], start: &str, end: &str) -> Insights {
    let mut active = 0usize;
    let (mut tokens, mut cost) = (0u64, 0f64);
    for d in daily {
        let date = d.date.get(..10).unwrap_or(&d.date);
        if !is_day_key(date) || date < start || date > end || (d.tokens == 0 && d.cost <= 0.) {
            continue;
        }
        active += 1;
        tokens += d.tokens;
        cost += d.cost.max(0.);
    }
    Insights {
        active_days: active,
        daily_avg_tokens: if active > 0 { tokens as f64 / active as f64 } else { 0. },
        daily_avg_cost: if active > 0 { cost / active as f64 } else { 0. },
    }
}

/// `statCardColumnWidths(contentWidths, { totalWidth, minWidth, safety })`
pub fn stat_card_column_widths(content: &[f32], total: f32, min_width: Option<f32>, safety: f32) -> Vec<f32> {
    if content.is_empty() {
        return Vec::new();
    }
    if total <= 0. {
        return vec![0.; content.len()];
    }
    let equal = total / content.len() as f32;
    let min = min_width.unwrap_or(equal * 0.72);
    let required: Vec<f32> = content.iter().map(|w| w.max(0.) + safety).collect();
    let mut cols: Vec<f32> = required.iter().map(|r| if *r > equal { *r } else { equal }).collect();
    let overflow = cols.iter().sum::<f32>() - total;
    if overflow > 0. {
        let caps: Vec<f32> = required.iter().zip(&cols).map(|(r, c)| (c - r.max(min)).max(0.)).collect();
        let cap_total: f32 = caps.iter().sum();
        if cap_total > 0. {
            for (c, cap) in cols.iter_mut().zip(&caps) {
                *c -= cap.min(overflow * (cap / cap_total));
            }
        }
    }
    let sum: f32 = cols.iter().sum();
    if sum > total && sum > 0. {
        let scale = total / sum;
        cols.iter_mut().for_each(|c| *c *= scale);
    }
    let mut rounded: Vec<f32> = cols.iter().map(|w| (w * 10.).round() / 10.).collect();
    let delta = ((total - rounded.iter().sum::<f32>()) * 10.).round() / 10.;
    if let Some(last) = rounded.last_mut() {
        *last = ((*last + delta) * 10.).round().max(0.) / 10.;
    }
    rounded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(date: &str, tokens: u64, clients: &[(&str, u64)]) -> Day {
        Day {
            date: date.into(),
            tokens,
            cost: tokens as f64 / 1000.,
            per_client: clients
                .iter()
                .map(|(k, v)| (k.to_string(), Bucket { tokens: *v, cost: *v as f64 / 1000., ..Bucket::default() }))
                .collect(),
            ..Day::default()
        }
    }

    #[::core::prelude::v1::test]
    fn anatomy_matches_upstream() {
        let a = compute_token_anatomy(Some(AnatomyInput {
            total: 1000,
            cache_read: 600,
            cache_write: 100,
            output: 50,
            unclassified: 0,
            input: None,
        }));
        assert_eq!(a.cache_miss, 250);
        assert_eq!(
            a.segments.iter().map(|s| s.key).collect::<Vec<_>>(),
            ["cacheMiss", "cacheRead", "cacheWrite", "output"]
        );
        assert!((a.cache_hit_rate.unwrap() - 600. / 950.).abs() < 1e-9);
        assert!(compute_token_anatomy(None).segments.is_empty());
    }

    #[::core::prelude::v1::test]
    fn hero_activity_requires_every_row() {
        let days = [Day { date: "2026-01-02".into(), active_time_ms: 60_000, messages: 3, ..Day::default() }];
        let src = ActivitySource {
            daily: &days,
            summary: None,
            range: Some(("2026-01-01".into(), "2026-01-02".into())),
            empty: false,
            live_usage_day: None,
        };
        assert_eq!(summarize_hero_activity(&[src], "month"), (Some(60_000), Some(3)));
        let src = ActivitySource {
            daily: &days,
            summary: None,
            range: Some(("2026-01-03".into(), "2026-01-03".into())),
            empty: false,
            live_usage_day: Some("2026-01-03".into()),
        };
        assert_eq!(summarize_hero_activity(&[src], "today"), (None, None));
    }

    #[::core::prelude::v1::test]
    fn ledger_delta_and_top() {
        let daily = [
            day("2026-01-01", 100, &[("claude", 80), ("codex", 20)]),
            day("2026-01-02", 150, &[("codex", 150)]),
            day("2026-01-04", 10, &[("antigravity-cli", 10)]),
        ];
        let rows = filter_trend_daily(&daily, Axis::Client, &BTreeSet::new());
        let ledger = build_daily_ledger(&rows, Axis::Client);
        assert_eq!(ledger[0].date, "2026-01-04");
        assert_eq!(ledger[0].delta_percent, None);
        assert_eq!(ledger[0].top.as_ref().unwrap().id, "antigravity");
        assert_eq!(ledger[1].delta_percent.map(|d| d.round()), Some(50.));
        let window = daily_window(&rows, 7, "2026-01-05");
        assert_eq!(window.len(), 7);
        assert!(!window.last().unwrap().has_record);
        let selected: BTreeSet<String> = ["codex".to_string()].into();
        let filtered = filter_trend_daily(&daily, Axis::Client, &selected);
        assert_eq!(filtered[0].tokens, 20);
    }

    #[::core::prelude::v1::test]
    fn bars_and_candles() {
        let daily = [day("2026-01-01", 100, &[("claude", 80), ("codex", 20)]), day("2026-01-02", 50, &[("codex", 50)])];
        let rows = filter_trend_daily(&daily, Axis::Client, &BTreeSet::new());
        let pad = Pad { top: 10., right: 14., bottom: 24., left: 56. };
        let m = daily_bars_chart(&rows, 400., 200., 0.3, Metric::Tokens, pad);
        assert_eq!(m.keys, ["claude", "codex"]);
        assert_eq!(m.max_total, 100.);
        assert_eq!(m.bars[0].segments.len(), 2);
        let c = candle_chart(&rows, 400., 200., 0.4, Metric::Tokens, 2, pad);
        assert_eq!(c.candles.len(), 1);
        assert_eq!((c.candles[0].open, c.candles[0].close, c.candles[0].up), (100., 50., false));
    }

    #[::core::prelude::v1::test]
    fn heatmap_and_columns() {
        let daily = [day("2026-01-01", 100, &[]), day("2026-01-05", 30, &[])];
        let h = contrib_heatmap(&daily, "2026-01-01", "2026-01-10", false);
        // 2026-01-01 is a Thursday: the grid starts the Sunday before.
        assert_eq!(h.cells[0].date, "2025-12-28");
        assert_eq!(h.weeks, 2);
        assert_eq!(h.month_labels, vec![(0, "2026-01".to_string())]);
        let ins = build_activity_insights(&daily, "2026-01-01", "2026-01-10");
        assert_eq!(ins.active_days, 2);
        let cols = stat_card_column_widths(&[50., 50., 200.], 300., None, 0.);
        assert!((cols.iter().sum::<f32>() - 300.).abs() < 0.2);
    }
}
