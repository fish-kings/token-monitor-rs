//! Where tokscale keeps its config, caches and custom pricing
//! (upstream `src/shared/tokscaleConfig.js`, mirroring tokscale-core
//! `get_config_dir()` / `home_dir()`).
//!
//! The directory is shared with the installed upstream app's scanner: reading
//! is fine; this module never writes there.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Target OS for path rules (injectable so tests cover every platform).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Windows,
    Other,
}

impl Platform {
    pub fn host() -> Self {
        if cfg!(target_os = "macos") {
            Platform::Mac
        } else if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Other
        }
    }
}

/// `TOKSCALE_BLANK_SENSITIVE_ENV_KEYS`: a blank value would make tokscale
/// resolve a relative root, so the spawned scanner must not inherit it.
pub const BLANK_SENSITIVE_ENV_KEYS: [&str; 3] = ["XDG_DATA_HOME", "XDG_CONFIG_HOME", "TOKSCALE_HEADLESS_DIR"];

/// Names to `env_remove` on a tokscale `Command`
/// (`tokscaleEnvWithBlanksDropped`). Windows names match case-insensitively.
pub fn blank_env_removals() -> Vec<OsString> {
    let windows = cfg!(windows);
    std::env::vars_os()
        .filter(|(name, value)| {
            let name = name.to_string_lossy();
            let sensitive = BLANK_SENSITIVE_ENV_KEYS
                .iter()
                .any(|k| if windows { k.eq_ignore_ascii_case(&name) } else { *k == name });
            sensitive && value.to_string_lossy().trim().is_empty()
        })
        .map(|(name, _)| name)
        .collect()
}

fn process_env(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?;
    // The spawned scanner never sees a blank sensitive key (see above).
    if BLANK_SENSITIVE_ENV_KEYS.contains(&name) && value.trim().is_empty() {
        return None;
    }
    Some(value)
}

fn profile_home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default()
}

fn windows_native_absolute(value: &str) -> bool {
    let raw = value.trim();
    let b = raw.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
    let unc = {
        let sep = |c: char| c == '\\' || c == '/';
        let mut chars = raw.chars();
        matches!((chars.next(), chars.next()), (Some(a), Some(b)) if sep(a) && sep(b)) && {
            let rest: Vec<&str> = raw[2..].split(['\\', '/']).collect();
            rest.len() >= 2 && !rest[0].is_empty() && !rest[1].is_empty()
        }
    };
    drive || unc
}

/// `tokscaleHomeDir`: on Windows an absolute `$HOME` wins over the profile.
pub fn home_dir_from(env: &dyn Fn(&str) -> Option<String>, profile: &Path, platform: Platform) -> PathBuf {
    if platform == Platform::Windows
        && let Some(home) = env("HOME").filter(|h| windows_native_absolute(h))
    {
        return PathBuf::from(home.trim());
    }
    profile.to_path_buf()
}

/// `tokscaleConfigDir`.
pub fn config_dir_from(env: &dyn Fn(&str) -> Option<String>, home: &Path, platform: Platform) -> PathBuf {
    if let Some(dir) = env("TOKSCALE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    match platform {
        Platform::Mac => home.join(".config").join("tokscale"),
        // Upstream prefers the native Roaming known folder; APPDATA is the
        // same folder unless a user redirected it in the environment only.
        Platform::Windows => env("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("tokscale"),
        Platform::Other => env("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"))
            .join("tokscale"),
    }
}

/// The home tokscale resolves home-rooted sources against.
pub fn tokscale_home_dir() -> PathBuf {
    home_dir_from(&process_env, &profile_home(), Platform::host())
}

/// Tokscale's config directory (`~/.config/tokscale` on macOS).
pub fn tokscale_config_dir() -> PathBuf {
    config_dir_from(&process_env, &profile_home(), Platform::host())
}

/// `customPricingPath()`.
pub fn custom_pricing_path() -> PathBuf {
    tokscale_config_dir().join("custom-pricing.json")
}

/// Amp's synced thread exports (`<config>/amp-cache/threads`).
pub fn amp_cache_threads_dir() -> PathBuf {
    tokscale_config_dir().join("amp-cache").join("threads")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn config_dir_rules() {
        let home = Path::new("/home/u");
        assert_eq!(config_dir_from(&env_of(&[]), home, Platform::Mac), Path::new("/home/u/.config/tokscale"));
        assert_eq!(config_dir_from(&env_of(&[("TOKSCALE_CONFIG_DIR", "/x")]), home, Platform::Mac), Path::new("/x"));
        assert_eq!(
            config_dir_from(&env_of(&[("XDG_CONFIG_HOME", "rel")]), home, Platform::Other),
            Path::new("/home/u/.config/tokscale")
        );
        assert_eq!(
            config_dir_from(&env_of(&[("XDG_CONFIG_HOME", "/xdg")]), home, Platform::Other),
            Path::new("/xdg/tokscale")
        );
        // macOS ignores XDG.
        assert_eq!(
            config_dir_from(&env_of(&[("XDG_CONFIG_HOME", "/xdg")]), home, Platform::Mac),
            Path::new("/home/u/.config/tokscale")
        );
    }

    #[test]
    fn windows_home_override() {
        let profile = Path::new("C:/Users/u");
        assert_eq!(home_dir_from(&env_of(&[("HOME", "D:\\home")]), profile, Platform::Windows), Path::new("D:\\home"));
        assert_eq!(home_dir_from(&env_of(&[("HOME", "/c/x")]), profile, Platform::Windows), profile);
        assert_eq!(
            home_dir_from(&env_of(&[("HOME", "\\\\srv\\share")]), profile, Platform::Windows),
            Path::new("\\\\srv\\share")
        );
        assert_eq!(home_dir_from(&env_of(&[("HOME", "D:\\home")]), profile, Platform::Mac), profile);
    }
}
