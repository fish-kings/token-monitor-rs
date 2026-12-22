//! Hub shared secrets in the rewrite's credential store (keychain service
//! `Token Monitor RS`, else `rs-credentials.json`). Upstream keeps them in
//! `settings.json` (`secret`, `hubHostSecret`); the rewrite never writes
//! them to settings and never prints them.

use tm_limits::credentials::{CredentialPath, Secret};

/// Which secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubSecret {
    /// `secret`: the connected Hub's shared secret (client mode).
    Client,
    /// `hubHostSecret`: the hosted Hub's shared secret (host mode).
    Host,
}

impl HubSecret {
    fn path(self) -> Option<CredentialPath> {
        CredentialPath::new(&["hub", if self == HubSecret::Client { "secret" } else { "hostSecret" }])
    }
}

/// Read a secret. Blocking (keychain): call from a background thread.
pub fn read(which: HubSecret) -> Option<Secret> {
    let store = crate::views::limits::credential_store()?;
    store.read(&which.path()?).ok().flatten().and_then(|s| s.trimmed())
}

/// Store (`Some`) or remove (`None`) a secret. Blocking.
pub fn write(which: HubSecret, value: Option<&str>) -> anyhow::Result<()> {
    let store = crate::views::limits::credential_store().ok_or_else(|| anyhow::anyhow!("no credential store"))?;
    let path = which.path().ok_or_else(|| anyhow::anyhow!("invalid credential path"))?;
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(value) => store.write(&path, &Secret::new(value)).map(|_| ()),
        None => store.remove(&path).map(|_| ()),
    }
}

fn profile_path(id: &str) -> Option<CredentialPath> {
    CredentialPath::new(&["hub", "profiles", id, "secret"])
}

/// A Hub profile's saved secret (`hubProfiles[].secret`). Blocking.
pub fn read_profile(id: &str) -> Option<Secret> {
    let store = crate::views::limits::credential_store()?;
    store.read(&profile_path(id)?).ok().flatten().and_then(|s| s.trimmed())
}

/// Store (`Some`) or remove (`None`) a Hub profile's secret. Blocking.
pub fn write_profile(id: &str, value: Option<&str>) -> anyhow::Result<()> {
    let store = crate::views::limits::credential_store().ok_or_else(|| anyhow::anyhow!("no credential store"))?;
    let path = profile_path(id).ok_or_else(|| anyhow::anyhow!("invalid credential path"))?;
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(value) => store.write(&path, &Secret::new(value)).map(|_| ()),
        None => store.remove(&path).map(|_| ()),
    }
}

/// `generateHubSecret`: 24 random bytes, base64url without padding.
pub fn generate() -> String {
    let mut bytes = [0u8; 24];
    if getrandom::fill(&mut bytes).is_err() {
        // Never fall back to a predictable secret.
        return String::new();
    }
    base64url(&bytes)
}

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        let chars = chunk.len() + 1;
        for i in 0..chars {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn secret_shape() {
        assert_eq!(base64url(b"\xfb\xff\xbf"), "-_-_");
        assert_eq!(base64url(b"ab"), "YWI");
        let a = generate();
        assert_eq!(a.len(), 32);
        assert_ne!(a, generate());
    }
}
