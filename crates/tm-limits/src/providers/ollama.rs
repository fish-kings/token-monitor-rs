//! Ollama limits (upstream `src/shared/providers/ollama/{account,limits}.js`).
//!
//! Two alternative lanes per account: the documented `GET /api/balance`
//! with an API key (identity from the web app's `POST /api/me`, cached), or
//! the signed-in `ollama.com/settings` page read with the user's session
//! Cookie and parsed from HTML.

use std::sync::{Mutex, OnceLock};

use serde_json::{Map, Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms, parse_iso_ms};

use super::group_c_util::{
    Url, clamp_percent, clean_secret, decimal_at, find_ci, lower, setting_secret, skip_close_tag, skip_tag_loose,
    skip_ws, starts_ci,
};
use crate::Env;
use crate::account_slots::Values;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{BROWSER_USER_AGENT, JsonOptions, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const OLLAMA_SETTINGS_URL: &str = "https://ollama.com/settings";
pub const OLLAMA_BALANCE_URL: &str = "https://ollama.com/api/balance";
pub const OLLAMA_ME_URL: &str = "https://ollama.com/api/me";
const VALIDATION_CACHE_MS: i64 = 30 * 1000;
const ACCOUNT_CACHE_MS: i64 = 6 * 60 * 60 * 1000;
const ACCOUNT_FAILURE_TTL_MS: i64 = 5 * 60 * 1000;
const MAX_CACHE_ENTRIES: usize = 4;
const SESSION_WINDOW_MINUTES: f64 = 5.0 * 60.0;
const WEEKLY_WINDOW_MINUTES: f64 = 7.0 * 24.0 * 60.0;
pub const OLLAMA_SESSION_COOKIE_NAMES: &[&str] = &[
    "session",
    "__Secure-session",
    "ollama_session",
    "__Host-ollama_session",
    "wos-session",
    "__Secure-next-auth.session-token",
    "next-auth.session-token",
];

/// The Ollama provider.
#[derive(Default)]
pub struct OllamaLimits;

impl OllamaLimits {
    pub fn new() -> Self {
        OllamaLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "ollama",
            vec![
                AccountSource {
                    id: "api",
                    kind: SourceKind::ApiKey,
                    relation: SourceRelation::Alternative,
                    products: &["ollama"],
                },
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Alternative,
                    products: &["ollama"],
                },
            ],
        );
        decl.fields = vec![
            AccountField::credential("ollamaApiKey")
                .resolve(|env| ollama_api_key(env, ""))
                .env_fallback(&["TOKEN_MONITOR_OLLAMA_API_KEY", "OLLAMA_API_KEY"]),
            AccountField::credential("ollamaCookie").resolve(|env| ollama_session_cookie(env, "")),
        ];
        decl.form_fields = vec![
            FormField { key: "ollamaApiKey", required: false, secret: true },
            FormField { key: "ollamaCookie", required: false, secret: true },
        ];
        decl.credential_choice = vec!["ollamaApiKey", "ollamaCookie"];
        decl.account_slots = true;
        decl.server_account_key = true;
        decl
    })
}

impl LimitsProvider for OllamaLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        let allow_cache = ctx.reason != "probe";
        fetch_ollama_limits(options, ctx, now_ms(), allow_cache, false)
    }

    fn proves_server_account(&self, key: &str, values: &Values, aliases: &[String]) -> bool {
        is_ollama_server_account_key(key, values, aliases)
    }
}

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn valid_cookie_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c))
}

/// `cookiePairs`.
fn cookie_pairs(value: &str) -> Vec<(String, String)> {
    let mut header = clean_secret(value);
    if starts_ci(&header, 0, "cookie") && header[6..].trim_start().starts_with(':') {
        header = header[6..].trim_start()[1..].trim().to_string();
    }
    if header.is_empty() {
        return Vec::new();
    }
    header
        .split(';')
        .filter_map(|part| {
            let sep = part.find('=').filter(|i| *i > 0)?;
            let name = part[..sep].trim();
            let value = part[sep + 1..].trim();
            let valid_value = !value.is_empty() && !value.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f);
            (valid_cookie_name(name) && valid_value).then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

fn is_session_cookie_name(name: &str) -> bool {
    OLLAMA_SESSION_COOKIE_NAMES.contains(&name)
        || name.starts_with("__Secure-next-auth.session-token.")
        || name.starts_with("next-auth.session-token.")
}

/// `normalizeOllamaCookieHeader`: every valid pair, when one is a session
/// cookie.
pub fn normalize_ollama_cookie_header(raw: &str) -> String {
    let cookie = clean_secret(raw);
    if cookie.is_empty() {
        return String::new();
    }
    let pairs = cookie_pairs(&cookie);
    if pairs.iter().any(|(n, _)| is_session_cookie_name(n)) {
        return pairs.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ");
    }
    String::new()
}

/// `ollamaSessionCookie(env, options)`.
pub fn ollama_session_cookie(env: &Env, explicit: &str) -> String {
    let explicit = normalize_ollama_cookie_header(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    ["OLLAMA_COOKIE", "TOKEN_MONITOR_OLLAMA_COOKIE"]
        .iter()
        .filter_map(|n| env.get(*n))
        .map(|v| normalize_ollama_cookie_header(v))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

/// `ollamaApiKey(env, options)`.
pub fn ollama_api_key(env: &Env, explicit: &str) -> String {
    let explicit = clean_secret(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    ["TOKEN_MONITOR_OLLAMA_API_KEY", "OLLAMA_API_KEY"]
        .iter()
        .filter_map(|n| env.get(*n))
        .map(|v| clean_secret(v))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

fn cookie_account_key(cookie_header: &str) -> String {
    let identity = cookie_pairs(cookie_header)
        .into_iter()
        .filter(|(n, _)| is_session_cookie_name(n))
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join(";");
    hash_key(&["ollama", &identity])
}

fn fallback_account_key(api_key: &str) -> String {
    hash_key(&["ollama", &format!("api-key:{api_key}")])
}

/// `isOllamaServerAccountKey`: only a provider-resolved identity (which
/// carries the credential fallback as an alias) is server proof.
pub fn is_ollama_server_account_key(key: &str, values: &Values, aliases: &[String]) -> bool {
    let empty = Env::new();
    let value = |k: &str| values.get(k).map(String::as_str).unwrap_or("");
    let api_key = ollama_api_key(&empty, value("ollamaApiKey"));
    let cookie = ollama_session_cookie(&empty, value("ollamaCookie"));
    let fallbacks: Vec<String> = [
        (!api_key.is_empty()).then(|| fallback_account_key(&api_key)),
        (!cookie.is_empty()).then(|| cookie_account_key(&cookie)),
    ]
    .into_iter()
    .flatten()
    .collect();
    !key.is_empty() && !fallbacks.iter().any(|f| f == key) && fallbacks.iter().any(|f| aliases.contains(f))
}

// ---------------------------------------------------------------------------
// Caches (module state, like upstream)
// ---------------------------------------------------------------------------

struct Validation {
    key: String,
    expires_at: i64,
    provider: Value,
}

fn validation_cache() -> &'static Mutex<Option<Validation>> {
    static CACHE: OnceLock<Mutex<Option<Validation>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn validation_key(cookie_header: &str) -> String {
    hash_key(&["ollama-validation", cookie_header])
}

/// `rememberOllamaValidation`: only a web-lane success proves a cookie.
pub fn remember_ollama_validation(cookie_header: &str, provider: &Value, now: i64) {
    if cookie_header.is_empty() {
        return;
    }
    let key = validation_key(cookie_header);
    let mut cache = validation_cache().lock().unwrap_or_else(|e| e.into_inner());
    let ok = provider.get("status").and_then(Value::as_str) == Some("ok")
        && provider.get("source").and_then(Value::as_str) == Some("web");
    if cache.as_ref().is_some_and(|c| c.key == key) {
        *cache = None;
    }
    if ok {
        *cache = Some(Validation { key, expires_at: now + VALIDATION_CACHE_MS, provider: provider.clone() });
    }
}

fn consume_validation(cookie_header: &str, now: i64) -> Option<Value> {
    let key = validation_key(cookie_header);
    let mut cache = validation_cache().lock().unwrap_or_else(|e| e.into_inner());
    let cached = cache.as_ref()?;
    if cached.expires_at < now {
        *cache = None;
        return None;
    }
    if cached.key != key {
        return None;
    }
    cache.take().map(|c| c.provider)
}

#[derive(Debug, Clone)]
struct ApiIdentity {
    account_key: String,
    account_email: String,
    account_label: String,
}

/// Insertion-ordered bounded map (`Map` with oldest-first eviction).
struct Bounded<T> {
    entries: Vec<(String, T)>,
}

impl<T> Bounded<T> {
    fn get(&self, key: &str) -> Option<&T> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn delete(&mut self, key: &str) {
        self.entries.retain(|(k, _)| k != key);
    }

    fn set(&mut self, key: String, value: T) {
        self.delete(&key);
        self.entries.push((key, value));
        while self.entries.len() > MAX_CACHE_ENTRIES {
            self.entries.remove(0);
        }
    }
}

fn account_cache() -> &'static Mutex<Bounded<(ApiIdentity, i64)>> {
    static CACHE: OnceLock<Mutex<Bounded<(ApiIdentity, i64)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Bounded { entries: Vec::new() }))
}

fn account_failures() -> &'static Mutex<Bounded<i64>> {
    static CACHE: OnceLock<Mutex<Bounded<i64>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Bounded { entries: Vec::new() }))
}

