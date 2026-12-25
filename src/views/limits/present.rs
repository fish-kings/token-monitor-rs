//! Row wording shared by the Limits surfaces: the per-provider presentation
//! policies (`renderer/providers/*/presentation.js` through
//! `limits/providerPresentation.js`), account titles with email masking
//! (`renderer/accountIdentity.js`) and the per-provider title rules
//! (`renderer/providers/*/windows.js accountTitle`).

use tm_core::limits::display::mimo_product_label;
use tm_core::limits::{LimitProvider, LimitStatus, LimitWindow, WindowKind, WindowMetric};

use crate::i18n::{t, t_with};

/// A record as the view draws it: the reading plus the name the user gave
/// the account (`accountDisplayName`, from `limitAccountPresentation`).
#[derive(Debug, Clone)]
pub(crate) struct Account {
    pub row: LimitProvider,
    pub display_name: String,
    /// The user cleared the name this account would get (`displayNameCleared`).
    pub name_cleared: bool,
}

impl Account {
    pub(crate) fn new(row: LimitProvider) -> Self {
        Account { row, display_name: String::new(), name_cleared: false }
    }
}

impl std::ops::Deref for Account {
    type Target = LimitProvider;
    fn deref(&self) -> &LimitProvider {
        &self.row
    }
}

fn id_of(p: &LimitProvider) -> String {
    p.provider.trim().to_lowercase()
}

// ---------------------------------------------------------------------------
// Status / failure / plan (`providerPresentation.js`, `windowsView.js:877–910`)
// ---------------------------------------------------------------------------

/// `limitProviderFailureLabel`: a provider's own wording for a failure.
pub(crate) fn failure_label(provider: &LimitProvider) -> String {
    match id_of(provider).as_str() {
        "mimo" if provider.status == LimitStatus::Error => return "Unavailable".into(),
        "workbuddy" if provider.action_required == "appSessionEncrypted" => {
            return t("settings.limits.status.appSessionEncrypted").to_string();
        }
        "copilot" if provider.action_required == "keychainAccess" => {
            return t("settings.limits.status.rsKeychainAccess").to_string();
        }
        _ => {}
    }
    super::status_label(provider.status)
}

/// `limitProviderSettingsRecord(rows, id)`: the owner's `settingsRecord`
/// policy (MiMo, MiniMax, Muse), else the last row.
pub(crate) fn settings_record<'a>(id: &str, rows: &[&'a LimitProvider]) -> Option<&'a LimitProvider> {
    let last_ok = || rows.iter().rev().find(|r| r.status == LimitStatus::Ok).copied();
    match id {
        "mimo" => last_ok()
            .or_else(|| rows.iter().find(|r| !tm_core::limits::display::is_mimo_membership_product(r)).copied()),
        "minimax" => last_ok().or_else(|| rows.iter().find(|r| r.source == "api").copied()),
        "muse" => rows
            .iter()
            .rev()
            .find(|r| r.status == LimitStatus::Ok && !r.stale)
            .or_else(|| rows.iter().rev().find(|r| r.status == LimitStatus::Ok))
            .or_else(|| rows.iter().find(|r| r.source == "web" && !r.stale))
            .or_else(|| rows.iter().find(|r| r.source == "web"))
            .copied(),
        _ => None,
    }
    .or_else(|| rows.last().copied())
}

/// The tone a status phrase is decorated with (`.limit-provider-tag-<tone>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusTone {
    Ok,
    Setup,
    Warn,
    Stale,
    Muted,
    Sync,
}

