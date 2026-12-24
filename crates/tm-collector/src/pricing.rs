//! Pricing authority and catalog refresh.
//!
//! Ports upstream `src/shared/pricingCatalog.js` (catalog freshness, revision
//! and the background refresher), `pricingFingerprint()` / `lookupModelPricing()`
//! from `collector.js`, and the read side of `tokscaleCustomPricing.js`.
//!
//! architecture.md "Catalog refresh": resident scans and price lookups run
//! offline; catalog downloads run in their own background task, independent
//! of source events; failures retain cached prices and back off. Any catalog
//! replacement (even a partial refresh) changes the pricing revision.
//! "Pricing authority": the pricing revision covers catalogs, the custom
//! pricing file and the binary; a change invalidates anchors and needs full
//! usage + History refreshes — the engine compares [`pricing_revision`] with
//! the revision stored in its anchor.
//!
//! Writing custom pricing (M11): the app's `customModelPricing` overrides go
//! to the rewrite's own `<data dir>/rs-tokscale-config/custom-pricing.json`
//! ([`apply_rs_custom_pricing`]), never to tokscale's shared
//! `custom-pricing.json` (which the installed app manages). That file is the
//! read-only seed: its models (hand-authored or the installed app's) are
//! copied and the rewrite's overrides win per model id. tokscale reads only
//! `<TOKSCALE_CONFIG_DIR>/custom-pricing.json`, so the rewrite's scanner runs
//! with `TOKSCALE_CONFIG_DIR` pointed at that directory, whose other entries
//! link back to the real config dir (catalogs, caches and locks stay
//! shared). Without overrides nothing is written and tokscale keeps its own
//! directory.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::Tokscale;
use crate::subprocess::{CancelToken, RunError};

/// `CATALOG_FILES` under `<tokscale config>/cache/`.
pub const CATALOG_FILES: [&str; 3] = ["pricing-litellm.json", "pricing-openrouter.json", "pricing-models-dev.json"];
/// `FRESH_MS`: catalogs younger than this are not re-downloaded.
pub const FRESH: Duration = Duration::from_secs(60 * 60);
/// Re-check interval after a fresh check or a successful refresh.
pub const RECHECK: Duration = Duration::from_secs(60);
/// `tokscale pricing refresh` deadline.
pub const REFRESH_TIMEOUT: Duration = Duration::from_secs(120);
/// `lookupModelPricing` default deadline.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);

pub fn catalog_paths(config_dir: &Path) -> Vec<PathBuf> {
    CATALOG_FILES.iter().map(|name| config_dir.join("cache").join(name)).collect()
}

fn ms(t: std::io::Result<SystemTime>) -> f64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

fn stat_identity(meta: &std::fs::Metadata) -> (u64, f64, f64) {
    #[cfg(unix)]
    let ctime = {
        use std::os::unix::fs::MetadataExt;
        meta.ctime() as f64 * 1000.0 + meta.ctime_nsec() as f64 / 1e6
    };
    #[cfg(not(unix))]
    let ctime = ms(meta.created());
    (meta.len(), ms(meta.modified()), ctime)
}

/// `catalogRevision`: each catalog's replacement identity (size, mtime, ctime)
/// as JSON, so a background refresh invalidates prices and anchors.
pub fn catalog_revision(config_dir: &Path) -> String {
    let entries: Vec<Value> = catalog_paths(config_dir)
        .into_iter()
        .map(|file| {
            let name = file.to_string_lossy().into_owned();
            match std::fs::metadata(&file) {
                Ok(meta) => {
                    let (size, mtime, ctime) = stat_identity(&meta);
                    json!([name, size, mtime, ctime])
                }
                Err(_) => json!([name, "missing"]),
            }
        })
        .collect();
    Value::Array(entries).to_string()
}

#[derive(Deserialize)]
struct CatalogHead {
    timestamp: Option<f64>,
    data: Option<serde::de::IgnoredAny>,
}

