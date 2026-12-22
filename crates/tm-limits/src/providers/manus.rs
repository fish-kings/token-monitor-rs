//! Manus limits (upstream `src/shared/providers/manus/{account,limits,desktop}.js`).
//!
//! Two alternative lanes reading one Connect RPC
//! (`user.v1.UserService/GetAvailableCredits`):
//! - `web`: a pasted session JWT or `session_id` cookie (`manusSessionToken`,
//!   or `TOKEN_MONITOR_MANUS_SESSION_TOKEN` / `MANUS_SESSION_TOKEN` /
//!   `MANUS_COOKIE`);
//! - `local`: the signed-in Manus desktop app's `session_id` cookie for
//!   `api.manus.im`, read read-only from its Chromium cookie store (Windows:
//!   from a private snapshot copy). Nothing is written back.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{Map, Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, normalize_iso, number_or_null};

use super::group_a_util::{base64url_decode, has_control, merge, raw_setting, status_row, strip_cookie_prefix};
use super::helpers;
use crate::Env;
use crate::account_slots::DiscoveredAccount;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const MANUS_CREDITS_URL: &str = "https://api.manus.im/user.v1.UserService/GetAvailableCredits";
const ENV_NAMES: &[&str] = &["TOKEN_MONITOR_MANUS_SESSION_TOKEN", "MANUS_SESSION_TOKEN", "MANUS_COOKIE"];
const COOKIE_HOST: &str = "api.manus.im";
const COOKIE_NAME: &str = "session_id";
const CREDIT_FIELDS: [&str; 6] =
    ["totalCredits", "freeCredits", "refreshCredits", "maxRefreshCredits", "proMonthlyCredits", "periodicCredits"];

/// The Manus provider.
#[derive(Default)]
pub struct ManusLimits {
    /// Cookie store candidates in place of the platform's (tests).
    candidates: Option<Vec<PathBuf>>,
}

impl ManusLimits {
    pub fn new() -> Self {
        ManusLimits { candidates: None }
    }

    /// A provider reading the desktop session from `candidates` (tests).
    pub fn with_candidates(candidates: Vec<PathBuf>) -> Self {
        ManusLimits { candidates: Some(candidates) }
    }

    fn candidates(&self, env: &Env) -> Vec<PathBuf> {
        self.candidates.clone().unwrap_or_else(|| manus_desktop_cookie_candidates(env))
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "manus",
            vec![
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Alternative,
                    products: &["manus"],
                },
                AccountSource {
                    id: "local",
                    kind: SourceKind::Desktop,
                    relation: SourceRelation::Alternative,
                    products: &["manus"],
                },
            ],
        );
        decl.fields = vec![AccountField::credential("manusSessionToken").env_fallback(ENV_NAMES)];
        decl.form_fields = vec![FormField { key: "manusSessionToken", required: true, secret: true }];
        decl.status_credential = Some("manusSessionToken");
        decl.account_slots = true;
        decl.discovered_accounts = true;
        decl
    })
}

impl LimitsProvider for ManusLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        let candidates = self.candidates(&ctx.env);
        fetch_manus_limits(options, ctx, &|| read_manus_desktop_session(&candidates)).map(|row| vec![row])
    }

    /// `discoverAccountSlots`: the signed-in desktop app's session.
    fn discovered_accounts(&self, env: &Env, _ctx: &ProbeContext) -> Result<Vec<DiscoveredAccount>, ProbeError> {
        match read_manus_desktop_session(&self.candidates(env)) {
            Ok(session) => Ok(vec![DiscoveredAccount {
                values: [("manusSessionToken".to_string(), session.token.clone())].into(),
                source_name: "Manus".into(),
                account_key: hash_key(&[
                    "manus",
                    if session.user_id.is_empty() { &session.token } else { &session.user_id },
                ]),
                account_email: session.email,
                fetch_deps: json!({ "accountSource": "local" }),
                ..Default::default()
            }]),
            Err(e) if e.provider_status() == LimitStatus::NotConfigured => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }
}

