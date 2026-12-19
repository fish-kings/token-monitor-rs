//! Pure parts of upstream `electron/limits/credentialCommands.js`: the probe
//! verdict and the per-provider revision counter that retires stale probes.
//! The save flow itself (normalize → probe → verdict → persist → select
//! provider) needs the provider registry and lives with the runtime.

use std::collections::HashMap;
use std::sync::Mutex;

/// What a credential probe proved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialVerdict {
    /// The provider accepted it.
    Valid,
    /// The provider itself rejected it: not saved.
    Invalid,
    /// Throttling, an outage, a timeout, a malformed answer: says nothing
    /// about the credential, so it is saved and the next poll settles it.
    Indeterminate,
}

impl CredentialVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            CredentialVerdict::Valid => "valid",
            CredentialVerdict::Invalid => "invalid",
            CredentialVerdict::Indeterminate => "indeterminate",
        }
    }

    /// Whether the credential is persisted (everything but `Invalid`).
    pub fn saves(self) -> bool {
        self != CredentialVerdict::Invalid
    }
}

/// `credentialVerdict(status)`.
pub fn credential_verdict(status: &str) -> CredentialVerdict {
    match status {
        "ok" => CredentialVerdict::Valid,
        "unauthorized" | "notConfigured" => CredentialVerdict::Invalid,
        _ => CredentialVerdict::Indeterminate,
    }
}

/// Per-provider revisions: every save attempt or other settings write to a
/// provider's form takes the next revision, and a probe whose revision is
/// no longer current is `superseded` and must not land.
#[derive(Debug, Default)]
pub struct ProbeRevisions(Mutex<HashMap<String, u64>>);

impl ProbeRevisions {
    pub fn new() -> Self {
        Self::default()
    }

    /// `nextRevision(providerId)`.
    pub fn next(&self, provider: &str) -> u64 {
        let mut map = self.0.lock().unwrap();
        let revision = map.entry(provider.to_string()).or_insert(0);
        *revision += 1;
        *revision
    }

    /// Whether `revision` is still the provider's latest.
    pub fn is_current(&self, provider: &str, revision: u64) -> bool {
        self.0.lock().unwrap().get(provider).copied() == Some(revision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts_follow_upstream() {
        assert_eq!(credential_verdict("ok"), CredentialVerdict::Valid);
        assert_eq!(credential_verdict("unauthorized"), CredentialVerdict::Invalid);
        assert_eq!(credential_verdict("notConfigured"), CredentialVerdict::Invalid);
        assert_eq!(credential_verdict("rateLimited"), CredentialVerdict::Indeterminate);
        assert_eq!(credential_verdict(""), CredentialVerdict::Indeterminate);
        assert!(CredentialVerdict::Indeterminate.saves());
    }

    #[test]
    fn later_revisions_supersede() {
        let revisions = ProbeRevisions::new();
        let first = revisions.next("kimi");
        assert!(revisions.is_current("kimi", first));
        let second = revisions.next("kimi");
        assert!(!revisions.is_current("kimi", first));
        assert!(revisions.is_current("kimi", second));
        assert!(!revisions.is_current("zai", 1));
    }
}
