//! The environment CLI-backed limit probes run under (upstream
//! `src/electron/limits/cliEnvironment.js`, `createLimitsCliEnvironment`).
//!
//! A CLI child (Claude Code, Codex, Kiro, agy, Grok, Aliyun, Ark, Muse)
//! makes its own network requests, so it must take the same route as this
//! app's HTTP: the app proxy setting (`proxyUrl` / `noProxy`) when set,
//! else the inherited proxy variables untouched, else — on macOS, where an
//! app launched from Finder inherits no shell variables — the system proxy
//! read from `scutil --proxy` (PAC and auto-discovery cannot be exported and
//! are left alone).

use std::net::{IpAddr, Ipv6Addr};
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

use regex::Regex;
use reqwest::Url;
use serde_json::{Map, Value};

use crate::Env;
use crate::error::ProbeError;
use crate::http::{SystemProxy, clean_proxy_url, resolve_proxy_config};
use crate::probe::CancelToken;
use crate::providers::helpers::{ProcessSpec, platform, run_process};

const PROXY_KEYS: [&str; 4] = ["http_proxy", "https_proxy", "all_proxy", "no_proxy"];
/// Loopback literals alongside the ranges CIDR-aware clients understand.
const LOCAL_BYPASS: [&str; 7] =
    ["localhost", ".localhost", "127.0.0.1", "127.0.0.0/8", "169.254.0.0/16", "::1", "fe80::/10"];
/// `BLOCKING_PROXY_URL`: an unusable proxy setting blocks rather than
/// falling back to a direct route.
const BLOCKING_PROXY_URL: &str = "http://proxy.invalid:1";

/// A proxy route for a child's environment.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProxyRoute {
    pub http_proxy: String,
    pub https_proxy: String,
    pub no_proxy: String,
}