/// `manusDesktopCookieCandidates`.
pub fn manus_desktop_cookie_candidates(env: &Env) -> Vec<PathBuf> {
    let Some(home) = helpers::home_dir(env) else { return Vec::new() };
    match helpers::platform() {
        "darwin" => vec![home.join("Library").join("Application Support").join("Manus").join("Cookies")],
        "win32" => {
            let app_data = helpers::env_text(env, "APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData").join("Roaming"));
            let local = helpers::env_text(env, "LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData").join("Local"));
            vec![
                local
                    .join("Packages")
                    .join("ManusAI.Manus_vajzd2mq3s8wj")
                    .join("LocalCache")
                    .join("Roaming")
                    .join("Manus")
                    .join("Network")
                    .join("Cookies"),
                app_data.join("Manus").join("Network").join("Cookies"),
            ]
        }
        // No official Linux desktop client.
        _ => Vec::new(),
    }
}

/// `SESSION_TOKEN_PATTERN`: a three-segment base64url JWT.
pub fn is_session_token(token: &str) -> bool {
    let parts: Vec<&str> = token.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'))
}

/// `manusSessionClaims`: the decoded JWT payload object (or empty).
pub fn manus_session_claims(token: &str) -> Map<String, Value> {
    let Some(payload) = token.split('.').nth(1).filter(|p| !p.is_empty()) else { return Map::new() };
    match serde_json::from_slice::<Value>(&base64url_decode(payload)) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

/// A desktop (or supplied) session.
#[derive(Debug, Clone, PartialEq)]
pub struct ManusSession {
    pub token: String,
    pub user_id: String,
    pub email: String,
}

fn session_from_token(token: &str) -> ManusSession {
    let claims = manus_session_claims(token);
    let user_id = match claims.get("user_id") {
        Some(Value::String(s)) => s.clone(),
        Some(v @ Value::Number(_)) => tm_core::limits::util::text(Some(v)),
        _ => String::new(),
    };
    let email = claims.get("email").and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
    ManusSession { token: token.to_string(), user_id, email }
}

/// A cookie row's `(value, encrypted_value)`.
type CookieRow = (Option<String>, Option<Vec<u8>>);

fn read_cookie_row(db: &Path) -> rusqlite::Result<Option<CookieRow>> {
    let conn = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let mut stmt =
        conn.prepare("SELECT value, encrypted_value FROM cookies WHERE host_key = ? AND name = ? LIMIT 1")?;
    let mut rows = stmt.query([COOKIE_HOST, COOKIE_NAME])?;
    match rows.next()? {
        Some(row) => Ok(Some((row.get(0).ok(), row.get(1).ok()))),
        None => Ok(None),
    }
}

/// Windows Chromium holds the store open exclusively: read a private
/// snapshot (with committed WAL data), never the source's sidecars.
fn read_snapshot_row(db: &Path) -> Result<Option<CookieRow>, ()> {
    let scratch = std::env::temp_dir().join(format!(
        "tm-manus-cookies-{}-{}",
        std::process::id(),
        tm_core::limits::util::now_ms()
    ));
    std::fs::create_dir_all(&scratch).map_err(|_| ())?;
    let result = (|| {
        let copy = scratch.join("Cookies");
        std::fs::copy(db, &copy).map_err(|_| ())?;
        let wal = PathBuf::from(format!("{}-wal", db.display()));
        match std::fs::copy(&wal, PathBuf::from(format!("{}-wal", copy.display()))) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(()),
        }
        read_cookie_row(&copy).map_err(|_| ())
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

/// `readManusDesktopSession(candidates)`.
pub fn read_manus_desktop_session(candidates: &[PathBuf]) -> Result<ManusSession, ProbeError> {
    if candidates.is_empty() {
        return Err(ProbeError::not_configured("Manus desktop session is not supported on this platform"));
    }
    let mut stat_failure = false;
    let db = candidates.iter().find(|c| match std::fs::metadata(c) {
        Ok(m) => m.is_file(),
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                stat_failure = true;
            }
            false
        }
    });
    let Some(db) = db else {
        if stat_failure {
            return Err(ProbeError::unavailable("Manus cookie store could not be read"));
        }
        return Err(ProbeError::not_configured("Manus cookie store not found"));
    };
    let row = if helpers::platform() == "win32" { read_snapshot_row(db) } else { read_cookie_row(db).map_err(|_| ()) }
        .map_err(|_| ProbeError::unavailable("Manus cookie store could not be read"))?;
    let (value, encrypted) = row.unwrap_or((None, None));
    let value = value.map(|v| v.trim().to_string()).unwrap_or_default();
    if value.is_empty() {
        if encrypted.is_some_and(|e| !e.is_empty()) {
            return Err(ProbeError::unavailable("Manus stores its session cookie encrypted"));
        }
        return Err(ProbeError::not_configured("Manus desktop app is not signed in"));
    }
    if !is_session_token(&value) {
        return Err(ProbeError::unauthorized("Manus session cookie is not a usable session"));
    }
    Ok(session_from_token(&value))
}

/// `normalizeManusSessionToken`: a bare JWT or its `session_id` cookie.
pub fn normalize_manus_session_token(value: &str) -> String {
    let raw = value.trim();
    if has_control(raw) {
        return String::new();
    }
    let header = strip_cookie_prefix(raw);
    // `(?:^|;)\s*session_id\s*=\s*([^;]+)`.
    let cookie = header.split(';').enumerate().find_map(|(i, part)| {
        let part = if i == 0 { part } else { part.trim_start() };
        let rest = part.strip_prefix(COOKIE_NAME)?.trim_start().strip_prefix('=')?.trim_start();
        (!rest.is_empty()).then_some(rest)
    });
    let token = cookie.map_or(header, str::trim);
    if is_session_token(token) { token.to_string() } else { String::new() }
}

fn credit_count(body: &Map<String, Value>, key: &str) -> Result<f64, ProbeError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(0.0),
        v => number_or_null(v).ok_or_else(|| ProbeError::parse(format!("Manus credits field {key} is not a number"))),
    }
}

