//! M8d data export: `shared/exporter.js` (pure serialization: JSON + three
//! CSVs, a stable signature) and `writeExportTo` / auto-export /
//! `export:now` from `electron/main.js`. Devices and limits never enter:
//! only the `periods` and the history are passed in.

pub mod card;

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::app::TokenMonitor;

const BOM: &str = "\u{feff}";
const PERIODS: [&str; 3] = ["today", "month", "allTime"];
const SNAPSHOT_COLUMNS: [&str; 5] = ["period", "dimension", "name", "tokens", "cost_usd"];
const DAILY_COLUMNS: [&str; 4] = ["date", "tool", "tokens", "cost_usd"];
const DAILY_MODEL_COLUMNS: [&str; 9] = [
    "date",
    "model",
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "unclassified_tokens",
    "total_tokens",
    "cost_usd",
];
/// `EXPORT_FILENAMES`: every generated file (orphans are removed).
pub const EXPORT_FILENAMES: [&str; 4] = [
    "token-monitor-export.json",
    "token-monitor-snapshot.csv",
    "token-monitor-daily.csv",
    "token-monitor-daily-models.csv",
];
/// `DEFAULT_EXPORT_INTERVAL_MS`
pub const DEFAULT_INTERVAL_MS: u64 = 60_000;
/// The Settings frequency choices.
pub const INTERVALS_MS: [u64; 6] = [30_000, 60_000, 300_000, 900_000, 1_800_000, 3_600_000];

/// `num(value)`
fn num(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite()).unwrap_or(0.0),
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.is_empty() { 0.0 } else { s.parse::<f64>().ok().filter(|v| v.is_finite()).unwrap_or(0.0) }
        }
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Null) => 0.0,
        _ => 0.0,
    }
}

/// JS `String(number)` for the CSV cells.
fn js_number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e21 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v}");
        if s.contains('e') { serde_json::Number::from_f64(v).map_or(s, |n| n.to_string()) } else { s }
    }
}

/// A CSV cell value (`String(value)`; null/undefined → empty).
#[derive(Debug, Clone, PartialEq)]
enum Cell {
    Text(String),
    Num(f64),
}

impl Cell {
    fn render(&self) -> String {
        match self {
            Cell::Text(s) => s.clone(),
            Cell::Num(v) => js_number(*v),
        }
    }
}

