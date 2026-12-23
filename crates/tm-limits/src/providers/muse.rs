//! Muse limits (upstream `src/shared/providers/muse/{account,limits,webLimits}.js`).
//!
//! Two complementary lanes:
//! - `cli` (product `code`): the native `muse usage --json` launcher on
//!   `PATH`/`~/.local/bin`/the Homebrew and system bins, run with stdin
//!   closed, auto-update disabled and a 15 s bound;
//! - `web` (product `web`): a pasted muse.ai Cookie header
//!   (`museWebCookie`, or `TOKEN_MONITOR_MUSE_WEB_COOKIE` /
//!   `MUSE_WEB_COOKIE`) calls the subscription server action, whose id is
//!   discovered from the site's Next.js chunks and cached per runtime.
//!
//! The provider-owned `fetchAccountSlotSnapshot` hands the default web-slot
//! key over between the environment cookie and saved slots; saved slots are
//! dispatched by the generic slot fetcher, web lane only. Web requests go
//! out with `redirect: 'manual'`, so an `auth.muse.ai` login redirect reads
//! as `unauthorized`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{iso_from_ms, now_ms};

use super::group_a_util::{
    first_raw, has_control, is_cookie_pair, merge, raw_setting, status_row, strip_cookie_prefix,
};
use super::helpers::{ProcessSpec, run_process};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::{ProbeError, status_for_http};
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

const ORIGIN: &str = "https://muse.ai";
const ENV_NAMES: &[&str] = &["TOKEN_MONITOR_MUSE_WEB_COOKIE", "MUSE_WEB_COOKIE"];
const ACTION_CACHE_KEY: &str = "muse:web:actionID";
const CLI_TIMEOUT_MS: u64 = 15_000;

/// The Muse provider.
pub struct MuseLimits {
    /// Also look in the Homebrew/system bins (tests turn this off so a real
    /// installation is never run).
    system_dirs: bool,
}

impl Default for MuseLimits {
    fn default() -> Self {
        Self::new()
    }
}

impl MuseLimits {
    pub fn new() -> Self {
        MuseLimits { system_dirs: true }
    }

    /// A provider that only looks on `PATH` and `~/.local/bin` (tests).
    pub fn without_system_dirs() -> Self {
        MuseLimits { system_dirs: false }
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "muse",
            vec![
                AccountSource {
                    id: "cli",
                    kind: SourceKind::Cli,
                    relation: SourceRelation::Complement,
                    products: &["code"],
                },
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Complement,
                    products: &["web"],
                },
            ],
        );
        decl.fields = vec![AccountField::credential("museWebCookie").env_fallback(ENV_NAMES)];
        decl.form_fields = vec![FormField { key: "museWebCookie", required: true, secret: true }];
        decl.status_credential = Some("museWebCookie");
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for MuseLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        // A save-time check validates only the submitted cookie; a saved slot
        // and a web-only snapshot dispatch carry only a web cookie
        // (`accountSlotWebOnly`).
        if ctx.credential_probe
            || ctx.slot.as_ref().is_some_and(|s| s.values.is_some())
            || ctx.fetch_deps.get("accountSlotWebOnly") == Some(&Value::Bool(true))
        {
            return fetch_muse_web_limits(options, ctx).map(|row| vec![row]);
        }
        let has_web = !muse_web_cookie(&ctx.env, &raw_setting(&options.settings, "museWebCookie")).is_empty();
        let cli = fetch_muse_code_limits(ctx, self.system_dirs)?;
        let web = if has_web {
            fetch_muse_web_limits(options, ctx)?
        } else {
            json!({ "provider": "muse", "source": "web", "removed": true })
        };
        // Retire an absent lane so a previous good reading is not retained.
        let code = if cli["status"] == "notConfigured" && has_web {
            json!({ "provider": "muse", "source": "cli", "removed": true })
        } else {
            cli
        };
        Ok(vec![code, web])
    }

    /// `fetchAccountSlotSnapshot`: Muse Web reports no identity, so the
    /// environment cookie and saved slots hand the default slot key over.
    fn fetch_account_slot_snapshot(
        &self,
        options: &ProbeOptions,
        ctx: &ProbeContext,
        collect: &crate::provider::SlotCollect<'_>,
    ) -> Option<Result<Vec<Value>, ProbeError>> {
        Some(muse_account_slot_snapshot(options, ctx, collect, self.system_dirs))
    }
}

/// `defaultWebSlotKey`: the provisional key of the environment cookie.
fn default_web_slot_key() -> String {
    tm_core::limits::util::hash_key(&["muse", "account-slot", "default"])
}

