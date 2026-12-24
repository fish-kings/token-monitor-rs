//! Account declarations (`limits/accounts.js` + `providers/<id>/account.js`):
//! the pure data a provider declares about where it reads, which settings
//! and credentials it owns, and how multiple accounts work.
//!
//! Only the parts the runtime and the account-slot fetcher consume are
//! modelled here. Settings-panel metadata (forms' labels, steps, URL
//! allowlists) belongs to the UI milestone and is added when that lands.

use serde_json::{Map, Value};
use tm_core::limits::RefreshScope;
use tm_core::limits::catalog::normalize_product_id;

use crate::Env;

/// `AccountSource.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Cli,
    Desktop,
    Web,
    ApiKey,
    Env,
    File,
    OAuth,
}

/// `AccountSource.relation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceRelation {
    /// Fallback order: the first lane that answers wins.
    Alternative,
    /// Lanes that may contribute together.
    Complement,
    Single,
}

/// One read lane (`AccountSource`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSource {
    /// Stable, provider-local id (`oauth`, `cli`, `web`, …).
    pub id: &'static str,
    pub kind: SourceKind,
    pub relation: SourceRelation,
    /// Stable provider-local entitlement ids.
    pub products: &'static [&'static str],
}

/// `AccountField.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// A secret (stored in the credential store, never in settings).
    Credential,
    Setting,
    Profiles,
    Managed,
}

/// One settings/credential key a provider owns (`AccountField`).
#[derive(Debug, Clone)]
pub struct AccountField {
    /// Settings key, also the config key (`claudeWebCookie`).
    pub key: &'static str,
    pub kind: FieldKind,
    /// `resolve`: the value read from the environment (env lane).
    pub resolve: Option<fn(&Env) -> String>,
    /// `envFallback`: env variables consulted after settings, in order.
    pub env_fallback: &'static [&'static str],
    /// `configDefault` for string fields.
    pub config_default: &'static str,
    /// `config: false` excludes the field from the account config.
    pub config: bool,
    /// `storePath`: the credential-store path when it is not the one
    /// derived from the key (`providers.<id>.<key minus the id prefix>`),
    /// e.g. `minimaxApiProfiles` -> `providers.minimax.profiles`.
    pub store_path: Option<&'static [&'static str]>,
}

impl AccountField {
    pub const fn credential(key: &'static str) -> Self {
        AccountField {
            key,
            kind: FieldKind::Credential,
            resolve: None,
            env_fallback: &[],
            config_default: "",
            config: true,
            store_path: None,
        }
    }

    pub const fn setting(key: &'static str) -> Self {
        AccountField { kind: FieldKind::Setting, ..Self::credential(key) }
    }

    pub const fn env_fallback(mut self, names: &'static [&'static str]) -> Self {
        self.env_fallback = names;
        self
    }

    pub const fn resolve(mut self, f: fn(&Env) -> String) -> Self {
        self.resolve = Some(f);
        self
    }

    /// Declare an explicit `storePath` (see [`AccountField::store_path`]).
    pub const fn store_path(mut self, path: &'static [&'static str]) -> Self {
        self.store_path = Some(path);
        self
    }
}

/// One field of an account form (`AccountFormField`), as far as the slot
/// fetcher needs it: which values a slot carries and which are required.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormField {
    pub key: &'static str,
    pub required: bool,
    /// `secret ?? input !== 'select'`.
    pub secret: bool,
}

/// `AccountDeclaration`.
#[derive(Debug, Clone)]
pub struct AccountDeclaration {
    pub id: &'static str,
    /// Ordered read sources.
    pub sources: Vec<AccountSource>,
    pub fields: Vec<AccountField>,
    /// The account form's fields (slot values); empty for no form.
    pub form_fields: Vec<FormField>,
    /// `form.credentialChoice.fields`: alternative authentication lanes.
    pub credential_choice: Vec<&'static str>,
    /// `accountCredentialKeys`: ordered independently authenticating keys.
    pub account_credential_keys: Vec<&'static str>,
    /// `status.credential`: the single credential key.
    pub status_credential: Option<&'static str>,
    /// `accountSlots`: saved accounts dispatched by the generic slot fetcher.
    pub account_slots: bool,
    /// `accountSlotOwner`: the provider owns authentication and the union of
    /// its accounts itself (slots persist owner records only).
    pub account_slot_owner: bool,
    /// `discoveredAccounts` is implemented (see
    /// [`crate::provider::LimitsProvider::discovered_accounts`]).
    pub discovered_accounts: bool,
    /// `accountRefresh`: the fetch honours an account-scoped refresh scope.
    pub account_refresh: bool,
    /// `environmentWhenSaved` (default true): with saved slots, whether the
    /// environment still contributes a default account.
    pub environment_when_saved: bool,
    /// `serverAccountKey` is implemented (see
    /// [`crate::provider::LimitsProvider::proves_server_account`]).
    pub server_account_key: bool,
}