type Row = Vec<(&'static str, Cell)>;

/// `csvEscape(value)`
pub fn csv_escape(s: &str) -> String {
    if s.contains(['"', ',', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

/// `toCsv(rows, columns)`: RFC 4180, CRLF, header, leading BOM (Excel).
fn to_csv(rows: &[Row], columns: &[&str]) -> String {
    let header = columns.iter().map(|c| csv_escape(c)).collect::<Vec<_>>().join(",");
    let mut lines = vec![header];
    for row in rows {
        lines.push(
            columns
                .iter()
                .map(|col| row.iter().find(|(k, _)| k == col).map(|(_, v)| csv_escape(&v.render())).unwrap_or_default())
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    format!("{BOM}{}\r\n", lines.join("\r\n"))
}

fn obj(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

/// `buildSnapshotRows(periods)`
fn snapshot_rows(periods: &Value) -> Vec<Row> {
    let mut rows = Vec::new();
    for period in PERIODS {
        let Some(p) = obj(periods.get(period)) else { continue };
        let empty = Map::new();
        for (dim, names, costs) in [("tool", "clients", "clientCosts"), ("model", "models", "modelCosts")] {
            let costs = obj(p.get(costs)).unwrap_or(&empty);
            for (name, tokens) in obj(p.get(names)).unwrap_or(&empty) {
                rows.push(vec![
                    ("period", Cell::Text(period.into())),
                    ("dimension", Cell::Text(dim.into())),
                    ("name", Cell::Text(name.clone())),
                    ("tokens", Cell::Num(num(Some(tokens)))),
                    ("cost_usd", Cell::Num(num(costs.get(name)))),
                ]);
            }
        }
    }
    rows
}

fn daily(history: Option<&Value>) -> &[Value] {
    history.and_then(|h| h.get("daily")).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// `String(day.date || '').slice(0, 10)`
fn day_date(day: &Value) -> String {
    let date = match day.get("date") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    date.chars().take(10).collect()
}

/// `buildDailyRows(history)`
fn daily_rows(history: Option<&Value>) -> Vec<Row> {
    let mut rows = Vec::new();
    for day in daily(history) {
        let date = day_date(day);
        if date.is_empty() {
            continue;
        }
        for (tool, v) in obj(day.get("perClient")).into_iter().flatten() {
            rows.push(vec![
                ("date", Cell::Text(date.clone())),
                ("tool", Cell::Text(tool.clone())),
                ("tokens", Cell::Num(num(v.get("tokens")))),
                ("cost_usd", Cell::Num(num(v.get("cost")))),
            ]);
        }
    }
    rows
}

/// `dailyModelComponents(day, value)`
fn daily_model_components(day: &Value, value: &Value) -> Row {
    let total = num(value.get("tokens")).max(0.0);
    let output = num(value.get("outputTokens")).max(0.0);
    let cache_read = num(value.get("cacheReadTokens")).max(0.0);
    let cache_write = num(value.get("cacheWriteTokens")).max(0.0);
    let known = output + cache_read + cache_write;
    let row = |input: f64, output: f64, read: f64, write: f64, unclassified: f64| -> Row {
        vec![
            ("input_tokens", Cell::Num(input)),
            ("output_tokens", Cell::Num(output)),
            ("cache_read_tokens", Cell::Num(read)),
            ("cache_write_tokens", Cell::Num(write)),
            ("unclassified_tokens", Cell::Num(unclassified)),
            ("total_tokens", Cell::Num(total)),
        ]
    };
    // A malformed split keeps its trusted total, all unclassified.
    if known > total {
        return row(0.0, 0.0, 0.0, 0.0, total);
    }
    let remaining = total - known;
    let unclassified = if value.get("unclassifiedTokens").is_some() {
        remaining.min(num(value.get("unclassifiedTokens")).max(0.0))
    } else if day.get("tokenComponentsAvailable") == Some(&Value::Bool(true)) {
        0.0
    } else {
        remaining
    };
    row((remaining - unclassified).max(0.0), output, cache_read, cache_write, unclassified)
}

/// `buildDailyModelRows(history)`
fn daily_model_rows(history: Option<&Value>) -> Vec<Row> {
    let mut rows = Vec::new();
    let null = Value::Null;
    for day in daily(history) {
        let date = day_date(day);
        if date.is_empty() {
            continue;
        }
        for (model, value) in obj(day.get("perModel")).into_iter().flatten() {
            let value = if value.is_null() { &null } else { value };
            let mut row: Row = vec![("date", Cell::Text(date.clone())), ("model", Cell::Text(model.clone()))];
            row.extend(daily_model_components(day, value));
            row.push(("cost_usd", Cell::Num(num(value.get("cost")))));
            rows.push(row);
        }
    }
    rows
}

/// `periodSnapshot(periods, key)`: lossless, minus session text (the
/// export promises "only your usage numbers").
fn period_snapshot(periods: &Value, key: &str) -> Value {
    match periods.get(key).filter(|p| p.is_object()) {
        Some(p) => tm_sync::payload::strip_session_text_from_device_record(&json!({ key: p }), false)[key].clone(),
        None => json!({}),
    }
}

fn history_list(history: Option<&Value>, key: &str) -> Value {
    history.and_then(|h| h.get(key)).filter(|v| v.is_array()).cloned().unwrap_or_else(|| json!([]))
}

/// `renderExportJson({ periods, history, meta })`
pub fn render_export_json(periods: &Value, history: Option<&Value>, generated_at: &str, version: &str) -> String {
    let payload = json!({
        "generatedAt": generated_at,
        "app": { "name": "token-monitor", "version": version },
        "snapshot": {
            "today": period_snapshot(periods, "today"),
            "month": period_snapshot(periods, "month"),
            "allTime": period_snapshot(periods, "allTime"),
        },
        "daily": history_list(history, "daily"),
        "monthly": history_list(history, "monthly"),
    });
    // `JSON.stringify(payload, null, 2)` + newline.
    format!("{}\n", serde_json::to_string_pretty(&payload).unwrap_or_default())
}

/// `stableStringify(value)`: sorted keys, so equal data reads equal.
fn stable_stringify(value: &Value) -> String {
    match value {
        Value::Array(list) => format!("[{}]", list.iter().map(stable_stringify).collect::<Vec<_>>().join(",")),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let body: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), stable_stringify(&map[k])))
                .collect();
            format!("{{{}}}", body.join(","))
        }
        other => other.to_string(),
    }
}

/// `exportSignature(periods, history)`: the meaningful payload only.
pub fn export_signature(periods: &Value, history: Option<&Value>) -> String {
    stable_stringify(&json!({
        "snapshot": {
            "today": period_snapshot(periods, "today"),
            "month": period_snapshot(periods, "month"),
            "allTime": period_snapshot(periods, "allTime"),
        },
        "daily": history_list(history, "daily"),
        "monthly": history_list(history, "monthly"),
    }))
}

/// `exportFileSet({ periods, history, meta })` → (name, contents).
pub fn export_file_set(
    periods: &Value,
    history: Option<&Value>,
    generated_at: &str,
    version: &str,
) -> Vec<(&'static str, String)> {
    let [json_name, snapshot_name, daily_name, models_name] = EXPORT_FILENAMES;
    let mut files = vec![
        (json_name, render_export_json(periods, history, generated_at, version)),
        (snapshot_name, to_csv(&snapshot_rows(periods), &SNAPSHOT_COLUMNS)),
    ];
    let daily = daily_rows(history);
    if !daily.is_empty() {
        files.push((daily_name, to_csv(&daily, &DAILY_COLUMNS)));
    }
    let models = daily_model_rows(history);
    if !models.is_empty() {
        files.push((models_name, to_csv(&models, &DAILY_MODEL_COLUMNS)));
    }
    files
}

/// `writeExportTo(dir, periods)`: temp + rename per file (a synced vault
/// never reads half a file), then remove orphaned generated files.
pub fn write_files(dir: &Path, files: &[(&'static str, String)]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    // Per-call token: concurrent auto + manual exports never share a temp.
    let mut token = [0u8; 8];
    let _ = getrandom::fill(&mut token);
    let token: String = token.iter().map(|b| format!("{b:02x}")).collect();
    for (name, contents) in files {
        let dest = dir.join(name);
        let tmp = dir.join(format!("{name}.tmp-{}-{token}", std::process::id()));
        std::fs::write(&tmp, contents)?;
        std::fs::rename(&tmp, &dest)?;
    }
    for name in EXPORT_FILENAMES {
        if !files.iter().any(|(n, _)| *n == name) {
            match std::fs::remove_file(dir.join(name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
    }
    Ok(())
}

/// Why an export did not write.
#[derive(Debug, Clone, PartialEq)]
pub enum ExportOutcome {
    Written,
    /// Auto-export: same folder, same data.
    Skipped,
    /// History unavailable is not "no history": never write a destructive
    /// partial set.
    HistoryUnavailable,
    Failed(String),
}

/// The main process's `lastExportAt` / `lastAutoExport` and the manual
/// button's transient label.
#[derive(Default)]
pub struct ExportState {
    last_export_at: i64,
    /// `settings.export.manualDone` / `manualFailed` until this instant.
    pub manual_label: Option<(&'static str, std::time::Instant)>,
    pub manual_busy: bool,
}

thread_local! {
    static STATE: std::cell::RefCell<ExportState> = std::cell::RefCell::new(ExportState::default());
}

pub(crate) fn with<R>(f: impl FnOnce(&mut ExportState) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// `exportIntervalMs()`: clamped to a sane floor.
pub fn interval_ms(value: u64) -> u64 {
    if value >= 1000 { value } else { DEFAULT_INTERVAL_MS }
}

impl TokenMonitor {
    /// `completeLocalSyncStats(stats).periods`: the displayed periods in
    /// upstream's shape (sessions included; text stripped on export).
    fn export_periods(&self) -> Value {
        if self.sync.active()
            && let Some(periods) = self.sync.stats.as_ref().and_then(|s| s.get("periods")).filter(|p| p.is_object())
        {
            return periods.clone();
        }
        let p = |period: &tm_core::usage::Period| tm_sync::record::period_json(period, true);
        json!({ "today": p(&self.summary.today), "month": p(&self.summary.month), "allTime": p(&self.summary.all_time) })
    }

    /// `getCompleteHistory()`; `None` while unavailable.
    fn export_history(&self) -> Option<Value> {
        self.trends.history.as_ref().map(tm_sync::record::history_json)
    }

    /// Serialize now, write off the UI thread.
    fn write_export(
        &self,
        dir: String,
        skip_unchanged: bool,
        cx: &mut gpui_kit::Context<Self>,
    ) -> gpui_kit::Task<ExportOutcome> {
        let periods = self.export_periods();
        let history = self.export_history().filter(|_| !self.placeholder_data());
        cx.background_executor().spawn(async move {
            let Some(history) = history else { return ExportOutcome::HistoryUnavailable };
            let signature = skip_unchanged.then(|| export_signature(&periods, Some(&history)));
            if let Some(sig) = &signature
                && with_last(|last| last.as_ref().is_some_and(|(d, s)| *d == dir && s == sig))
            {
                return ExportOutcome::Skipped;
            }
            let generated = crate::service_status::iso(chrono::Utc::now().timestamp_millis());
            let files = export_file_set(&periods, Some(&history), &generated, env!("CARGO_PKG_VERSION"));
            match write_files(&PathBuf::from(&dir), &files) {
                // Recorded only after a full write: a failure retries.
                Ok(()) => {
                    if let Some(sig) = signature {
                        set_last(dir, sig);
                    }
                    ExportOutcome::Written
                }
                Err(e) => ExportOutcome::Failed(e.to_string()),
            }
        })
    }

    /// The auto-export on the stats clock (`exportAutoEnabled`,
    /// `exportDir`, `exportIntervalMs`).
    pub(crate) fn tick_auto_export(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let s = &self.settings;
        if !s.export_auto_enabled || s.export_dir.is_empty() || crate::app::demo_mode_requested() {
            return;
        }
        let now = chrono::Utc::now().timestamp_millis();
        if with(|e| now - e.last_export_at < interval_ms(s.export_interval_ms) as i64) {
            return;
        }
        with(|e| e.last_export_at = now);
        let task = self.write_export(s.export_dir.clone(), true, cx);
        cx.background_executor()
            .spawn(async move {
                // A missing history only returns its reason (retried on the
                // next interval); a failed write is logged.
                if let ExportOutcome::Failed(e) = task.await {
                    eprintln!("[export] auto-export failed: {e}");
                }
            })
            .detach();
    }

    /// `export:now`: pick a folder, then write the full set.
    pub(crate) fn export_now(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if with(|e| e.manual_busy) {
            return;
        }
        let picked = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        with(|e| e.manual_busy = true);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let dir = match picked.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(dir) = dir else {
                with(|e| e.manual_busy = false);
                let _ = this.update(cx, |_, cx| cx.notify());
                return;
            };
            let Ok(task) = this.update(cx, |this, cx| this.write_export(dir.to_string_lossy().into_owned(), false, cx))
            else {
                return;
            };
            let outcome = task.await;
            with(|e| {
                e.manual_busy = false;
                let key = if outcome == ExportOutcome::Written {
                    "settings.export.manualDone"
                } else {
                    "settings.export.manualFailed"
                };
                e.manual_label = Some((key, std::time::Instant::now()));
            });
            let _ = this.update(cx, |_, cx| cx.notify());
            // The label returns to "Manual export…" after 1.6s.
            cx.background_executor().timer(std::time::Duration::from_millis(1600)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
}

/// The auto-export's last (dir, signature), shared with the writer thread.
static LAST_AUTO: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

fn with_last<R>(f: impl FnOnce(&Option<(String, String)>) -> R) -> R {
    f(&LAST_AUTO.lock().unwrap_or_else(|e| e.into_inner()))
}

fn set_last(dir: String, signature: String) {
    *LAST_AUTO.lock().unwrap_or_else(|e| e.into_inner()) = Some((dir, signature));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn csv_rows_follow_upstream() {
        assert_eq!(csv_escape("a,b"), "\"a,b\"");
        assert_eq!(csv_escape("say \"hi\""), "\"say \"\"hi\"\"\"");
        let periods = json!({
            "today": { "clients": { "claude": 10 }, "clientCosts": { "claude": 0.5 }, "models": { "opus": 4 } },
            "devices": { "ignored": true },
        });
        let csv = to_csv(&snapshot_rows(&periods), &SNAPSHOT_COLUMNS);
        assert_eq!(
            csv,
            "\u{feff}period,dimension,name,tokens,cost_usd\r\ntoday,tool,claude,10,0.5\r\ntoday,model,opus,4,0\r\n"
        );
    }

    #[::core::prelude::v1::test]
    fn daily_model_components_split_or_fall_back() {
        let day = json!({ "tokenComponentsAvailable": true });
        let get = |row: &Row, k: &str| row.iter().find(|(c, _)| *c == k).map(|(_, v)| v.render()).unwrap();
        let row = daily_model_components(&day, &json!({ "tokens": 100, "outputTokens": 10, "cacheReadTokens": 50 }));
        assert_eq!((get(&row, "input_tokens"), get(&row, "unclassified_tokens")), ("40".into(), "0".into()));
        let row = daily_model_components(&json!({}), &json!({ "tokens": 100, "outputTokens": 10 }));
        assert_eq!((get(&row, "input_tokens"), get(&row, "unclassified_tokens")), ("0".into(), "90".into()));
        let row = daily_model_components(&day, &json!({ "tokens": 5, "outputTokens": 10 }));
        assert_eq!((get(&row, "output_tokens"), get(&row, "unclassified_tokens")), ("0".into(), "5".into()));
    }

    #[::core::prelude::v1::test]
    fn file_set_signature_and_write() {
        let periods =
            json!({ "today": { "clients": { "codex": 1 }, "sessions": { "s": { "title": "secret", "tokens": 1 } } } });
        let history = json!({ "daily": [{ "date": "2026-12-22T00:00", "perClient": { "codex": { "tokens": 1, "cost": 0.1 } } }] });
        let files = export_file_set(&periods, Some(&history), "2026-12-23T00:00:00.000Z", "1.0.0");
        let names: Vec<&str> = files.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["token-monitor-export.json", "token-monitor-snapshot.csv", "token-monitor-daily.csv"]);
        assert!(!files[0].1.contains("secret"), "session titles never reach the export");
        assert!(files[2].1.contains("2026-12-22,codex,1,0.1"));
        let reordered =
            json!({ "today": { "sessions": { "s": { "tokens": 1, "title": "x" } }, "clients": { "codex": 1 } } });
        assert_eq!(export_signature(&periods, Some(&history)), export_signature(&reordered, Some(&history)));

        let dir = std::env::temp_dir().join(format!("tm-export-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("token-monitor-daily-models.csv"), "stale").unwrap();
        write_files(&dir, &files).unwrap();
        assert!(dir.join("token-monitor-daily.csv").exists());
        assert!(!dir.join("token-monitor-daily-models.csv").exists(), "orphans are removed");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