fn cached_account(key: &str, now: i64) -> Option<ApiIdentity> {
    let mut cache = account_cache().lock().unwrap_or_else(|e| e.into_inner());
    let (identity, expires) = cache.get(key).cloned()?;
    if expires <= now {
        cache.delete(key);
        return None;
    }
    Some(identity)
}

fn account_failure_fresh(key: &str, now: i64) -> bool {
    let mut failures = account_failures().lock().unwrap_or_else(|e| e.into_inner());
    match failures.get(key).copied() {
        None => false,
        Some(until) if until <= now => {
            failures.delete(key);
            false
        }
        Some(_) => true,
    }
}

fn remember_failure(key: &str, now: i64) {
    account_failures().lock().unwrap_or_else(|e| e.into_inner()).set(key.to_string(), now + ACCOUNT_FAILURE_TTL_MS);
}

// ---------------------------------------------------------------------------
// HTML parsing (`parseOllamaUsageHtml`)
// ---------------------------------------------------------------------------

/// Floor `i` to a char boundary.
fn floor_boundary(text: &str, mut i: usize) -> usize {
    i = i.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Remove comments, `<script>`/`<style>` elements and `&nbsp;`.
fn strip_non_content(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let lc = lower(html);
    let mut i = 0;
    while i < html.len() {
        if html[i..].starts_with("<!--")
            && let Some(j) = html[i + 4..].find("-->")
        {
            out.push(' ');
            i = i + 4 + j + 3;
            continue;
        }
        let mut handled = false;
        for tag in ["script", "style"] {
            if starts_ci(html, i, &format!("<{tag}")) {
                let after = i + 1 + tag.len();
                let boundary = html.as_bytes().get(after).is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'));
                if !boundary {
                    continue;
                }
                let Some(open_end) = html[after..].find('>').map(|j| after + j + 1) else { continue };
                // Lazy match to the first `</tag\s*>`.
                let mut from = open_end;
                while let Some(c) = find_ci(&lc, &format!("</{tag}"), from) {
                    if let Some(end) = skip_close_tag(html, c, tag) {
                        out.push(' ');
                        i = end;
                        handled = true;
                        break;
                    }
                    from = c + 1;
                }
                if handled {
                    break;
                }
            }
        }
        if handled {
            continue;
        }
        let ch = html[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    let mut result = String::with_capacity(out.len());
    let lo = lower(&out);
    let mut i = 0;
    while i < out.len() {
        if lo[i..].starts_with("&nbsp;") || lo[i..].starts_with("&#160;") {
            result.push(' ');
            i += 6;
        } else {
            let ch = out[i..].chars().next().unwrap_or(' ');
            result.push(ch);
            i += ch.len_utf8();
        }
    }
    result
}

/// `DOLLAR_AMOUNT` at `i`: `(?:[0-9]{1,3}(?:,[0-9]{3})+|[0-9]+)(?:\.[0-9]+)?`.
fn dollar_amount_at(text: &str, i: usize) -> Option<(f64, usize)> {
    let b = text.as_bytes();
    let digits = |from: usize| {
        let mut j = from;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        j
    };
    let first = digits(i);
    if first == i {
        return None;
    }
    let mut end = None;
    if first - i <= 3 {
        let mut j = first;
        let mut groups = 0;
        while j + 3 < b.len() && b[j] == b',' && b[j + 1..j + 4].iter().all(u8::is_ascii_digit) {
            j += 4;
            groups += 1;
        }
        if groups > 0 {
            end = Some(j);
        }
    }
    let mut end = end.unwrap_or(first);
    if end + 1 < b.len() && b[end] == b'.' && b[end + 1].is_ascii_digit() {
        end = digits(end + 1);
    }
    let value: f64 = text[i..end].replace(',', "").parse().ok()?;
    value.is_finite().then_some((value, end))
}

fn ws1(text: &str, i: usize) -> Option<usize> {
    let j = skip_ws(text, i);
    (j > i).then_some(j)
}

fn monthly_dollars(block: &str) -> Option<Value> {
    let mut from = 0;
    while let Some(gt) = block[from..].find('>').map(|j| j + from) {
        from = gt + 1;
        let attempt = (|| {
            let mut i = skip_ws(block, gt + 1);
            if block.as_bytes().get(i) != Some(&b'$') {
                return None;
            }
            let (used, j) = dollar_amount_at(block, i + 1)?;
            i = ws1(block, j)?;
            if !starts_ci(block, i, "of") {
                return None;
            }
            i = ws1(block, i + 2)?;
            if block.as_bytes().get(i) != Some(&b'$') {
                return None;
            }
            let (limit, j) = dollar_amount_at(block, i + 1)?;
            i = ws1(block, j)?;
            if !starts_ci(block, i, "used") {
                return None;
            }
            i = skip_ws(block, i + 4);
            block[i..].starts_with("</").then_some((used, limit))
        })();
        if let Some((used, limit)) = attempt {
            if limit <= 0.0 || !(used / limit * 100.0).is_finite() {
                return None;
            }
            return Some(json!({
                "metric": "credits", "label": "Included credits", "used": used, "limit": limit,
                "remaining": (limit - used).max(0.0), "currency": "USD"
            }));
        }
    }
    None
}

/// `([0-9]+(?:\.[0-9]+)?)\s*%\s*used`.
fn percent_used(block: &str) -> Option<String> {
    let b = block.as_bytes();
    for i in 0..b.len() {
        if !b[i].is_ascii_digit() {
            continue;
        }
        let Some((n, j)) = decimal_at(block, i) else { continue };
        let k = skip_ws(block, j);
        if b.get(k) != Some(&b'%') {
            continue;
        }
        let k = skip_ws(block, k + 1);
        if starts_ci(block, k, "used") {
            return Some(n.to_string());
        }
    }
    None
}

/// `width\s*:\s*([0-9]+(?:\.[0-9]+)?)\s*%`.
fn width_percent(block: &str) -> Option<String> {
    let lc = lower(block);
    let mut from = 0;
    while let Some(i) = find_ci(&lc, "width", from) {
        from = i + 1;
        let k = skip_ws(block, i + 5);
        if block.as_bytes().get(k) != Some(&b':') {
            continue;
        }
        let k = skip_ws(block, k + 1);
        let Some((n, j)) = decimal_at(block, k) else { continue };
        if block.as_bytes().get(skip_ws(block, j)) == Some(&b'%') {
            return Some(n.to_string());
        }
    }
    None
}

/// `data-time=["']([^"']+)["']`.
fn data_time(block: &str) -> String {
    let lc = lower(block);
    let mut from = 0;
    while let Some(i) = find_ci(&lc, "data-time=", from) {
        from = i + 1;
        let q = i + "data-time=".len();
        if !matches!(block.as_bytes().get(q), Some(b'"') | Some(b'\'')) {
            continue;
        }
        let rest = &block[q + 1..];
        let end = rest.find(['"', '\'']).unwrap_or(0);
        if end > 0 {
            return rest[..end].to_string();
        }
    }
    String::new()
}

/// Ollama's `toIso`: `new Date(String(value))`.
fn date_iso(value: &str) -> Value {
    if value.is_empty() {
        return Value::Null;
    }
    parse_iso_ms(value).map(|ms| json!(iso_from_ms(ms))).unwrap_or(Value::Null)
}

/// `<h[1-6]\b` at `i`: returns the index after the digit.
fn heading_open(text: &str, i: usize) -> Option<usize> {
    let b = text.as_bytes();
    if b.get(i) != Some(&b'<') || !matches!(b.get(i + 1), Some(b'h') | Some(b'H')) {
        return None;
    }
    if !matches!(b.get(i + 2), Some(b'1'..=b'6')) {
        return None;
    }
    let boundary = b.get(i + 3).is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_'));
    boundary.then_some(i + 3)
}

/// `<h[1-6]\b[^>]*>`: returns the index after `>`.
fn heading_tag(text: &str, i: usize) -> Option<usize> {
    let after = heading_open(text, i)?;
    text[after..].find('>').map(|j| after + j + 1)
}

/// `<\/h[1-6]\s*>` at `i` (after whitespace).
fn heading_close(text: &str, i: usize) -> Option<usize> {
    let i = skip_ws(text, i);
    let b = text.as_bytes();
    if !starts_ci(text, i, "</h") || !matches!(b.get(i + 3), Some(b'1'..=b'6')) {
        return None;
    }
    let j = skip_ws(text, i + 4);
    (b.get(j) == Some(&b'>')).then_some(j + 1)
}

/// Index of the first `<h[1-6]\b[^>]*>\s*Usage credits` at or after `from`.
fn usage_credits_heading(text: &str, from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while let Some(lt) = text[i..].find('<').map(|j| j + i) {
        i = lt + 1;
        if let Some(after) = heading_tag(text, lt) {
            let k = skip_ws(text, after);
            if starts_ci(text, k, "Usage credits") {
                return Some((lt, k + "Usage credits".len()));
            }
        }
    }
    None
}

/// `<span[^>]*>\s*\$(AMOUNT)\s*</span\s*>` at `i`.
fn span_dollars(text: &str, i: usize) -> Option<(f64, usize)> {
    let j = skip_tag_loose(text, i, "span")?;
    let j = skip_ws(text, j);
    if text.as_bytes().get(j) != Some(&b'$') {
        return None;
    }
    let (amount, k) = dollar_amount_at(text, j + 1)?;
    let end = skip_close_tag(text, skip_ws(text, k), "span")?;
    Some((amount, end))
}

fn credit_wallet_windows(text: &str) -> Vec<Value> {
    // <h[1-6]\b[^>]*>\s*Usage credits(?:\s*<span[^>]*>[^<]*</span\s*>)?\s*</h[1-6]\s*>
    let mut heading_end = None;
    let mut from = 0;
    while let Some((start, after)) = usage_credits_heading(text, from) {
        from = start + 1;
        let with_span = (|| {
            let j = skip_tag_loose(text, after, "span")?;
            let k = text[j..].find('<').map(|x| x + j)?;
            let k = skip_close_tag(text, k, "span")?;
            heading_close(text, k)
        })();
        if let Some(end) = with_span.or_else(|| heading_close(text, after)) {
            heading_end = Some(end);
            break;
        }
    }
    let Some(heading_end) = heading_end else { return Vec::new() };
    let tail = &text[heading_end..];
    let tail_lc = lower(tail);
    // tail.split(/<\/section\s*>|<h[1-6]\b/i)[0]
    let mut cut = tail.len();
    let mut i = 0;
    while let Some(lt) = tail[i..].find('<').map(|j| j + i) {
        i = lt + 1;
        if heading_open(tail, lt).is_some()
            || (tail_lc[lt..].starts_with("</section") && skip_close_tag(tail, lt, "section").is_some())
        {
            cut = lt;
            break;
        }
    }
    let wallet = &tail[..cut];

    // ^\s*(?:<div[^>]*>\s*)*<span[^>]*>\s*\$(AMOUNT)\s*</span\s*>
    let mut j = skip_ws(wallet, 0);
    let balance = loop {
        if let Some(found) = span_dollars(wallet, j) {
            break Some(found.0);
        }
        match skip_tag_loose(wallet, j, "div") {
            Some(next) => j = skip_ws(wallet, next),
            None => break None,
        }
    };
    // <span[^>]*>\s*Monthly credits used\s*</span\s*>\s*<span[^>]*>\s*\$(AMOUNT)\s*</span\s*>
    let wallet_lc = lower(wallet);
    let mut spent = None;
    let mut from = 0;
    while let Some(s) = find_ci(&wallet_lc, "<span", from) {
        from = s + 1;
        let found = (|| {
            let j = skip_tag_loose(wallet, s, "span")?;
            let j = skip_ws(wallet, j);
            if !starts_ci(wallet, j, "Monthly credits used") {
                return None;
            }
            let j = skip_close_tag(wallet, j + "Monthly credits used".len(), "span")?;
            span_dollars(wallet, j).map(|(a, _)| a)
        })();
        if found.is_some() {
            spent = found;
            break;
        }
    }
    // <p[^>]*>\s*(Refills\s+to\s+\$[0-9,.]+\s+in\s+[^<]{1,160}?)\s*</p\s*>
    let mut refill = String::new();
    let mut from = 0;
    while let Some(s) = find_ci(&wallet_lc, "<p", from) {
        from = s + 1;
        let found = (|| {
            let j = skip_tag_loose(wallet, s, "p")?;
            let start = skip_ws(wallet, j);
            if !starts_ci(wallet, start, "Refills") {
                return None;
            }
            let k = ws1(wallet, start + 7)?;
            if !starts_ci(wallet, k, "to") {
                return None;
            }
            let k = ws1(wallet, k + 2)?;
            if wallet.as_bytes().get(k) != Some(&b'$') {
                return None;
            }
            let mut m = k + 1;
            while m < wallet.len() && matches!(wallet.as_bytes()[m], b'0'..=b'9' | b',' | b'.') {
                m += 1;
            }
            if m == k + 1 {
                return None;
            }
            let m = ws1(wallet, m)?;
            if !starts_ci(wallet, m, "in") {
                return None;
            }
            let m = ws1(wallet, m + 2)?;
            let lt = wallet[m..].find('<').map(|x| x + m)?;
            let body = wallet[m..lt].trim_end();
            let count = body.chars().count();
            if !(1..=160).contains(&count) {
                return None;
            }
            skip_close_tag(wallet, lt, "p")?;
            Some(wallet[start..m + body.len()].trim().to_string())
        })();
        if let Some(text) = found {
            refill = text;
            break;
        }
    }
    let mut windows = Vec::new();
    if let Some(remaining) = balance {
        windows
            .push(json!({ "kind": "billing", "metric": "credits", "label": "Credit balance", "remaining": remaining,
            "currency": "USD", "showMeter": false, "resetDescription": refill }));
    }
    if let Some(used) = spent {
        windows.push(json!({ "kind": "billing", "metric": "spend", "label": "Monthly credits used", "used": used,
            "currency": "USD", "showMeter": false }));
    }
    windows
}

/// `([^<]+)</span\s*>` after `<span[^>]*>` at `i`.
fn span_text(text: &str, i: usize) -> Option<String> {
    let j = skip_tag_loose(text, i, "span")?;
    let k = text[j..].find('<').map(|x| x + j)?;
    if k == j {
        return None;
    }
    skip_close_tag(text, k, "span")?;
    Some(text[j..k].to_string())
}

fn plan_name(text: &str) -> String {
    let lc = lower(text);
    // (?:Included usage|Cloud Usage)\s*</span\s*>\s*<span[^>]*>([^<]+)</span\s*>
    let mut best: Option<(usize, String)> = None;
    for label in ["included usage", "cloud usage"] {
        let mut from = 0;
        while let Some(i) = find_ci(&lc, label, from) {
            from = i + 1;
            let found = skip_close_tag(text, i + label.len(), "span").and_then(|j| span_text(text, j));
            if let Some(name) = found {
                if best.as_ref().is_none_or(|(b, _)| i < *b) {
                    best = Some((i, name));
                }
                break;
            }
        }
    }
    if let Some((_, name)) = best
        && !name.is_empty()
    {
        return name.trim().to_string();
    }
    // <h[1-6][^>]*>\s*Usage credits\s*<span[^>]*>([^<]+)</span\s*>
    let mut i = 0;
    while let Some(lt) = text[i..].find('<').map(|j| j + i) {
        i = lt + 1;
        let b = text.as_bytes();
        if !matches!(b.get(lt + 1), Some(b'h') | Some(b'H')) || !matches!(b.get(lt + 2), Some(b'1'..=b'6')) {
            continue;
        }
        let Some(after) = text[lt + 3..].find('>').map(|j| lt + 3 + j + 1) else { continue };
        let k = skip_ws(text, after);
        if !starts_ci(text, k, "Usage credits") {
            continue;
        }
        if let Some(name) = span_text(text, k + "Usage credits".len()) {
            return name.trim().to_string();
        }
    }
    String::new()
}

fn header_email(text: &str) -> String {
    // id=["']header-email["'][^>]*>([^<]+)<
    let lc = lower(text);
    let mut from = 0;
    while let Some(i) = find_ci(&lc, "id=", from) {
        from = i + 1;
        let q = i + 3;
        if !matches!(text.as_bytes().get(q), Some(b'"') | Some(b'\'')) || !starts_ci(text, q + 1, "header-email") {
            continue;
        }
        let close = q + 1 + "header-email".len();
        if !matches!(text.as_bytes().get(close), Some(b'"') | Some(b'\'')) {
            continue;
        }
        let Some(gt) = text[close + 1..].find('>').map(|j| close + 1 + j) else { continue };
        let Some(lt) = text[gt + 1..].find('<').map(|j| gt + 1 + j) else { continue };
        if lt > gt + 1 {
            return text[gt + 1..lt].trim().to_string();
        }
    }
    String::new()
}

/// The parsed settings page.
#[derive(Debug, Clone, Default)]
pub struct OllamaUsage {
    pub windows: Vec<Value>,
    pub plan_name: String,
    pub account_email: String,
}

impl OllamaUsage {
    pub fn window(&self, kind: &str) -> Option<&Value> {
        self.windows.iter().find(|w| w["kind"] == kind)
    }
}

struct Label {
    index: usize,
    label: String,
}

fn usage_labels(text: &str) -> Vec<Label> {
    let mut labels = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let mut matched = false;
        for label in ["Session usage", "Hourly usage", "Weekly usage"] {
            if starts_ci(text, i, label) {
                labels.push(Label { index: i, label: text[i..i + label.len()].to_string() });
                i += label.len();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        if text.as_bytes()[i] == b'>' {
            let j = skip_ws(text, i + 1);
            for label in ["Monthly usage", "Free usage"] {
                if starts_ci(text, j, label) {
                    let k = skip_ws(text, j + label.len());
                    if text.as_bytes().get(k) == Some(&b'<') {
                        labels.push(Label { index: i, label: text[j..j + label.len()].to_string() });
                        i = k + 1;
                        matched = true;
                    }
                    break;
                }
            }
        }
        if !matched {
            i += 1;
        }
    }
    labels
}

/// `parseOllamaUsageHtml`.
pub fn parse_ollama_usage_html(html: &str) -> OllamaUsage {
    let text = strip_non_content(html);
    let labels = usage_labels(&text);
    let kind_for = |label: &str| {
        let l = label.to_ascii_lowercase();
        if l.starts_with("weekly") {
            "weekly"
        } else if l.starts_with("monthly") || l.starts_with("free") {
            "billing"
        } else {
            "session"
        }
    };
    let mut windows: Vec<Value> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for (index, current) in labels.iter().enumerate() {
        let kind = kind_for(&current.label);
        if seen.contains(&kind) {
            continue;
        }
        let next = labels[index + 1..].iter().find(|c| !c.label.eq_ignore_ascii_case(&current.label));
        let cap = floor_boundary(&text, current.index + 4000);
        let end = next.map(|n| n.index).unwrap_or(cap).min(cap);
        let mut block = &text[current.index..end.max(current.index)];
        if let Some((start, _)) = usage_credits_heading(block, 0) {
            block = &block[..start];
        }
        let dollars = if kind == "billing" { monthly_dollars(block) } else { None };
        let used_percent = match &dollars {
            Some(d) => {
                Some(clamp_percent(d["used"].as_f64().unwrap_or(0.0) / d["limit"].as_f64().unwrap_or(1.0) * 100.0))
            }
            None => percent_used(block)
                .or_else(|| width_percent(block))
                .and_then(|t| t.parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .map(clamp_percent),
        };
        let Some(used_percent) = used_percent else { continue };
        let mut window = Map::new();
        window.insert("kind".into(), json!(kind));
        match &dollars {
            Some(Value::Object(d)) => window.extend(d.clone()),
            _ if kind == "billing" => {
                window.insert("label".into(), json!("Monthly"));
            }
            _ => {}
        }
        window.insert("usedPercent".into(), json!(used_percent));
        window.insert("resetsAt".into(), date_iso(&data_time(block)));
        if kind != "billing" {
            let minutes = if kind == "weekly" {
                WEEKLY_WINDOW_MINUTES
            } else if current.label.to_ascii_lowercase().starts_with("hourly") {
                60.0
            } else {
                SESSION_WINDOW_MINUTES
            };
            window.insert("windowMinutes".into(), json!(minutes));
        }
        window.insert("showMeter".into(), json!(true));
        windows.push(Value::Object(window));
        seen.push(kind);
    }
    let order = |w: &Value| match w["kind"].as_str() {
        Some("session") => 0,
        Some("weekly") => 1,
        _ => 2,
    };
    windows.sort_by_key(order);
    windows.extend(credit_wallet_windows(&text));
    let email = header_email(&text);
    OllamaUsage {
        windows,
        plan_name: plan_name(&text),
        account_email: if email.contains('@') { email.to_lowercase() } else { String::new() },
    }
}

/// `looksSignedOut`.
pub fn looks_signed_out(html: &str) -> bool {
    let lower = html.to_lowercase();
    let has = |s: &str| lower.contains(s);
    let auth_route = has("/api/auth/signin")
        || has("/auth/signin")
        || ["href=\"/signin\"", "href='/signin'", "action=\"/signin\"", "action='/signin'"].iter().any(|s| has(s))
        || ["href=\"/login\"", "href='/login'", "action=\"/login\"", "action='/login'"].iter().any(|s| has(s));
    let email = ["type=\"email\"", "type='email'", "name=\"email\"", "name='email'"].iter().any(|s| has(s));
    let password =
        ["type=\"password\"", "type='password'", "name=\"password\"", "name='password'"].iter().any(|s| has(s));
    has("<form") && (auth_route || has("sign in to ollama") || (email && password))
}

// ---------------------------------------------------------------------------
// Balance JSON (`parseOllamaBalance`)
// ---------------------------------------------------------------------------

/// `finiteNumber`: numbers and plain decimal strings only.
fn finite_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) => {
            let t = s.trim();
            let body = t.strip_prefix('-').unwrap_or(t);
            let valid = match body.split_once('.') {
                Some((a, b)) => {
                    !a.is_empty()
                        && !b.is_empty()
                        && a.bytes().all(|c| c.is_ascii_digit())
                        && b.bytes().all(|c| c.is_ascii_digit())
                }
                None => !body.is_empty() && body.bytes().all(|c| c.is_ascii_digit()),
            };
            if valid { t.parse::<f64>().ok().filter(|v| v.is_finite()) } else { None }
        }
        _ => None,
    }
}

fn used_from_remaining(value: Option<&Value>) -> Option<f64> {
    let n = match value? {
        Value::Number(n) => n.as_f64()?,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::String(s) if s.is_empty() => return None,
        Value::String(s) => {
            if s.trim().is_empty() {
                0.0
            } else {
                s.trim().parse::<f64>().ok()?
            }
        }
        _ => return None,
    };
    n.is_finite().then(|| (clamp_percent(100.0 - n) * 1000.0).round() / 1000.0)
}

fn date_field(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(s)) => date_iso(s),
        Some(Value::Number(n)) => date_iso(&n.to_string()),
        _ => Value::Null,
    }
}

