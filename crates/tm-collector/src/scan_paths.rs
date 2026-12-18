//! Custom scan paths (upstream `src/shared/customScanPaths.js`): the
//! per-client extra roots from settings, normalised, and the
//! `TOKSCALE_EXTRA_DIRS` value the scanner needs.
//!
//! The engine sets [`tokscale_extra_dirs_env`]'s result as `TOKSCALE_EXTRA_DIRS`
//! on every scan `Command` (when non-empty) and folds
//! [`custom_scan_paths_fingerprint`] into its anchor config fingerprint.

use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

pub const MAX_CUSTOM_SCAN_PATHS: usize = 64;
pub const MAX_CUSTOM_SCAN_PATHS_PER_CLIENT: usize = 16;
pub const MAX_CUSTOM_SCAN_PATH_LENGTH: usize = 4096;
pub const LIMIT_ERROR_GLOBAL: &str = "custom-scan-path-limit-global";
pub const LIMIT_ERROR_PER_CLIENT: &str = "custom-scan-path-limit-per-client";

/// `CUSTOM_SCAN_CLIENT_IDS` in catalog order: catalog ids minus fork-only
/// clients and those whose scanner ignores extra roots (opencode, cursor,
/// goose, proma).
pub const CUSTOM_SCAN_CLIENT_IDS: &[&str] = &[
    "claude",
    "codex",
    "hermes",
    "openclaw",
    "antigravity",
    "gemini",
    "cline",
    "amp",
    "droid",
    "kimi",
    "qwen",
    "grok",
    "copilot",
    "pi",
    "omp",
    "senpi",
    "zed",
    "kilo",
    "commandcode",
    "mimo",
    "muse",
    "zcode",
    "kiro",
    "codebuddy",
    "workbuddy",
    "qoder",
    "reasonix",
    "dsh",
    "cherrystudio",
    "lmstudio",
    "unsloth",
    "devin",
    "fx",
    "mcode",
    "mistral",
    "prime-agent",
    "jcode",
    "junie",
    "opencodereview",
];

/// `LEGACY_CLIENT_ID_ALIASES`, inverted: current id → legacy keys.
fn legacy_keys(client: &str) -> &'static [&'static str] {
    match client {
        "kilo" => &["kilocode"],
        "devin" => &["devin-cli", "devin-desktop"],
        "mimo" => &["micode"],
        _ => &[],
    }
}

/// `tokscaleCustomScanClientIds`: the tokscale ids a custom root is handed to.
pub fn custom_scan_client_ids(client: &str) -> Vec<&str> {
    match client {
        "mistral" => vec!["vibe"],
        "antigravity" => vec!["antigravity", "antigravity-cli"],
        "mimo" => vec!["micode", "micode-desktop"],
        "kilo" => vec!["kilocode"],
        "devin" => vec!["devin-cli", "devin-desktop"],
        other => vec![other],
    }
}

fn is_absolute(value: &str, windows: bool) -> bool {
    if windows {
        let b = value.as_bytes();
        (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
            || (value.starts_with("\\\\") && value.len() > 2 && !value[2..].starts_with('\\'))
    } else {
        value.starts_with('/')
    }
}

/// `normalizeCustomScanPaths`: valid absolute paths per supported client
/// (catalog order, deduped — case-insensitively on Windows — legacy keys
/// folded, no commas/NUL/newlines), capped at 16 per client and 64 total.
pub fn normalize_custom_scan_paths(value: &Value) -> Vec<(String, Vec<String>)> {
    normalize_for(value, cfg!(windows))
}

fn valid_for(value: &Value, windows: bool) -> Vec<(String, Vec<String>)> {
    let Some(obj) = value.as_object() else { return Vec::new() };
    let mut result = Vec::new();
    for client in CUSTOM_SCAN_CLIENT_IDS {
        let mut paths: Vec<String> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for key in std::iter::once(*client).chain(legacy_keys(client).iter().copied()) {
            for raw in obj.get(key).and_then(Value::as_array).into_iter().flatten() {
                let dir = raw.as_str().map(str::trim).unwrap_or("");
                if dir.is_empty() || dir.chars().count() > MAX_CUSTOM_SCAN_PATH_LENGTH || !is_absolute(dir, windows) {
                    continue;
                }
                // TOKSCALE_EXTRA_DIRS is comma-separated with no escaping.
                if dir.contains([',', '\0', '\r', '\n']) {
                    continue;
                }
                let key = if windows { dir.to_lowercase() } else { dir.to_string() };
                if seen.contains(&key) {
                    continue;
                }
                seen.push(key);
                paths.push(dir.to_string());
            }
        }
        if !paths.is_empty() {
            result.push((client.to_string(), paths));
        }
    }
    result
}

fn normalize_for(value: &Value, windows: bool) -> Vec<(String, Vec<String>)> {
    let mut total = 0;
    let mut result = Vec::new();
    for (client, paths) in valid_for(value, windows) {
        let remaining = MAX_CUSTOM_SCAN_PATHS - total;
        if remaining == 0 {
            break;
        }
        let paths: Vec<String> = paths.into_iter().take(MAX_CUSTOM_SCAN_PATHS_PER_CLIENT.min(remaining)).collect();
        total += paths.len();
        if !paths.is_empty() {
            result.push((client, paths));
        }
    }
    result
}

/// `customScanPathLimitError`: `""`, or the limit the raw value exceeds.
pub fn custom_scan_path_limit_error(value: &Value) -> &'static str {
    let mut total = 0;
    for (_, paths) in valid_for(value, cfg!(windows)) {
        if paths.len() > MAX_CUSTOM_SCAN_PATHS_PER_CLIENT {
            return LIMIT_ERROR_PER_CLIENT;
        }
        total += paths.len();
    }
    if total > MAX_CUSTOM_SCAN_PATHS { LIMIT_ERROR_GLOBAL } else { "" }
}

