//! How a limits refresh scope names an account, and which rows it names
//! (`limits/accountScope.js`). Shared by the runtime (filing a scoped
//! probe's rows) and the UI (matching an in-flight probe to rows).

use serde::{Deserialize, Serialize};

use super::model::LimitProvider;

/// A refresh scope: a provider, optionally narrowed to one account.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshScope {
    pub provider: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account_key: String,
    /// Managed/slot account id (`accountId ?? managedAccountId ?? id`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account_email: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account_label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_detail: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub region: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

impl RefreshScope {
    /// A provider-wide scope.
    pub fn provider(id: &str) -> Self {
        RefreshScope { provider: id.trim().to_lowercase(), ..Default::default() }
    }
}

/// Which identity field a scope or probe names (strongest first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IdentityField {
    AccountKey,
    Id,
    Email,
    Name,
    Label,
}

impl IdentityField {
    pub const ORDER: [IdentityField; 5] =
        [IdentityField::AccountKey, IdentityField::Id, IdentityField::Email, IdentityField::Name, IdentityField::Label];

    pub fn as_str(self) -> &'static str {
        match self {
            IdentityField::AccountKey => "accountKey",
            IdentityField::Id => "id",
            IdentityField::Email => "email",
            IdentityField::Name => "name",
            IdentityField::Label => "label",
        }
    }

    fn of_scope(self, s: &RefreshScope) -> &str {
        match self {
            IdentityField::AccountKey => &s.account_key,
            IdentityField::Id => &s.account_id,
            IdentityField::Email => &s.account_email,
            IdentityField::Name => &s.account_name,
            IdentityField::Label => &s.account_label,
        }
    }

    /// Rows carry no managed id; that field never matches a row.
    fn of_row(self, r: &LimitProvider) -> &str {
        match self {
            IdentityField::AccountKey => &r.account_key,
            IdentityField::Id => "",
            IdentityField::Email => &r.account_email,
            IdentityField::Name => &r.account_name,
            IdentityField::Label => &r.account_label,
        }
    }
}

/// `accountIdentityDescriptor`: the first identity field a scope fills.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityDescriptor {
    pub field: IdentityField,
    /// Lowercased, trimmed.
    pub value: String,
}

impl IdentityDescriptor {
    /// `part`: `field:value`.
    pub fn part(&self) -> String {
        format!("{}:{}", self.field.as_str(), self.value)
    }
}

pub fn identity_descriptor(scope: &RefreshScope) -> Option<IdentityDescriptor> {
    IdentityField::ORDER.into_iter().find_map(|field| {
        let v = field.of_scope(scope).trim().to_lowercase();
        (!v.is_empty()).then_some(IdentityDescriptor { field, value: v })
    })
}

/// Same, read off a row (`accountIdentityDescriptor(row)`).
pub fn row_identity_descriptor(row: &LimitProvider) -> Option<IdentityDescriptor> {
    IdentityField::ORDER.into_iter().find_map(|field| {
        let v = field.of_row(row).trim().to_lowercase();
        (!v.is_empty()).then_some(IdentityDescriptor { field, value: v })
    })
}

/// `accountSelectionKey`: Alibaba plans are selected per region.
pub fn account_selection_key(provider: &str, account_key: &str, region: &str) -> String {
    let key = account_key.trim();
    if !key.is_empty() && provider == "alibaba" {
        let region = if region.trim().is_empty() { "cn" } else { region.trim() };
        format!("{key}:{region}")
    } else {
        key.to_string()
    }
}

fn region_ok(provider: &str, scope_region: &str, row_region: &str) -> bool {
    provider != "alibaba"
        || scope_region.trim().is_empty()
        || row_region.trim().eq_ignore_ascii_case(scope_region.trim())
}

/// `rowMatchesScope`.
pub fn row_matches_scope(row: &LimitProvider, scope: &RefreshScope) -> bool {
    let Some(d) = identity_descriptor(scope) else { return false };
    d.field.of_row(row).trim().to_lowercase() == d.value && region_ok(&scope.provider, &scope.region, &row.region)
}

/// `scheduledRefreshScope`: the scope a timer-driven refresh of `row` uses.
pub fn scheduled_refresh_scope(row: &LimitProvider) -> RefreshScope {
    let provider = row.provider.trim().to_string();
    if provider == "antigravity" && row.source == "cli" {
        return RefreshScope { provider, ..Default::default() };
    }
    RefreshScope {
        provider,
        account_key: row.account_key.trim().to_string(),
        account_email: row.account_email.trim().to_lowercase(),
        account_name: row.account_name.trim().to_string(),
        account_label: row.account_label.trim().to_string(),
        source_detail: row.source_detail.trim().to_string(),
        ..Default::default()
    }
}

/// Which account a running probe is for (`probeAccount`); `None` field means
/// a credential-only scope that names no row (`private`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeAccount {
    pub field: Option<IdentityField>,
    pub value: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub region: String,
}

pub fn probe_account(scope: &RefreshScope) -> ProbeAccount {
    match identity_descriptor(scope) {
        Some(d) => ProbeAccount {
            field: Some(d.field),
            value: d.value,
            region: if scope.provider == "alibaba" { scope.region.trim().to_lowercase() } else { String::new() },
        },
        None => ProbeAccount { field: None, value: String::new(), region: String::new() },
    }
}

/// A probe in flight: provider-wide (`account: None`) or one account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveProbe {
    pub provider: String,
    pub account: Option<ProbeAccount>,
}

/// `probeCoversRow`.
pub fn probe_covers_row(probe: &ActiveProbe, row: &LimitProvider) -> bool {
    if probe.provider != row.provider {
        return false;
    }
    let Some(account) = &probe.account else { return true };
    let Some(field) = account.field else { return false };
    field.of_row(row).trim().to_lowercase() == account.value
        && (probe.provider != "alibaba"
            || account.region.is_empty()
            || row.region.trim().to_lowercase() == account.region)
}

#[cfg(test)]
mod tests {
    use super::super::model::normalize_limit_provider;
    use super::*;
    use serde_json::json;

    #[test]
    fn scopes_match_by_strongest_field() {
        let row = normalize_limit_provider(&json!({
            "provider": "codex", "status": "ok", "accountKey": "K", "accountEmail": "a@b.co"
        }))
        .unwrap();
        let by_key = RefreshScope { account_key: "k".into(), ..RefreshScope::provider("codex") };
        assert!(row_matches_scope(&row, &by_key));
        let by_email = RefreshScope { account_email: "A@B.co".into(), ..RefreshScope::provider("codex") };
        assert!(row_matches_scope(&row, &by_email));
        assert!(!row_matches_scope(&row, &RefreshScope::provider("codex")));
        assert_eq!(identity_descriptor(&by_key).unwrap().part(), "accountKey:k");

        let scope = scheduled_refresh_scope(&row);
        assert_eq!(scope.account_key, "K");
        let probe = ActiveProbe { provider: "codex".into(), account: Some(probe_account(&scope)) };
        assert!(probe_covers_row(&probe, &row));
        assert!(probe_covers_row(&ActiveProbe { provider: "codex".into(), account: None }, &row));
        let private = probe_account(&RefreshScope::provider("codex"));
        assert!(!probe_covers_row(&ActiveProbe { provider: "codex".into(), account: Some(private) }, &row));
    }

    #[test]
    fn alibaba_selection_includes_region() {
        assert_eq!(account_selection_key("alibaba", "k", ""), "k:cn");
        assert_eq!(account_selection_key("claude", "k", "en"), "k");
    }
}