/// `catalogsFresh`: every catalog parses completely, has `data` and a
/// timestamp within the last hour (not in the future). Parsed once per file
/// identity.
pub fn catalogs_fresh(config_dir: &Path, now_ms: f64) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (String, f64)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    catalog_paths(config_dir).into_iter().all(|file| {
        let Ok(meta) = std::fs::metadata(&file) else {
            cache.lock().unwrap().remove(&file);
            return false;
        };
        let (size, mtime, ctime) = stat_identity(&meta);
        let key = format!("{size}:{mtime}:{ctime}");
        let cached = cache.lock().unwrap().get(&file).filter(|(k, _)| *k == key).map(|(_, t)| *t);
        let timestamp = match cached {
            Some(t) => t,
            None => {
                let parsed = std::fs::File::open(&file)
                    .ok()
                    .and_then(|f| serde_json::from_reader::<_, CatalogHead>(std::io::BufReader::new(f)).ok());
                match parsed {
                    Some(CatalogHead { timestamp: Some(t), data: Some(_) }) if t.is_finite() => {
                        cache.lock().unwrap().insert(file.clone(), (key, t));
                        t
                    }
                    _ => {
                        cache.lock().unwrap().remove(&file);
                        return false;
                    }
                }
            }
        };
        timestamp * 1000.0 <= now_ms && now_ms - timestamp * 1000.0 < FRESH.as_millis() as f64
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `pricingFingerprint` with explicit inputs: catalog revision, the custom
/// pricing file (path + bytes) and the binary identity (path + stat).
pub fn pricing_revision_for(config_dir: &Path, custom_pricing: &Path, binary: Option<&Path>) -> String {
    let mut hash = Sha256::new();
    hash.update(catalog_revision(config_dir).as_bytes());
    hash.update(custom_pricing.to_string_lossy().as_bytes());
    match std::fs::read(custom_pricing) {
        Ok(bytes) => hash.update(&bytes),
        Err(e) => {
            let code = match e.kind() {
                std::io::ErrorKind::NotFound => "ENOENT",
                std::io::ErrorKind::PermissionDenied => "EACCES",
                _ => "unreadable",
            };
            hash.update(format!("|file:{code}").as_bytes());
        }
    }
    match binary {
        Some(bin) => {
            hash.update(Value::from(bin.to_string_lossy().into_owned()).to_string().as_bytes());
            match std::fs::metadata(bin) {
                Ok(meta) => {
                    let (size, mtime, ctime) = stat_identity(&meta);
                    hash.update(json!([size, mtime, ctime]).to_string().as_bytes());
                }
                Err(_) => hash.update(b"|binary:missing"),
            }
        }
        None => hash.update(b"|binary:none"),
    }
    hex(&hash.finalize())
}

/// The current pricing revision (hex SHA-256) for `tokscale`'s binary and the
/// default tokscale config dir. Cheap (stats + one small file read).
pub fn pricing_revision(tokscale: &Tokscale) -> String {
    let dir = crate::tokscale_config::tokscale_config_dir();
    pricing_revision_for(&dir, &effective_custom_pricing_path(tokscale), Some(tokscale.path()))
}

/// The `custom-pricing.json` this binary's runs read: the rewrite's own file
/// when its environment redirects `TOKSCALE_CONFIG_DIR`, else tokscale's.
pub fn effective_custom_pricing_path(tokscale: &Tokscale) -> PathBuf {
    tokscale
        .extra_env()
        .into_iter()
        .find(|(k, v)| k == CONFIG_DIR_ENV && !v.is_empty())
        .map(|(_, dir)| PathBuf::from(dir).join(CUSTOM_PRICING_FILE))
        .unwrap_or_else(crate::tokscale_config::custom_pricing_path)
}

// ---------------------------------------------------------------------------
// Refresh

/// One source line of `tokscale pricing refresh --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshSource {
    pub source: String,
    pub models: u64,
    pub error: Option<String>,
}

/// Parse `{"sources":[{"source","models","error"}]}`.
pub fn parse_refresh_output(stdout: &[u8]) -> Result<Vec<RefreshSource>> {
    let value: Value = serde_json::from_slice(stdout).context("tokscale pricing refresh returned malformed JSON")?;
    let sources = value.get("sources").and_then(Value::as_array).context("tokscale pricing refresh has no sources")?;
    Ok(sources
        .iter()
        .map(|s| RefreshSource {
            source: s.get("source").and_then(Value::as_str).unwrap_or("").to_string(),
            models: s.get("models").and_then(Value::as_u64).unwrap_or(0),
            error: s.get("error").and_then(Value::as_str).map(str::to_string),
        })
        .collect())
}

/// Run `tokscale pricing refresh --json --no-spinner` once (blocking).
/// Fails on a non-zero exit or when every source failed.
pub fn refresh_catalogs(tokscale: &Tokscale, cancel: &CancelToken) -> Result<Vec<RefreshSource>> {
    let out = tokscale
        .run_subcommand(&["pricing", "refresh", "--json", "--no-spinner"], REFRESH_TIMEOUT, cancel, false)
        .map_err(|e: RunError| anyhow::anyhow!(e))?;
    if !out.success() {
        let line = out.stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("tokscale pricing refresh failed");
        bail!("{}", line.trim());
    }
    let sources = parse_refresh_output(&out.stdout)?;
    if !sources.is_empty() && sources.iter().all(|s| s.error.is_some()) {
        bail!("{}", sources[0].error.as_deref().unwrap_or("pricing refresh failed"));
    }
    Ok(sources)
}

/// Delay before the next check: [`RECHECK`] after success/fresh, otherwise
/// `min(30 min, 5 min × 2^min(failures−1, 3)) × (1 + jitter·0.2)`,
/// `jitter ∈ [0, 1)`.
pub fn next_refresh_delay(failures: u32, jitter: f64) -> Duration {
    if failures == 0 {
        return RECHECK;
    }
    let base = (5 * 60_000u64 * 2u64.pow((failures - 1).min(3))).min(30 * 60_000);
    Duration::from_millis((base as f64 * (1.0 + jitter.clamp(0.0, 1.0) * 0.2)) as u64)
}

fn jitter() -> f64 {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    (nanos % 1_000_000) as f64 / 1_000_000.0
}

struct RefresherShared {
    stopped: bool,
    running: bool,
}

/// `createPricingCatalogRefresher`: a background thread that refreshes stale
/// catalogs and calls `on_update` when any catalog file was replaced (even
/// by a failed, partial refresh). `on_update` should request a full tick with
/// a forced History refresh (`runTick('pricing-change', { forceHistory })`).
pub struct PricingCatalogRefresher {
    shared: Arc<(Mutex<RefresherShared>, Condvar)>,
    cancel: CancelToken,
    thread: Option<JoinHandle<()>>,
}

impl PricingCatalogRefresher {
    /// Start immediately (first check at once).
    pub fn start(
        tokscale: Arc<Tokscale>,
        on_update: impl Fn() + Send + 'static,
        on_error: impl Fn(&anyhow::Error) + Send + 'static,
    ) -> Self {
        let config_dir = crate::tokscale_config::tokscale_config_dir();
        let shared = Arc::new((Mutex::new(RefresherShared { stopped: false, running: false }), Condvar::new()));
        let cancel = CancelToken::new();
        let thread = {
            let shared = shared.clone();
            let cancel = cancel.clone();
            std::thread::Builder::new()
                .name("pricing-refresh".into())
                .spawn(move || {
                    let mut failures: u32 = 0;
                    let mut delay = Duration::ZERO;
                    loop {
                        {
                            let (lock, cvar) = &*shared;
                            let guard = lock.lock().unwrap();
                            let (mut guard, _) = cvar.wait_timeout_while(guard, delay, |s| !s.stopped).unwrap();
                            if guard.stopped {
                                return;
                            }
                            guard.running = true;
                        }
                        let now_ms = ms(Ok(SystemTime::now()));
                        if catalogs_fresh(&config_dir, now_ms) {
                            delay = RECHECK;
                        } else {
                            let before = catalog_revision(&config_dir);
                            match refresh_catalogs(&tokscale, &cancel) {
                                Ok(_) => failures = 0,
                                Err(e) => {
                                    failures += 1;
                                    if !cancel.is_cancelled() {
                                        on_error(&e);
                                    }
                                }
                            }
                            if !cancel.is_cancelled() && catalog_revision(&config_dir) != before {
                                on_update();
                            }
                            delay = next_refresh_delay(failures, jitter());
                        }
                        let (lock, cvar) = &*shared;
                        lock.lock().unwrap().running = false;
                        cvar.notify_all();
                    }
                })
                .expect("spawn pricing refresher")
        };
        Self { shared, cancel, thread: Some(thread) }
    }

    /// Block until no refresh is in flight (`whenIdle`).
    pub fn wait_idle(&self) {
        let (lock, cvar) = &*self.shared;
        let _guard = cvar.wait_while(lock.lock().unwrap(), |s| s.running && !s.stopped).unwrap();
    }

    /// Stop the loop; an in-flight refresh subprocess is terminated.
    pub fn stop(&mut self) {
        {
            let (lock, cvar) = &*self.shared;
            lock.lock().unwrap().stopped = true;
            cvar.notify_all();
        }
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for PricingCatalogRefresher {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---------------------------------------------------------------------------
// Offline lookups

/// `tokscale --offline pricing <model> --json` (per-token USD rates).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelPricing {
    pub model_id: String,
    pub matched_key: String,
    /// e.g. `LiteLLM`, `OpenRouter`, `models.dev`, `custom`.
    pub source: String,
    pub input_cost_per_token: Option<f64>,
    pub output_cost_per_token: Option<f64>,
    pub cache_read_input_token_cost: Option<f64>,
    pub cache_creation_input_token_cost: Option<f64>,
    /// The full response, for fields not modelled here (`allRates`, …).
    pub raw: Value,
}

/// Parse a lookup response; `Ok(None)` for `{"error":"Model not found"}`.
pub fn parse_model_pricing(stdout: &[u8]) -> Result<Option<ModelPricing>> {
    let value: Value = serde_json::from_slice(stdout).context("tokscale pricing returned malformed JSON")?;
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        if error.to_lowercase().contains("not found") {
            return Ok(None);
        }
        bail!("{error}");
    }
    let s = |k: &str| value.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let p = value.get("pricing");
    let f = |k: &str| p.and_then(|p| p.get(k)).and_then(Value::as_f64);
    Ok(Some(ModelPricing {
        model_id: s("modelId"),
        matched_key: s("matchedKey"),
        source: s("source"),
        input_cost_per_token: f("inputCostPerToken"),
        output_cost_per_token: f("outputCostPerToken"),
        cache_read_input_token_cost: f("cacheReadInputTokenCost"),
        cache_creation_input_token_cost: f("cacheCreationInputTokenCost"),
        raw: value,
    }))
}

/// `lookupModelPricing`: offline, never downloads. `Ok(None)` when the model
/// has no price.
pub fn lookup_model_pricing(tokscale: &Tokscale, model_id: &str, cancel: &CancelToken) -> Result<Option<ModelPricing>> {
    let id = model_id.trim();
    if id.is_empty() {
        bail!("lookupModelPricing: modelId is required");
    }
    let out = tokscale
        .run_subcommand(&["--offline", "pricing", id, "--json", "--no-spinner"], LOOKUP_TIMEOUT, cancel, false)
        .map_err(|e: RunError| anyhow::anyhow!(e))?;
    match parse_model_pricing(&out.stdout) {
        Ok(result) => Ok(result),
        Err(_) if !out.success() => {
            let line = out.stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("tokscale pricing failed");
            bail!("{}", line.trim())
        }
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------------------
// Custom pricing (read side of tokscaleCustomPricing.js)

/// One custom override, per million tokens (`customPricing` setting shape).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CustomPricingEntry {
    pub model_id: String,
    pub input_per_m: Option<f64>,
    pub output_per_m: Option<f64>,
    pub cache_read_per_m: Option<f64>,
    pub cache_write_per_m: Option<f64>,
    pub cache_write_1h_per_m: Option<f64>,
}

const KEY_INPUT: &str = "input_cost_per_million_tokens";
const KEY_OUTPUT: &str = "output_cost_per_million_tokens";
const KEY_CACHE_READ: &str = "cache_read_input_token_cost_per_million_tokens";
const KEY_CACHE_WRITE: &str = "cache_creation_input_token_cost_per_million_tokens";
const KEY_CACHE_WRITE_1H: &str = "cache_creation_input_token_cost_per_million_tokens_above_1hr";

/// `toUnitPrice`: `Ok(None)` unset, `Err` invalid, else a finite price ≥ 0.
fn unit_price(value: Option<&Value>) -> std::result::Result<Option<f64>, ()> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite() && *v >= 0.0).map(Some).ok_or(()),
        _ => Err(()),
    }
}