impl AccountDeclaration {
    /// A declaration with one source and nothing else.
    pub fn new(id: &'static str, sources: Vec<AccountSource>) -> Self {
        AccountDeclaration {
            id,
            sources,
            fields: Vec::new(),
            form_fields: Vec::new(),
            credential_choice: Vec::new(),
            account_credential_keys: Vec::new(),
            status_credential: None,
            account_slots: false,
            account_slot_owner: false,
            discovered_accounts: false,
            account_refresh: false,
            environment_when_saved: true,
            server_account_key: false,
        }
    }

    /// `registerProvider`'s product validation.
    pub fn validate(&self) -> Result<(), String> {
        for source in &self.sources {
            let mut seen = std::collections::HashSet::new();
            if source.products.is_empty()
                || source.products.iter().any(|p| p.is_empty() || normalize_product_id(p) != *p || !seen.insert(*p))
            {
                return Err(format!("limits accounts: invalid source products for {}:{}", self.id, source.id));
            }
        }
        if self.account_slots && !self.account_slot_owner && self.form_fields.is_empty() {
            return Err(format!("limits registry: invalid accountSlots declaration for {}", self.id));
        }
        Ok(())
    }

    /// Every product id the sources declare, unique, in order.
    pub fn products(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for p in self.sources.iter().flat_map(|s| s.products.iter()) {
            if !out.contains(p) {
                out.push(p);
            }
        }
        out
    }

    /// The keys a slot record's `values` may carry.
    pub fn form_keys(&self) -> Vec<&'static str> {
        self.form_fields.iter().map(|f| f.key).collect()
    }

    /// `accountSlotKey`.
    pub fn account_slot_key(&self) -> String {
        format!("{}AccountSlots", self.id)
    }

    /// `defaultIdentityKey`.
    pub fn default_identity_key(&self) -> String {
        format!("{}DefaultAccountIdentity", self.id)
    }

    /// The ambient (discovered) accounts settings key.
    pub fn ambient_accounts_key(&self) -> String {
        format!("{}AmbientAccounts", self.id)
    }

    /// Settings keys whose change scopes a refresh to this provider
    /// (`limitProviderSettingKeys`).
    pub fn watched_setting_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.fields.iter().map(|f| f.key.to_string()).collect();
        if self.account_slots {
            keys.push(self.account_slot_key());
        }
        keys
    }
}

/// `limitAccountRefreshScope`: the refresh scope for one rendered row. Only
/// providers whose fetch filters by account key get an account scope.
pub fn limit_account_refresh_scope(
    decl: Option<&AccountDeclaration>,
    provider: &str,
    row: &Map<String, Value>,
) -> RefreshScope {
    let mut scope = RefreshScope::provider(provider);
    let Some(decl) = decl else { return scope };
    if !decl.account_refresh && !(decl.account_slots && !decl.account_slot_owner) {
        return scope;
    }
    let text = |key: &str| row.get(key).and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
    let account_key = text("accountKey");
    if account_key.is_empty() {
        return scope;
    }
    scope.account_key = account_key;
    scope.account_email = text("accountEmail").to_lowercase();
    scope.account_name = text("accountName");
    scope.account_label = text("accountLabel");
    scope.source_detail = text("sourceDetail");
    if provider == "alibaba" {
        scope.region = text("region").to_lowercase();
    }
    scope
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decl() -> AccountDeclaration {
        AccountDeclaration::new(
            "claude",
            vec![AccountSource {
                id: "oauth",
                kind: SourceKind::OAuth,
                relation: SourceRelation::Single,
                products: &["claude"],
            }],
        )
    }

    #[test]
    fn validates_products() {
        assert!(decl().validate().is_ok());
        let mut bad = decl();
        bad.sources[0].products = &["Claude"];
        assert!(bad.validate().is_err());
        let mut slots = decl();
        slots.account_slots = true;
        assert!(slots.validate().is_err());
    }

    #[test]
    fn refresh_scope_needs_account_refresh_and_key() {
        let row = json!({ "accountKey": " k1 ", "accountEmail": "A@B.C", "region": "INTL" });
        let row = row.as_object().unwrap();
        assert_eq!(limit_account_refresh_scope(Some(&decl()), "claude", row), RefreshScope::provider("claude"));
        let mut d = decl();
        d.account_refresh = true;
        let s = limit_account_refresh_scope(Some(&d), "claude", row);
        assert_eq!((s.account_key.as_str(), s.account_email.as_str(), s.region.as_str()), ("k1", "a@b.c", ""));
    }
}