/// `limitProviderStatusLabel` (`limits/providerPresentation.js:278–296`)
/// with the per-provider `statusLabel` / `statusLabels` / `linked` policies
/// (`renderer/providers/<id>/presentation.js`), as the i18n key upstream's
/// `LIMIT_STATUS_LABEL_KEYS` (`app.js:225–273`) maps each phrase to.
/// `no_synced` stands in for upstream's `noSyncedData` status, which only a
/// synthesized missing record carries (`missingLimitProviderStatus`).
pub(crate) fn provider_status_key(provider: &LimitProvider, no_synced: bool) -> (&'static str, StatusTone) {
    if provider.stale {
        return ("settings.limits.status.stale", StatusTone::Stale);
    }
    // A synthesized `noSyncedData` row matches no owner phrase.
    if no_synced {
        return ("settings.limits.status.noSyncedData", StatusTone::Sync);
    }
    let id = id_of(provider);
    let source = provider.source.trim().to_lowercase();
    let status = provider.status;
    // `statusLabel(row, source, status)`: owner-specific phrases first.
    match id.as_str() {
        "antigravity" if provider.action_required == "accountVerification" => {
            return ("settings.antigravity.verificationRequired", StatusTone::Setup);
        }
        "workbuddy" if provider.action_required == "appSessionEncrypted" => {
            return ("settings.limits.status.appSessionEncrypted", StatusTone::Warn);
        }
        // The Copilot CLI's login (this app's own lane, not upstream's).
        "copilot" if provider.action_required == "keychainAccess" => {
            return ("settings.limits.status.rsKeychainAccess", StatusTone::Warn);
        }
        "copilot" if source == "cli" && status == LimitStatus::Unauthorized => {
            return ("settings.limits.status.signInAgain", StatusTone::Setup);
        }
        "minimax" if source == "oauth" && matches!(status, LimitStatus::Unauthorized | LimitStatus::NotConfigured) => {
            let key = if status == LimitStatus::Unauthorized {
                "settings.limits.status.signInAgain"
            } else {
                "settings.limits.status.signIn"
            };
            return (key, StatusTone::Setup);
        }
        _ => {}
    }
    // `statusLabels[status]`, possibly by source.
    let owned: Option<&'static str> = match (id.as_str(), status) {
        (
            "alibaba" | "commandcode" | "hark" | "manus" | "qoder" | "stepfun" | "trae" | "typesafe" | "workbuddy"
            | "zed" | "copilot",
            LimitStatus::NotConfigured,
        ) => Some("settings.limits.status.signIn"),
        ("cline", LimitStatus::Unauthorized) => Some(if source == "api" {
            "settings.limits.status.updateApiKey"
        } else {
            "settings.limits.status.openCline"
        }),
        (
            "copilot" | "deepseek" | "factory" | "openrouter" | "zai" | "zaiteam" | "minimax" | "volcengine",
            LimitStatus::Unauthorized,
        ) => Some("settings.limits.status.updateApiKey"),
        (
            "cline" | "deepseek" | "factory" | "openrouter" | "zai" | "zaiteam" | "minimax",
            LimitStatus::NotConfigured,
        ) => Some("settings.limits.status.addApiKey"),
        ("grok", LimitStatus::Unauthorized) => Some("settings.limits.status.relogin"),
        ("grok", LimitStatus::NotConfigured) => Some("settings.limits.status.runGrokLogin"),
        ("hermes", LimitStatus::NotConfigured) => Some("settings.limits.status.runHermesAuth"),
        ("hermes", LimitStatus::Unauthorized) => Some("settings.limits.status.openHermes"),
        ("kimi" | "thirdparty", LimitStatus::Unauthorized) => Some("settings.limits.status.updateCredential"),
        ("kimi" | "thirdparty" | "ollama", LimitStatus::NotConfigured) => Some("settings.limits.status.addCredential"),
        ("kiro", LimitStatus::NotConfigured) => Some("settings.limits.status.runKiroLogin"),
        ("mimo", LimitStatus::Error) => Some("settings.limits.status.unavailable"),
        ("muse", LimitStatus::Unauthorized) => Some(if source == "web" {
            "settings.limits.status.signInAgain"
        } else {
            "settings.limits.status.runMuseLogin"
        }),
        ("muse", LimitStatus::NotConfigured) => Some(if source == "web" {
            "settings.limits.status.addCredential"
        } else {
            "settings.limits.status.installMuseCode"
        }),
        ("ollama", LimitStatus::Unauthorized) => Some(if source == "api" {
            "settings.limits.status.updateApiKey"
        } else {
            "settings.limits.status.signInAgain"
        }),
        ("volcengine", LimitStatus::NotConfigured) => Some(if source == "cli" {
            "settings.limits.status.checkArkcliSetup"
        } else {
            "settings.limits.status.addApiKey"
        }),
        _ => None,
    };
    if let Some(key) = owned {
        return (key, if status == LimitStatus::Error { StatusTone::Warn } else { StatusTone::Setup });
    }
    match status {
        LimitStatus::Ok => {
            // `isLinkedStatus`: `linked: source => source === 'web'`.
            let linked =
                source == "web" && matches!(id.as_str(), "claude" | "manus" | "mimo" | "muse" | "opencode" | "zed");
            (if linked { "settings.limits.status.linked" } else { "settings.limits.status.live" }, StatusTone::Ok)
        }
        LimitStatus::Disabled => ("settings.limits.status.disabled", StatusTone::Muted),
        LimitStatus::Unauthorized => ("settings.limits.status.signInAgain", StatusTone::Setup),
        LimitStatus::RateLimited => ("settings.limits.status.limited", StatusTone::Warn),
        LimitStatus::SourceRateLimited => ("settings.limits.status.usageApiLimited", StatusTone::Warn),
        LimitStatus::Unavailable => ("settings.limits.status.unavailable", StatusTone::Warn),
        LimitStatus::NotConfigured => ("settings.limits.status.notSetUp", StatusTone::Setup),
        LimitStatus::Error => ("settings.limits.status.error", StatusTone::Warn),
    }
}