/// `normalizeCustomPricingSetting`: clean the settings array (last entry per
/// model wins, input or output required, invalid values drop the entry).
pub fn normalize_custom_pricing_setting(value: &Value) -> Vec<CustomPricingEntry> {
    let Some(list) = value.as_array() else { return Vec::new() };
    let mut by_id: Vec<CustomPricingEntry> = Vec::new();
    for raw in list {
        let Some(obj) = raw.as_object() else { continue };
        let model_id = obj.get("modelId").and_then(Value::as_str).map(str::trim).unwrap_or("");
        if model_id.is_empty() {
            continue;
        }
        let fields = ["inputPerM", "outputPerM", "cacheReadPerM", "cacheWritePerM", "cacheWrite1hPerM"]
            .map(|k| unit_price(obj.get(k)));
        if fields.iter().any(|f| f.is_err()) {
            continue;
        }
        let [i, o, cr, cw, cw1] = fields.map(|f| f.unwrap());
        if i.is_none() && o.is_none() {
            continue;
        }
        let entry = CustomPricingEntry {
            model_id: model_id.to_string(),
            input_per_m: i,
            output_per_m: o,
            cache_read_per_m: cr,
            cache_write_per_m: cw,
            cache_write_1h_per_m: cw1,
        };
        // Map semantics: a re-set keeps the first insertion position.
        match by_id.iter_mut().find(|e| e.model_id == entry.model_id) {
            Some(slot) => *slot = entry,
            None => by_id.push(entry),
        }
    }
    by_id
}