/// The normalised setting as a JSON object (what upstream persists).
pub fn normalized_value(value: &Value) -> Value {
    let map: Map<String, Value> = normalize_custom_scan_paths(value)
        .into_iter()
        .map(|(c, p)| (c, Value::Array(p.into_iter().map(Value::String).collect())))
        .collect();
    Value::Object(map)
}

/// `customScanPathsFingerprint`: empty when nothing is configured (so the
/// common case keeps existing anchors valid).
pub fn custom_scan_paths_fingerprint(value: &Value) -> String {
    let normalized = normalized_value(value);
    if normalized.as_object().is_some_and(|m| m.is_empty()) { String::new() } else { normalized.to_string() }
}

/// Inputs for Antigravity suppression (the built-in extension roots).
#[derive(Debug, Clone, Default)]
pub struct ScanPathContext {
    /// The OS profile home.
    pub profile_home: PathBuf,
    /// Tokscale's home (`tokscale_config::tokscale_home_dir`).
    pub tokscale_home: PathBuf,
    /// `GEMINI_CLI_HOME`, when set.
    pub gemini_cli_home: Option<PathBuf>,
    /// Antigravity ACP roots (T3/Orca) the scanner already covers.
    pub antigravity_acp_paths: Vec<PathBuf>,
    /// ACP roots only under the profile home (`profileOnlyAcpPaths`), which
    /// must be forwarded as `antigravity-cli` extra roots.
    pub profile_only_acp_paths: Vec<PathBuf>,
}

impl ScanPathContext {
    /// From the process environment, without ACP discovery.
    pub fn from_env() -> Self {
        let profile_home =
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default();
        Self {
            profile_home,
            tokscale_home: crate::tokscale_config::tokscale_home_dir(),
            gemini_cli_home: std::env::var("GEMINI_CLI_HOME").ok().filter(|v| !v.trim().is_empty()).map(PathBuf::from),
            ..Default::default()
        }
    }
}

/// Lexically normalised, symlink-resolved, case-folded on Windows.
fn canonical_dir(dir: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut out = PathBuf::new();
    for c in resolved.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    if cfg!(windows) { PathBuf::from(out.to_string_lossy().to_lowercase()) } else { out }
}

/// `dirContains`: `leaf` is `root` or inside it.
fn dir_contains(root: &Path, leaf: &Path) -> bool {
    leaf.starts_with(root)
}

fn antigravity_extension_dirs(ctx: &ScanPathContext) -> Vec<PathBuf> {
    let base = ctx.tokscale_home.join(".gemini");
    let mut dirs =
        vec![base.join("antigravity").join("conversations"), base.join("antigravity-insiders").join("conversations")];
    if let Some(configured) = &ctx.gemini_cli_home
        && canonical_dir(configured) != canonical_dir(&base)
    {
        for app in ["antigravity", "antigravity-insiders"] {
            dirs.push(configured.join(app).join("conversations"));
        }
    }
    dirs
}

fn covered_by_antigravity_extension(target: &Path, ctx: &ScanPathContext) -> bool {
    antigravity_extension_dirs(ctx).iter().any(|root| dir_contains(&canonical_dir(root), target))
}

/// `suppressedCustomScanIds`: a persisted Antigravity root inside a built-in
/// root drops its `antigravity-cli` leg (already scanned).
fn suppressed_ids<'a>(client: &'a str, dir: &str, ctx: &ScanPathContext) -> Vec<&'a str> {
    let ids = custom_scan_client_ids(client);
    if client != "antigravity" {
        return ids;
    }
    let target = canonical_dir(Path::new(dir));
    let covered_by_acp = ctx.antigravity_acp_paths.iter().any(|root| dir_contains(&canonical_dir(root), &target));
    if !covered_by_acp && !covered_by_antigravity_extension(&target, ctx) {
        return ids;
    }
    ids.into_iter().filter(|id| *id != "antigravity-cli").collect()
}