/// `normalizeSecretSetting` (`shared/limits/registry.js:27–33`): trimmed,
/// one pair of matching surrounding quotes removed.
pub fn normalize_secret_setting(value: &str) -> String {
    let raw = value.trim();
    let quoted = raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"')) || (raw.starts_with('\'') && raw.ends_with('\'')));
    if quoted { raw[1..raw.len() - 1].trim().to_string() } else { raw.to_string() }
}

/// A write-time field normalizer refused the value (`error.code`, possibly
/// empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidFieldFormat(pub String);

/// `normalizeAccountField(key, value)` (`electron/limits/accountSettings.js:191`):
/// the `normalize` a provider's `account.js` declares for the field
/// (`providers/<id>/account.js`), else the raw value. `Err` is a normalizer
/// that throws, which `draftFor` reports as `invalidFormat`
/// (`credentialCommands.js:50–60`).
pub fn normalize_account_field(key: &str, value: &str) -> Result<String, InvalidFieldFormat> {
    use crate::providers as p;
    let thrown = |e: crate::error::ProbeError| InvalidFieldFormat(e.code);
    Ok(match key {
        "alibabaCookie" => p::alibaba::normalize_alibaba_cookie_header(value),
        "clineApiKey"
        | "factoryApiKey"
        | "volcengineApiKey"
        | "volcengineAccessKeyId"
        | "volcengineSecretAccessKey"
        | "volcengineAgentAccessKeyId"
        | "volcengineAgentSecretAccessKey" => normalize_secret_setting(value),
        "volcengineRegion" | "volcengineAgentRegion" => value.trim().to_lowercase(),
        "claudeWebCookie" => p::claude::normalize_claude_web_cookie_input(value).map_err(thrown)?,
        "claudeWebOrganizationId" => p::claude::normalize_claude_web_organization_id(value).map_err(thrown)?,
        "devinOrganization" => p::devin::normalize_devin_organization(value),
        "copilotEnterpriseHost" => {
            let raw = value.trim();
            let raw = if raw.len() >= 8 && raw[..8].eq_ignore_ascii_case("https://") {
                &raw[8..]
            } else if raw.len() >= 7 && raw[..7].eq_ignore_ascii_case("http://") {
                &raw[7..]
            } else {
                raw
            };
            raw.split('/').next().unwrap_or("").to_lowercase()
        }
        "deepseekWebToken" => p::deepseek::normalize_deepseek_web_token(value),
        "manusSessionToken" => p::manus::normalize_manus_session_token(value),
        "geminiCookie" => p::gemini::normalize_gemini_cookie_header(value),
        "geminiAccountIndex" => {
            if value.trim().is_empty() {
                String::new()
            } else {
                let index = p::gemini::account_index(value);
                if index.is_empty() {
                    return Err(InvalidFieldFormat("GEMINI_ACCOUNT_INDEX_INVALID".into()));
                }
                index
            }
        }
        "museWebCookie" => p::muse::normalize_muse_web_cookie_header(value),
        "opendesignCookie" => p::opendesign::normalize_opendesign_cookie_header(value),
        "notionCookie" => p::notion::normalize_notion_cookie_header(value),
        "notionWorkspaceId" => {
            if value.is_empty() {
                String::new()
            } else {
                let id = p::notion::canonical_uuid(value);
                if id.is_empty() {
                    return Err(InvalidFieldFormat("NOTION_WORKSPACE_ID_INVALID".into()));
                }
                id
            }
        }
        "zaiTeamOrganizationId" | "zaiTeamProjectId" => value.trim().to_string(),
        "qoderSite" => {
            let raw = value.trim().to_lowercase();
            if raw == "cn" || raw == "china" || raw.contains("qoder.com.cn") { "cn".into() } else { "global".into() }
        }
        _ => value.to_string(),
    })
}

#[cfg(test)]
mod normalize_tests {
    use super::*;

    #[test]
    fn field_normalizers_follow_upstream() {
        assert_eq!(normalize_secret_setting("  'sk-1' "), "sk-1");
        assert_eq!(normalize_account_field("clineApiKey", "\"k\"").unwrap(), "k");
        assert!(normalize_account_field("claudeWebCookie", "not a key").is_err());
        assert_eq!(normalize_account_field("claudeWebCookie", "sk-ant-abc").unwrap(), "sessionKey=sk-ant-abc");
        assert!(normalize_account_field("notionWorkspaceId", "nope").is_err());
        assert_eq!(normalize_account_field("copilotEnterpriseHost", "https://Acme.ghe.com/x").unwrap(), "acme.ghe.com");
        assert_eq!(normalize_account_field("unknownField", " v ").unwrap(), " v ");
    }
}
