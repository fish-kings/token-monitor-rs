//! The pinned scanner build (upstream `scripts/ensure-vendored-tokscale.js`
//! and `scripts/vendoredTokscale.js`, as the installed CLI uses them): when no
//! tokscale binary is installed, the release asset recorded in
//! `vendor/tokscale.json` (upstream's manifest, verbatim) is downloaded from
//! its GitHub release, checked against the pinned SHA-256, smoke-tested
//! with `--version` and kept in the rewrite's own cache
//! (`<data>/rs-scanner-cache/scanners/<platform>/<sha256>/tokscale`).
//!
//! This crate has no HTTP client: the caller passes the download function
//! (tm-limits' transport in the CLI and the app).

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// `MAX_BYTES`
pub const MAX_BYTES: usize = 50 * 1024 * 1024;
/// `DOWNLOAD_TIMEOUT_MS`
pub const DOWNLOAD_TIMEOUT_MS: u64 = 60 * 1000;
/// The rewrite's scanner cache directory inside the shared data directory.
pub const CACHE_DIR_NAME: &str = "rs-scanner-cache";

const MANIFEST: &str = include_str!("../vendor/tokscale.json");

/// One platform's pinned asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub package: String,
    pub asset: String,
    pub sha256: String,
}

/// `scripts/vendor/tokscale.json`.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub mode: String,
    pub release_repo: String,
    pub release_tag: String,
    pub commit: String,
    platforms: Vec<(String, Entry)>,
}

impl Manifest {
    pub fn builtin() -> Manifest {
        Manifest::parse(MANIFEST).expect("bundled tokscale manifest")
    }

    pub fn parse(text: &str) -> Result<Manifest> {
        let v: Value = serde_json::from_str(text)?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let platforms = v
            .get("platforms")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, e)| {
                        Some((
                            k.clone(),
                            Entry {
                                package: e.get("package")?.as_str()?.to_string(),
                                asset: e.get("asset")?.as_str()?.to_string(),
                                sha256: e.get("sha256")?.as_str()?.to_lowercase(),
                            },
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Manifest {
            mode: s("mode"),
            release_repo: s("releaseRepo"),
            release_tag: s("releaseTag"),
            commit: s("commit"),
            platforms,
        })
    }

    /// `manifestMode(manifest)`: `override` (default) or `upstream`.
    pub fn mode(&self) -> Result<&'static str> {
        match self.mode.as_str() {
            "" | "override" => Ok("override"),
            "upstream" => Ok("upstream"),
            other => bail!("Invalid \"mode\" in scripts/vendor/tokscale.json: \"{other}\""),
        }
    }

    pub fn entry(&self, key: &str) -> Option<&Entry> {
        self.platforms.iter().find(|(k, _)| k == key).map(|(_, e)| e)
    }

    /// The release asset URL.
    pub fn asset_url(&self, entry: &Entry) -> String {
        format!("https://github.com/{}/releases/download/{}/{}", self.release_repo, self.release_tag, entry.asset)
    }
}

/// `runtimePlatformKey()`: Node's `platform-arch`, `-musl` on a non-glibc Linux.
pub fn runtime_platform_key() -> String {
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "ia32",
        other => other,
    };
    let key = format!("{platform}-{arch}");
    if platform != "linux" {
        return key;
    }
    let glibc =
        cfg!(target_env = "gnu") || std::fs::read_to_string("/usr/bin/ldd").is_ok_and(|t| t.contains("GNU C Library"));
    if glibc { key } else { format!("{key}-musl") }
}

fn binary_name(key: &str) -> &'static str {
    if key.starts_with("win32-") { "tokscale.exe" } else { "tokscale" }
}

/// `sha256(buffer)`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// `verifySha256(buffer, expected)`.
pub fn verify_sha256(bytes: &[u8], expected: &str) -> Result<()> {
    let actual = sha256_hex(bytes);
    if actual != expected {
        bail!("sha256 mismatch: expected {expected}, got {actual}");
    }
    Ok(())
}