/// `parseManusCredits`: `(total, windows)`.
pub fn parse_manus_credits(body: &Value) -> Result<(f64, Vec<Value>), ProbeError> {
    let body = body.as_object().ok_or_else(|| ProbeError::parse("Manus credits response is not an object"))?;
    if !CREDIT_FIELDS.iter().any(|k| body.get(*k).is_some_and(|v| !v.is_null())) {
        return Err(ProbeError::parse("Manus credits response carries no credit fields"));
    }
    let total = credit_count(body, "totalCredits")?;
    credit_count(body, "freeCredits")?;
    let refresh = credit_count(body, "refreshCredits")?;
    let max_refresh = credit_count(body, "maxRefreshCredits")?;
    let interval =
        body.get("refreshInterval").and_then(Value::as_str).map(|s| s.trim().to_lowercase()).unwrap_or_default();
    let mut windows = Vec::new();
    if max_refresh > 0.0 {
        let remaining = refresh.min(max_refresh).max(0.0);
        let used = max_refresh - remaining;
        let used_percent = used / max_refresh * 100.0;
        let daily = interval == "daily";
        let mut w = json!({
            "kind": if daily { "daily" } else { "billing" }, "label": if daily { "Daily" } else { "Refresh" },
            "used": used, "limit": max_refresh, "remaining": remaining, "usedPercent": used_percent,
            "remainingPercent": 100.0 - used_percent, "resetsAt": normalize_iso(body.get("nextRefreshTime"))
        });
        if daily {
            w["windowMinutes"] = json!(24 * 60);
        }
        windows.push(w);
    }
    let monthly_limit = credit_count(body, "proMonthlyCredits")?;
    let monthly_remaining = credit_count(body, "periodicCredits")?;
    if monthly_limit > 0.0 {
        let remaining = monthly_remaining.min(monthly_limit).max(0.0);
        let used = monthly_limit - remaining;
        windows.push(json!({
            "kind": "billing", "label": "Monthly", "used": used, "limit": monthly_limit, "remaining": remaining,
            "usedPercent": used / monthly_limit * 100.0, "remainingPercent": remaining / monthly_limit * 100.0, "resetsAt": null
        }));
    }
    // The spendable total is a points balance, not a quota with a ceiling.
    windows.push(json!({
        "kind": "billing", "label": "Credits", "metric": "credits", "currency": "CREDITS",
        "remaining": total, "resetsAt": null, "showMeter": false
    }));
    Ok((total, windows))
}