/// `limitProviderPlanValue`: an owner's plan (`Some("")` suppresses the
/// legacy account-label fallback).
fn plan_value(provider: &LimitProvider) -> Option<String> {
    match id_of(provider).as_str() {
        "mimo" if !mimo_product_label(provider).is_empty() => Some(provider.plan_label.trim().to_string()),
        "minimax" => Some(provider.plan_label.trim().to_string()),
        _ => None,
    }
}

fn looks_like_email(value: &str) -> bool {
    let mut parts = value.splitn(2, '@');
    let (Some(local), Some(domain)) = (parts.next(), parts.next()) else { return false };
    !local.is_empty() && !domain.is_empty() && !domain.contains('@') && !value.chars().any(char::is_whitespace)
}

/// `limitProviderLegacyPlanLabel`.
fn legacy_plan_label(provider: &LimitProvider) -> String {
    let label = provider.account_label.trim();
    if id_of(provider) == "cursor" {
        let email = provider.account_email.trim();
        if (!email.is_empty() && label.eq_ignore_ascii_case(email)) || looks_like_email(label) {
            return String::new();
        }
    }
    label.to_string()
}

/// `limitProviderDisplayLabel`: the first letter capitalised (not emails).
fn display_label(value: &str) -> String {
    let label = value.trim();
    if label.is_empty() || label.contains('@') {
        return label.to_string();
    }
    let mut chars = label.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => c.to_ascii_uppercase().to_string() + chars.as_str(),
        _ => label.to_string(),
    }
}

/// Strip a case-insensitive word prefix followed by whitespace.
fn strip_prefix_words(label: &str, words: &[&str]) -> Option<String> {
    let mut rest = label;
    for word in words {
        if rest.len() < word.len() || !rest[..word.len()].eq_ignore_ascii_case(word) {
            return None;
        }
        rest = &rest[word.len()..];
        let trimmed = rest.trim_start();
        if trimmed.len() == rest.len() {
            return None;
        }
        rest = trimmed;
    }
    Some(rest.trim().to_string())
}

/// `limitProviderPlanDisplayLabel`.
pub(crate) fn plan_display_label(provider: &LimitProvider, value: &str) -> String {
    let label = display_label(value);
    let stripped = match id_of(provider).as_str() {
        "muse" if provider.source == "web" => strip_prefix_words(&label, &["Muse"]),
        "zai" => strip_prefix_words(&label, &["GLM", "Coding"]),
        "zed" => strip_prefix_words(&label, &["Zed"]),
        _ => None,
    };
    match stripped {
        Some(s) if !s.is_empty() => s,
        _ => label,
    }
}

/// `limitProviderPlan`: the plan cell, or the failure in its place.
pub(crate) fn provider_plan(provider: &LimitProvider) -> String {
    if provider.status != LimitStatus::Ok && !provider.stale {
        return failure_label(provider);
    }
    if let Some(count) = super::free_models::count_text(provider) {
        return count.to_string();
    }
    if let Some(owned) = plan_value(provider) {
        return if owned.is_empty() { String::new() } else { plan_display_label(provider, &owned) };
    }
    let plan = provider.plan_label.trim();
    let label = if plan.is_empty() { legacy_plan_label(provider) } else { plan.to_string() };
    if !label.is_empty() {
        return plan_display_label(provider, &label);
    }
    if provider.status != LimitStatus::Ok { super::status_label(provider.status) } else { String::new() }
}

/// `limitProviderSourceLabel`.
pub(crate) fn source_label(provider: &LimitProvider) -> String {
    let source = provider.source.trim().to_lowercase();
    let detail = provider.source_detail.trim().to_lowercase();
    let owned = match id_of(provider).as_str() {
        "codex" if source == "rpc" => match detail.as_str() {
            "app" => "App",
            "cli" => "CLI",
            "managed" => "Managed",
            "unknown" => "RPC",
            _ => "",
        },
        "grok" if source == "rpc" => "CLI",
        "trae" if source == "api" => "Web",
        "volcengine" if source == "cli" => "arkcli",
        _ => "",
    };
    if !owned.is_empty() {
        return owned.into();
    }
    match source.as_str() {
        "oauth" => "OAuth",
        "cli" => "CLI",
        "web" => "Web",
        "rpc" => "RPC",
        "local" => "Local",
        "api" => "API",
        _ => "",
    }
    .into()
}

// ---------------------------------------------------------------------------
// Account titles (`accountIdentity.js`)
// ---------------------------------------------------------------------------

/// `maskEmailAddress`: `c***x@example.com`.
pub(crate) fn mask_email_address(value: &str) -> String {
    let email = value.trim();
    let Some(at) = email.rfind('@') else { return email.to_string() };
    if at == 0 || at == email.len() - 1 {
        return email.to_string();
    }
    let (local, domain) = (&email[..at], &email[at + 1..]);
    let chars: Vec<char> = local.chars().collect();
    let first = chars.first().map(|c| c.to_string()).unwrap_or_default();
    let last = if chars.len() > 1 { chars.last().map(|c| c.to_string()).unwrap_or_default() } else { String::new() };
    format!("{first}***{last}@{domain}")
}