fn muse_account_slot_snapshot(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    collect: &crate::provider::SlotCollect<'_>,
    system_dirs: bool,
) -> Result<Vec<Value>, ProbeError> {
    let previous_web: Vec<&tm_core::limits::LimitProvider> =
        options.previous_limits.iter().filter(|r| r.provider == "muse" && r.source == "web").collect();
    let scoped = options.refresh_scope.as_ref().is_some_and(|s| !s.account_key.is_empty());
    let default_key = default_web_slot_key();
    let web_only = || {
        let mut c = ctx.clone();
        c.fetch_deps = json!({ "accountSlotWebOnly": true });
        c
    };
    let saved = options.settings.get("museAccountSlots").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    if !saved {
        let mut rows = if scoped { collect(options, &web_only())? } else { collect(options, ctx)? };
        if scoped || ctx.cancel.is_cancelled() {
            return Ok(rows);
        }
        let web_index = rows.iter().position(|r| r["source"] == "web");
        let web_ok = web_index.is_some_and(|i| rows[i]["status"] == "ok");
        let web_live = web_index.is_some_and(|i| rows[i]["removed"] != true);
        for old in previous_web.iter().filter(|r| !r.account_key.is_empty()) {
            if old.account_key == default_key && web_live && !web_ok {
                // Keep the failure on the same identity so its last-good windows remain.
                if let Some(i) = web_index {
                    rows[i]["accountKey"] = json!(old.account_key);
                }
            } else {
                let mut removal =
                    json!({ "provider": "muse", "source": "web", "accountKey": old.account_key, "removed": true });
                if old.account_key == default_key && web_ok {
                    removal["replacementAccount"] = json!({ "source": "web" });
                }
                rows.push(removal);
            }
        }
        return Ok(rows);
    }
    let cli = if scoped { None } else { Some(fetch_muse_code_limits(ctx, system_dirs)?) };
    let mut web_options = options.clone();
    web_options.previous_limits.retain(|r| r.source != "cli");
    let mut web = collect(&web_options, &web_only())?;
    if !scoped && !ctx.cancel.is_cancelled() && previous_web.iter().any(|r| r.account_key.is_empty()) {
        match web.iter().position(|r| r["accountKey"] == default_key.as_str() && r["removed"] != true) {
            Some(i) if web[i]["status"] == "ok" => {
                web.push(json!({ "provider": "muse", "source": "web", "removed": true,
                    "replacementAccount": { "accountKey": default_key } }));
            }
            // A successful saved cookie cannot replace the environment cookie's quota.
            Some(i) => web[i]["accountKey"] = json!(""),
            None => {
                if muse_web_cookie(&ctx.env, &raw_setting(&options.settings, "museWebCookie")).is_empty() {
                    web.push(json!({ "provider": "muse", "source": "web", "removed": true }));
                }
            }
        }
    }
    let mut rows: Vec<Value> = cli
        .map(|c| {
            if c["status"] == "notConfigured" {
                json!({ "provider": "muse", "source": "cli", "removed": true })
            } else {
                c
            }
        })
        .into_iter()
        .collect();
    rows.extend(web);
    Ok(rows)
}

// ---------------------------------------------------------------------------
// CLI lane
// ---------------------------------------------------------------------------

/// `existingMuseCli`: the first existing native launcher.
pub fn existing_muse_cli(env: &Env, system_dirs: bool) -> Option<PathBuf> {
    let name = if cfg!(windows) { "muse.exe" } else { "muse" };
    let delimiter = if cfg!(windows) { ';' } else { ':' };
    let path_var = env.get("PATH").or_else(|| env.get("Path")).cloned().unwrap_or_default();
    let mut dirs: Vec<PathBuf> = path_var.split(delimiter).filter(|d| !d.is_empty()).map(PathBuf::from).collect();
    if let Some(home) = env.get("HOME").or_else(|| env.get("USERPROFILE")).filter(|h| !h.is_empty()) {
        dirs.push(Path::new(home).join(".local").join("bin"));
    }
    if system_dirs && !cfg!(windows) {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|f| f.is_absolute() && f.is_file())
}

fn allowance_window(period: Option<&Value>, kind: &str) -> Result<Option<Value>, ProbeError> {
    let period = match period {
        None | Some(Value::Null) => return Ok(None),
        Some(p) => p,
    };
    let pct = period
        .as_object()
        .and_then(|o| o.get("usedPercent"))
        .and_then(|v| v.as_f64().filter(|_| v.is_number()))
        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
        .ok_or_else(|| ProbeError::unavailable("Invalid Muse allowance period"))?;
    let mut window = json!({ "kind": kind, "productId": "code", "label": if kind == "weekly" { "Weekly" } else { "Session" }, "usedPercent": pct });
    match period.get("resetsAtMs") {
        None | Some(Value::Null) => {}
        Some(v) => {
            let ms = v.as_f64().filter(|m| m.is_finite() && *m > 0.0 && *m <= 8.64e15);
            let ms = ms.ok_or_else(|| ProbeError::unavailable("Invalid Muse reset time"))?;
            window["resetsAt"] = json!(iso_from_ms(ms as i64));
            window["boundaryKind"] = json!("reset");
        }
    }
    match period.get("windowDurationMins") {
        None | Some(Value::Null) => {}
        Some(v) => {
            let d = v.as_f64().filter(|d| d.is_finite() && *d > 0.0);
            window["windowMinutes"] = json!(d.ok_or_else(|| ProbeError::unavailable("Invalid Muse window duration"))?);
        }
    }
    Ok(Some(window))
}

