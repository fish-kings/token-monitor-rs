//! Filesystem boundary of the iCloud adapter: the injectable [`FsApi`], the
//! container layout, bounded no-follow JSON reads and durable atomic writes
//! (`pathState`, `readJsonFile`, `atomicWriteJson`, `syncDirectory`).

use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::{ICLOUD_SYNC_DIR, MAX_ICLOUD_DOCUMENT_BYTES, RS_SYNC_VERSION_DIR, UPSTREAM_SYNC_VERSION_DIR};

/// An iCloud adapter error with upstream's `error.code` category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcloudError {
    pub code: String,
    pub message: String,
    /// `error.atomicWriteRenamed`: the target was replaced before a later
    /// durability step (directory fsync) failed.
    pub atomic_write_renamed: bool,
}

impl IcloudError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), atomic_write_renamed: false }
    }

    pub fn io(error: &io::Error) -> Self {
        Self::new(errno_code(error), error.to_string())
    }
}

impl fmt::Display for IcloudError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for IcloudError {}

#[cfg(target_os = "macos")]
mod sys {
    pub const O_NOFOLLOW: i32 = 0x0100;
    pub const ELOOP: i32 = 62;
    pub const ENOTSUP: i32 = 45;
    pub const ENOSPC: i32 = 28;
    pub const EMFILE: i32 = 24;
    pub const ENFILE: i32 = 23;
}

#[cfg(not(target_os = "macos"))]
mod sys {
    pub const O_NOFOLLOW: i32 = 0o400000;
    pub const ELOOP: i32 = 40;
    pub const ENOTSUP: i32 = 95;
    pub const ENOSPC: i32 = 28;
    pub const EMFILE: i32 = 24;
    pub const ENFILE: i32 = 23;
}

const EMLINK: i32 = 31;

/// Node-style `error.code` for an I/O error.
pub fn errno_code(error: &io::Error) -> String {
    let named = match error.raw_os_error() {
        Some(2) => "ENOENT",
        Some(1) => "EPERM",
        Some(5) => "EIO",
        Some(13) => "EACCES",
        Some(17) => "EEXIST",
        Some(20) => "ENOTDIR",
        Some(21) => "EISDIR",
        Some(22) => "EINVAL",
        Some(EMLINK) => "EMLINK",
        Some(code) if code == sys::ELOOP => "ELOOP",
        Some(code) if code == sys::ENOTSUP => "ENOTSUP",
        Some(code) if code == sys::ENOSPC => "ENOSPC",
        Some(code) if code == sys::EMFILE => "EMFILE",
        Some(code) if code == sys::ENFILE => "ENFILE",
        _ => match error.kind() {
            io::ErrorKind::NotFound => "ENOENT",
            io::ErrorKind::PermissionDenied => "EACCES",
            io::ErrorKind::AlreadyExists => "EEXIST",
            io::ErrorKind::Unsupported => "ENOSYS",
            _ => "EIO",
        },
    };
    named.to_string()
}

/// The kind of a path as seen by `lstat` (symlinks are not followed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    Directory,
    File,
    Other,
}

/// The filesystem primitives the store uses. Tests wrap [`RealFs`] to inject
/// faults, mirroring upstream's `fsApi` option.
pub trait FsApi: Send + Sync {
    fn lstat(&self, path: &Path) -> io::Result<PathKind>;
    fn read_dir(&self, path: &Path) -> io::Result<Vec<String>>;
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    /// Open for reading with `O_NOFOLLOW`.
    fn open_read(&self, path: &Path) -> io::Result<std::fs::File>;
    /// `open(path, 'wx', 0o600)` + write + `fsync` + close + `chmod 0600`.
    fn write_new_synced(&self, path: &Path, body: &[u8]) -> io::Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    /// `fsync` a directory.
    fn sync_dir(&self, path: &Path) -> io::Result<()>;
}

/// The real filesystem.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealFs;

impl FsApi for RealFs {
    fn lstat(&self, path: &Path) -> io::Result<PathKind> {
        let meta = std::fs::symlink_metadata(path)?;
        Ok(if meta.is_dir() {
            PathKind::Directory
        } else if meta.is_file() {
            PathKind::File
        } else {
            PathKind::Other
        })
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(path)? {
            names.push(entry?.file_name().to_string_lossy().into_owned());
        }
        Ok(names)
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        std::fs::create_dir_all(path)
    }

    fn open_read(&self, path: &Path) -> io::Result<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).custom_flags(sys::O_NOFOLLOW).open(path)
    }

    fn write_new_synced(&self, path: &Path, body: &[u8]) -> io::Result<()> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        file.write_all(body)?;
        file.sync_all()?;
        drop(file);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        std::fs::File::open(path)?.sync_all()
    }
}

/// The shared default filesystem.
pub fn real_fs() -> Arc<dyn FsApi> {
    Arc::new(RealFs)
}

/// Whether the logical product platform is macOS (`platform === 'darwin'`).
pub fn is_darwin(platform: &str) -> bool {
    platform == "darwin" || platform == "macos"
}