/// `maskEmailName`: a name that is an email is masked like one.
pub(crate) fn mask_email_name(name: &str, mask: bool) -> String {
    if mask && looks_like_email(name) { mask_email_address(name) } else { name.to_string() }
}

fn email_of(p: &LimitProvider) -> &str {
    p.account_email.trim()
}

/// `accountEmailLabel`: masked when asked, with `suffix` appended when the
/// visible form collides with a peer's.
fn account_email_label(account: &LimitProvider, peers: &[&Account], mask: bool, suffix: &str) -> String {
    let email = email_of(account);
    if email.is_empty() {
        return String::new();
    }
    let visible = if mask { mask_email_address(email) } else { email.to_string() };
    let collisions = peers
        .iter()
        .filter(|peer| {
            let e = email_of(peer);
            !e.is_empty() && (if mask { mask_email_address(e) } else { e.to_string() }).eq_ignore_ascii_case(&visible)
        })
        .count();
    let suffix = suffix.trim();
    if collisions > 1 && !suffix.is_empty() { format!("{visible} · {suffix}") } else { visible }
}

/// `accountStableFingerprint`.
pub(crate) fn stable_fingerprint(account: &LimitProvider) -> String {
    let seed = account.account_key.trim();
    if seed.is_empty() {
        return String::new();
    }
    if seed.len() > 7 && seed[..7].eq_ignore_ascii_case("sha256:") {
        return seed[7..].chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_lowercase();
    }
    let mut hash: u32 = 0x811c_9dc5;
    for unit in seed.encode_utf16() {
        hash = (hash ^ u32::from(unit)).wrapping_mul(0x0100_0193);
    }
    format!("{hash:08x}")
}

/// `accountUniqueStableSuffix`.
fn unique_stable_suffix(account: &LimitProvider, peers: &[&Account]) -> String {
    let print = stable_fingerprint(account);
    if print.is_empty() {
        return String::new();
    }
    let prints: Vec<String> = peers.iter().map(|p| stable_fingerprint(p)).collect();
    for length in print.len().min(6)..=print.len() {
        let prefix = &print[..length];
        if prints.iter().filter(|c| c.get(..length) == Some(prefix)).count() == 1 {
            return prefix.to_string();
        }
    }
    String::new()
}

/// `uniqueAccountLabel`: the descriptive label, then a fingerprint, then
/// the row number once labels repeat.
fn unique_account_label(
    account: &Account,
    peers: &[&Account],
    base: &dyn Fn(&Account) -> String,
    index: Option<usize>,
) -> String {
    let label = base(account);
    if label.is_empty() {
        return label;
    }
    let colliding: Vec<&Account> = peers.iter().copied().filter(|p| base(p).eq_ignore_ascii_case(&label)).collect();
    if colliding.len() <= 1 {
        return label;
    }
    let suffix = unique_stable_suffix(account, &colliding);
    if !suffix.is_empty() {
        return format!("{label} · #{suffix}");
    }
    match index {
        Some(i) => format!("{label} · #{}", i + 1),
        None => label,
    }
}

/// `accountTitleLabel`: the default title for providers identified by
/// email or name.
pub(crate) fn account_title_label(account: &Account, peers: &[&Account], mask: bool, index: usize) -> String {
    let base = |peer: &Account| -> String {
        if !peer.display_name.is_empty() {
            return peer.display_name.clone();
        }
        let name = peer.account_name.trim();
        let suffix = if id_of(peer) == "antigravity" { "" } else { name };
        let email = account_email_label(peer, peers, mask, suffix);
        if email.is_empty() { name.to_string() } else { email }
    };
    unique_account_label(account, peers, &base, Some(index))
}

/// `codexAccountDisplayLabel` with the Limits surface's `Personal` workspace.
fn codex_account_display_label(account: &Account, peers: &[&Account], mask: bool, index: usize) -> String {
    let workspace = |p: &LimitProvider| -> String {
        let name = p.account_name.trim();
        if !name.is_empty() {
            name.to_string()
        } else if p.workspace_kind == "personal" {
            "Personal".into()
        } else {
            String::new()
        }
    };
    let base = |peer: &Account| -> String {
        let ws = workspace(peer);
        let email = account_email_label(peer, peers, mask, &ws);
        if email.is_empty() { ws } else { email }
    };
    unique_account_label(account, peers, &base, Some(index))
}

/// `limitAccountDefaultTitle`.
pub(crate) fn default_title(account: &Account, peers: &[&Account], mask: bool, index: usize) -> String {
    let label = account_title_label(account, peers, mask, index);
    if label.is_empty() {
        t_with("settings.limits.accountFallback", &[("number", &(index + 1).to_string())]).to_string()
    } else {
        label
    }
}

