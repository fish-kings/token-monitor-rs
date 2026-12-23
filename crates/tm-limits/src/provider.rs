//! The provider contract: what one AI tool's limits module implements
//! (upstream `src/shared/providers/<id>/limits.js` + `account.js`), and the
//! inputs a probe receives.
//!
//! A probe is **blocking** and runs on a worker thread. It returns loose JSON
//! rows in upstream's wire shape (what upstream's `map*ToProvider` builds);
//! the runtime normalizes them with
//! [`tm_core::limits::normalize_limit_provider`], applies identity,
//! retention and fencing, and publishes the snapshot.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Map, Value};
use tm_core::limits::{LimitProvider, RefreshScope};

use crate::Env;
use crate::account_slots::{DiscoveredAccount, Values};
use crate::accounts::AccountDeclaration;
use crate::credentials::Secret;
use crate::error::ProbeError;
use crate::http::{HttpClient, ProbeHttp, Transport};
use crate::probe::{CancelToken, ProbeObserver};

/// `DEFAULT_PROVIDER_PHYSICAL_BOUND_MS`: one job's probe budget.
pub const DEFAULT_PROVIDER_PHYSICAL_BOUND_MS: u64 = 120_000;

/// The config snapshot one probe reads (upstream's flat `options` object).
#[derive(Debug, Clone, Default)]
pub struct ProbeOptions {
    /// Provider-owned settings and resolved credentials, by upstream
    /// settings key (`claudeWebCookie`, `codexManagedAccounts`,
    /// `openrouterAccountSlots`, …).
    pub settings: Map<String, Value>,
    /// The rows this runtime accepted for the provider (`previousLimits`):
    /// compare against these to retire a vanished identity.
    pub previous_limits: Vec<LimitProvider>,
    /// `limitRefreshScope`: set for an account-scoped dispatch.
    pub refresh_scope: Option<RefreshScope>,
    /// This device's id in synced device lists.
    pub device_id: Option<String>,
}

impl ProbeOptions {
    /// A trimmed string setting (`''` when absent).
    pub fn text(&self, key: &str) -> String {
        match self.settings.get(key) {
            Some(Value::String(s)) => s.trim().to_string(),
            _ => String::new(),
        }
    }

    /// Whether the dispatch is scoped to one account of this provider.
    pub fn scoped_account_key(&self) -> Option<&str> {
        self.refresh_scope.as_ref().map(|s| s.account_key.as_str()).filter(|k| !k.is_empty())
    }
}

/// Mutable state providers may share with the runtime across probes
/// (`providerRuntimeState`): remembered slot identities, native account
/// names, provider-owned caches. Values are JSON so the map stays generic.
#[derive(Debug, Clone, Default)]
pub struct ProviderRuntimeState {
    inner: Arc<Mutex<HashMap<String, Value>>>,
}

impl ProviderRuntimeState {
    pub fn get(&self, key: &str) -> Option<Value> {
        self.inner.lock().ok()?.get(key).cloned()
    }

    pub fn set(&self, key: impl Into<String>, value: Value) {
        if let Ok(mut m) = self.inner.lock() {
            m.insert(key.into(), value);
        }
    }

    pub fn remove(&self, key: &str) {
        if let Ok(mut m) = self.inner.lock() {
            m.remove(key);
        }
    }
}

/// A resolved slot identity (`SlotIdentity`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SlotIdentity {
    pub account_key: String,
    pub account_key_aliases: Vec<String>,
    pub account_name: String,
    pub account_email: String,
}

/// `onAccountSlotResolved(provider, slotId, identity, values)`: persist a
/// slot's resolved identity (the app writes it back to the slot record).
pub type SlotResolvedHook = Arc<dyn Fn(&str, &str, &SlotIdentity, &Values) + Send + Sync>;

/// A credential a probe renewed through the provider's own endpoint
/// (upstream `onClaudeWebCookieRenewed`, `onStepfunTokenRenewed`,
/// `renewAccountSlotCredential`, `onThirdPartyCredentialsRenewed`). Only
/// credentials this app stores itself are ever renewed; other tools' files
/// and keychain items are never written.
#[derive(Debug, Clone)]
pub struct CredentialRenewal {
    pub provider: String,
    /// The settings key of the credential (`claudeWebCookie`, `stepfunToken`,
    /// `thirdPartyProfiles`).
    pub field: String,
    /// The saved account (managed account or slot) the credential belongs
    /// to; `None` for the provider-level field.
    pub account_id: Option<String>,
    /// The value the probe read (compare-and-swap: a newer paste wins).
    pub previous: Secret,
    pub value: Secret,
    /// Non-secret context (adapter, base URL, profile name).
    pub context: Value,
}