/// `smokeTest(binPath)`: `--version` must exit 0 within 10 s.
pub fn smoke_test(bin: &Path) -> Result<String> {
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("--version");
    let out = crate::subprocess::run(cmd, Duration::from_secs(10), &crate::subprocess::CancelToken::new(), false)
        .map_err(|e| anyhow!("Binary failed to execute: {e}"))?;
    if out.code != Some(0) {
        let stdout = String::from_utf8_lossy(&out.stdout);
        bail!(
            "Binary exited {:?}: {}",
            out.code,
            if out.stderr.is_empty() { stdout.as_ref() } else { out.stderr.as_str() }
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// What `ensure` found or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// No pinned asset for this platform.
    Fallback,
    /// The manifest defers to the plain upstream scanner (nothing pinned).
    Upstream,
    /// The cached binary already matches the pin.
    Matched,
    /// Downloaded, verified and smoke-tested (with its `--version`).
    Installed(String),
    /// `check_only`: nothing cached yet.
    Missing,
    /// `check_only`: a cached file fails the checksum.
    Mismatch,
}

/// The outcome: status, platform key and (when usable) the binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ensured {
    pub status: Status,
    pub key: String,
    pub bin: Option<PathBuf>,
}

/// Downloads `url` (follow redirects, 60 s); returns the body.
pub type Download<'a> = &'a dyn Fn(&str) -> Result<Vec<u8>>;

/// The cache path for the pinned build of `key`.
pub fn cached_path(cache_dir: &Path, key: &str, entry: &Entry) -> PathBuf {
    cache_dir.join("scanners").join(key).join(&entry.sha256).join(binary_name(key))
}

fn matches(path: &Path, sha: &str) -> bool {
    std::fs::read(path).is_ok_and(|b| sha256_hex(&b) == sha)
}

/// `ensureVendoredTokscale({cacheDir, checkOnly, download})`.
pub fn ensure(
    manifest: &Manifest,
    key: &str,
    cache_dir: &Path,
    check_only: bool,
    download: Download<'_>,
    smoke: &dyn Fn(&Path) -> Result<String>,
) -> Result<Ensured> {
    let done = |status, bin| Ok(Ensured { status, key: key.to_string(), bin });
    let Some(entry) = manifest.entry(key) else { return done(Status::Fallback, None) };
    if manifest.mode()? == "upstream" {
        return done(Status::Upstream, None);
    }
    let target = cached_path(cache_dir, key, entry);
    if matches(&target, &entry.sha256) {
        return done(Status::Matched, Some(target));
    }
    if check_only {
        return done(if target.exists() { Status::Mismatch } else { Status::Missing }, None);
    }
    let dir = target.parent().context("cache path")?;
    create_private_dir(dir)?;
    let url = manifest.asset_url(entry);
    let bytes = download(&url)?;
    if bytes.len() > MAX_BYTES {
        bail!("Asset too large: {} bytes", bytes.len());
    }
    verify_sha256(&bytes, &entry.sha256)?;
    // Unique per invocation; the final rename is the atomic step.
    let temp = PathBuf::from(format!(
        "{}.vendor-tmp-{}-{:08x}",
        target.display(),
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0)
    ));
    let result = (|| -> Result<String> {
        std::fs::write(&temp, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
        }
        let version = smoke(&temp)?;
        std::fs::rename(&temp, &target)?;
        Ok(version)
    })();
    let _ = std::fs::remove_file(&temp);
    let version = result?;
    done(Status::Installed(version), Some(target))
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// The cache inside the shared data directory.
pub fn cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(CACHE_DIR_NAME)
}

impl crate::Tokscale {
    /// An installed scanner (`locate`), else the verified cached build.
    pub fn locate_or_cached(data_dir: Option<&Path>) -> Option<Self> {
        if let Some(found) = Self::locate() {
            return Some(found);
        }
        let dir = cache_dir(data_dir?);
        let manifest = Manifest::builtin();
        let key = runtime_platform_key();
        let never = |_: &str| -> Result<Vec<u8>> { Err(anyhow!("check only")) };
        let ensured = ensure(&manifest, &key, &dir, true, &never, &smoke_test).ok()?;
        ensured.bin.map(Self::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(sha: &str) -> Manifest {
        Manifest::parse(&format!(
            r#"{{"mode":"override","releaseRepo":"o/r","releaseTag":"t1","commit":"abc",
                "platforms":{{"test-key":{{"package":"p","asset":"tokscale-test","sha256":"{sha}"}}}}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn builtin_manifest_matches_upstream() {
        let m = Manifest::builtin();
        assert_eq!(m.mode().unwrap(), "override");
        assert_eq!(m.release_repo, "Javis603/tokscale");
        let e = m.entry("darwin-arm64").unwrap();
        assert_eq!(e.sha256, "02e31b74a51eeaff0c05845e9dd457ceaa6d121061a9cb9ddca55bf7441f943d");
        assert_eq!(
            m.asset_url(e),
            "https://github.com/Javis603/tokscale/releases/download/token-monitor-6e969ad0/tokscale-darwin-arm64"
        );
        assert!(!runtime_platform_key().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn downloads_verifies_and_caches_a_local_fixture() {
        let body = b"#!/bin/sh\necho tokscale 9.9.9\n".to_vec();
        let m = fixture(&sha256_hex(&body));
        let dir = std::env::temp_dir().join(format!("tm-vendored-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let calls = std::sync::Mutex::new(Vec::new());
        let download = |url: &str| -> Result<Vec<u8>> {
            calls.lock().unwrap().push(url.to_string());
            Ok(body.clone())
        };
        // Nothing cached yet.
        let check = ensure(&m, "test-key", &dir, true, &download, &smoke_test).unwrap();
        assert_eq!(check.status, Status::Missing);
        let first = ensure(&m, "test-key", &dir, false, &download, &smoke_test).unwrap();
        assert_eq!(first.status, Status::Installed("tokscale 9.9.9".into()));
        assert_eq!(calls.lock().unwrap().as_slice(), ["https://github.com/o/r/releases/download/t1/tokscale-test"]);
        let again = ensure(&m, "test-key", &dir, false, &download, &smoke_test).unwrap();
        assert_eq!(again.status, Status::Matched);
        assert_eq!(calls.lock().unwrap().len(), 1);
        // A tampered cache reads as a mismatch; a bad download never lands.
        std::fs::write(again.bin.as_ref().unwrap(), b"evil").unwrap();
        assert_eq!(ensure(&m, "test-key", &dir, true, &download, &smoke_test).unwrap().status, Status::Mismatch);
        let bad = |_: &str| -> Result<Vec<u8>> { Ok(b"other".to_vec()) };
        let err = ensure(&m, "test-key", &dir, false, &bad, &smoke_test).unwrap_err().to_string();
        assert!(err.starts_with("sha256 mismatch"), "{err}");
        assert_eq!(ensure(&m, "unknown", &dir, false, &download, &smoke_test).unwrap().status, Status::Fallback);
        let _ = std::fs::remove_dir_all(dir);
    }
}
