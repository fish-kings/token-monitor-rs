//! Where the rewrite's credential document lives: the OS keychain (one
//! generic-password item under [`KEYRING_SERVICE`]), a private
//! `rs-credentials.json` fallback, or memory (tests).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Result, anyhow};

use super::fsutil::{ReadOptions, read_regular_file_no_follow, write_private_atomic};
use super::secret::Secret;

/// The rewrite's own keychain service. Never upstream's service names.
pub const KEYRING_SERVICE: &str = "Token Monitor RS";
/// The keychain item's account name.
pub const KEYRING_ACCOUNT: &str = "credentials";
/// The fallback file in the data dir (never upstream's `credentials.json`).
pub const CREDENTIALS_FILE_NAME: &str = "rs-credentials.json";
const MAX_DOCUMENT_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Keychain,
    File,
    Memory,
}

/// Stores the whole credential document as one opaque secret.
pub trait CredentialBackend: Send + Sync {
    fn kind(&self) -> BackendKind;
    /// The stored document, `None` when nothing has been stored yet.
    fn load(&self) -> Result<Option<Secret>>;
    fn store(&self, document: &Secret) -> Result<()>;
    fn clear(&self) -> Result<()>;
}

/// The OS keychain via `keyring` (macOS Keychain, Windows Credential Manager).
pub struct KeychainBackend {
    service: String,
    account: String,
}

impl KeychainBackend {
    pub fn new(service: &str, account: &str) -> Self {
        KeychainBackend { service: service.into(), account: account.into() }
    }

    /// The production item: [`KEYRING_SERVICE`] / [`KEYRING_ACCOUNT`].
    pub fn default_item() -> Self {
        Self::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
    }

    fn entry(&self) -> Result<keyring::Entry> {
        keyring::Entry::new(&self.service, &self.account).map_err(|e| anyhow!("keychain unavailable: {e}"))
    }

    /// Whether this platform has a persistent keychain `keyring` is built for.
    pub fn platform_supported() -> bool {
        cfg!(any(target_os = "macos", target_os = "windows"))
    }
}

impl CredentialBackend for KeychainBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Keychain
    }

    fn load(&self) -> Result<Option<Secret>> {
        match self.entry()?.get_password() {
            Ok(text) => Ok(Some(Secret::new(text))),
            Err(keyring::Error::NoEntry) => Ok(None),
            // Error text from keyring never contains the secret.
            Err(e) => Err(anyhow!("keychain read failed: {e}")),
        }
    }

    fn store(&self, document: &Secret) -> Result<()> {
        self.entry()?.set_password(document.expose()).map_err(|e| anyhow!("keychain write failed: {e}"))
    }

    fn clear(&self) -> Result<()> {
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(anyhow!("keychain delete failed: {e}")),
        }
    }
}

/// `rs-credentials.json`: upstream's protection approach — a 0700 data dir,
/// a 0600 file opened without following symlinks, atomic fsynced writes.
pub struct FileBackend {
    path: PathBuf,
}

impl FileBackend {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        FileBackend { path: path.into() }
    }

    pub fn in_dir(data_dir: &Path) -> Self {
        Self::new(data_dir.join(CREDENTIALS_FILE_NAME))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn exists(&self) -> bool {
        std::fs::symlink_metadata(&self.path).is_ok()
    }
}

impl CredentialBackend for FileBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::File
    }

    fn load(&self) -> Result<Option<Secret>> {
        let options =
            ReadOptions { description: "Credential store", max_bytes: Some(MAX_DOCUMENT_BYTES), mode: Some(0o600) };
        Ok(read_regular_file_no_follow(&self.path, &options)?.map(Secret::new))
    }

    fn store(&self, document: &Secret) -> Result<()> {
        write_private_atomic(&self.path, document.expose().as_bytes())
    }

    fn clear(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// An in-memory backend for tests; can be told to fail.
#[derive(Default)]
pub struct MemoryBackend {
    value: Mutex<Option<Secret>>,
    fail_writes: Mutex<bool>,
    fail_reads: Mutex<bool>,
}

impl MemoryBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_fail_writes(&self, fail: bool) {
        *self.fail_writes.lock().unwrap() = fail;
    }

    pub fn set_fail_reads(&self, fail: bool) {
        *self.fail_reads.lock().unwrap() = fail;
    }

    /// The stored document text (tests only inspect structure).
    pub fn raw(&self) -> Option<Secret> {
        self.value.lock().unwrap().clone()
    }
}

impl CredentialBackend for MemoryBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Memory
    }

    fn load(&self) -> Result<Option<Secret>> {
        if *self.fail_reads.lock().unwrap() {
            return Err(anyhow!("memory backend read failure"));
        }
        Ok(self.value.lock().unwrap().clone())
    }

    fn store(&self, document: &Secret) -> Result<()> {
        if *self.fail_writes.lock().unwrap() {
            return Err(anyhow!("memory backend write failure"));
        }
        *self.value.lock().unwrap() = Some(document.clone());
        Ok(())
    }

    fn clear(&self) -> Result<()> {
        *self.value.lock().unwrap() = None;
        Ok(())
    }
}

impl<T: CredentialBackend + ?Sized> CredentialBackend for std::sync::Arc<T> {
    fn kind(&self) -> BackendKind {
        (**self).kind()
    }
    fn load(&self) -> Result<Option<Secret>> {
        (**self).load()
    }
    fn store(&self, document: &Secret) -> Result<()> {
        (**self).store(document)
    }
    fn clear(&self) -> Result<()> {
        (**self).clear()
    }
}