/// The parsed CLI reading.
#[derive(Debug, Clone, PartialEq)]
pub struct MuseUsage {
    pub windows: Vec<Value>,
    pub plan_label: String,
    pub as_of_ms: Option<f64>,
}

/// `parseMuseUsage`.
pub fn parse_muse_usage(text: &str) -> Result<MuseUsage, ProbeError> {
    let data: Value = serde_json::from_str(text).map_err(|_| ProbeError::parse("Invalid Muse usage JSON"))?;
    let Some(allowance) = data
        .as_object()
        .filter(|o| o.get("schemaVersion").and_then(Value::as_f64) == Some(1.0))
        .and_then(|o| o.get("allowance"))
    else {
        return Err(ProbeError::unavailable("Unsupported Muse usage schema"));
    };
    // Null is not a zero reading.
    if allowance.is_null() {
        return Ok(MuseUsage { windows: Vec::new(), plan_label: String::new(), as_of_ms: None });
    }
    if !allowance.is_object() {
        return Err(ProbeError::unavailable("Invalid Muse allowance"));
    }
    let windows: Vec<Value> =
        [allowance_window(allowance.get("window"), "session")?, allowance_window(allowance.get("weekly"), "weekly")?]
            .into_iter()
            .flatten()
            .collect();
    let plan_label = allowance.get("tier").and_then(Value::as_str).unwrap_or("").to_string();
    let as_of_ms = match allowance.get("asOfMs") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_f64()
                .filter(|m| m.is_finite() && *m > 0.0)
                .ok_or_else(|| ProbeError::unavailable("Invalid Muse observation time"))?,
        ),
    };
    Ok(MuseUsage { windows, plan_label, as_of_ms })
}

/// `runMuseUsageCli`.
fn run_muse_usage_cli(command: &Path, ctx: &ProbeContext) -> Result<String, ProbeError> {
    let mut env = crate::cli_env::resolve_limits_cli_env(&ctx.env, &ctx.cancel)?;
    env.insert("MUSE_NO_AUTO_UPDATE".into(), "1".into());
    let command_text = command.to_string_lossy().into_owned();
    let tmp = std::env::temp_dir();
    let spec = ProcessSpec {
        command: &command_text,
        args: vec!["usage".into(), "--json".into()],
        env,
        // Quota polling must not load a project's configuration.
        cwd: Some(&tmp),
        timeout: Duration::from_millis(CLI_TIMEOUT_MS),
        max_output: 256 * 1024,
    };
    let output = run_process(&spec, &ctx.cancel)?;
    if output.success() {
        return Ok(output.stdout);
    }
    let stderr = output.stderr.to_lowercase();
    if let Some(at) = stderr.find("not logged in: run ") {
        let rest = stderr[at + 19..].trim_start_matches(['`', '\'']);
        if rest.starts_with("muse login") {
            return Err(ProbeError::unauthorized("Sign in with muse login"));
        }
    }
    Err(ProbeError::unavailable("muse usage failed"))
}

/// `fetchMuseCodeLimits`.
pub fn fetch_muse_code_limits(ctx: &ProbeContext, system_dirs: bool) -> Result<Value, ProbeError> {
    let now = now_ms();
    let base = json!({ "source": "cli", "updatedAt": iso_from_ms(now) });
    let Some(command) = existing_muse_cli(&ctx.env, system_dirs) else {
        return Ok(status_row("muse", LimitStatus::NotConfigured, base));
    };
    match run_muse_usage_cli(&command, ctx).and_then(|text| parse_muse_usage(&text)) {
        Ok(usage) => {
            let updated = usage.as_of_ms.map_or(now, |a| (a as i64).min(now));
            let status = if usage.windows.is_empty() { LimitStatus::Unavailable } else { LimitStatus::Ok };
            // The CLI exposes no stable account id; do not invent one.
            let mut row = status_row("muse", status, json!({ "source": "cli" }));
            merge(
                &mut row,
                json!({ "windows": usage.windows, "planLabel": usage.plan_label, "updatedAt": iso_from_ms(updated) }),
            );
            Ok(row)
        }
        Err(e) if e.is_abort() => Err(e),
        Err(e) => Ok(status_row("muse", e.provider_status(), base)),
    }
}

// ---------------------------------------------------------------------------
// Web lane (`webLimits.js`)
// ---------------------------------------------------------------------------

/// `normalizeMuseWebCookieHeader`.
pub fn normalize_muse_web_cookie_header(value: &str) -> String {
    if has_control(value) {
        return String::new();
    }
    let pairs: Vec<&str> = strip_cookie_prefix(value.trim()).split(';').map(str::trim).collect();
    if pairs.iter().any(|p| !is_cookie_pair(p)) {
        return String::new();
    }
    pairs.join("; ")
}

/// `museWebCookie(env, options)`.
pub fn muse_web_cookie(env: &Env, setting: &str) -> String {
    normalize_muse_web_cookie_header(&first_raw(setting, env, ENV_NAMES))
}