/// `process.platform` for this build.
pub fn host_platform() -> &'static str {
    if cfg!(target_os = "macos") { "darwin" } else { std::env::consts::OS }
}

/// `defaultCloudDocsRoot`: `~/Library/Mobile Documents/com~apple~CloudDocs`.
pub fn default_cloud_docs_root(home: &Path) -> PathBuf {
    home.join("Library").join("Mobile Documents").join("com~apple~CloudDocs")
}

/// `safePathForDisplay`: `~/…` under home, otherwise a redacted marker.
pub fn safe_path_for_display(root: &Path, home: &Path) -> String {
    if root == home {
        return "~".into();
    }
    match root.strip_prefix(home) {
        Ok(rest) if !rest.as_os_str().is_empty() => format!("~/{}", rest.to_string_lossy()),
        _ => format!("[redacted]/{ICLOUD_SYNC_DIR}/{RS_SYNC_VERSION_DIR}"),
    }
}

/// One namespace's directories inside `Token Monitor/` in iCloud Drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceDirs {
    pub sync_root: PathBuf,
    pub devices_root: PathBuf,
    pub fixed_ranges_root: PathBuf,
    pub subscriptions_root: PathBuf,
    pub deletions_root: PathBuf,
}

impl NamespaceDirs {
    fn new(sync_root: PathBuf) -> Self {
        Self {
            devices_root: sync_root.join("devices"),
            fixed_ranges_root: sync_root.join("fixed-ranges"),
            subscriptions_root: sync_root.join("subscriptions"),
            deletions_root: sync_root.join("deletions"),
            sync_root,
        }
    }
}

/// `pathLayout` / `pathState` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathLayout {
    pub supported: bool,
    pub available: bool,
    /// `waiting` / `unsupported` / `initializing` / `available` / `error`.
    pub status: String,
    pub reason: String,
    pub cloud_docs_root: PathBuf,
    /// The rewrite's own (writable) namespace: `Token Monitor/rs-sync-v1`.
    pub rs: NamespaceDirs,
    /// Upstream's namespace `Token Monitor/sync-v1`, read-only.
    pub upstream: NamespaceDirs,
    pub display_root: String,
}

impl PathLayout {
    /// `pathLayout`.
    pub fn new(platform: &str, home: &Path, cloud_docs_root: Option<&Path>) -> Self {
        let root = cloud_docs_root.map(Path::to_path_buf).unwrap_or_else(|| default_cloud_docs_root(home));
        let base = root.join(ICLOUD_SYNC_DIR);
        let rs = NamespaceDirs::new(base.join(RS_SYNC_VERSION_DIR));
        let upstream = NamespaceDirs::new(base.join(UPSTREAM_SYNC_VERSION_DIR));
        let darwin = is_darwin(platform);
        Self {
            supported: darwin,
            available: false,
            status: if darwin { "waiting" } else { "unsupported" }.into(),
            reason: if darwin { "icloud-drive-not-found" } else { "unsupported-platform" }.into(),
            display_root: safe_path_for_display(&rs.sync_root, home),
            cloud_docs_root: root,
            rs,
            upstream,
        }
    }

    fn with(&self, available: bool, status: &str, reason: &str) -> Self {
        Self { available, status: status.into(), reason: reason.into(), ..self.clone() }
    }
}

/// `pathState`: probe the iCloud Drive root without creating anything.
pub fn path_state(platform: &str, home: &Path, cloud_docs_root: Option<&Path>, fs: &dyn FsApi) -> PathLayout {
    let base = PathLayout::new(platform, home, cloud_docs_root);
    if !base.supported {
        return base;
    }
    match fs.lstat(&base.cloud_docs_root) {
        Ok(PathKind::Directory) => match fs.lstat(&base.rs.sync_root) {
            Ok(kind) => {
                let status = if kind == PathKind::Directory { "available" } else { "initializing" };
                base.with(true, status, "")
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => base.with(true, "initializing", ""),
            Err(_) => base.with(true, "error", "icloud-sync-root-unreadable"),
        },
        Ok(_) => base.with(false, "error", "icloud-root-not-directory"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => base,
        Err(_) => base.with(false, "error", "icloud-root-unreadable"),
    }
}

/// `ensureSyncDirectories`: create the rewrite's namespace (never upstream's).
pub fn ensure_sync_directories(paths: &PathLayout, fs: &dyn FsApi) -> io::Result<PathLayout> {
    if !paths.supported || !paths.available {
        return Ok(paths.clone());
    }
    for dir in [&paths.rs.sync_root, &paths.rs.devices_root, &paths.rs.subscriptions_root, &paths.rs.deletions_root] {
        fs.create_dir_all(dir)?;
        if fs.lstat(dir)? != PathKind::Directory {
            return Err(io::Error::from_raw_os_error(20));
        }
    }
    Ok(paths.with(true, "available", ""))
}

/// `readJsonFile` failure reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFailure {
    Missing,
    SymlinkNotAllowed,
    ReadFailed,
    NotRegularFile,
    DocumentTooLarge,
    InvalidJson,
}

impl ReadFailure {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::SymlinkNotAllowed => "symlink-not-allowed",
            Self::ReadFailed => "read-failed",
            Self::NotRegularFile => "not-regular-file",
            Self::DocumentTooLarge => "document-too-large",
            Self::InvalidJson => "invalid-json",
        }
    }
}

