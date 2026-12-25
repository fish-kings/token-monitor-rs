//! Read-only access to the credential sources upstream providers read:
//! macOS Keychain generic passwords the CLIs create themselves (e.g.
//! Claude Code's `Claude Code-credentials`), JSON/text credential files in
//! home directories, and environment variables.
//!
//! Nothing here writes, refreshes, or changes permissions of these sources.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};

use super::fsutil::{ReadOptions, read_regular_file_no_follow};
use super::secret::{Secret, SecretJson};

/// Upstream's `security` lookup timeout.
pub const KEYCHAIN_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Default size cap for a CLI credential file.
pub const DEFAULT_MAX_CREDENTIAL_FILE_BYTES: u64 = 1024 * 1024;

/// `security find-generic-password -s <service> -w` (upstream
/// `readMacKeychainSecret`): the item's password, trimmed. `Ok(None)` when
/// the item does not exist or off macOS. Never creates or edits an item.
pub fn mac_keychain_generic_password(service: &str) -> Result<Option<Secret>> {
    mac_keychain_generic_password_with(service, KEYCHAIN_LOOKUP_TIMEOUT)
}

pub fn mac_keychain_generic_password_with(service: &str, timeout: Duration) -> Result<Option<Secret>> {
    if service.trim().is_empty() {
        return Ok(None);
    }
    keychain_password(&["-s", service], timeout)
}

/// The password of the one item `service` holds for `account`. macOS may ask
/// the user first, so `timeout` has to leave time for an answer.
pub fn mac_keychain_account_password(service: &str, account: &str, timeout: Duration) -> Result<Option<Secret>> {
    if service.trim().is_empty() || account.trim().is_empty() {
        return Ok(None);
    }
    keychain_password(&["-s", service, "-a", account], timeout)
}

/// When the item of `service` / `account` was last modified, as an opaque
/// stamp to compare. Reads attributes only, which never asks the user.
/// `Ok(None)` when the item does not exist or off macOS.
pub fn mac_keychain_item_modified(service: &str, account: &str) -> Result<Option<String>> {
    if service.trim().is_empty() || account.trim().is_empty() {
        return Ok(None);
    }
    let Some(bytes) = find_generic_password(&["-s", service, "-a", account], KEYCHAIN_LOOKUP_TIMEOUT)? else {
        return Ok(None);
    };
    Ok(Some(modified_stamp(&String::from_utf8_lossy(&bytes))))
}

/// The `"mdat"<timedate>=…` value of `security`'s attribute listing.
fn modified_stamp(listing: &str) -> String {
    listing
        .lines()
        .find_map(|line| line.trim().strip_prefix("\"mdat\""))
        .and_then(|rest| rest.split_once('='))
        .map(|(_, value)| value.trim().to_string())
        .unwrap_or_default()
}

fn keychain_password(selector: &[&str], timeout: Duration) -> Result<Option<Secret>> {
    let args: Vec<&str> = selector.iter().copied().chain(["-w"]).collect();
    let Some(bytes) = find_generic_password(&args, timeout)? else { return Ok(None) };
    let text = String::from_utf8(bytes).map_err(|_| anyhow!("keychain item is not UTF-8"))?;
    Ok(Secret::new(text).trimmed())
}

/// Run `security find-generic-password <args>`; `Ok(None)` for a missing item.
fn find_generic_password(args: &[&str], timeout: Duration) -> Result<Option<Vec<u8>>> {
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }
    let mut child = Command::new("/usr/bin/security")
        .arg("find-generic-password")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
    let mut stderr = child.stderr.take().ok_or_else(|| anyhow!("no stderr"))?;
    let out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let err = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stderr.read_to_string(&mut buf);
        buf
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!("macOS keychain lookup timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let bytes = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    // 44 = errSecItemNotFound.
    if status.code() == Some(44) {
        return Ok(None);
    }
    if !status.success() {
        let detail = stderr.trim();
        bail!(
            "{}",
            if detail.is_empty() { format!("security exited {}", status.code().unwrap_or(-1)) } else { detail.into() }
        );
    }
    Ok(Some(bytes))
}