fn included_balance(json: &Value) -> Option<Vec<Value>> {
    let included = json.get("included").filter(|v| v.is_object() || v.is_array())?;
    let session = included.get("session").filter(|v| v.is_object() || v.is_array());
    let weekly = included.get("weekly").filter(|v| v.is_object() || v.is_array());
    if session.is_some() || weekly.is_some() {
        let mut windows = Vec::new();
        if let Some(s) = session
            && let Some(used) = used_from_remaining(s.get("remaining_percent"))
        {
            windows.push(json!({ "kind": "session", "usedPercent": used, "resetsAt": date_field(s.get("resets_at")),
                "windowMinutes": SESSION_WINDOW_MINUTES, "showMeter": true }));
        }
        if let Some(w) = weekly
            && let Some(used) = used_from_remaining(w.get("remaining_percent"))
        {
            windows.push(json!({ "kind": "weekly", "usedPercent": used, "resetsAt": date_field(w.get("resets_at")),
                "windowMinutes": WEEKLY_WINDOW_MINUTES, "showMeter": true }));
        }
        return (!windows.is_empty()).then_some(windows);
    }
    let allowance = finite_number(included.get("allowance_usd")).filter(|a| *a > 0.0)?;
    let balance = finite_number(included.get("balance_usd"))?;
    let remaining = balance.max(0.0);
    let used = (allowance - remaining).clamp(0.0, allowance);
    let until = included.get("period").filter(|p| p.is_object()).and_then(|p| p.get("until"));
    Some(vec![json!({
        "kind": "billing", "metric": "credits", "label": "Included credits", "used": used, "limit": allowance,
        "remaining": remaining, "currency": "USD", "resetsAt": date_field(until), "showMeter": true
    })])
}

