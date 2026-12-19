//! Private file helpers (`readRegularFileNoFollow`, `writePrivateJsonAtomic`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

/// Options for [`read_regular_file_no_follow`].
#[derive(Debug, Clone, Default)]
pub struct ReadOptions<'a> {
    /// Names the file in error messages (`File` when empty).
    pub description: &'a str,
    /// Refuse files larger than this.
    pub max_bytes: Option<u64>,
    /// Tighten the file mode after opening (only for the app's own files;
    /// never set it when reading another tool's credentials).
    pub mode: Option<u32>,
}

/// Read a regular file without following a symlink at its final component.
/// `Ok(None)` when it does not exist.
pub fn read_regular_file_no_follow(path: &Path, options: &ReadOptions) -> Result<Option<String>> {
    let description = if options.description.is_empty() { "File" } else { options.description };
    let mut open = OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(not(unix))]
    {
        match fs::symlink_metadata(path) {
            Ok(meta) if !meta.is_file() => bail!("{description} must be a regular file"),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("{description} could not be read")),
        }
    }
    let mut file = match open.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => bail!("{description} must be a regular file"),
        Err(e) => return Err(e).with_context(|| format!("{description} could not be opened")),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        bail!("{description} must be a regular file");
    }
    if let Some(max) = options.max_bytes
        && meta.len() > max
    {
        bail!("{description} exceeds {max} bytes");
    }
    #[cfg(unix)]
    if let Some(mode) = options.mode {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    let mut bytes = Vec::new();
    match options.max_bytes {
        Some(max) => {
            (&mut file).take(max + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > max {
                bail!("{description} exceeds {max} bytes");
            }
        }
        None => {
            file.read_to_end(&mut bytes)?;
        }
    }
    String::from_utf8(bytes).map(Some).map_err(|_| anyhow!("{description} is not UTF-8"))
}

/// Write `value` as pretty JSON through a private (0600) temporary file,
/// fsync it, rename it over `path` and fsync the directory (0700).
pub fn write_private_json_atomic(path: &Path, value: &Value) -> Result<()> {
    let text = format!("{}\n", serde_json::to_string_pretty(value)?);
    write_private_atomic(path, text.as_bytes())
}

pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let directory = path.parent().ok_or_else(|| anyhow!("no parent directory"))?;
    create_private_dir(directory)?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let temporary = directory.join(format!("{name}.{}.{nanos}.tmp", std::process::id()));
    let result = (|| -> Result<()> {
        let mut open = OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600);
        }
        let mut file = open.open(&temporary)?;
        file.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        if let Ok(dir) = File::open(directory) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub fn create_private_dir(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(directory)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(directory)
    }
}