/// `namedApiAccountTitle`.
fn named_api_title(account: &Account, index: usize, provider: &str) -> String {
    let name = [account.account_name.trim(), account.account_label.trim()]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    if name.eq_ignore_ascii_case("environment") {
        return t(&format!("settings.{provider}.environment")).to_string();
    }
    if name.is_empty() { format!("Account {}", index + 1) } else { name }
}

/// `mimoAccountGroups` (`shared/limits/windowLabels.js`).
pub(crate) fn mimo_account_groups<'a>(providers: &[&'a Account]) -> Vec<Vec<&'a Account>> {
    let mut keys: Vec<String> = Vec::new();
    let mut groups: Vec<Vec<&Account>> = Vec::new();
    for (index, provider) in providers.iter().enumerate() {
        let name = provider.account_name.trim();
        let suffix = mimo_suffix(name);
        let email = provider.account_email.trim().to_lowercase();
        let key = if let Some(s) = suffix {
            format!("suffix:{}", s.to_lowercase())
        } else if !email.is_empty() {
            format!("email:{email}")
        } else if !name.is_empty() {
            format!("name:{}", name.to_lowercase())
        } else if !provider.account_key.is_empty() {
            format!("row:{}", provider.account_key)
        } else {
            format!("row:{index}")
        };
        match keys.iter().position(|k| *k == key) {
            Some(i) => groups[i].push(provider),
            None => {
                keys.push(key);
                groups.push(vec![provider]);
            }
        }
    }
    groups
}

/// `/(?:^|\s(?:·\s)?)(MiMo [a-f0-9]{7})$/i`.
fn mimo_suffix(name: &str) -> Option<&str> {
    let len = "MiMo ".len() + 7;
    if name.len() < len || !name.is_char_boundary(name.len() - len) {
        return None;
    }
    let tail = &name[name.len() - len..];
    let ok = tail[..5].eq_ignore_ascii_case("mimo ") && tail[5..].chars().all(|c| c.is_ascii_hexdigit());
    if !ok {
        return None;
    }
    let before = &name[..name.len() - len];
    (before.is_empty() || before.ends_with(char::is_whitespace)).then_some(tail)
}

/// `mimoAccountRepresentatives`.
pub(crate) fn mimo_representatives<'a>(groups: &[Vec<&'a Account>]) -> Vec<&'a Account> {
    groups.iter().map(|g| *g.iter().find(|r| !r.account_email.is_empty()).unwrap_or(&g[0])).collect()
}

/// `minimaxAccountGroups`: an API row joins the Code (OAuth) row it is
/// related to; the Code row leads.
pub(crate) fn minimax_account_groups<'a>(providers: &[&'a Account]) -> Vec<Vec<&'a Account>> {
    let mut keys: Vec<String> = Vec::new();
    let mut groups: Vec<Vec<&Account>> = Vec::new();
    for (index, provider) in providers.iter().enumerate() {
        let code = (provider.source == "api")
            .then(|| {
                providers.iter().find(|row| {
                    row.source == "oauth"
                        && !row.account_key.is_empty()
                        && !provider.account_key.is_empty()
                        && !row.region.is_empty()
                        && row.region == provider.region
                        && provider.related_account_key == row.account_key
                })
            })
            .flatten();
        let key = match code {
            Some(code) => code.account_key.clone(),
            None if !provider.account_key.is_empty() => provider.account_key.clone(),
            None => format!("\0row{index}"),
        };
        match keys.iter().position(|k| *k == key) {
            Some(i) => groups[i].push(provider),
            None => {
                keys.push(key);
                groups.push(vec![provider]);
            }
        }
    }
    for group in &mut groups {
        group.sort_by_key(|p| p.source != "oauth");
    }
    groups
}