/// `buildTokscaleModels`: entries → tokscale's `models` map.
pub fn build_tokscale_models(entries: &[CustomPricingEntry]) -> Map<String, Value> {
    let mut models = Map::new();
    for e in entries {
        let mut m = Map::new();
        for (key, v) in [
            (KEY_INPUT, e.input_per_m),
            (KEY_OUTPUT, e.output_per_m),
            (KEY_CACHE_READ, e.cache_read_per_m),
            (KEY_CACHE_WRITE, e.cache_write_per_m),
            (KEY_CACHE_WRITE_1H, e.cache_write_1h_per_m),
        ] {
            if let Some(v) = v {
                m.insert(key.into(), json!(v));
            }
        }
        models.insert(e.model_id.clone(), Value::Object(m));
    }
    models
}

/// Read the effective `custom-pricing.json` `models` map (including entries
/// hand-authored outside the app). Empty when missing or unreadable.
pub fn read_custom_pricing(path: &Path) -> BTreeMap<String, CustomPricingEntry> {
    let Some(models) = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("models").and_then(Value::as_object).cloned())
    else {
        return BTreeMap::new();
    };
    models
        .into_iter()
        .filter_map(|(id, m)| {
            let m = m.as_object()?;
            let get = |k: &str| m.get(k).and_then(Value::as_f64);
            Some((
                id.clone(),
                CustomPricingEntry {
                    model_id: id,
                    input_per_m: get(KEY_INPUT),
                    output_per_m: get(KEY_OUTPUT),
                    cache_read_per_m: get(KEY_CACHE_READ),
                    cache_write_per_m: get(KEY_CACHE_WRITE),
                    cache_write_1h_per_m: get(KEY_CACHE_WRITE_1H),
                },
            ))
        })
        .collect()
}