/// `tokscaleExtraDirsEnv`: the inherited `TOKSCALE_EXTRA_DIRS` followed by
/// `<tokscale id>:<dir>` for each custom root (and profile-only ACP roots).
pub fn tokscale_extra_dirs_env(value: &Value, inherited: &str, ctx: &ScanPathContext) -> String {
    let mut additions: Vec<(String, String)> = Vec::new();
    for (client, paths) in normalize_custom_scan_paths(value) {
        for dir in paths {
            for id in suppressed_ids(&client, &dir, ctx) {
                additions.push((id.to_string(), dir.clone()));
            }
        }
    }
    for dir in &ctx.profile_only_acp_paths {
        let target = canonical_dir(dir);
        if additions
            .iter()
            .any(|(id, d)| id == "antigravity-cli" && dir_contains(&canonical_dir(Path::new(d)), &target))
        {
            continue;
        }
        if !covered_by_antigravity_extension(&target, ctx) {
            additions.push(("antigravity-cli".into(), dir.to_string_lossy().into_owned()));
        }
    }
    std::iter::once(inherited.trim().to_string())
        .chain(additions.into_iter().map(|(id, dir)| format!("{id}:{dir}")))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

/// Convenience: the env var to set on a scan `Command`, or `None` to leave
/// the inherited value alone.
pub fn extra_dirs_env_for(value: &Value, ctx: &ScanPathContext) -> Option<(&'static str, String)> {
    let inherited = std::env::var("TOKSCALE_EXTRA_DIRS").unwrap_or_default();
    let joined = tokscale_extra_dirs_env(value, &inherited, ctx);
    (!joined.is_empty() && joined != inherited).then_some(("TOKSCALE_EXTRA_DIRS", joined))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_and_folds_legacy_keys() {
        let v = json!({
            "codex": ["/a", " /a ", "rel", "/b,c", "/c"],
            "claude": ["/x"],
            "kilocode": ["/k"],
            "opencode": ["/o"],
            "catpaw": ["/p"]
        });
        let n = normalize_for(&v, false);
        assert_eq!(
            n,
            vec![
                ("claude".to_string(), vec!["/x".to_string()]),
                ("codex".to_string(), vec!["/a".to_string(), "/c".to_string()]),
                ("kilo".to_string(), vec!["/k".to_string()]),
            ]
        );
        assert_eq!(
            normalize_for(&json!({"claude": ["C:\\x", "c:\\X", "\\\\srv\\s", "/u"]}), true),
            vec![("claude".to_string(), vec!["C:\\x".to_string(), "\\\\srv\\s".to_string()])]
        );
    }

    #[test]
    fn caps_and_limit_errors() {
        let many: Vec<String> = (0..20).map(|i| format!("/p{i}")).collect();
        let v = json!({"claude": many});
        assert_eq!(normalize_for(&v, false)[0].1.len(), 16);
        assert_eq!(custom_scan_path_limit_error(&v), LIMIT_ERROR_PER_CLIENT);
        let mut obj = Map::new();
        for c in &CUSTOM_SCAN_CLIENT_IDS[..5] {
            obj.insert(c.to_string(), json!((0..15).map(|i| format!("/{c}{i}")).collect::<Vec<_>>()));
        }
        let v = Value::Object(obj);
        assert_eq!(custom_scan_path_limit_error(&v), LIMIT_ERROR_GLOBAL);
        assert_eq!(normalize_for(&v, false).iter().map(|(_, p)| p.len()).sum::<usize>(), 64);
        assert_eq!(custom_scan_paths_fingerprint(&json!({})), "");
    }

    #[test]
    fn extra_dirs_env() {
        let ctx =
            ScanPathContext { profile_home: "/home/u".into(), tokscale_home: "/home/u".into(), ..Default::default() };
        let v = json!({
            "mistral": ["/m"],
            "antigravity": ["/home/u/.gemini/antigravity/conversations/sub", "/elsewhere"],
            "claude": ["/c"]
        });
        assert_eq!(
            tokscale_extra_dirs_env(&v, " claude:/old ", &ctx),
            "claude:/old,claude:/c,antigravity:/home/u/.gemini/antigravity/conversations/sub,\
antigravity:/elsewhere,antigravity-cli:/elsewhere,vibe:/m"
        );
        let ctx = ScanPathContext { profile_only_acp_paths: vec!["/home/u/.t3/acp".into()], ..ctx };
        assert_eq!(tokscale_extra_dirs_env(&json!({}), "", &ctx), "antigravity-cli:/home/u/.t3/acp");
    }
}