/// `limitAccountTitle`: the provider's own title rule, else the default.
pub(crate) fn account_title(id: &str, account: &Account, index: usize, peers: &[&Account], mask: bool) -> String {
    let display = (!account.display_name.is_empty()).then(|| account.display_name.clone());
    match id {
        "codex" => display.unwrap_or_else(|| {
            let label = codex_account_display_label(account, peers, mask, index);
            if label.is_empty() { format!("Account {}", index + 1) } else { label }
        }),
        "opencode" => {
            let name = display.unwrap_or_else(|| account.account_name.trim().to_string());
            if !name.is_empty() {
                return name;
            }
            let legacy = account.account_label.trim();
            if !legacy.is_empty() && legacy != "Go" && legacy != "Zen" {
                legacy.to_string()
            } else {
                format!("Account {}", index + 1)
            }
        }
        "openrouter" | "thirdparty" => display.unwrap_or_else(|| named_api_title(account, index, id)),
        "volcengine" => display.unwrap_or_else(|| default_title(account, peers, mask, index)),
        "muse" => display.unwrap_or_else(|| {
            let title = match account.source.as_str() {
                "cli" => "Muse Code",
                "web" => "Muse",
                _ => return default_title(account, peers, mask, index),
            };
            if peers.iter().filter(|r| r.source == account.source).count() < 2 {
                return title.into();
            }
            let device = account.source_device_id.trim();
            if device.is_empty() { title.into() } else { format!("{title} · {device}") }
        }),
        "mimo" => {
            let product = mimo_product_label(account);
            if !product.is_empty() {
                let groups = mimo_account_groups(peers);
                let reps = mimo_representatives(&groups);
                let gi = groups.iter().position(|g| g.iter().any(|r| std::ptr::eq(*r, account))).unwrap_or(0);
                let identity = reps.get(gi).map(|r| default_title(r, &reps, mask, gi)).unwrap_or_default();
                return format!("{identity} · {product}");
            }
            // Older rows carried the product in accountName.
            let renamed: Vec<Account> = peers
                .iter()
                .map(|r| {
                    let mut a = (*r).clone();
                    let name = [r.account_name.trim(), r.account_label.trim()]
                        .into_iter()
                        .find(|s| !s.is_empty())
                        .unwrap_or("")
                        .to_string();
                    a.row.account_name = name;
                    a
                })
                .collect();
            let refs: Vec<&Account> = renamed.iter().collect();
            let me = peers.iter().position(|r| std::ptr::eq(*r, account)).unwrap_or(index);
            let label = refs.get(me).map(|a| account_title_label(a, &refs, mask, index)).unwrap_or_default();
            if label.is_empty() { format!("Account {}", index + 1) } else { label }
        }
        "minimax" => {
            let groups = minimax_account_groups(peers);
            if peers.len() > 1 && groups.len() == 1 {
                return String::new();
            }
            let reps: Vec<&Account> = groups.iter().map(|g| g[0]).collect();
            let gi = groups.iter().position(|g| g.iter().any(|r| std::ptr::eq(*r, account))).unwrap_or(0);
            reps.get(gi).map(|r| default_title(r, &reps, mask, gi)).unwrap_or_default()
        }
        _ => default_title(account, peers, mask, index),
    }
}

// ---------------------------------------------------------------------------
// Antigravity (`providers/antigravity/presentation.js`)
// ---------------------------------------------------------------------------

/// `antigravityQuotaWindow`: `"Gemini 5-hour"` → (`Gemini`, `5-hour`).
pub(crate) fn antigravity_quota_window(window: &LimitWindow) -> Option<(String, &'static str)> {
    let (suffix, period) = match window.kind {
        WindowKind::Session => ("5-hour", "5-hour"),
        WindowKind::Weekly => ("weekly", "Weekly"),
        _ => return None,
    };
    let label = window.label.trim();
    if label.len() <= suffix.len() || !label.is_char_boundary(label.len() - suffix.len()) {
        return None;
    }
    let (head, tail) = label.split_at(label.len() - suffix.len());
    if !tail.eq_ignore_ascii_case(suffix) || !head.ends_with(char::is_whitespace) {
        return None;
    }
    let group = head.trim();
    (!group.is_empty()).then(|| (group.to_string(), period))
}

/// `antigravityQuotaWindowVisible`.
pub(crate) fn antigravity_window_visible(window: &LimitWindow) -> bool {
    antigravity_quota_window(window).is_some() || window.remaining_percent.is_some() || window.used_percent.is_some()
}

const WEEKLY_BLOCK_NOTE: &str = "You have hit your weekly limit, the 5-hour limit does not currently apply.";

/// `antigravityWeeklyBlockedWindow`: a 5-hour window blocked by its
/// exhausted weekly reads as an empty meter.
pub(crate) fn antigravity_weekly_blocked_window(window: &LimitWindow, windows: &[LimitWindow]) -> LimitWindow {
    if window.kind != WindowKind::Session
        || window.show_meter
        || !window.reset_description.starts_with(WEEKLY_BLOCK_NOTE)
    {
        return window.clone();
    }
    let group = antigravity_quota_window(window).map(|(g, _)| g);
    let exhausted = group.as_ref().is_some_and(|group| {
        windows.iter().any(|c| {
            c.kind == WindowKind::Weekly
                && c.show_meter
                && c.used_percent == Some(100.0)
                && antigravity_quota_window(c).map(|(g, _)| g).as_ref() == Some(group)
        })
    });
    if !exhausted {
        return window.clone();
    }
    let mut out = window.clone();
    out.show_meter = true;
    out.remaining_percent = Some(0.0);
    out.used_percent = Some(100.0);
    out.reset_description.clear();
    out
}

// ---------------------------------------------------------------------------
// Third-party APIs (`providers/thirdparty/presentation.js`)
// ---------------------------------------------------------------------------

/// `thirdPartyAdapterVisual`: (colour, mark id).
pub(crate) fn third_party_visual(provider: &LimitProvider) -> Option<(u32, &'static str)> {
    match provider.adapter_id.trim().to_lowercase().as_str() {
        "newapi-account" | "newapi-token" => Some((0xC738FB, "newapi")),
        "sub2api" => Some((0x39D9E7, "sub2api")),
        "custom" => Some((0x8A96A8, "thirdparty")),
        _ => None,
    }
}