/// `fetchManusLimits`, with the desktop reader injected.
pub fn fetch_manus_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    read_desktop: &dyn Fn() -> Result<ManusSession, ProbeError>,
) -> Result<Value, ProbeError> {
    let setting = raw_setting(&options.settings, "manusSessionToken");
    let supplied = super::group_a_util::first_raw(&setting, &ctx.env, ENV_NAMES);
    let lane = ctx
        .fetch_deps
        .get("accountSource")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| if supplied.is_empty() { "local".into() } else { "web".into() });
    let saved_slot = ctx.slot.as_ref().is_some_and(|s| s.values.is_some());
    if saved_slot && supplied.is_empty() {
        return Ok(status_row("manus", LimitStatus::NotConfigured, json!({ "source": lane })));
    }
    let detail = if lane == "web" { "managed" } else { "app" };
    let mut base = json!({ "source": lane, "sourceDetail": detail });
    // An explicit session selects that account; never fall back to another.
    let token = normalize_manus_session_token(&supplied);
    if !supplied.is_empty() && token.is_empty() {
        return Ok(status_row("manus", LimitStatus::Unauthorized, base));
    }
    let session = if token.is_empty() {
        match read_desktop() {
            Ok(s) => s,
            Err(e) => return Ok(status_row("manus", e.provider_status(), base)),
        }
    } else {
        session_from_token(&token)
    };
    let account_key = hash_key(&["manus", if session.user_id.is_empty() { &session.token } else { &session.user_id }]);
    merge(&mut base, json!({ "accountKey": account_key }));
    if !session.email.is_empty() {
        merge(&mut base, json!({ "accountEmail": session.email }));
    }
    let request = Request::post(MANUS_CREDITS_URL)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("Authorization", format!("Bearer {}", session.token))
        .header("User-Agent", BROWSER_USER_AGENT)
        .body(b"{}".to_vec())
        .error_on_redirect();
    let result = ctx.http.send(request).and_then(|response| {
        if !response.ok() {
            let status = match response.status {
                401 | 403 => LimitStatus::Unauthorized,
                429 => LimitStatus::SourceRateLimited,
                _ => LimitStatus::Unavailable,
            };
            return Err(
                ProbeError::new(status, format!("returned {}", response.status)).with_http_status(response.status)
            );
        }
        parse_manus_credits(&response.json()?)
    });
    match result {
        Ok((total, windows)) => {
            merge(&mut base, json!({ "windows": windows, "balance": { "amount": total, "currency": "CREDITS" } }));
            Ok(status_row("manus", LimitStatus::Ok, base))
        }
        Err(e) if e.is_abort() => Err(e),
        Err(e) => Ok(status_row("manus", e.provider_status(), base)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::normalize_limit_provider;

    fn b64(value: &Value) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let bytes = value.to_string().into_bytes();
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk.iter().fold(0u32, |acc, b| (acc << 8) | u32::from(*b)) << (8 * (3 - chunk.len()));
            for i in 0..=chunk.len() {
                out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        out
    }
    fn token() -> String {
        format!(
            "{}.{}.c2lnbmF0dXJl",
            b64(&json!({ "alg": "HS256", "typ": "JWT" })),
            b64(&json!({ "user_id": "fixture-user", "email": "fixture@example.com" }))
        )
    }
    fn credits() -> Value {
        json!({ "totalCredits": 1180, "freeCredits": 1000, "refreshCredits": 180, "maxRefreshCredits": 300,
            "nextRefreshTime": "2026-05-02T16:00:00Z", "refreshInterval": "daily", "qualityTrial": 1 })
    }
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-manus-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    fn cookie_db(dir: &Path, value: &str, encrypted: &[u8]) -> PathBuf {
        let db = dir.join("Cookies");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE cookies (host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB);")
            .unwrap();
        conn.execute("INSERT INTO cookies VALUES ('other.site', 'session_id', 'x.y.z', x'')", []).unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![COOKIE_HOST, COOKIE_NAME, value, encrypted],
        )
        .unwrap();
        db
    }

    #[test]
    fn desktop_session_reads_one_host_scoped_cookie() {
        let dir = scratch("read");
        let db = cookie_db(&dir, &token(), b"");
        let session = read_manus_desktop_session(std::slice::from_ref(&db)).unwrap();
        assert_eq!(
            session,
            ManusSession { token: token(), user_id: "fixture-user".into(), email: "fixture@example.com".into() }
        );
        let status = |c: &[PathBuf]| read_manus_desktop_session(c).unwrap_err().provider_status();
        assert_eq!(status(&[]), LimitStatus::NotConfigured);
        assert_eq!(status(&[dir.join("missing")]), LimitStatus::NotConfigured);
        for (value, enc, expected) in [
            ("", &b""[..], LimitStatus::NotConfigured),
            ("", &b"v10cipher"[..], LimitStatus::Unavailable),
            ("not-a-jwt", &b""[..], LimitStatus::Unauthorized),
        ] {
            let d = scratch(&format!("case{}", expected.as_str()));
            assert_eq!(status(&[cookie_db(&d, value, enc)]), expected);
            let _ = std::fs::remove_dir_all(&d);
        }
        let junk = dir.join("junk");
        std::fs::write(&junk, b"not sqlite at all, definitely not").unwrap();
        assert_eq!(status(&[junk]), LimitStatus::Unavailable);
        let p = ManusLimits::with_candidates(vec![db]);
        let found = p.discovered_accounts(&Env::new(), &ProbeContext::offline(Arc::new(Env::new()))).unwrap();
        assert_eq!(found[0].account_key, hash_key(&["manus", "fixture-user"]));
        assert_eq!(found[0].fetch_deps["accountSource"], "local");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claims_and_tokens() {
        assert!(manus_session_claims("").is_empty());
        assert!(manus_session_claims("a.%%%.c").is_empty());
        assert!(manus_session_claims(&format!("a.{}.c", b64(&json!([1, 2])))).is_empty());
        assert_eq!(manus_session_claims(&token())["user_id"], "fixture-user");
        assert_eq!(normalize_manus_session_token(&token()), token());
        assert_eq!(
            normalize_manus_session_token(&format!("Cookie: other=ignored; session_id={}; tracking=ignored", token())),
            token()
        );
        for v in ["not-a-token".to_string(), format!("session_id={}\r\nX-Injected: 1", token()), "other=value".into()] {
            assert_eq!(normalize_manus_session_token(&v), "");
        }
    }

    #[test]
    fn credits_parse() {
        let (total, w) = parse_manus_credits(&credits()).unwrap();
        assert_eq!(total, 1180.0);
        assert_eq!(
            w[0],
            json!({ "kind": "daily", "label": "Daily", "used": 120.0, "limit": 300.0, "remaining": 180.0, "usedPercent": 40.0,
                "remainingPercent": 60.0, "resetsAt": "2026-05-02T16:00:00.000Z", "windowMinutes": 1440 })
        );
        assert_eq!(w[1]["remaining"], 1180.0);
        let (total, w) = parse_manus_credits(&json!({ "maxRefreshCredits": 300, "refreshInterval": "daily" })).unwrap();
        assert_eq!((total, w[0]["usedPercent"].as_f64()), (0.0, Some(100.0)));
        assert!(w[0]["resetsAt"].is_null());
        assert_eq!(parse_manus_credits(&json!({ "totalCredits": 50 })).unwrap().1.len(), 1);
        let mut monthly = credits();
        monthly["refreshInterval"] = json!("monthly");
        let w = parse_manus_credits(&monthly).unwrap().1;
        assert_eq!((w[0]["label"].as_str(), w[0].get("windowMinutes")), (Some("Refresh"), None));
        let mut over = credits();
        over["refreshCredits"] = json!(500);
        assert_eq!(parse_manus_credits(&over).unwrap().1[0]["used"], 0.0);
        for body in [
            json!(null),
            json!([]),
            json!("x"),
            json!({}),
            json!({ "qualityTrial": 1 }),
            json!({ "totalCredits": "lots" }),
        ] {
            assert!(parse_manus_credits(&body).is_err());
        }
    }

    fn run(
        o: &ProbeOptions,
        f: &Arc<FixtureTransport>,
        desktop: &dyn Fn() -> Result<ManusSession, ProbeError>,
    ) -> Value {
        fetch_manus_limits(o, &ProbeContext::for_test(Env::new(), f.clone()), desktop).unwrap()
    }

    #[test]
    fn fetch_lanes_and_failures() {
        let desktop = || Ok(session_from_token(&token()));
        let f = FixtureTransport::new();
        f.respond_json(MANUS_CREDITS_URL, 200, &credits());
        let raw = run(&ProbeOptions::default(), &f, &desktop);
        assert!(!raw.to_string().contains(&token()));
        let row = normalize_limit_provider(&raw).unwrap();
        assert_eq!((row.status, row.source.as_str(), row.source_detail.as_str()), (LimitStatus::Ok, "local", "app"));
        assert_eq!(row.account_key, hash_key(&["manus", "fixture-user"]));
        assert_eq!(row.account_email, "fixture@example.com");
        assert_eq!(raw["balance"]["amount"], 1180.0);
        let req = &f.requests.lock().unwrap()[0];
        assert_eq!(req.body.as_deref(), Some(&b"{}"[..]));
        assert!(req.headers.contains(&("Authorization".into(), format!("Bearer {}", token()))));
        assert!(!req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie")));

        let bare = || Ok(ManusSession { token: token(), user_id: String::new(), email: String::new() });
        for (status, expected) in
            [(401, "unauthorized"), (403, "unauthorized"), (429, "sourceRateLimited"), (500, "unavailable")]
        {
            let f = FixtureTransport::new();
            f.respond(MANUS_CREDITS_URL, Ok(Response::new(status, Vec::new(), Vec::new())));
            let raw = run(&ProbeOptions::default(), &f, &bare);
            assert_eq!(raw["status"], expected);
            assert_eq!(raw["accountKey"], hash_key(&["manus", &token()]));
        }
        let f = FixtureTransport::new();
        f.respond_json(MANUS_CREDITS_URL, 200, &json!({ "unexpected": true }));
        assert_eq!(run(&ProbeOptions::default(), &f, &bare)["status"], "unavailable");
        for status in [LimitStatus::NotConfigured, LimitStatus::Unauthorized, LimitStatus::Unavailable] {
            let f = FixtureTransport::new();
            let fail = move || Err(ProbeError::new(status, "x"));
            assert_eq!(run(&ProbeOptions::default(), &f, &fail)["status"], status.as_str());
            assert!(f.requests.lock().unwrap().is_empty());
        }
        // A supplied session never reads the desktop store.
        let f = FixtureTransport::new();
        f.respond_json(MANUS_CREDITS_URL, 200, &credits());
        let mut o = ProbeOptions::default();
        o.settings.insert("manusSessionToken".into(), json!(format!("session_id={}", token())));
        let never = || -> Result<ManusSession, ProbeError> { panic!("must not read desktop") };
        let row = normalize_limit_provider(&run(&o, &f, &never)).unwrap();
        assert_eq!((row.status, row.source.as_str(), row.source_detail.as_str()), (LimitStatus::Ok, "web", "managed"));
        o.settings.insert("manusSessionToken".into(), json!("garbage"));
        assert_eq!(run(&o, &f, &never)["status"], "unauthorized");
        assert!(declaration().validate().is_ok());
    }
}