/// Persist a [`CredentialRenewal`]; `true` once it is durably stored.
pub type CredentialRenewedHook = Arc<dyn Fn(&CredentialRenewal) -> bool + Send + Sync>;

/// The generic slot fetcher a provider's slot snapshot wraps (`collect`).
pub type SlotCollect<'a> = dyn Fn(&ProbeOptions, &ProbeContext) -> Result<Vec<Value>, ProbeError> + 'a;

/// The account a slot dispatch is for (`accountSlotSaved`,
/// `accountSlotId`, `accountSlotValues`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SlotDispatch {
    pub id: String,
    /// `None` for the default (environment) account.
    pub values: Option<Values>,
}

/// Everything a probe may use besides its options.
#[derive(Clone)]
pub struct ProbeContext {
    /// Environment variables (credential env lanes, proxy, data dirs). A
    /// saved slot's fetch sees only the data-dir variables.
    pub env: Arc<Env>,
    /// HTTP with observation, cancellation and the dispatch deadline.
    pub http: ProbeHttp,
    pub cancel: CancelToken,
    /// When the runtime abandons this dispatch.
    pub deadline: Option<Instant>,
    /// Why the probe runs (`startup`, `interval`, `manual`, `retry`, …).
    pub reason: String,
    /// The dispatch scope (provider-wide or one account).
    pub scope: RefreshScope,
    pub runtime_state: ProviderRuntimeState,
    /// Set when the generic slot fetcher dispatches one saved account.
    pub slot: Option<SlotDispatch>,
    /// Provider-owned dispatch dependencies of a discovered account.
    pub fetch_deps: Value,
    pub on_slot_resolved: Option<SlotResolvedHook>,
    /// Where renewed credentials are persisted (`None`: renewals that need
    /// persistence are not attempted, like upstream without the callback).
    pub on_credential_renewed: Option<CredentialRenewedHook>,
    /// `deps.probe`: a save-time credential check of a draft. Providers then
    /// read only the drafted credential (never the environment or another
    /// tool's files) and skip persistent bookkeeping.
    pub credential_probe: bool,
    observer: Arc<ProbeObserver>,
    transport: Arc<dyn Transport>,
}

impl ProbeContext {
    /// A context over `transport` (the runtime passes [`HttpClient`]).
    pub fn new(
        env: Arc<Env>,
        transport: Arc<dyn Transport>,
        cancel: CancelToken,
        deadline: Option<Instant>,
        observer: Arc<ProbeObserver>,
    ) -> Self {
        let http = ProbeHttp::new(transport.clone(), cancel.clone(), observer.clone(), deadline);
        ProbeContext {
            env,
            http,
            cancel,
            deadline,
            reason: String::new(),
            scope: RefreshScope::default(),
            runtime_state: ProviderRuntimeState::default(),
            slot: None,
            fetch_deps: Value::Null,
            on_slot_resolved: None,
            on_credential_renewed: None,
            credential_probe: false,
            observer,
            transport,
        }
    }

    /// A standalone context for unit tests: no network (every request
    /// fails unless `transport` is a fixture), no deadline.
    pub fn for_test(env: Env, transport: Arc<dyn Transport>) -> Self {
        Self::new(Arc::new(env), transport, CancelToken::new(), None, ProbeObserver::new())
    }

    /// A context that cannot reach the network (local discovery outside a
    /// dispatch).
    pub fn offline(env: Arc<Env>) -> Self {
        Self::new(
            env,
            Arc::new(crate::http::FixtureTransport::default()),
            CancelToken::new(),
            None,
            ProbeObserver::new(),
        )
    }

    /// A context with the real HTTP client for `env`.
    pub fn with_http_client(
        env: Arc<Env>,
        cancel: CancelToken,
        deadline: Option<Instant>,
        observer: Arc<ProbeObserver>,
    ) -> Self {
        let transport: Arc<dyn Transport> = Arc::new(HttpClient::for_env(&env));
        Self::new(env, transport, cancel, deadline, observer)
    }

    /// `noteLimitFailure`: report a failure the provider caught and turned
    /// into a row (one account of several, a fallback source).
    pub fn note_failure(&self, error: &ProbeError, source: &str, stage: &str) {
        self.observer.failure(error, source, stage);
    }

    /// Whether renewed credentials can be persisted at all.
    pub fn can_persist_renewals(&self) -> bool {
        self.on_credential_renewed.is_some()
    }

    /// Persist a renewed credential; `false` without a hook or when the
    /// store refused it (the stored value changed meanwhile).
    pub fn renew_credential(&self, renewal: &CredentialRenewal) -> bool {
        self.on_credential_renewed.as_ref().is_some_and(|hook| hook(renewal))
    }