/// `normalizeCustomPricingSetting` back to the settings shape (unset rates
/// omitted, as `JSON.stringify` drops `undefined`).
pub fn custom_pricing_setting_value(entries: &[CustomPricingEntry]) -> Value {
    Value::Array(
        entries
            .iter()
            .map(|e| {
                let mut m = Map::new();
                m.insert("modelId".into(), json!(e.model_id));
                for (key, v) in [
                    ("inputPerM", e.input_per_m),
                    ("outputPerM", e.output_per_m),
                    ("cacheReadPerM", e.cache_read_per_m),
                    ("cacheWritePerM", e.cache_write_per_m),
                    ("cacheWrite1hPerM", e.cache_write_1h_per_m),
                ] {
                    if let Some(v) = v {
                        m.insert(key.into(), json!(v));
                    }
                }
                Value::Object(m)
            })
            .collect(),
    )
}

/// `customPricingForm.hasUsableBasePrice`: every set rate finite and ≥ 0,
/// and an input or output rate present.
pub fn has_usable_base_price(entry: &CustomPricingEntry) -> bool {
    let rates = [
        entry.input_per_m,
        entry.output_per_m,
        entry.cache_read_per_m,
        entry.cache_write_per_m,
        entry.cache_write_1h_per_m,
    ];
    rates.iter().flatten().all(|v| v.is_finite() && *v >= 0.0)
        && (entry.input_per_m.is_some() || entry.output_per_m.is_some())
}