/// `parseOllamaBalance`: `None` when the payload has nothing to show.
pub fn parse_ollama_balance(json: &Value) -> Option<Vec<Value>> {
    let mut windows = included_balance(json).unwrap_or_default();
    if let Some(balance) = finite_number(json.get("purchased").and_then(|p| p.get("balance_usd"))) {
        windows.push(json!({ "kind": "billing", "metric": "credits", "label": "Credit balance", "remaining": balance,
            "currency": "USD", "showMeter": false }));
    }
    let included = json.get("included");
    let allowance = finite_number(included.and_then(|i| i.get("allowance_usd")));
    let included_balance = finite_number(included.and_then(|i| i.get("balance_usd")));
    if let (Some(a), Some(b)) = (allowance, included_balance)
        && a >= 0.0
    {
        let spent = (a - b).max(0.0);
        if spent.is_finite() {
            windows.push(json!({ "kind": "billing", "metric": "spend", "label": "Monthly credits used", "used": spent,
                "currency": "USD", "showMeter": false }));
        }
    }
    (!windows.is_empty()).then_some(windows)
}

// ---------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------

fn ollama_json(ctx: &ProbeContext, request: Request) -> Result<Value, ProbeError> {
    // `requestOllamaJson`: `redirect: 'manual'`, so a 3xx is a non-OK answer.
    ctx.http.json(request.manual_redirect(), &JsonOptions { forbidden_is_unauthorized: true, ..Default::default() })
}