fn invalid_response() -> ProbeError {
    ProbeError::unavailable("Muse subscription response changed")
}

/// `\(([^()]+ tokens left)\)`.
fn tokens_left(label: Option<&Value>) -> String {
    let Some(text) = label.and_then(Value::as_str) else { return String::new() };
    let mut from = 0;
    while let Some(open) = text[from..].find('(').map(|i| from + i) {
        let inner_end = text[open + 1..].find([')', '(']).map(|i| open + 1 + i);
        if let Some(end) = inner_end
            && text.as_bytes()[end] == b')'
        {
            let inner = &text[open + 1..end];
            if inner.len() > " tokens left".len() && inner.ends_with(" tokens left") {
                return inner.to_string();
            }
        }
        from = open + 1;
    }
    String::new()
}

/// `parseMuseWebSubscription`: `(planLabel, windows)`.
pub fn parse_muse_web_subscription(text: &str) -> Result<(String, Vec<Value>), ProbeError> {
    let mut sub: Option<Value> = None;
    for line in text.split('\n') {
        let hex = line.bytes().take_while(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c)).count();
        if hex == 0 || line.as_bytes().get(hex) != Some(&b':') {
            continue;
        }
        let body = line[hex + 1..].trim_end();
        if !body.starts_with('{') || !body.ends_with('}') {
            continue;
        }
        if let Ok(row) = serde_json::from_str::<Value>(body)
            && row.get("success") == Some(&Value::Bool(true))
        {
            sub = Some(row.get("subscription").cloned().unwrap_or(Value::Null));
        }
    }
    let sub = sub.unwrap_or(Value::Null);
    let percent = sub
        .pointer("/usage/percentUsed")
        .filter(|v| v.is_number())
        .and_then(Value::as_f64)
        .filter(|p| p.is_finite() && *p >= 0.0)
        .ok_or_else(invalid_response)?;
    let resets = sub
        .pointer("/usage/resetsAt")
        .filter(|v| v.is_number())
        .and_then(Value::as_f64)
        .filter(|r| *r > 0.0 && r * 1000.0 <= 8.64e15)
        .ok_or_else(invalid_response)?;
    let mut windows = vec![json!({
        "productId": "web", "kind": "weekly", "label": "Weekly", "usedPercent": percent, "windowMinutes": 10080,
        "resetsAt": iso_from_ms((resets * 1000.0) as i64), "resetDescription": tokens_left(sub.get("usageRowValueLabel"))
    })];
    // Top-ups are micro-dollars, not tokens or part of the weekly quota.
    let num = |k: &str| sub.get(k).and_then(Value::as_f64).filter(|v| v.is_finite());
    if let (Some(balance), Some(total)) = (num("topupBalance"), num("topupTotal"))
        && balance >= 0.0
        && total > 0.0
    {
        windows.push(json!({
            "productId": "web", "kind": "billing", "metric": "credits", "label": "Additional balance",
            "remaining": balance / 1e6, "currency": "USD", "showMeter": false,
            "resetDescription": tokens_left(sub.get("topupRowValueLabel"))
        }));
    }
    let plan = sub.pointer("/tier/name").and_then(Value::as_str).unwrap_or("").to_string();
    Ok((plan, windows))
}

fn is_chunk_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'~' | b'.' | b'-')
}

/// `chunkPaths`: unique `/_next/static/[immutable/]chunks/*.js` paths.
pub fn chunk_paths(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find("static/").map(|i| from + i) {
        from = at + 1;
        let mut p = at + 7;
        if text[p..].starts_with("immutable/") {
            p += 10;
        }
        if !text[p..].starts_with("chunks/") {
            continue;
        }
        let name_start = p + 7;
        let mut end = name_start;
        while end < bytes.len() && is_chunk_char(bytes[end]) {
            end += 1;
        }
        // Greedy `[\w~.-]+\.js`: the last `.js` in the run with a name before it.
        let run = &text[name_start..end];
        let Some(js) = run.rfind(".js").filter(|i| *i > 0) else { continue };
        let path = format!("/_next/{}", &text[at..name_start + js + 3]);
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

fn word_run(bytes: &[u8], at: usize) -> usize {
    bytes[at..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'_').count()
}

/// `\.A\((\d+)\)\.then\(\(\{[^}]*Settings`: the settings module id.
fn settings_module_id(text: &str) -> Option<String> {
    let mut from = 0;
    while let Some(at) = text[from..].find(".A(").map(|i| from + i) {
        from = at + 1;
        let digits_start = at + 3;
        let digits = text[digits_start..].bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            continue;
        }
        let rest = &text[digits_start + digits..];
        let Some(body) = rest.strip_prefix(").then(({") else { continue };
        let scope = body.find('}').map_or(body, |i| &body[..i]);
        if scope.contains("Settings") {
            return Some(text[digits_start..digits_start + digits].to_string());
        }
    }
    None
}

/// `[,{\[]ID,\w+=>\{\w+\.v\(\w+=>Promise\.all\(\[([^\]]*)`: the loader's chunk list.
fn settings_loader(text: &str, id: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let needle = format!("{id},");
    let mut from = 0;
    while let Some(at) = text[from..].find(&needle).map(|i| from + i) {
        from = at + 1;
        if at == 0 || !matches!(bytes[at - 1], b',' | b'{' | b'[') {
            continue;
        }
        let mut p = at + needle.len();
        let step = |p: &mut usize, lit: &str| -> bool {
            let n = word_run(bytes, *p);
            if n == 0 || !text[*p + n..].starts_with(lit) {
                return false;
            }
            *p += n + lit.len();
            true
        };
        if step(&mut p, "=>{") && step(&mut p, ".v(") && step(&mut p, "=>Promise.all([") {
            let end = text[p..].find(']').map_or(text.len(), |i| p + i);
            return Some(text[p..end].to_string());
        }
    }
    None
}

/// `"([0-9a-f]{40,})",[^"]{0,200}"fetchSubscriptionAction"`.
fn subscription_action_id(body: &str) -> Option<String> {
    let bytes = body.as_bytes();
    for (i, _) in body.match_indices('"') {
        let start = i + 1;
        let n = bytes[start..].iter().take_while(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c)).count();
        if n < 40 || !body[start + n..].starts_with("\",") {
            continue;
        }
        let after = start + n + 2;
        let gap = bytes[after..].iter().take(201).take_while(|c| **c != b'"').count();
        if gap <= 200 && body[after + gap..].starts_with("\"fetchSubscriptionAction\"") {
            return Some(body[start..start + n].to_string());
        }
    }
    None
}