/// `thirdPartyAdapterFamily`.
fn third_party_family(provider: &LimitProvider) -> &'static str {
    match provider.adapter_id.trim().to_lowercase().as_str() {
        "newapi-account" | "newapi-token" => "newapi",
        "sub2api" => "sub2api",
        "custom" => "thirdparty",
        _ => "",
    }
}

/// `thirdPartySharedAdapterFamily`.
pub(crate) fn third_party_shared_family(providers: &[&Account]) -> Option<&'static str> {
    let first = third_party_family(providers.first()?);
    providers.iter().all(|p| third_party_family(p) == first).then_some(first)
}

/// `thirdPartyGroupPlanText`.
pub(crate) fn third_party_plan_text(provider: &LimitProvider) -> Option<String> {
    if provider.status != LimitStatus::Ok {
        return None;
    }
    let text = match provider.adapter_id.trim().to_lowercase().as_str() {
        "newapi-account" => "New API · Account",
        "newapi-token" => "New API · API key",
        "sub2api" => "Sub2API · Account",
        "custom" => "Custom",
        _ => match provider.plan_label.to_lowercase().as_str() {
            "account" => "Account",
            "api key" => "API key",
            "custom" => "Custom",
            _ => return None,
        },
    };
    Some(text.into())
}

// ---------------------------------------------------------------------------
// WorkBuddy (`providers/workbuddy/presentation.js workbuddyCreditTotals`)
// ---------------------------------------------------------------------------

/// The non-measurement fields a total's windows must share.
fn credit_signature(w: &LimitWindow) -> String {
    let mut copy = w.clone();
    copy.used = None;
    copy.remaining = None;
    copy.limit = None;
    copy.used_percent = None;
    copy.remaining_percent = None;
    copy.to_value().to_string()
}

/// `workbuddyCreditTotals`: the group's summed credit windows, when every
/// account reports the same finite entitlement. (The Rust row model has no
/// `realm`; the region comparison stands for both.)
pub(crate) fn workbuddy_credit_totals(providers: &[&Account]) -> Option<Vec<LimitWindow>> {
    if providers.len() < 2 {
        return None;
    }
    let keys: Vec<&str> = providers.iter().map(|p| p.account_key.trim()).collect();
    if keys.iter().any(|k| k.is_empty()) || keys.iter().collect::<std::collections::HashSet<_>>().len() != keys.len() {
        return None;
    }
    let mut readings: Vec<Vec<(String, &LimitWindow)>> = Vec::new();
    for p in providers {
        if p.provider != "workbuddy"
            || p.status != LimitStatus::Ok
            || p.stale
            || !p.action_required.is_empty()
            || p.windows.is_empty()
        {
            return None;
        }
        let mut windows: Vec<(String, &LimitWindow)> = Vec::new();
        for w in &p.windows {
            let valid = w.metric == Some(WindowMetric::Credits)
                && w.currency.as_deref().is_some_and(|c| !c.is_empty())
                && w.detail != "unlimited"
                && w.limit.is_some_and(|l| l.is_finite() && l > 0.0)
                && w.used.zip(w.limit).is_some_and(|(u, l)| (0.0..=l).contains(&u))
                && w.remaining.zip(w.limit).is_some_and(|(r, l)| (0.0..=l).contains(&r));
            if !valid {
                return None;
            }
            let key = credit_signature(w);
            if windows.iter().any(|(k, _)| *k == key) {
                return None;
            }
            windows.push((key, w));
        }
        readings.push(windows);
    }
    if providers.iter().any(|p| p.region != providers[0].region) {
        return None;
    }
    let first = &readings[0];
    if readings.iter().any(|r| r.len() != first.len() || first.iter().any(|(k, _)| !r.iter().any(|(rk, _)| rk == k))) {
        return None;
    }
    let totals: Vec<LimitWindow> = first
        .iter()
        .map(|(key, window)| {
            let sum = |f: fn(&LimitWindow) -> f64| -> f64 {
                readings.iter().map(|r| r.iter().find(|(k, _)| k == key).map(|(_, w)| f(w)).unwrap_or(0.0)).sum()
            };
            let used = sum(|w| w.used.unwrap_or(0.0));
            let remaining = sum(|w| w.remaining.unwrap_or(0.0));
            let limit = sum(|w| w.limit.unwrap_or(0.0));
            let mut out = (*window).clone();
            out.used = Some(used);
            out.remaining = Some(remaining);
            out.limit = Some(limit);
            out.used_percent = Some(used / limit * 100.0);
            out.remaining_percent = Some(remaining / limit * 100.0);
            out
        })
        .collect();
    totals
        .iter()
        .all(|w| {
            [w.used, w.remaining, w.limit, w.used_percent, w.remaining_percent]
                .iter()
                .all(|v| v.is_some_and(f64::is_finite))
        })
        .then_some(totals)
}