fn first_text(data: &Value, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|k| data.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

/// `resolveApiIdentity`: cached six hours; a failure is not retried for
/// five minutes.
fn resolve_api_identity(
    api_key: &str,
    ctx: &ProbeContext,
    now: i64,
    allow_cache: bool,
) -> Result<Option<ApiIdentity>, ProbeError> {
    let key_hash = hash_key(&["ollama-api-key", api_key]);
    if allow_cache {
        if let Some(cached) = cached_account(&key_hash, now) {
            return Ok(Some(cached));
        }
        if account_failure_fresh(&key_hash, now) {
            return Ok(None);
        }
    }
    let request = Request::post(OLLAMA_ME_URL)
        .header("Authorization", format!("Bearer {api_key}"))
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .body(b"{}".to_vec());
    let data = match ollama_json(ctx, request) {
        Ok(d) => d,
        Err(e) if e.is_abort() => return Err(e),
        Err(e) => {
            if allow_cache {
                if e.status == "unauthorized" {
                    account_cache().lock().unwrap_or_else(|p| p.into_inner()).delete(&key_hash);
                }
                remember_failure(&key_hash, now);
            }
            return Ok(None);
        }
    };
    let email = first_text(&data, &["Email", "email"]).to_lowercase();
    if email.is_empty() || !email.contains('@') {
        if allow_cache {
            remember_failure(&key_hash, now);
        }
        return Ok(None);
    }
    let identity = ApiIdentity {
        account_key: hash_key(&["ollama", &email]),
        account_email: email,
        account_label: first_text(&data, &["Plan", "plan"]),
    };
    if allow_cache {
        account_failures().lock().unwrap_or_else(|p| p.into_inner()).delete(&key_hash);
        account_cache()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .set(key_hash, (identity.clone(), now + ACCOUNT_CACHE_MS));
    }
    Ok(Some(identity))
}

fn status_row(source: &str, status: &str, updated_at: &str) -> Value {
    json!({ "provider": "ollama", "source": source, "status": status, "updatedAt": updated_at, "windows": [] })
}

fn fetch_api_limits(
    api_key: &str,
    options: &ProbeOptions,
    ctx: &ProbeContext,
    now: i64,
    updated_at: &str,
    allow_cache: bool,
) -> Result<Vec<Value>, ProbeError> {
    let request = Request::get(OLLAMA_BALANCE_URL)
        .header("Authorization", format!("Bearer {api_key}"))
        .header("Accept", "application/json");
    let payload = match ollama_json(ctx, request) {
        Ok(p) => p,
        Err(e) if e.is_abort() => return Err(e),
        Err(e) => return Ok(vec![status_row("api", e.provider_status().as_str(), updated_at)]),
    };
    let Some(windows) = parse_ollama_balance(&payload) else {
        return Ok(vec![status_row("api", "unavailable", updated_at)]);
    };
    let identity = if allow_cache { resolve_api_identity(api_key, ctx, now, true)? } else { None };
    let account_key = identity.as_ref().map(|i| i.account_key.clone()).unwrap_or_else(|| fallback_account_key(api_key));
    let mut row = json!({
        "provider": "ollama", "accountKey": account_key, "source": "api", "status": "ok",
        "updatedAt": updated_at, "windows": windows
    });
    if let Some(identity) = &identity {
        row["accountKeyAliases"] = json!([fallback_account_key(api_key)]);
        if !identity.account_email.is_empty() {
            row["accountEmail"] = json!(identity.account_email);
        }
        if !identity.account_label.is_empty() {
            row["accountLabel"] = json!(identity.account_label);
        }
    }
    let mut rows = vec![row];
    if allow_cache {
        for previous in &options.previous_limits {
            if previous.provider == "ollama" && !previous.account_key.is_empty() && previous.account_key != account_key
            {
                rows.push(json!({ "provider": "ollama", "accountKey": previous.account_key, "removed": true }));
            }
        }
    }
    Ok(rows)
}

fn is_auth_url(url: &Url) -> bool {
    let (host, path) = (url.host.as_str(), url.path.to_ascii_lowercase());
    ((host == "ollama.com" || host == "www.ollama.com") && path == "/signin")
        || host == "signin.ollama.com"
        || (host.ends_with(".workos.com") && path.starts_with("/user_management/authorize"))
}

fn should_attach_cookie(url: &Url) -> bool {
    url.scheme == "https" && (url.host == "ollama.com" || url.host == "www.ollama.com")
}

/// `requestSettings`: manual redirects, the Cookie only on HTTPS Ollama.
fn request_settings(ctx: &ProbeContext, cookie_header: &str) -> Result<crate::http::Response, ProbeError> {
    let mut url = Url::parse(OLLAMA_SETTINGS_URL).ok_or_else(|| ProbeError::unavailable("bad settings URL"))?;
    for _ in 0..=4 {
        let mut request = Request::get(url.href());
        if should_attach_cookie(&url) {
            request = request.header("Cookie", cookie_header);
        }
        let request = request
            .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
            .header("Accept-Language", "en-US,en;q=0.9")
            .header("User-Agent", BROWSER_USER_AGENT)
            .manual_redirect();
        let response = ctx.http.send(request)?;
        if response.status < 300 || response.status >= 400 {
            return Ok(response);
        }
        let next = response.header("location").and_then(|l| url.join(l));
        let Some(next) = next else { return Err(ProbeError::unavailable("Ollama redirect missing Location")) };
        if is_auth_url(&next) {
            return Err(ProbeError::unauthorized("Ollama session expired"));
        }
        if !should_attach_cookie(&next) {
            return Err(ProbeError::unavailable("Ollama redirected outside its HTTPS origin"));
        }
        url = next;
    }
    Err(ProbeError::unavailable("Ollama returned too many redirects"))
}

fn fetch_cookie_limits(cookie_header: &str, ctx: &ProbeContext, updated_at: &str) -> Result<Value, ProbeError> {
    let response = request_settings(ctx, cookie_header)?;
    match response.status {
        401 | 403 => return Err(ProbeError::unauthorized(format!("Ollama settings returned {}", response.status))),
        429 => {
            return Err(ProbeError::new(
                tm_core::limits::LimitStatus::SourceRateLimited,
                "Ollama settings returned 429",
            ));
        }
        _ if !response.ok() => {
            return Err(ProbeError::unavailable(format!("Ollama settings returned {}", response.status)));
        }
        _ => {}
    }
    let html = response.text();
    let parsed = parse_ollama_usage_html(&html);
    if parsed.windows.is_empty() {
        return Err(if looks_signed_out(&html) {
            ProbeError::unauthorized("Ollama settings page had no usage meters")
        } else {
            ProbeError::unavailable("Ollama settings page had no usage meters")
        });
    }
    let fallback = cookie_account_key(cookie_header);
    let mut row = json!({
        "provider": "ollama",
        "accountKey": if parsed.account_email.is_empty() { fallback.clone() } else { hash_key(&["ollama", &parsed.account_email]) },
        "accountEmail": parsed.account_email,
        "accountLabel": parsed.plan_name,
        "source": "web", "status": "ok", "updatedAt": updated_at, "windows": parsed.windows
    });
    if !parsed.account_email.is_empty() {
        row["accountKeyAliases"] = json!([fallback]);
    }
    Ok(row)
}

/// `fetchOllamaLimits`.
pub fn fetch_ollama_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    now: i64,
    allow_cache: bool,
    bypass_validation_cache: bool,
) -> Result<Vec<Value>, ProbeError> {
    let updated_at = iso_from_ms(now);
    let api_key = ollama_api_key(&ctx.env, &setting_secret(&options.settings, "ollamaApiKey"));
    if !api_key.is_empty() {
        return fetch_api_limits(&api_key, options, ctx, now, &updated_at, allow_cache);
    }
    let cookie =
        ollama_session_cookie(&ctx.env, options.settings.get("ollamaCookie").and_then(Value::as_str).unwrap_or(""));
    if cookie.is_empty() {
        return Ok(vec![status_row("web", "notConfigured", &updated_at)]);
    }
    if !bypass_validation_cache && let Some(cached) = consume_validation(&cookie, now) {
        return Ok(vec![cached]);
    }
    match fetch_cookie_limits(&cookie, ctx, &updated_at) {
        Ok(row) => Ok(vec![row]),
        Err(e) if e.is_abort() => Err(e),
        Err(e) => Ok(vec![status_row("web", e.provider_status().as_str(), &updated_at)]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;

    const SETTINGS_HTML: &str = r#"
<span>Cloud Usage</span><span>Pro</span>
<span id="header-email">USER@example.com</span>
<section aria-label="Session usage 14.5% used">
  <div style="width: 14.5%"></div>
  <div data-time="2026-07-09T08:00:00Z">Resets soon</div>
</section>
<section><span>Weekly usage</span><span>10.3% used</span>
  <div data-time="2026-07-13T00:00:00Z"></div>
</section>"#;

    const MONTHLY: &str = r#"
<section>
  <h2><span>Included usage</span><span class="badge">pro</span
  ></h2>
  <h2 id="header-email">FIXTURE@example.com</h2>
  <div><span>Monthly usage</span><span>$7.50 of $60 used</span
  >
    <div data-usage-track aria-label="Monthly usage $7.50 of $60 used">
      <div style="width: 12.5%;"></div>
    </div>
    <p>Free usage credits can be used with the following cloud models:</p>
    <div data-time="2026-11-25T12:00:00Z">Resets in 4 weeks.</div>
  </div>
</section>"#;

    const WALLET: &str = r#"
<section>
  <div><h2>Usage credits<span>pro</span></h2>
    <span>$18.25</span>
    <p>Refills to $30 in 3 weeks.</p>
  </div>
  <div><span>Monthly credits used</span><span>$4.50</span></div>
</section>"#;

    fn opts(pairs: &[(&str, &str)]) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        for (k, v) in pairs {
            o.settings.insert(k.to_string(), json!(v));
        }
        o
    }

    fn html(status: u16, body: &str, location: Option<&str>) -> Result<Response, ProbeError> {
        let headers = location.map(|l| vec![("Location".to_string(), l.to_string())]).unwrap_or_default();
        Ok(Response::new(status, headers, body.as_bytes().to_vec()))
    }

    fn run(o: &ProbeOptions, fixtures: &Arc<FixtureTransport>, bypass: bool) -> Vec<Value> {
        let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
        fetch_ollama_limits(o, &ctx, now_ms(), true, bypass).unwrap()
    }

    fn labels(windows: &[Value]) -> Vec<String> {
        windows.iter().map(|w| w["label"].as_str().unwrap_or("").to_string()).collect()
    }

    #[test]
    fn cookie_normalization() {
        assert_eq!(normalize_ollama_cookie_header("wos-session=current"), "wos-session=current");
        assert_eq!(
            normalize_ollama_cookie_header("Cookie: aid=1; wos-session=current; cf_clearance=ok"),
            "aid=1; wos-session=current; cf_clearance=ok"
        );
        assert_eq!(normalize_ollama_cookie_header(&format!("{}==", "a".repeat(80))), "");
        assert_eq!(normalize_ollama_cookie_header("foo__Secure-session=wrong; aid=1"), "");
        assert_eq!(
            normalize_ollama_cookie_header("foo__Secure-session=wrong; __Secure-session=right"),
            "foo__Secure-session=wrong; __Secure-session=right"
        );
        let env: Env = [("OLLAMA_COOKIE".to_string(), "wos-session=env".to_string())].into();
        assert_eq!(ollama_session_cookie(&env, "wos-session=settings"), "wos-session=settings");
        assert_eq!(ollama_session_cookie(&env, ""), "wos-session=env");
        let env: Env = [("OLLAMA_API_KEY".to_string(), "legacy-key".to_string())].into();
        assert_eq!(ollama_api_key(&env, "settings-key"), "settings-key");
        assert_eq!(ollama_api_key(&env, ""), "legacy-key");
    }

    #[test]
    fn parses_settings_page() {
        let p = parse_ollama_usage_html(SETTINGS_HTML);
        assert_eq!((p.plan_name.as_str(), p.account_email.as_str()), ("Pro", "user@example.com"));
        let s = p.window("session").unwrap();
        assert_eq!((s["usedPercent"].as_f64(), s["windowMinutes"].as_f64()), (Some(14.5), Some(300.0)));
        assert_eq!(s["resetsAt"], "2026-07-09T08:00:00.000Z");
        let w = p.window("weekly").unwrap();
        assert_eq!((w["usedPercent"].as_f64(), w["windowMinutes"].as_f64()), (Some(10.3), Some(10080.0)));

        let p = parse_ollama_usage_html(
            r#"<section>Weekly usage<div style="width: 80%"></div></section>
               <section>Hourly usage<span>25% used</span></section>"#,
        );
        let k: Vec<(&str, f64)> =
            p.windows.iter().map(|w| (w["kind"].as_str().unwrap(), w["usedPercent"].as_f64().unwrap())).collect();
        assert_eq!(k, [("session", 25.0), ("weekly", 80.0)]);
        assert_eq!(p.window("session").unwrap()["windowMinutes"], 60.0);

        let p = parse_ollama_usage_html(
            r#"<h2><span>Cloud usage</span><span class="badge">free</span
    ></h2>
    <div><span>Session usage</span><span>0% used</span>
      <div aria-label="Session usage 0% used"></div>
      <div class="local-time" data-time="2026-07-12T06:00:00Z">Resets in 2 hours.</div></div>
    <div><span>Weekly usage</span><span>0% used</span>
      <div aria-label="Weekly usage 0% used"></div>
      <div class="local-time" data-time="2026-07-13T00:00:00Z">Resets in 20 hours.</div></div>"#,
        );
        assert_eq!(p.plan_name, "free");
        assert_eq!(p.window("session").unwrap()["resetsAt"], "2026-07-12T06:00:00.000Z");
        assert_eq!(p.window("weekly").unwrap()["resetsAt"], "2026-07-13T00:00:00.000Z");
    }

    #[test]
    fn monthly_free_and_wallet_blocks() {
        let p = parse_ollama_usage_html(MONTHLY);
        assert_eq!((p.plan_name.as_str(), p.account_email.as_str()), ("pro", "fixture@example.com"));
        assert_eq!(
            p.windows,
            vec![json!({
                "kind": "billing", "metric": "credits", "label": "Included credits", "used": 7.5, "limit": 60.0,
                "remaining": 52.5, "currency": "USD", "usedPercent": 12.5,
                "resetsAt": "2026-11-25T12:00:00.000Z", "showMeter": true
            })]
        );

        let free = MONTHLY
            .replace(">pro</span", ">free</span")
            .replace("Monthly usage", "Free usage")
            .replace("$7.50 of $60 used", "69.5% used")
            .replacen("12.5%", "69.5%", 1);
        let p = parse_ollama_usage_html(&free);
        assert_eq!(
            p.windows,
            vec![json!({ "kind": "billing", "label": "Monthly", "usedPercent": 69.5,
            "resetsAt": "2026-11-25T12:00:00.000Z", "showMeter": true })]
        );

        let p = parse_ollama_usage_html(WALLET);
        assert_eq!(p.plan_name, "pro");
        assert_eq!(
            p.windows,
            vec![
                json!({ "kind": "billing", "metric": "credits", "label": "Credit balance", "remaining": 18.25, "currency": "USD",
                "showMeter": false, "resetDescription": "Refills to $30 in 3 weeks." }),
                json!({ "kind": "billing", "metric": "spend", "label": "Monthly credits used", "used": 4.5, "currency": "USD", "showMeter": false }),
            ]
        );
        assert_eq!(
            labels(&parse_ollama_usage_html(&WALLET.replace("<span>$18.25</span>", "")).windows),
            ["Monthly credits used"]
        );
        assert_eq!(
            labels(&parse_ollama_usage_html(&WALLET.replace("<span>$4.50</span>", "")).windows),
            ["Credit balance"]
        );
        for label in ["Previous Monthly credits used", "Monthly credits used estimate"] {
            assert_eq!(
                labels(&parse_ollama_usage_html(&WALLET.replace("Monthly credits used", label)).windows),
                ["Credit balance"]
            );
        }
        let outside = "<section><h2>Usage credits<span>pro</span></h2><span>$0.00</span></section>\
            <section><span>Monthly credits used</span><span>$99</span><p>Refills to $100 in 2 weeks.</p></section>";
        assert_eq!(
            parse_ollama_usage_html(outside).windows,
            vec![json!({ "kind": "billing", "metric": "credits",
            "label": "Credit balance", "remaining": 0.0, "currency": "USD", "showMeter": false, "resetDescription": "" })]
        );
        assert_eq!(
            parse_ollama_usage_html(&WALLET.replace("3 weeks.", "3 weeks")).windows[0]["resetDescription"],
            "Refills to $30 in 3 weeks"
        );

        let legacy = r#"<section><span>Weekly usage</span><span>42% used</span><div data-time="2026-11-02T00:00:00Z"></div></section>"#;
        let p = parse_ollama_usage_html(&format!("{MONTHLY}{legacy}{WALLET}"));
        let got: Vec<(String, Option<f64>)> = p
            .windows
            .iter()
            .map(|w| {
                let label =
                    w["label"].as_str().map(str::to_string).unwrap_or_else(|| w["kind"].as_str().unwrap().to_string());
                (label, w["usedPercent"].as_f64())
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("weekly".into(), Some(42.0)),
                ("Included credits".into(), Some(12.5)),
                ("Credit balance".into(), None),
                ("Monthly credits used".into(), None)
            ]
        );
    }

    #[test]
    fn monthly_currency_and_non_content() {
        let dollars = |v: &str| format!("<span>Monthly usage</span><span>{v}</span>");
        assert_eq!(parse_ollama_usage_html(&dollars("$1,250 of $5,000 used")).windows[0]["usedPercent"], 25.0);
        for v in ["$1,25 of $60 used", "$7.50 of $5,00 used", "$0 of $0 used"] {
            assert!(parse_ollama_usage_html(&dollars(v)).windows.is_empty(), "{v}");
            let fallback = parse_ollama_usage_html(&format!("{}<div style=\"width: 17%\"></div>", dollars(v)));
            assert_eq!(fallback.windows[0]["usedPercent"], 17.0);
            assert!(fallback.windows[0].get("metric").is_none());
        }
        assert!(parse_ollama_usage_html("<p>Free usage credits apply.</p><span>83% used</span>").windows.is_empty());
        assert!(
            parse_ollama_usage_html("<script><span>Monthly usage</span><span>83% used</span></script>")
                .windows
                .is_empty()
        );
        let alt = parse_ollama_usage_html(
            "<span>Monthly usage</span><span>unavailable</span><span>Free usage</span><span>17% used</span>",
        );
        assert_eq!((alt.windows.len(), alt.windows[0]["usedPercent"].as_f64()), (1, Some(17.0)));
        for ignored in ["<!-- ignored -->", "<script>ignored</script>", "<style>ignored</style>"] {
            assert!(
                parse_ollama_usage_html(&format!("<span>Mont{ignored}hly usage</span><span>17% used</span>"))
                    .windows
                    .is_empty()
            );
        }
    }

    #[test]
    fn balance_payloads() {
        let legacy = json!({ "included": {
            "session": { "remaining_percent": 85.61, "resets_at": "2026-10-23T14:00:00Z" },
            "weekly": { "remaining_percent": 33.37, "resets_at": "2026-10-26T00:00:00Z" } } });
        let w = parse_ollama_balance(&legacy).unwrap();
        assert_eq!((w[0]["usedPercent"].as_f64(), w[1]["usedPercent"].as_f64()), (Some(14.39), Some(66.63)));
        assert_eq!(w[0]["resetsAt"], "2026-10-23T14:00:00.000Z");
        let w = parse_ollama_balance(&json!({ "included": { "balance_usd": 45, "allowance_usd": 60,
            "period": { "until": "2026-11-08T08:00:00Z" } }, "purchased": { "balance_usd": 12.5 } }))
        .unwrap();
        assert_eq!(w.len(), 3);
        assert_eq!((w[0]["used"].as_f64(), w[0]["remaining"].as_f64()), (Some(15.0), Some(45.0)));
        assert_eq!(w[0]["resetsAt"], "2026-11-08T08:00:00.000Z");
        assert!(parse_ollama_balance(&json!({})).is_none());
        assert!(parse_ollama_balance(&json!({ "included": { "balance_usd": 1 } })).is_none());
        assert!(parse_ollama_balance(&json!({ "included": { "session": { "remaining_percent": "n/a" } } })).is_none());
        assert!(parse_ollama_balance(&json!({ "included": { "balance_usd": null, "allowance_usd": 60 } })).is_none());
        assert!(parse_ollama_balance(&json!({ "included": { "balance_usd": "", "allowance_usd": 60 } })).is_none());
        let w = parse_ollama_balance(&json!({ "included": { "balance_usd": "52.50", "allowance_usd": 60 }, "purchased": { "balance_usd": "18.25" } })).unwrap();
        assert_eq!(labels(&w), ["Included credits", "Credit balance", "Monthly credits used"]);
    }

    #[test]
    fn cookie_lane_fetch_redirects_and_statuses() {
        let fixtures = FixtureTransport::new();
        fixtures.respond(OLLAMA_SETTINGS_URL, html(200, SETTINGS_HTML, None));
        let rows = run(&opts(&[("ollamaCookie", "wos-session=current; aid=1")]), &fixtures, true);
        assert_eq!(rows[0]["accountKey"], json!(hash_key(&["ollama", "user@example.com"])));
        assert_eq!((rows[0]["accountLabel"].as_str(), rows[0]["status"].as_str()), (Some("Pro"), Some("ok")));
        assert!(
            fixtures.requests.lock().unwrap()[0]
                .headers
                .contains(&("Cookie".into(), "wos-session=current; aid=1".into()))
        );

        let fixtures = FixtureTransport::new();
        fixtures.respond(OLLAMA_SETTINGS_URL, html(307, "", Some("/settings/")));
        fixtures.respond("https://ollama.com/settings/", html(200, SETTINGS_HTML, None));
        let rows = run(&opts(&[("ollamaCookie", "wos-session=current")]), &fixtures, true);
        assert_eq!(rows[0]["status"], "ok");
        assert_eq!(fixtures.requests.lock().unwrap().len(), 2);
        assert!(fixtures.requests.lock().unwrap().iter().all(|r| r.redirect == crate::http::Redirect::Manual));

        for (response, expected) in [
            (html(302, "", Some("https://signin.ollama.com/start")), "unauthorized"),
            (html(302, "", Some("https://example.com/")), "unavailable"),
            (html(200, "<form action=\"/signin\"><input type=\"email\"></form>", None), "unauthorized"),
            (html(401, "", None), "unauthorized"),
            (html(429, "", None), "sourceRateLimited"),
            (Err(ProbeError::unavailable("network down").with_code("ECONNRESET")), "unavailable"),
        ] {
            let fixtures = FixtureTransport::new();
            fixtures.respond(OLLAMA_SETTINGS_URL, response);
            assert_eq!(run(&opts(&[("ollamaCookie", "wos-session=value")]), &fixtures, true)[0]["status"], expected);
        }
    }

    #[test]
    fn validation_cache_is_one_shot() {
        let cookie = "wos-session=one-shot-cache-rs";
        let fixtures = FixtureTransport::new();
        fixtures.respond(OLLAMA_SETTINGS_URL, html(200, SETTINGS_HTML, None));
        let validated = run(&opts(&[("ollamaCookie", cookie)]), &fixtures, true).remove(0);
        remember_ollama_validation(cookie, &validated, now_ms());
        let failing = FixtureTransport::new();
        failing.respond(OLLAMA_SETTINGS_URL, html(500, "", None));
        assert_eq!(run(&opts(&[("ollamaCookie", cookie)]), &failing, false)[0]["status"], "ok");
        assert_eq!(failing.requests.lock().unwrap().len(), 0);
        assert_eq!(run(&opts(&[("ollamaCookie", cookie)]), &failing, false)[0]["status"], "unavailable");
        assert_eq!(failing.requests.lock().unwrap().len(), 1);
    }

    #[test]
    fn api_lane_identity_cache_and_removals() {
        let balance = json!({ "included": { "session": { "remaining_percent": 85.61 }, "weekly": { "remaining_percent": 33.37 } } });
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(OLLAMA_BALANCE_URL, 200, &balance);
        fixtures.respond_json(OLLAMA_ME_URL, 200, &json!({ "Email": "User@Example.com", "Plan": "pro" }));
        let key = "ollama-key-identity-rs";
        let rows = run(&opts(&[("ollamaApiKey", key), ("ollamaCookie", "wos-session=x")]), &fixtures, false);
        assert_eq!(rows[0]["accountKey"], json!(hash_key(&["ollama", "user@example.com"])));
        assert_eq!(rows[0]["accountKeyAliases"], json!([fallback_account_key(key)]));
        assert_eq!(
            (rows[0]["accountEmail"].as_str(), rows[0]["accountLabel"].as_str()),
            (Some("user@example.com"), Some("pro"))
        );
        {
            let requests = fixtures.requests.lock().unwrap();
            assert_eq!(
                requests.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(),
                [OLLAMA_BALANCE_URL, OLLAMA_ME_URL]
            );
            assert_eq!(requests[1].method, reqwest::Method::POST);
            assert!(requests.iter().all(|r| r.redirect == crate::http::Redirect::Manual));
        }
        // Cached: no second /api/me.
        run(&opts(&[("ollamaApiKey", key)]), &fixtures, false);
        assert_eq!(fixtures.requests.lock().unwrap().iter().filter(|r| r.url == OLLAMA_ME_URL).count(), 1);

        // A failed lookup falls back to the key identity and is not retried.
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(OLLAMA_BALANCE_URL, 200, &balance);
        fixtures.respond(OLLAMA_ME_URL, Ok(Response::new(500, vec![], Vec::new())));
        let mut o = opts(&[("ollamaApiKey", "ollama-key-failing-rs")]);
        o.previous_limits = vec![
            tm_core::limits::normalize_limit_provider(&json!({
            "provider": "ollama", "accountKey": "sha256:old", "status": "ok" }))
            .unwrap(),
        ];
        let rows = run(&o, &fixtures, false);
        assert_eq!(rows[0]["accountKey"], json!(fallback_account_key("ollama-key-failing-rs")));
        assert_eq!(rows[1], json!({ "provider": "ollama", "accountKey": "sha256:old", "removed": true }));
        run(&o, &fixtures, false);
        assert_eq!(fixtures.requests.lock().unwrap().iter().filter(|r| r.url == OLLAMA_ME_URL).count(), 1);

        for (code, status) in
            [(401, "unauthorized"), (403, "unauthorized"), (429, "sourceRateLimited"), (500, "unavailable")]
        {
            let fixtures = FixtureTransport::new();
            fixtures.respond(OLLAMA_BALANCE_URL, Ok(Response::new(code, vec![], Vec::new())));
            assert_eq!(
                run(&opts(&[("ollamaApiKey", "k"), ("ollamaCookie", "wos-session=x")]), &fixtures, false)[0]["status"],
                status
            );
            assert_eq!(fixtures.requests.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn server_account_proof() {
        let values: Values = [("ollamaApiKey".to_string(), "k1".to_string())].into();
        let fallback = fallback_account_key("k1");
        assert!(!is_ollama_server_account_key(&fallback, &values, std::slice::from_ref(&fallback)));
        assert!(is_ollama_server_account_key("sha256:email", &values, std::slice::from_ref(&fallback)));
        assert!(!is_ollama_server_account_key("sha256:email", &values, &[]));
        assert!(declaration().validate().is_ok());
    }
}