/// A JSON credential file another tool owns (read-only, no symlink at the
/// final component, size-capped, mode untouched). `Ok(None)` when missing.
pub fn read_json_credential_file(path: &Path, description: &str, max_bytes: Option<u64>) -> Result<Option<SecretJson>> {
    let Some(text) = read_text_credential_file(path, description, max_bytes)? else { return Ok(None) };
    let value = serde_json::from_str(text.expose()).map_err(|_| anyhow!("{description} is not valid JSON"))?;
    Ok(Some(SecretJson::new(value)))
}

/// A text credential file another tool owns (env files, token files).
pub fn read_text_credential_file(path: &Path, description: &str, max_bytes: Option<u64>) -> Result<Option<Secret>> {
    let options = ReadOptions {
        description,
        max_bytes: Some(max_bytes.unwrap_or(DEFAULT_MAX_CREDENTIAL_FILE_BYTES)),
        mode: None,
    };
    Ok(read_regular_file_no_follow(path, &options)?.map(Secret::new))
}

/// The user's home directory (`os.homedir()`).
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// `env[var] || path.join(home, default_rel)` — how CLIs let a variable move
/// their config dir (e.g. `CLAUDE_CONFIG_DIR` or `~/.claude`).
pub fn config_dir(env_var: &str, default_rel: &str) -> Option<PathBuf> {
    match std::env::var_os(env_var).filter(|v| !v.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => home_dir().map(|home| home.join(default_rel)),
    }
}

/// A non-empty (trimmed) environment variable as a secret.
pub fn env_secret(name: &str) -> Option<Secret> {
    std::env::var(name).ok().and_then(|v| Secret::new(v).trimmed())
}

/// The first non-empty of several environment variables.
pub fn first_env_secret(names: &[&str]) -> Option<Secret> {
    names.iter().find_map(|name| env_secret(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_sources_are_none() {
        let dir = std::env::temp_dir().join(format!("tm-src-{}", std::process::id()));
        assert!(read_json_credential_file(&dir.join("nope.json"), "Test file", None).unwrap().is_none());
        assert!(env_secret("TM_LIMITS_TEST_SURELY_UNSET_VARIABLE").is_none());
        // A throwaway service name nobody creates.
        let missing = mac_keychain_generic_password("Token Monitor RS Test Missing Item 7f3a").unwrap();
        assert!(missing.is_none());
        let service = "Token Monitor RS Test Missing Item 7f3a";
        assert!(mac_keychain_item_modified(service, "nobody").unwrap().is_none());
        assert!(mac_keychain_account_password(service, "nobody", KEYCHAIN_LOOKUP_TIMEOUT).unwrap().is_none());
    }

    #[test]
    fn modification_stamp_of_a_listing() {
        let listing = concat!(
            "attributes:\n    \"acct\"<blob>=\"https://github.com:octocat:github\"\n",
            "    \"mdat\"<timedate>=0x3230  \"20261225025206Z\\000\"\n    \"nega\"<sint32>=<NULL>\n",
        );
        assert_eq!(modified_stamp(listing), "0x3230  \"20261225025206Z\\000\"");
        assert_eq!(modified_stamp("nothing"), "");
    }

    #[test]
    fn json_file_reads_without_touching_mode() {
        let dir = std::env::temp_dir().join(format!("tm-src-json-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("creds.json");
        std::fs::write(&file, r#"{"claudeAiOauth":{"accessToken":"t"}}"#).unwrap();
        #[cfg(unix)]
        let before = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(&file).unwrap().permissions().mode()
        };
        let json = read_json_credential_file(&file, "Test file", None).unwrap().unwrap();
        assert_eq!(json.expose()["claudeAiOauth"]["accessToken"], "t");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode(), before);
        }
        assert!(read_json_credential_file(&file, "Test file", Some(4)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