/// `customPricingForm.upsertOverride`: replace the entry with the same
/// model id in place, else append.
pub fn upsert_override(list: &[CustomPricingEntry], entry: CustomPricingEntry) -> Vec<CustomPricingEntry> {
    let mut out = list.to_vec();
    match out.iter_mut().find(|e| e.model_id == entry.model_id) {
        Some(slot) => *slot = entry,
        None => out.push(entry),
    }
    out
}

/// `customPricingForm.removeOverride`.
pub fn remove_override(list: &[CustomPricingEntry], model_id: &str) -> Vec<CustomPricingEntry> {
    list.iter().filter(|e| e.model_id != model_id).cloned().collect()
}

/// `toPerMillion`: a per-token rate as USD / 1M, six decimals.
pub fn to_per_million(value: Option<f64>) -> Option<f64> {
    let v = value.filter(|v| v.is_finite())?;
    Some(((v * 1e6) * 1e6).round() / 1e6)
}

/// The variable tokscale resolves its config dir from.
pub const CONFIG_DIR_ENV: &str = "TOKSCALE_CONFIG_DIR";
/// The file name tokscale reads overrides from (inside its config dir).
pub const CUSTOM_PRICING_FILE: &str = "custom-pricing.json";
/// The rewrite's own tokscale config dir, under its data dir.
pub const RS_CONFIG_DIR: &str = "rs-tokscale-config";

/// Seed models (the read-only shared file) with the managed ones on top.
/// Other top-level fields of the seed (`provider_overrides`, …) are kept.
pub fn merge_seed(seed: Option<&Value>, managed: &Map<String, Value>) -> Value {
    let mut doc = seed.and_then(Value::as_object).cloned().unwrap_or_default();
    let mut models = doc.get("models").and_then(Value::as_object).cloned().unwrap_or_default();
    for (id, model) in managed {
        models.insert(id.clone(), model.clone());
    }
    doc.insert("models".into(), Value::Object(models));
    Value::Object(doc)
}