/// `parseProxyUrl` → `normalizeProxyUrl`: `scheme://host[:port]`, or
/// `None` for anything a proxy setting may not hold.
pub fn normalize_proxy_url(value: &str) -> Option<String> {
    let raw = clean_proxy_url(value);
    if raw.is_empty() {
        return None;
    }
    let has_scheme = Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").expect("regex").is_match(&raw);
    let with_scheme = if has_scheme { raw.clone() } else { format!("http://{raw}") };
    let url = Url::parse(&with_scheme).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str().filter(|h| !h.is_empty())?;
    if (url.path() != "/" && !url.path().is_empty()) || url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    Some(match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

/// One supported `noProxy` entry (`parseNoProxyEntry`).
#[derive(Debug, Clone, PartialEq)]
struct BypassEntry {
    host: String,
    port: String,
    ip: bool,
    key: String,
}

fn canonical_ipv6(address: &str) -> Option<String> {
    address.parse::<Ipv6Addr>().ok().map(|ip| format!("[{ip}]"))
}

fn parse_no_proxy_entry(raw: &str) -> Option<Result<BypassEntry, ()>> {
    let value = raw.trim().to_lowercase();
    if value.is_empty() {
        return None;
    }
    let entry = |host: String, port: String, ip: bool| {
        let key = if port.is_empty() { host.clone() } else { format!("{host}:{port}") };
        Some(Ok(BypassEntry { host, port, ip, key }))
    };
    if value == "*" {
        return entry("*".into(), String::new(), false);
    }
    if value.parse::<Ipv6Addr>().is_ok() {
        return entry(canonical_ipv6(&value)?, String::new(), true);
    }
    let (mut rest, mut port) = (value.clone(), String::new());
    let bracketed = Regex::new(r"^\[([^\]]+)\](?::(\d+))?$").expect("regex");
    if let Some(c) = bracketed.captures(&value) {
        let Some(host) = canonical_ipv6(&c[1]) else { return Some(Err(())) };
        rest = host;
        port = c.get(2).map(|m| m.as_str().to_string()).unwrap_or_default();
    } else {
        if let Some(c) = Regex::new(r"^(.+):(\d+)$").expect("regex").captures(&value) {
            rest = c[1].to_string();
            port = c[2].to_string();
        }
        rest = rest.strip_prefix("*.").or_else(|| rest.strip_prefix('.')).unwrap_or(&rest).to_string();
        let ipv4 = rest.parse::<std::net::Ipv4Addr>().is_ok();
        let host_name = Regex::new(r"^[a-z0-9_-]+(?:\.[a-z0-9_-]+)*$").expect("regex");
        // A name the URL parser reads as an address (`10.0.0`, `0xc0000201`).
        let url_ip = Url::parse(&format!("http://{rest}/"))
            .ok()
            .and_then(|u| u.host_str().map(|h| h.parse::<IpAddr>().is_ok()))
            .unwrap_or(true);
        if !ipv4 && (!host_name.is_match(&rest) || url_ip) {
            return Some(Err(()));
        }
    }
    if !port.is_empty() && !port.parse::<u32>().is_ok_and(|p| (1..=65535).contains(&p)) {
        return Some(Err(()));
    }
    let ip = rest.starts_with('[') || rest.parse::<std::net::Ipv4Addr>().is_ok();
    entry(rest, port, ip)
}

/// `parsedNoProxyEntries`: supported entries, deduplicated; `*` alone.
fn parsed_no_proxy_entries(value: &str) -> Vec<BypassEntry> {
    let mut out: Vec<BypassEntry> = Vec::new();
    for part in value.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let Some(Ok(entry)) = parse_no_proxy_entry(part) else { continue };
        if out.iter().any(|e| e.key == entry.key) {
            continue;
        }
        out.push(entry);
    }
    if out.iter().any(|e| e.host == "*") {
        return vec![BypassEntry { host: "*".into(), port: String::new(), ip: false, key: "*".into() }];
    }
    out
}

/// `effectiveAppProxy(settings)`: the app proxy setting's route, if set.
fn effective_app_proxy(settings: &Map<String, Value>) -> Option<(String, Vec<BypassEntry>)> {
    let raw = clean_proxy_url(settings.get("proxyUrl").and_then(Value::as_str).unwrap_or(""));
    if raw.is_empty() {
        return None;
    }
    let url = normalize_proxy_url(&raw).unwrap_or_else(|| BLOCKING_PROXY_URL.to_string());
    let bypass = parsed_no_proxy_entries(settings.get("noProxy").and_then(Value::as_str).unwrap_or(""));
    Some((url, bypass))
}

fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        if !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

/// The top-level `key : value` lines of `scutil --proxy`.
fn mac_proxy_values(output: &str) -> std::collections::HashMap<String, String> {
    let line = Regex::new(r"(?m)^ {2}(\w+) : ([^\r\n]+)$").expect("regex");
    line.captures_iter(output).map(|c| (c[1].to_string(), c[2].trim().to_string())).collect()
}

/// `parseMacSystemProxy`: the top-level `scutil --proxy` settings, or
/// `None` when PAC / auto-discovery is on or no HTTP(S) proxy is enabled.
pub fn parse_mac_system_proxy(output: &str) -> Option<ProxyRoute> {
    let values = mac_proxy_values(output);
    let get = |k: &str| values.get(k).map(String::as_str);
    if get("ProxyAutoConfigEnable") == Some("1") || get("ProxyAutoDiscoveryEnable") == Some("1") {
        return None;
    }
    let proxy_for = |scheme: &str| -> String {
        let host = get(&format!("{scheme}Proxy")).unwrap_or("");
        let port = get(&format!("{scheme}Port")).unwrap_or("");
        if get(&format!("{scheme}Enable")) != Some("1")
            || host.is_empty()
            || port.is_empty()
            || !port.chars().all(|c| c.is_ascii_digit())
            || port.parse::<u64>().unwrap_or(0) < 1
        {
            return String::new();
        }
        let host = if host.parse::<Ipv6Addr>().is_ok() { format!("[{host}]") } else { host.to_string() };
        normalize_proxy_url(&format!("http://{host}:{port}")).unwrap_or_default()
    };
    let http_proxy = proxy_for("HTTP");
    let https_proxy = proxy_for("HTTPS");
    if http_proxy.is_empty() && https_proxy.is_empty() {
        return None;
    }
    let list = Regex::new(r"(?ms)^ {2}ExceptionsList : <array> \{\r?\n(.*?)^ {2}\}")
        .expect("regex")
        .captures(output)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    let entry = Regex::new(r"(?m)^ {4}\d+ : ([^\s,]+)\s*$").expect("regex");
    let exceptions = entry.captures_iter(&list).map(|c| {
        let e = c[1].to_string();
        e.strip_prefix("*.").map(|rest| format!(".{rest}")).unwrap_or(e)
    });
    let no_proxy = unique(exceptions.chain(LOCAL_BYPASS.iter().map(|s| s.to_string()))).join(",");
    Some(ProxyRoute { http_proxy, https_proxy, no_proxy })
}

/// Every proxy `scutil --proxy` reports as on, also the kinds
/// [`parse_mac_system_proxy`] cannot export (SOCKS, automatic configuration).
pub fn parse_system_proxy(output: &str) -> SystemProxy {
    let values = mac_proxy_values(output);
    let on = |key: &str| values.get(&format!("{key}Enable")).is_some_and(|v| v == "1");
    let address = |kind: &str| -> Option<String> {
        let host = values.get(&format!("{kind}Proxy")).filter(|h| on(kind) && !h.is_empty())?;
        let host = if host.parse::<Ipv6Addr>().is_ok() { format!("[{host}]") } else { host.clone() };
        let port = values.get(&format!("{kind}Port")).filter(|p| p.parse::<u16>().is_ok_and(|p| p > 0));
        crate::http::proxy_address(&match port {
            Some(port) => format!("http://{host}:{port}"),
            None => format!("http://{host}"),
        })
    };
    SystemProxy {
        http: address("HTTP"),
        https: address("HTTPS"),
        socks: address("SOCKS"),
        automatic: on("ProxyAutoConfig") || on("ProxyAutoDiscovery"),
    }
}

/// The macOS proxy settings now; nothing on other systems.
pub fn read_system_proxy() -> SystemProxy {
    if platform() != "darwin" {
        return SystemProxy::default();
    }
    read_mac_proxy(&CancelToken::new()).as_deref().map(parse_system_proxy).unwrap_or_default()
}

/// `withProxyEnvironment`: replace every proxy variable with `route`.
pub fn with_proxy_environment(env: &Env, route: &ProxyRoute, windows: bool) -> Env {
    let mut next: Env = env
        .iter()
        .filter(|(k, _)| !PROXY_KEYS.contains(&k.to_lowercase().as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (key, value) in
        [("http_proxy", &route.http_proxy), ("https_proxy", &route.https_proxy), ("no_proxy", &route.no_proxy)]
    {
        if value.is_empty() {
            continue;
        }
        next.insert(key.to_uppercase(), value.clone());
        // On Windows the names alias each other; POSIX CLIs differ in case.
        if !windows {
            next.insert(key.to_string(), value.clone());
        }
    }
    next
}

/// `readMacProxy`: `scutil --proxy` (1 s, 64 KiB).
fn read_mac_proxy(cancel: &CancelToken) -> Option<String> {
    let spec = ProcessSpec {
        command: "/usr/sbin/scutil",
        args: vec!["--proxy".into()],
        env: std::env::vars().collect(),
        cwd: None,
        timeout: Duration::from_millis(1000),
        max_output: 64 * 1024,
    };
    run_process(&spec, cancel).ok().filter(|o| o.success()).map(|o| o.stdout)
}

/// The app proxy setting (`proxyUrl` / `noProxy`) as upstream's
/// `getSettings()` sees it. The settings proxy itself is applied to HTTP by
/// A5.2 (WP5); whoever loads or changes it calls [`set_app_proxy_settings`].
fn app_proxy_settings() -> &'static RwLock<Map<String, Value>> {
    static SETTINGS: OnceLock<RwLock<Map<String, Value>>> = OnceLock::new();
    SETTINGS.get_or_init(|| RwLock::new(Map::new()))
}

/// Record the app proxy setting for CLI children (empty strings clear it).
pub fn set_app_proxy_settings(proxy_url: &str, no_proxy: &str) {
    if let Ok(mut settings) = app_proxy_settings().write() {
        settings.insert("proxyUrl".into(), Value::String(proxy_url.to_string()));
        settings.insert("noProxy".into(), Value::String(no_proxy.to_string()));
    }
}

/// `resolveLimitsCliEnv(env, signal)`: the environment a CLI child gets.
pub fn resolve_limits_cli_env(env: &Env, cancel: &CancelToken) -> Result<Env, ProbeError> {
    let settings = app_proxy_settings().read().map(|s| s.clone()).unwrap_or_default();
    resolve_with(env, &settings, cancel, platform(), read_mac_proxy)
}

fn resolve_with(
    env: &Env,
    settings: &Map<String, Value>,
    cancel: &CancelToken,
    platform: &str,
    read_mac_proxy: impl Fn(&CancelToken) -> Option<String>,
) -> Result<Env, ProbeError> {
    cancel.check()?;
    let windows = platform == "win32";
    let inherited = resolve_proxy_config(env);
    let mut app = effective_app_proxy(settings);
    let mut system = None;
    if app.is_none() && inherited.http_proxy.is_empty() && inherited.https_proxy.is_empty() && platform == "darwin" {
        system = read_mac_proxy(cancel).as_deref().and_then(parse_mac_system_proxy);
        cancel.check()?;
        app = effective_app_proxy(settings);
    }
    if let Some((url, bypass)) = app {
        let entries: Vec<String> = bypass
            .iter()
            .flat_map(|e| {
                if e.ip || e.host == "*" {
                    vec![e.key.clone()]
                } else {
                    let port = if e.port.is_empty() { String::new() } else { format!(":{}", e.port) };
                    vec![e.key.clone(), format!(".{}{port}", e.host)]
                }
            })
            .collect();
        let no_proxy = if entries.iter().any(|e| e == "*") {
            "*".to_string()
        } else {
            let extra = if windows { vec!["loopback".to_string()] } else { Vec::new() };
            unique(entries.into_iter().chain(LOCAL_BYPASS.iter().map(|s| s.to_string())).chain(extra)).join(",")
        };
        let route = ProxyRoute { http_proxy: url.clone(), https_proxy: url, no_proxy };
        return Ok(with_proxy_environment(env, &route, windows));
    }
    let Some(system) = system.filter(|_| inherited.http_proxy.is_empty() && inherited.https_proxy.is_empty()) else {
        return Ok(env.clone());
    };
    let mut next = with_proxy_environment(env, &system, windows);
    // Keep each CLI's existing case preference when both spellings are set.
    for name in ["NO_PROXY", "no_proxy"] {
        let own = clean_proxy_url(env.get(name).map(String::as_str).unwrap_or(""));
        let bypass = if own.is_empty() { inherited.no_proxy.clone() } else { own };
        if !bypass.is_empty() {
            let value = if bypass == "*" { "*".to_string() } else { format!("{bypass},{}", system.no_proxy) };
            next.insert(name.to_string(), value);
        }
    }
    Ok(next)
}

// ---------------------------------------------------------------------------
// WSL (upstream `src/shared/wslUsage.js`)
// ---------------------------------------------------------------------------

/// `parseRunningWslDistros`: `wsl.exe` prints UTF-16LE unless `WSL_UTF8=1`.
pub fn parse_running_wsl_distros(output: &[u8]) -> Vec<String> {
    let utf16 = output.contains(&0) || output.starts_with(&[0xff, 0xfe]);
    let text = if utf16 {
        let units: Vec<u16> = output.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(output).into_owned()
    };
    text.split('\n')
        .map(|l| l.trim_end_matches('\r').replace(['\u{0}', '\u{feff}'], "").trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// `listRunningWslDistros`: only when WSL is installed (the read-only
/// `reg query` gate cannot trigger an install); 5 s per command.
pub fn list_running_wsl_distros(cancel: &CancelToken) -> Vec<String> {
    if platform() != "win32" {
        return Vec::new();
    }
    let run = |command: &str, args: &[&str]| -> Option<Vec<u8>> {
        let spec = ProcessSpec {
            command,
            args: args.iter().map(|a| a.to_string()).collect(),
            env: std::env::vars().collect(),
            cwd: None,
            timeout: Duration::from_millis(5000),
            max_output: 64 * 1024,
        };
        // `run_process` decodes text lossily; the UTF-16 output survives as
        // NUL-interleaved ASCII, which the parser handles.
        run_process(&spec, cancel).ok().filter(|o| o.success()).map(|o| o.stdout.into_bytes())
    };
    if run("reg", &["query", "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Lxss"]).is_none() {
        return Vec::new();
    }
    run("wsl.exe", &["--list", "--quiet", "--running"]).map(|out| parse_running_wsl_distros(&out)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SCUTIL: &str = "<dictionary> {\n  ExceptionsList : <array> {\n    0 : *.local\n    1 : 169.254/16\n  }\n  HTTPEnable : 1\n  HTTPPort : 7890\n  HTTPProxy : 127.0.0.1\n  HTTPSEnable : 1\n  HTTPSPort : 7890\n  HTTPSProxy : 127.0.0.1\n}\n";

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn parses_wsl_distros_in_both_encodings() {
        let utf16: Vec<u8> = "Ubuntu\r\nDebian\r\n".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(parse_running_wsl_distros(&utf16), ["Ubuntu", "Debian"]);
        assert_eq!(parse_running_wsl_distros(b"Ubuntu-22.04\n\n"), ["Ubuntu-22.04"]);
    }

    #[test]
    fn parses_scutil_and_skips_pac() {
        let route = parse_mac_system_proxy(SCUTIL).unwrap();
        assert_eq!(route.http_proxy, "http://127.0.0.1:7890");
        assert_eq!(route.https_proxy, "http://127.0.0.1:7890");
        assert!(route.no_proxy.starts_with(".local,169.254/16,localhost,"));
        let pac = SCUTIL.replace("  HTTPEnable : 1\n", "  HTTPEnable : 1\n  ProxyAutoConfigEnable : 1\n");
        assert!(parse_mac_system_proxy(&pac).is_none());
        assert!(parse_mac_system_proxy("<dictionary> {\n  HTTPEnable : 0\n}\n").is_none());
    }

    #[test]
    fn reads_every_kind_of_system_proxy() {
        let some = |s: &str| Some(s.to_string());
        let all = parse_system_proxy(SCUTIL);
        assert_eq!((all.http, all.https, all.socks), (some("127.0.0.1:7890"), some("127.0.0.1:7890"), None));
        let socks = parse_system_proxy(
            "<dictionary> {\n  HTTPEnable : 0\n  HTTPPort : 7890\n  HTTPProxy : 127.0.0.1\n  SOCKSEnable : 1\n  SOCKSPort : 1080\n  SOCKSProxy : ::1\n}\n",
        );
        assert_eq!(socks, SystemProxy { socks: some("[::1]:1080"), ..Default::default() });
        // The PAC URL may hold a token: only the fact is kept.
        let pac = parse_system_proxy(
            "<dictionary> {\n  ProxyAutoConfigEnable : 1\n  ProxyAutoConfigURLString : http://h/x.pac?token=1\n}\n",
        );
        assert_eq!(pac, SystemProxy { automatic: true, ..Default::default() });
        assert_eq!(parse_system_proxy(""), SystemProxy::default());
    }

    #[test]
    fn system_proxy_applies_only_without_inherited_or_app_proxy() {
        let cancel = CancelToken::new();
        let read = |_: &CancelToken| Some(SCUTIL.to_string());
        let out = resolve_with(&env(&[("PATH", "/bin"), ("no_proxy", "corp")]), &Map::new(), &cancel, "darwin", read)
            .unwrap();
        assert_eq!(out["HTTPS_PROXY"], "http://127.0.0.1:7890");
        assert_eq!(out["https_proxy"], "http://127.0.0.1:7890");
        assert!(out["no_proxy"].starts_with("corp,.local"));
        // An inherited proxy is left to the CLI.
        let inherited = env(&[("HTTPS_PROXY", "http://corp:8080")]);
        assert_eq!(resolve_with(&inherited, &Map::new(), &cancel, "darwin", read).unwrap(), inherited);
        // Not macOS: untouched.
        let plain = env(&[("PATH", "/bin")]);
        assert_eq!(resolve_with(&plain, &Map::new(), &cancel, "linux", read).unwrap(), plain);
    }

    #[test]
    fn app_proxy_wins_and_bad_settings_block() {
        let cancel = CancelToken::new();
        let never = |_: &CancelToken| -> Option<String> { panic!("system proxy must not be read") };
        let mut settings = Map::new();
        settings.insert("proxyUrl".into(), json!("127.0.0.1:7897"));
        settings.insert("noProxy".into(), json!("*.corp.example, 10.0.0.1, [::1]:8080"));
        let out = resolve_with(
            &env(&[("HTTP_PROXY", "http://old:1"), ("all_proxy", "socks5://x")]),
            &settings,
            &cancel,
            "linux",
            never,
        )
        .unwrap();
        assert_eq!(out["HTTP_PROXY"], "http://127.0.0.1:7897");
        assert!(!out.contains_key("all_proxy"));
        assert!(out["NO_PROXY"].starts_with("corp.example,.corp.example,10.0.0.1,[::1]:8080,localhost"));
        settings.insert("proxyUrl".into(), json!("socks5://127.0.0.1:1"));
        let out = resolve_with(&Env::new(), &settings, &cancel, "linux", never).unwrap();
        assert_eq!(out["HTTPS_PROXY"], BLOCKING_PROXY_URL);
        assert_eq!(normalize_proxy_url("https://proxy.example:8443/"), Some("https://proxy.example:8443".into()));
        assert_eq!(normalize_proxy_url("http://user:pw@proxy:1"), None);
    }
}