fn read_error_reason(error: &io::Error) -> ReadFailure {
    match error.raw_os_error() {
        Some(code) if code == sys::ELOOP || code == EMLINK => ReadFailure::SymlinkNotAllowed,
        _ if error.kind() == io::ErrorKind::NotFound => ReadFailure::Missing,
        _ => ReadFailure::ReadFailed,
    }
}

/// `readJsonFile`: open without following symlinks, stat the same handle,
/// bound the size before and after reading, then parse.
pub fn read_json_file(fs: &dyn FsApi, target: &Path, max_bytes: usize) -> Result<Value, ReadFailure> {
    let mut file = fs.open_read(target).map_err(|e| read_error_reason(&e))?;
    let meta = file.metadata().map_err(|e| read_error_reason(&e))?;
    if !meta.is_file() {
        return Err(ReadFailure::NotRegularFile);
    }
    if meta.len() > max_bytes as u64 {
        return Err(ReadFailure::DocumentTooLarge);
    }
    let mut body = Vec::new();
    (&mut file).take(max_bytes as u64 + 1).read_to_end(&mut body).map_err(|e| read_error_reason(&e))?;
    if body.len() > max_bytes {
        return Err(ReadFailure::DocumentTooLarge);
    }
    let text = String::from_utf8(body).map_err(|_| ReadFailure::InvalidJson)?;
    serde_json::from_str(&text).map_err(|_| ReadFailure::InvalidJson)
}

/// `syncDirectory`: a real macOS host must report directory fsync failures;
/// other hosts downgrade an unsupported primitive. Returns `durable`.
pub fn sync_directory(fs: &dyn FsApi, directory: &Path) -> io::Result<bool> {
    match fs.sync_dir(directory) {
        Ok(()) => Ok(true),
        Err(error) => {
            let unsupported =
                ["EISDIR", "EINVAL", "ENOSYS", "ENOTSUP", "EOPNOTSUPP", "EPERM"].contains(&errno_code(&error).as_str());
            if host_platform() != "darwin" && unsupported { Ok(false) } else { Err(error) }
        }
    }
}

/// `boundedJsonBody`: `JSON.stringify(value) + "\n"` within `max_bytes`.
pub fn bounded_json_body(value: &Value, max_bytes: usize) -> Result<String, IcloudError> {
    let body = format!("{}\n", serde_json::to_string(value).unwrap_or_else(|_| "null".into()));
    if body.len() > max_bytes {
        return Err(IcloudError::new(
            "document_too_large",
            format!("iCloud document exceeds {max_bytes} bytes ({} bytes)", body.len()),
        ));
    }
    Ok(body)
}

fn random_hex(bytes: usize) -> String {
    uuid::Uuid::new_v4().simple().to_string().chars().take(bytes * 2).collect()
}

/// `atomicWriteJson`: write a private temporary sibling, fsync it, rename it
/// over the target and fsync the directory. The temporary file is removed on
/// failure before the rename.
pub fn atomic_write_json(fs: &dyn FsApi, target: &Path, value: &Value, max_bytes: usize) -> Result<(), IcloudError> {
    let body = bounded_json_body(value, max_bytes)?;
    let directory = target.parent().map(Path::to_path_buf).unwrap_or_default();
    fs.create_dir_all(&directory).map_err(|e| IcloudError::io(&e))?;
    let base = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let millis = chrono::Utc::now().timestamp_millis();
    let temp = directory.join(format!(".{base}.{}.{millis}.{}.tmp", std::process::id(), random_hex(6)));
    let staged = fs.write_new_synced(&temp, body.as_bytes()).and_then(|()| fs.rename(&temp, target));
    if let Err(error) = staged {
        let _ = fs.remove_file(&temp);
        return Err(IcloudError::io(&error));
    }
    sync_directory(fs, &directory)
        .map(|_| ())
        .map_err(|error| IcloudError { atomic_write_renamed: true, ..IcloudError::io(&error) })
}

/// `readdir` filtered and sorted. `Err` carries the listing category.
pub fn list_files(
    fs: &dyn FsApi,
    directory: &Path,
    matcher: impl Fn(&str) -> bool,
) -> Result<Vec<String>, &'static str> {
    match fs.read_dir(directory) {
        Ok(names) => {
            let mut files: Vec<String> = names.into_iter().filter(|n| matcher(n)).collect();
            files.sort();
            Ok(files)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err("directory-unavailable"),
        Err(_) => Err("directory-read-failed"),
    }
}

/// The default upper bound for a cloud document.
pub const DEFAULT_MAX_BYTES: usize = MAX_ICLOUD_DOCUMENT_BYTES;

/// Whether an error is a watch-descriptor budget exhaustion.
pub fn descriptor_exhausted(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(c) if c == sys::ENOSPC || c == sys::EMFILE || c == sys::ENFILE)
}