    /// The saved account id of a slot dispatch (`accountSlotSaved &&
    /// accountSlotId !== 'environment'`).
    pub fn saved_slot_id(&self) -> Option<&str> {
        self.slot.as_ref().filter(|s| s.values.is_some() && s.id != "environment").map(|s| s.id.as_str())
    }

    /// A server Retry-After the provider read itself (non-HTTP transports).
    pub fn note_retry_after(&self, ms: f64) {
        self.observer.retry_after(ms);
    }

    pub fn observer(&self) -> &Arc<ProbeObserver> {
        &self.observer
    }

    /// The same dispatch with a different environment (slot isolation).
    pub fn with_env(&self, env: Env) -> Self {
        ProbeContext { env: Arc::new(env), ..self.clone() }
    }

    pub fn transport(&self) -> Arc<dyn Transport> {
        self.transport.clone()
    }
}

/// One provider's limits module.
///
/// Implementations live one per file under `crates/tm-limits/src/providers/`
/// and are registered in `providers/mod.rs`. See the crate README for the
/// step-by-step guide.
pub trait LimitsProvider: Send + Sync + 'static {
    /// The account declaration (id, sources, fields, account behaviour).
    /// `declaration().id` must be a catalog id (`tm_core::limits::catalog`).
    fn declaration(&self) -> &AccountDeclaration;

    fn id(&self) -> &'static str {
        self.declaration().id
    }

    /// Read this provider's limits (upstream `fetch<Provider>Limits`).
    ///
    /// Return one loose JSON row per account in upstream's wire shape; a
    /// status-only row (`{"provider": id, "status": "notConfigured"}`) when
    /// nothing is set up. `Err` publishes a status row with
    /// [`ProbeError::provider_status`] and enters the retry policy when the
    /// status is transient. Special row fields the runtime consumes:
    /// `removed: true` (retire an identity), `invalidateCachedWindowLabels`
    /// and `accountKeyAliases`.
    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError>;

    /// How many sequential jobs one provider-wide probe runs (accounts,
    /// fallback sources); the probe deadline is
    /// `DEFAULT_PROVIDER_PHYSICAL_BOUND_MS * jobs + 5 s`. `None` = 1, or the
    /// slot count for account-slot providers.
    fn probe_jobs(&self, _options: &ProbeOptions, _env: &Env) -> Option<usize> {
        None
    }

    /// Runs on the runtime thread after a healthy row commits under its own
    /// identity (`commitAcceptedReading`), with the raw probe row.
    fn commit_accepted_reading(&self, _raw: &Value, _row: &LimitProvider, _state: &ProviderRuntimeState) {}

    /// `limits.fetchAccountSlotSnapshot(options, deps, collect)`: a
    /// provider-owned wrapper around the generic slot fetcher (`collect`) for
    /// account-slot providers whose device-local lane must not be filed under
    /// a saved slot (Alibaba and Volcengine CLIs, Muse's environment cookie).
    /// `None` dispatches `collect` directly.
    fn fetch_account_slot_snapshot(
        &self,
        _options: &ProbeOptions,
        _ctx: &ProbeContext,
        _collect: &SlotCollect<'_>,
    ) -> Option<Result<Vec<Value>, ProbeError>> {
        None
    }

    /// Keep an identity's last known metadata (account key, names, region,
    /// source) on a transient keyless failure (upstream: WorkBuddy, Alibaba).
    fn preserve_transient_metadata(&self) -> bool {
        false
    }

    // -- account slots (only consulted when `declaration().account_slots`) --

    /// Accounts the provider discovers locally (`discoveredAccounts`).
    /// `Err` means discovery failed (an unreadable store is not a sign-out).
    fn discovered_accounts(&self, _env: &Env, _ctx: &ProbeContext) -> Result<Vec<DiscoveredAccount>, ProbeError> {
        Ok(Vec::new())
    }

    /// `serverAccountKey`: whether `key` proves a server account identity
    /// for `values`.
    fn proves_server_account(&self, _key: &str, _values: &Values, _aliases: &[String]) -> bool {
        false
    }

    /// `accountSlotRowKey`: the row key duplicate answers are merged on.
    fn account_slot_row_key(&self, _row: &Value) -> Option<String> {
        None
    }

    /// `accountSlotIsSecondary`: a row that is not the dispatched
    /// account's own identity (it never moves the slot's key).
    fn account_slot_is_secondary(&self, _row: &Value, _values: &Values, _env: &Env) -> bool {
        false
    }

    /// `accountSlotKeys`: extra keys a slot's values own.
    fn account_slot_keys(&self, _values: &Values) -> Vec<String> {
        Vec::new()
    }
}