/// `applyCustomPricing` for the rewrite. Writes
/// `<data_dir>/rs-tokscale-config/custom-pricing.json` (seeded from
/// `<real_config_dir>/custom-pricing.json`, which is only read) and mirrors
/// the real config dir's other entries as links. `Ok(Some(dir))` is the
/// directory to pass as `TOKSCALE_CONFIG_DIR`; `Ok(None)` when there are no
/// overrides (the rewrite's file is removed and tokscale keeps its own dir).
pub fn apply_rs_custom_pricing(
    setting: &Value,
    data_dir: &Path,
    real_config_dir: &Path,
) -> std::io::Result<Option<PathBuf>> {
    let managed = build_tokscale_models(&normalize_custom_pricing_setting(setting));
    let rs_dir = data_dir.join(RS_CONFIG_DIR);
    let rs_file = rs_dir.join(CUSTOM_PRICING_FILE);
    if managed.is_empty() {
        return match std::fs::remove_file(&rs_file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(None),
        };
    }
    if rs_dir == real_config_dir {
        return Err(std::io::Error::other("rewrite pricing dir equals the tokscale config dir"));
    }
    std::fs::create_dir_all(&rs_dir)?;
    mirror_config_dir(&rs_dir, real_config_dir)?;
    let seed = std::fs::read(real_config_dir.join(CUSTOM_PRICING_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .filter(Value::is_object);
    let doc = merge_seed(seed.as_ref(), &managed);
    let bytes = serde_json::to_vec_pretty(&doc).map_err(std::io::Error::other)?;
    let tmp = rs_dir.join(format!(".{CUSTOM_PRICING_FILE}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, &bytes)?;
    if let Err(e) = std::fs::rename(&tmp, &rs_file) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(Some(rs_dir))
}

/// Link every entry of the real tokscale config dir (except its
/// `custom-pricing.json`) into `rs_dir`, so a redirected tokscale shares the
/// catalogs, caches and locks; `cache/` is created first so catalog
/// downloads land in the shared dir. Dangling links are dropped.
fn mirror_config_dir(rs_dir: &Path, real: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(real.join("cache"))?;
    if let Ok(entries) = std::fs::read_dir(rs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_link = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink());
            if is_link && std::fs::metadata(&path).is_err() {
                let _ = remove_link(&path);
            }
        }
    }
    for entry in std::fs::read_dir(real)?.flatten() {
        let name = entry.file_name();
        if name == CUSTOM_PRICING_FILE || name.to_string_lossy().starts_with(".custom-pricing") {
            continue;
        }
        let link = rs_dir.join(&name);
        if std::fs::symlink_metadata(&link).is_ok() {
            continue;
        }
        let target = entry.path();
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        make_link(&target, &link, is_dir)?;
    }
    Ok(())
}

#[cfg(unix)]
fn make_link(target: &Path, link: &Path, _is_dir: bool) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn make_link(target: &Path, link: &Path, is_dir: bool) -> std::io::Result<()> {
    if is_dir {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

#[cfg(not(any(unix, windows)))]
fn make_link(_: &Path, _: &Path, _: bool) -> std::io::Result<()> {
    Err(std::io::Error::other("links unsupported"))
}

fn remove_link(path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-pricing-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cache")).unwrap();
        dir
    }

    #[test]
    fn backoff_schedule() {
        assert_eq!(next_refresh_delay(0, 0.5), RECHECK);
        assert_eq!(next_refresh_delay(1, 0.0), Duration::from_secs(300));
        assert_eq!(next_refresh_delay(2, 0.0), Duration::from_secs(600));
        assert_eq!(next_refresh_delay(4, 0.0), Duration::from_secs(1800));
        assert_eq!(next_refresh_delay(9, 0.0), Duration::from_secs(1800));
        assert_eq!(next_refresh_delay(1, 1.0), Duration::from_secs(360));
    }

    #[test]
    fn freshness_and_revision() {
        let dir = tmp("fresh");
        let now = 1_797_582_950_000.0;
        assert!(!catalogs_fresh(&dir, now));
        let rev_missing = catalog_revision(&dir);
        for name in CATALOG_FILES {
            std::fs::write(dir.join("cache").join(name), r#"{"timestamp":1797582900,"data":{"m":{}}}"#).unwrap();
        }
        assert!(catalogs_fresh(&dir, now));
        assert!(!catalogs_fresh(&dir, now + 3_600_000.0));
        assert!(!catalogs_fresh(&dir, 1_797_582_000_000.0), "future timestamp");
        assert_ne!(catalog_revision(&dir), rev_missing);
        std::fs::write(dir.join("cache").join(CATALOG_FILES[0]), r#"{"timestamp":1797582900,"da"#).unwrap();
        assert!(!catalogs_fresh(&dir, now), "truncated catalog");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn revision_tracks_custom_pricing() {
        let dir = tmp("rev");
        let custom = dir.join("custom-pricing.json");
        let a = pricing_revision_for(&dir, &custom, None);
        assert_eq!(a, pricing_revision_for(&dir, &custom, None));
        std::fs::write(&custom, r#"{"models":{}}"#).unwrap();
        assert_ne!(a, pricing_revision_for(&dir, &custom, None));
        assert_eq!(a.len(), 64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_refresh_and_lookup_shapes() {
        // Shapes from installed tokscale 4.25.0.
        let s = parse_refresh_output(
            br#"{"sources":[{"source":"litellm","models":5286,"error":null},{"source":"openrouter","models":324,"error":null}]}"#,
        )
        .unwrap();
        assert_eq!(s[0], RefreshSource { source: "litellm".into(), models: 5286, error: None });
        let p = parse_model_pricing(
            br#"{"modelId":"claude-sonnet-4-5","matchedKey":"claude-sonnet-4-5","source":"LiteLLM",
                "pricing":{"inputCostPerToken":3e-6,"outputCostPerToken":0.000015,"cacheReadInputTokenCost":3e-7,"cacheCreationInputTokenCost":3.75e-6}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(p.source, "LiteLLM");
        assert_eq!(p.output_cost_per_token, Some(0.000015));
        assert_eq!(parse_model_pricing(br#"{"error":"Model not found","modelId":"x"}"#).unwrap(), None);
    }

    #[test]
    fn custom_pricing_round_trip() {
        let setting = json!([
            {"modelId": " a ", "inputPerM": 1, "outputPerM": ""},
            {"modelId": "b", "cacheReadPerM": 1},
            {"modelId": "c", "inputPerM": -1},
            {"modelId": "d", "outputPerM": 0, "cacheWrite1hPerM": 2},
            {"modelId": "a", "inputPerM": 3}
        ]);
        let entries = normalize_custom_pricing_setting(&setting);
        assert_eq!(entries.iter().map(|e| e.model_id.as_str()).collect::<Vec<_>>(), ["a", "d"]);
        assert_eq!(entries[0].input_per_m, Some(3.0));
        let models = build_tokscale_models(&entries);
        assert_eq!(models["d"], json!({KEY_OUTPUT: 0.0, KEY_CACHE_WRITE_1H: 2.0}));
        let dir = tmp("custom");
        let path = dir.join("custom-pricing.json");
        std::fs::write(&path, json!({"models": Value::Object(models)}).to_string()).unwrap();
        let read = read_custom_pricing(&path);
        assert_eq!(read["a"].input_per_m, Some(3.0));
        assert_eq!(read["d"].cache_write_1h_per_m, Some(2.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rs_custom_pricing_keeps_the_seed_read_only() {
        let root = tmp("rs-apply");
        let real = root.join("tokscale");
        let data = root.join("data");
        std::fs::create_dir_all(real.join("antigravity-cache")).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let seed = r#"{"models":{"hand":{"input_cost_per_million_tokens":1},"a":{"input_cost_per_million_tokens":9}},"provider_overrides":[]}"#;
        std::fs::write(real.join(CUSTOM_PRICING_FILE), seed).unwrap();
        let setting = json!([{ "modelId": "a", "inputPerM": 2, "outputPerM": 4 }]);
        let dir = apply_rs_custom_pricing(&setting, &data, &real).unwrap().expect("redirect");
        assert_eq!(dir, data.join(RS_CONFIG_DIR));
        assert_eq!(std::fs::read_to_string(real.join(CUSTOM_PRICING_FILE)).unwrap(), seed, "seed untouched");
        let written: Value = serde_json::from_slice(&std::fs::read(dir.join(CUSTOM_PRICING_FILE)).unwrap()).unwrap();
        assert_eq!(written["models"]["a"][KEY_INPUT], json!(2.0));
        assert_eq!(written["models"]["hand"][KEY_INPUT], json!(1));
        assert_eq!(written["provider_overrides"], json!([]));
        assert!(dir.join("antigravity-cache").exists(), "real entries linked");
        assert!(dir.join("cache").exists());
        assert!(real.join("cache").is_dir());
        // A second apply is idempotent; clearing the overrides removes only ours.
        assert!(apply_rs_custom_pricing(&setting, &data, &real).unwrap().is_some());
        assert_eq!(apply_rs_custom_pricing(&json!([]), &data, &real).unwrap(), None);
        assert!(!dir.join(CUSTOM_PRICING_FILE).exists());
        assert_eq!(std::fs::read_to_string(real.join(CUSTOM_PRICING_FILE)).unwrap(), seed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn form_helpers_follow_upstream() {
        let a = CustomPricingEntry { model_id: "a".into(), input_per_m: Some(1.0), ..Default::default() };
        let b = CustomPricingEntry { model_id: "b".into(), output_per_m: Some(0.0), ..Default::default() };
        let list = upsert_override(std::slice::from_ref(&a), b.clone());
        assert_eq!(list.len(), 2);
        let a2 = CustomPricingEntry { input_per_m: Some(3.0), ..a.clone() };
        assert_eq!(upsert_override(&list, a2.clone())[0], a2);
        assert_eq!(remove_override(&list, "a"), vec![b.clone()]);
        assert!(has_usable_base_price(&b));
        assert!(!has_usable_base_price(&CustomPricingEntry {
            model_id: "c".into(),
            cache_read_per_m: Some(1.0),
            ..Default::default()
        }));
        assert!(!has_usable_base_price(&CustomPricingEntry { input_per_m: Some(-1.0), ..a.clone() }));
        assert_eq!(to_per_million(Some(3e-6)), Some(3.0));
        assert_eq!(to_per_million(Some(3.75e-7)), Some(0.375));
        assert_eq!(to_per_million(None), None);
        let value = custom_pricing_setting_value(&[b]);
        assert_eq!(value, json!([{ "modelId": "b", "outputPerM": 0.0 }]));
        assert_eq!(normalize_custom_pricing_setting(&value).len(), 1);
    }
}