/// `isWorkbuddyPlaceholder` (`shared/providers/workbuddy/identity.js`):
/// the legacy local-app sentinel row, not a known account.
pub(crate) fn is_workbuddy_placeholder(provider: &LimitProvider) -> bool {
    const PLACEHOLDER_KEYS: [&str; 2] = [
        "sha256:6ff2121c4f5c0196427ef836a66871994d1208557ff71d282c5ada1964378185",
        "sha256:89611f6e433217c45827d1bc99bcabe93a3dc58ff826efd996601ca74349348b",
    ];
    provider.provider == "workbuddy"
        && provider.status != LimitStatus::Ok
        && provider.account_name.is_empty()
        && provider.account_email.is_empty()
        && PLACEHOLDER_KEYS.contains(&provider.account_key.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn account(value: serde_json::Value) -> Account {
        Account::new(tm_core::limits::model::normalize_limit_provider(&value).unwrap())
    }

    #[::core::prelude::v1::test]
    fn status_phrases_follow_provider_policies() {
        let row = |v: serde_json::Value| account(v).row;
        let key = |v: serde_json::Value| provider_status_key(&row(v), false).0;
        assert_eq!(
            key(json!({ "provider": "grok", "status": "notConfigured" })),
            "settings.limits.status.runGrokLogin"
        );
        assert_eq!(
            key(json!({ "provider": "cline", "status": "unauthorized", "source": "api" })),
            "settings.limits.status.updateApiKey"
        );
        assert_eq!(key(json!({ "provider": "cline", "status": "unauthorized" })), "settings.limits.status.openCline");
        assert_eq!(
            key(json!({ "provider": "volcengine", "status": "notConfigured", "source": "cli" })),
            "settings.limits.status.checkArkcliSetup"
        );
        assert_eq!(key(json!({ "provider": "codex", "status": "notConfigured" })), "settings.limits.status.notSetUp");
        assert_eq!(
            key(json!({ "provider": "claude", "status": "ok", "source": "web" })),
            "settings.limits.status.linked"
        );
        assert_eq!(
            key(json!({ "provider": "claude", "status": "ok", "source": "oauth" })),
            "settings.limits.status.live"
        );
        assert_eq!(
            key(
                json!({ "provider": "antigravity", "status": "unauthorized", "actionRequired": "accountVerification" })
            ),
            "settings.antigravity.verificationRequired"
        );
        assert_eq!(key(json!({ "provider": "mimo", "status": "error" })), "settings.limits.status.unavailable");
        assert_eq!(
            provider_status_key(&row(json!({ "provider": "cline", "status": "notConfigured" })), true).0,
            "settings.limits.status.noSyncedData"
        );
    }

    #[::core::prelude::v1::test]
    fn masks_and_disambiguates_emails() {
        assert_eq!(mask_email_address("claude@example.com"), "c***e@example.com");
        assert_eq!(mask_email_address("a@b.co"), "a***@b.co");
        let a = account(
            json!({ "provider": "claude", "status": "ok", "accountKey": "k1", "accountEmail": "javis@example.com" }),
        );
        let b = account(
            json!({ "provider": "claude", "status": "ok", "accountKey": "k2", "accountEmail": "jonas@example.com" }),
        );
        let peers = [&a, &b];
        assert_eq!(default_title(&a, &peers, false, 0), "javis@example.com");
        let masked = default_title(&a, &peers, true, 0);
        assert!(masked.starts_with("j***s@example.com · #"), "{masked}");
        assert_ne!(masked, default_title(&b, &peers, true, 1));
    }

    #[::core::prelude::v1::test]
    fn plan_policies() {
        let zed = account(json!({ "provider": "zed", "status": "ok", "planLabel": "Zed Pro" }));
        assert_eq!(provider_plan(&zed), "Pro");
        let zai = account(json!({ "provider": "zai", "status": "ok", "planLabel": "GLM Coding Max" }));
        assert_eq!(provider_plan(&zai), "Max");
        // No Cursor row: Cursor merged into Grok and is no limits provider.
        assert!(
            tm_core::limits::model::normalize_limit_provider(&json!({ "provider": "cursor", "status": "ok" }))
                .is_none()
        );
        let plus = account(json!({ "provider": "codex", "status": "ok", "planLabel": "plus" }));
        assert_eq!(provider_plan(&plus), "Plus");
    }

    #[::core::prelude::v1::test]
    fn antigravity_groups() {
        let mut w = LimitWindow::new(WindowKind::Session);
        w.label = "Claude/GPT 5-hour".into();
        assert_eq!(antigravity_quota_window(&w), Some(("Claude/GPT".into(), "5-hour")));
        w.label = "5-hour".into();
        assert_eq!(antigravity_quota_window(&w), None);
    }
}