struct WebResponse {
    status: u16,
    text: String,
}

fn web_request(ctx: &ProbeContext, request: Request, with_cookie: bool) -> Result<WebResponse, ProbeError> {
    let response = ctx.http.send(request.header("User-Agent", BROWSER_USER_AGENT).manual_redirect())?;
    let location = response.header("location").unwrap_or("");
    if with_cookie
        && (response.status == 401 || response.status == 403 || location.starts_with("https://auth.muse.ai/"))
    {
        let challenge = response.header("cf-mitigated") == Some("challenge");
        let status = if challenge { LimitStatus::Unavailable } else { LimitStatus::Unauthorized };
        return Err(ProbeError::new(status, "Muse session rejected").with_http_status(response.status));
    }
    Ok(WebResponse { status: response.status, text: response.text() })
}

fn fetch_chunks(ctx: &ProbeContext, paths: &[String]) -> Result<Vec<String>, ProbeError> {
    let mut out = Vec::new();
    for path in paths {
        let request = Request::get(format!("{ORIGIN}{path}")).header("Accept", "*/*");
        match web_request(ctx, request, false) {
            Ok(r) if r.status == 200 => out.push(r.text),
            Ok(_) => out.push(String::new()),
            Err(e) if e.is_abort() => return Err(e),
            Err(_) => {
                ctx.cancel.check()?;
                out.push(String::new());
            }
        }
    }
    Ok(out)
}

fn discover_action(ctx: &ProbeContext, cookie: &str) -> Result<String, ProbeError> {
    let page = web_request(
        ctx,
        Request::get(format!("{ORIGIN}/")).header("Cookie", cookie).header("Accept", "text/html"),
        true,
    )?;
    if page.status != 200 {
        return Err(ProbeError::new(status_for_http(page.status), "Muse page unavailable"));
    }
    let paths: Vec<String> = chunk_paths(&page.text).into_iter().take(96).collect();
    let mut text = String::new();
    for batch in paths.chunks(8) {
        text.push('\n');
        text.push_str(&fetch_chunks(ctx, batch)?.join("\n"));
        if text.len() > 8 * 1024 * 1024 {
            return Err(invalid_response());
        }
        let Some(loader) = settings_module_id(&text).and_then(|id| settings_loader(&text, &id)) else { continue };
        let settings: Vec<String> = chunk_paths(&loader).into_iter().take(32).collect();
        for group in settings.chunks(8) {
            for body in fetch_chunks(ctx, group)? {
                if let Some(id) = subscription_action_id(&body) {
                    return Ok(id);
                }
            }
        }
        break;
    }
    Err(invalid_response())
}

fn post_action(ctx: &ProbeContext, cookie: &str, id: &str) -> Result<WebResponse, ProbeError> {
    let request = Request::post(format!("{ORIGIN}/"))
        .header("Cookie", cookie)
        .header("Accept", "text/x-component")
        .header("Content-Type", "text/plain;charset=UTF-8")
        .header("Next-Action", id)
        .header("Origin", ORIGIN)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .body(br#"[{"includeAgreement":true}]"#.to_vec());
    web_request(ctx, request, true)
}

/// `fetchMuseWebLimits`.
pub fn fetch_muse_web_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Value, ProbeError> {
    let base = json!({ "source": "web", "accountLabel": "Muse (Meta)" });
    let cookie = muse_web_cookie(&ctx.env, &raw_setting(&options.settings, "museWebCookie"));
    if cookie.is_empty() {
        return Ok(status_row("muse", LimitStatus::NotConfigured, base));
    }
    let state = &ctx.runtime_state;
    let result = (|| -> Result<(String, Vec<Value>), ProbeError> {
        let stale = |r: &WebResponse| [400, 404, 409].contains(&r.status);
        let mut action = state.get(ACTION_CACHE_KEY).and_then(|v| v.as_str().map(str::to_string));
        let mut response = match &action {
            Some(id) => Some(post_action(ctx, &cookie, id)?),
            None => None,
        };
        if response.as_ref().is_none_or(stale) {
            state.remove(ACTION_CACHE_KEY);
            let id = discover_action(ctx, &cookie)?;
            let r = post_action(ctx, &cookie, &id)?;
            if stale(&r) {
                return Err(invalid_response());
            }
            action = Some(id);
            response = Some(r);
        }
        let response = response.ok_or_else(invalid_response)?;
        if response.status != 200 {
            return Err(ProbeError::new(status_for_http(response.status), "Muse subscription unavailable"));
        }
        let parsed = parse_muse_web_subscription(&response.text)?;
        ctx.cancel.check()?;
        if let Some(id) = action {
            state.set(ACTION_CACHE_KEY, json!(id));
        }
        Ok(parsed)
    })();
    match result {
        Ok((plan, windows)) => {
            let mut row = base;
            merge(&mut row, json!({ "planLabel": plan, "windows": windows }));
            Ok(status_row("muse", LimitStatus::Ok, row))
        }
        Err(e) if e.is_abort() => Err(e),
        Err(e) => {
            let status = match e.provider_status() {
                s @ (LimitStatus::Unauthorized | LimitStatus::SourceRateLimited) => s,
                _ => LimitStatus::Unavailable,
            };
            Ok(status_row("muse", status, base))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::normalize_limit_provider;

    const ACTION_ID: &str = "40b8543b16fd341fb0eabb78dda06647b09e0e8472";
    const COOKIE: &str = "hatch_sess=fixture";

    fn free() -> String {
        concat!(
            "0:{\"a\":\"$@1\",\"q\":\"\",\"i\":false}\n",
            "1:{\"success\":true,\"subscription\":{\"subscriptionType\":\"FREE\",\"tier\":{\"tierId\":\"hatch_free\",\"name\":\"Muse 免費版\",\"tierCode\":\"HATCH_FREE\",\"isPaid\":false,\"rank\":0},\"usage\":{\"state\":\"METERED\",\"percentUsed\":4,\"resetsAt\":1797471379,\"quotaStatus\":\"SUFFICIENT\"},\"usageRowValueLabel\":\"已使用 4%\",\"topupBalance\":120000000,\"topupTotal\":120000000,\"topupRowValueLabel\":\"已使用 0%（剩餘 30 億個符元）\"}}\n"
        )
        .to_string()
    }
    fn paid() -> String {
        let row: Value = serde_json::from_str(free().lines().nth(1).unwrap().strip_prefix("1:").unwrap()).unwrap();
        let mut row = row;
        let sub = &mut row["subscription"];
        sub["usageRowValueLabel"] = json!("3% used (2.8B tokens left)");
        sub["topupBalance"] = json!(60000000);
        sub["topupTotal"] = json!(80000000);
        sub["topupRowValueLabel"] = json!("25% used (1.5B tokens left)");
        sub["tier"] = json!({ "name": "Maximum", "isPaid": true });
        sub["usage"]["percentUsed"] = json!(3);
        format!("0:{{}}\n1:{row}\n")
    }
    fn layout(f: &FixtureTransport, dir: &str) {
        let ok = |body: String| Ok(Response::new(200, Vec::new(), body.into_bytes()));
        f.respond(&format!("{ORIGIN}/_next/static/{dir}/app.js"), ok("e.A(434304).then(({preloadHatchSettingsData:e})=>e({queryClient:eh,viewerId:ev,gateway:ey,billingEligible:n,confidentialVm:r})).catch(()=>{})".into()));
        f.respond(&format!("{ORIGIN}/_next/static/{dir}/loader.js"), ok(format!("}},434304,s=>{{s.v(t=>Promise.all([\"static/{dir}/settings.js\"].map(t=>s.l(t))).then(()=>t(333613)))}}")));
        f.respond(&format!("{ORIGIN}/_next/static/{dir}/settings.js"), ok(format!("\"use strict\";var t=e.i(395551);let n=(0,t.createServerReference)(\"{ACTION_ID}\",t.callServer,void 0,t.findSourceMapURL,\"fetchSubscriptionAction\");")));
    }
    fn web_ctx(f: &Arc<FixtureTransport>) -> ProbeContext {
        ProbeContext::for_test(Env::new(), f.clone())
    }
    fn options() -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings.insert("museWebCookie".into(), json!(COOKIE));
        o
    }
    fn page(dir: &str) -> Result<Response, ProbeError> {
        Ok(Response::new(200, Vec::new(), format!("<script src=\"/_next/static/{dir}/app.js\"></script><script src=\"/_next/static/{dir}/loader.js\"></script>").into_bytes()))
    }

    #[test]
    fn cookie_and_subscription_parsing() {
        assert_eq!(
            normalize_muse_web_cookie_header("Cookie: hatch_sess=fixture; other=value"),
            "hatch_sess=fixture; other=value"
        );
        for v in ["bare-token", "curl https://muse.ai", "a=b\r\nx=y", "=value", "a=b; broken"] {
            assert_eq!(normalize_muse_web_cookie_header(v), "");
        }
        let (plan, w) = parse_muse_web_subscription(&free()).unwrap();
        assert_eq!(plan, "Muse 免費版");
        assert_eq!(w[0]["usedPercent"], 4.0);
        assert_eq!(w[0]["resetsAt"], iso_from_ms(1797471379000));
        assert_eq!(w[0]["resetDescription"], "");
        assert_eq!(w[1]["remaining"], 120.0);
        let (plan, w) = parse_muse_web_subscription(&paid()).unwrap();
        assert_eq!(plan, "Maximum");
        assert_eq!(w[0]["resetDescription"], "2.8B tokens left");
        assert_eq!((w[1]["remaining"].as_f64(), w[1]["currency"].as_str()), (Some(60.0), Some("USD")));
        let no_topup = free().replace(
            "\"topupBalance\":120000000,\"topupTotal\":120000000",
            "\"topupBalance\":null,\"topupTotal\":null",
        );
        assert_eq!(parse_muse_web_subscription(&no_topup).unwrap().1.len(), 1);
        for text in [
            "1:{\"success\":false}".to_string(),
            free().replace("\"percentUsed\":4", "\"percentUsed\":null"),
            free().replace("1797471379", "\"invalid\""),
        ] {
            assert!(parse_muse_web_subscription(&text).is_err());
        }
    }

    #[test]
    fn discovery_caches_and_rediscovers() {
        for (dir, stored) in
            [("chunks", None), ("immutable/chunks", Some("40aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"))]
        {
            let f = FixtureTransport::new();
            layout(&f, dir);
            let root = format!("{ORIGIN}/");
            if stored.is_some() {
                f.respond(&root, Ok(Response::new(404, Vec::new(), b"Server action not found.".to_vec())));
            }
            f.respond(&root, page(dir));
            f.respond(&root, Ok(Response::new(200, Vec::new(), free().into_bytes())));
            let ctx = web_ctx(&f);
            if let Some(s) = stored {
                ctx.runtime_state.set(ACTION_CACHE_KEY, json!(s));
            }
            let row = normalize_limit_provider(&fetch_muse_web_limits(&options(), &ctx).unwrap()).unwrap();
            assert_eq!(row.status, LimitStatus::Ok, "{dir}");
            assert_eq!(row.account_key, "");
            assert_eq!(row.windows[0].used_percent, Some(4.0));
            assert_eq!(ctx.runtime_state.get(ACTION_CACHE_KEY), Some(json!(ACTION_ID)));
            {
                let reqs = f.requests.lock().unwrap();
                for r in reqs.iter() {
                    let has_cookie = r.headers.iter().any(|(k, _)| k == "Cookie");
                    assert_eq!(has_cookie, !r.url.contains("/_next/"));
                }
                let posts: Vec<&Request> = reqs.iter().filter(|r| r.method == reqwest::Method::POST).collect();
                assert_eq!(posts.len(), if stored.is_some() { 2 } else { 1 });
                assert_eq!(
                    posts.last().unwrap().headers.iter().find(|(k, _)| k == "Next-Action").unwrap().1,
                    ACTION_ID
                );
            }
            f.requests.lock().unwrap().clear();
            assert_eq!(fetch_muse_web_limits(&options(), &ctx).unwrap()["status"], "ok");
            assert_eq!(f.requests.lock().unwrap().len(), 1);
        }
        let ctx = web_ctx(&FixtureTransport::new());
        assert_eq!(fetch_muse_web_limits(&ProbeOptions::default(), &ctx).unwrap()["status"], "notConfigured");
    }

    #[test]
    fn login_redirect_is_unauthorized() {
        let f = FixtureTransport::new();
        let login = vec![("Location".to_string(), "https://auth.muse.ai/login?next=/".to_string())];
        f.respond(&format!("{ORIGIN}/"), Ok(Response::new(307, login, Vec::new())));
        let ctx = web_ctx(&f);
        assert_eq!(fetch_muse_web_limits(&options(), &ctx).unwrap()["status"], "unauthorized");
        assert!(f.requests.lock().unwrap().iter().all(|r| r.redirect == crate::http::Redirect::Manual));
    }

    #[test]
    fn cli_usage_parsing() {
        let reset = 1_793_059_200_000_i64;
        let text = json!({ "schemaVersion": 1, "allowance": { "tier": "Power Usage",
            "window": { "usedPercent": 25, "windowDurationMins": 300, "resetsAtMs": reset },
            "weekly": { "usedPercent": 80, "resetsAtMs": reset + 6 * 86_400_000 } } })
        .to_string();
        let usage = parse_muse_usage(&text).unwrap();
        assert_eq!(usage.plan_label, "Power Usage");
        assert_eq!(usage.windows[0]["windowMinutes"], 300.0);
        assert_eq!(usage.windows[0]["resetsAt"], iso_from_ms(reset));
        assert_eq!(usage.windows[1]["label"], "Weekly");
        assert!(
            parse_muse_usage(&json!({ "schemaVersion": 1, "allowance": null }).to_string()).unwrap().windows.is_empty()
        );
        for bad in [
            json!({ "schemaVersion": 2, "allowance": null }),
            json!({ "schemaVersion": 1 }),
            json!({ "schemaVersion": 1, "allowance": { "window": { "usedPercent": 101 } } }),
            json!({ "schemaVersion": 1, "allowance": { "window": { "usedPercent": 5, "resetsAtMs": -1 } } }),
            json!({ "schemaVersion": 1, "allowance": { "asOfMs": "x" } }),
        ] {
            assert!(parse_muse_usage(&bad.to_string()).is_err(), "{bad}");
        }
        assert!(parse_muse_usage("not json").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn slot_snapshot_keeps_the_default_web_key_on_failure() {
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let previous = tm_core::limits::normalize_limit_provider(&json!({ "provider": "muse", "source": "web",
            "accountKey": default_web_slot_key(), "status": "ok", "windows": [] }))
        .unwrap();
        let o = ProbeOptions { previous_limits: vec![previous], ..Default::default() };
        let failing = |_: &ProbeOptions, _: &ProbeContext| {
            Ok(vec![
                json!({ "provider": "muse", "source": "cli", "status": "notConfigured", "windows": [] }),
                json!({ "provider": "muse", "source": "web", "status": "unauthorized", "windows": [] }),
            ])
        };
        let rows = MuseLimits::without_system_dirs().fetch_account_slot_snapshot(&o, &ctx, &failing).unwrap().unwrap();
        assert_eq!(rows[1]["accountKey"], default_web_slot_key());
        let healthy = |_: &ProbeOptions, _: &ProbeContext| {
            Ok(vec![json!({ "provider": "muse", "source": "web", "status": "ok", "windows": [] })])
        };
        let rows = MuseLimits::without_system_dirs().fetch_account_slot_snapshot(&o, &ctx, &healthy).unwrap().unwrap();
        assert_eq!(rows[1]["removed"], true);
        assert_eq!(rows[1]["replacementAccount"], json!({ "source": "web" }));
        // Saved slots: the slots read web only.
        let mut o = ProbeOptions::default();
        o.settings.insert("museAccountSlots".into(), json!([{ "id": "a" }]));
        o.refresh_scope = Some(tm_core::limits::RefreshScope {
            account_key: "k".into(),
            ..tm_core::limits::RefreshScope::provider("muse")
        });
        let web_only = |_: &ProbeOptions, c: &ProbeContext| {
            assert_eq!(c.fetch_deps["accountSlotWebOnly"], true);
            Ok(vec![json!({ "provider": "muse", "source": "web", "accountKey": "k", "status": "ok", "windows": [] })])
        };
        let rows = MuseLimits::without_system_dirs().fetch_account_slot_snapshot(&o, &ctx, &web_only).unwrap().unwrap();
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn cli_lane_runs_the_launcher() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tm-muse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let env_for = |path: &Path| -> Env {
            [("PATH".to_string(), path.display().to_string()), ("HOME".to_string(), dir.display().to_string())].into()
        };
        let p = MuseLimits::without_system_dirs();
        let ctx = ProbeContext::for_test(env_for(&dir), FixtureTransport::new());
        let rows = p.fetch(&ProbeOptions::default(), &ctx).unwrap();
        assert_eq!(rows[0]["status"], "notConfigured");
        assert_eq!(rows[1]["removed"], true);
        let script = dir.join("muse");
        let body = r#"#!/bin/sh
[ "$1 $2 $MUSE_NO_AUTO_UPDATE" = "usage --json 1" ] || exit 3
echo '{"schemaVersion":1,"allowance":{"tier":"Pro","window":{"usedPercent":10},"asOfMs":1000}}'
"#;
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let rows = p.fetch(&ProbeOptions::default(), &ctx).unwrap();
        let row = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((row.status, row.source.as_str(), row.plan_label.as_str()), (LimitStatus::Ok, "cli", "Pro"));
        assert_eq!(row.updated_at.as_deref(), Some("1970-01-01T00:00:01.000Z"));
        std::fs::write(&script, "#!/bin/sh\necho 'Error: not logged in: run `muse login`' >&2\nexit 1\n").unwrap();
        assert_eq!(p.fetch(&ProbeOptions::default(), &ctx).unwrap()[0]["status"], "unauthorized");
        // With a web cookie, an absent CLI is retired instead of reported.
        std::fs::remove_file(&script).unwrap();
        let rows = p.fetch(&options(), &ProbeContext::for_test(env_for(&dir), FixtureTransport::new())).unwrap();
        assert_eq!((rows[0]["removed"].as_bool(), rows[1]["status"].as_str()), (Some(true), Some("unavailable")));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(declaration().validate().is_ok());
    }
}
