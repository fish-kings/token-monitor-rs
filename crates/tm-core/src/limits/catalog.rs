//! The AI Tool Limits provider catalog (`limits/providers.js`) and limit
//! product ids (`limits/products.js`).
//!
//! The catalog is the single source of truth for a provider's identity: id,
//! display order (what a fresh install gets) and the name every surface
//! shows. A provider's *behaviour* lives in `tm-limits` (one file per
//! provider); this list only names it, so the data model, Hub and UI can
//! know every provider without loading any collector.

/// One catalog entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogEntry {
    pub id: &'static str,
    pub label: &'static str,
    /// Overrides `label` wherever the provider is named as a tool you
    /// configure or pay for (Limits/Home provider lists, settings).
    pub settings_label: Option<&'static str>,
    /// Configured accounts stay separate across devices.
    pub portable_account_key: bool,
    /// Lists models instead of reading a quota (this app's own, not
    /// upstream's): off until switched on, never on a quota surface, never
    /// uploaded.
    pub model_list: bool,
}

const fn entry(id: &'static str, label: &'static str, portable: bool) -> CatalogEntry {
    CatalogEntry { id, label, settings_label: None, portable_account_key: portable, model_list: false }
}

/// OpenCode's free models (`providers/opencode_free.rs`).
pub const OPENCODE_FREE: &str = "opencodefree";

/// `LIMIT_PROVIDER_CATALOG`, in fresh-install order.
pub const LIMIT_PROVIDER_CATALOG: &[CatalogEntry] = &[
    entry("claude", "Claude", true),
    entry("codex", "Codex", true),
    entry("opencode", "OpenCode", true),
    CatalogEntry { model_list: true, ..entry(OPENCODE_FREE, "OpenCode Free", false) },
    entry("hermes", "Hermes", true),
    // No Cursor entry: Cursor merged into Grok (user decision).
    entry("antigravity", "Antigravity", false),
    entry("cline", "Cline", true),
    entry("factory", "Factory Droid", true),
    entry("kimi", "Kimi", false),
    entry("grok", "Grok", false),
    entry("copilot", "GitHub Copilot", false),
    entry("zed", "Zed", false),
    entry("commandcode", "Command Code", false),
    entry("mimo", "Xiaomi MiMo", true),
    entry("muse", "Muse", false),
    CatalogEntry { settings_label: Some("Z.ai / GLM"), ..entry("zai", "GLM", false) },
    entry("zaiteam", "GLM Team", true),
    entry("kiro", "Kiro", false),
    entry("workbuddy", "WorkBuddy", false),
    entry("qoder", "Qoder", false),
    entry("deepseek", "DeepSeek", true),
    entry("devin", "Devin", false),
    entry("minimax", "Minimax", false),
    entry("mistral", "Mistral", false),
    entry("gemini", "Gemini", false),
    entry("typesafe", "TypeSafe", false),
    entry("openrouter", "OpenRouter", true),
    entry("volcengine", "Volcengine", true),
    entry("ollama", "Ollama", false),
    entry("trae", "Trae CN", false),
    entry("alibaba", "Alibaba Cloud", true),
    entry("stepfun", "StepFun", false),
    entry("notion", "Notion AI", true),
    entry("manus", "Manus", true),
    entry("hark", "Hark", true),
    entry("opendesign", "OpenDesign", true),
    entry("thirdparty", "Third-party APIs", true),
];

/// `LIMIT_PROVIDER_IDS`.
pub fn provider_ids() -> impl Iterator<Item = &'static str> {
    LIMIT_PROVIDER_CATALOG.iter().map(|e| e.id)
}

pub fn catalog_entry(id: &str) -> Option<&'static CatalogEntry> {
    LIMIT_PROVIDER_CATALOG.iter().find(|e| e.id == id)
}

/// Whether `id` is a known provider id (`VALID_PROVIDERS`).
pub fn is_provider_id(id: &str) -> bool {
    catalog_entry(id).is_some()
}

/// Whether `id` lists models instead of reading a quota.
pub fn is_model_list(id: &str) -> bool {
    catalog_entry(id).is_some_and(|e| e.model_list)
}

/// The providers with a quota: what tray, dock, notch, widget and
/// subscriptions choose from.
pub fn quota_provider_ids() -> impl Iterator<Item = &'static str> {
    LIMIT_PROVIDER_CATALOG.iter().filter(|e| !e.model_list).map(|e| e.id)
}

/// Where `id` goes in a custom order that may lack it: at the end, but a
/// model list right behind the provider before it in the catalog.
pub fn custom_rank(order: &[&str], id: &str) -> (usize, bool) {
    let at = |id: &str| order.iter().position(|o| *o == id);
    if let Some(rank) = at(id) {
        return (rank, false);
    }
    let before = catalog_index(id).checked_sub(1).filter(|_| is_model_list(id));
    let rank = before.and_then(|i| at(LIMIT_PROVIDER_CATALOG.get(i)?.id));
    (rank.unwrap_or(usize::MAX), true)
}

/// `order` completed with `missing` ids. An id goes to the end, but a model
/// list goes right behind the provider before it in the catalog, so an order
/// saved before it existed keeps it beside OpenCode.
pub fn complete_order(
    mut order: Vec<&'static str>,
    missing: impl IntoIterator<Item = &'static str>,
) -> Vec<&'static str> {
    let (lists, quota): (Vec<_>, Vec<_>) =
        missing.into_iter().filter(|id| !order.contains(id)).partition(|id| is_model_list(id));
    order.extend(quota);
    for id in lists {
        let before = catalog_index(id).checked_sub(1).map(|i| LIMIT_PROVIDER_CATALOG[i].id);
        let at = order.iter().position(|o| Some(*o) == before).map_or(order.len(), |i| i + 1);
        order.insert(at, id);
    }
    order
}

/// Catalog position (unknown ids sort last).
pub fn catalog_index(id: &str) -> usize {
    LIMIT_PROVIDER_CATALOG.iter().position(|e| e.id == id).unwrap_or(usize::MAX)
}

/// `LIMIT_PROVIDER_LABELS[id]`: the live-quota name (tray detail, rows).
pub fn provider_label(id: &str) -> &'static str {
    catalog_entry(id).map(|e| e.label).unwrap_or("")
}

/// `settingsLabel || label`: the configured-tool name.
pub fn provider_settings_label(id: &str) -> &'static str {
    catalog_entry(id).map(|e| e.settings_label.unwrap_or(e.label)).unwrap_or("")
}

/// `LIMIT_PROVIDER_BY_CLIENT`: client ids whose Limits provider differs.
const PROVIDER_BY_CLIENT: &[(&str, &str)] =
    &[("droid", "factory"), ("zcode", "zai"), ("qodercn", "qoder"), ("dsh", "deepseek"), ("mcode", "minimax")];

/// `limitProviderForClient`: which provider a tracked client's tokens
/// belong to, or `None` when the client has no Limits side.
pub fn provider_for_client(client: &str) -> Option<&'static str> {
    let id = client.trim().to_lowercase();
    if id.is_empty() {
        return None;
    }
    let provider = PROVIDER_BY_CLIENT.iter().find(|(c, _)| *c == id).map(|(_, p)| *p).unwrap_or(id.as_str());
    catalog_entry(provider).map(|e| e.id)
}

/// `LIMIT_WINDOW_METRICS`: the only window metrics on the wire.
pub const LIMIT_WINDOW_METRICS: [&str; 2] = ["credits", "spend"];

/// `limitProvidersForDetectedClients`: providers mapped from clients whose
/// local source is currently detected, in catalog order.
pub fn providers_for_detected_clients<'a>(detected_clients: impl IntoIterator<Item = &'a str>) -> Vec<&'static str> {
    let detected: Vec<&'static str> = detected_clients.into_iter().filter_map(provider_for_client).collect();
    provider_ids().filter(|id| detected.contains(id)).collect()
}

/// `supportsManualPlanLabel`.
pub fn supports_manual_plan_label(provider: &str, source: &str, account_key: &str) -> bool {
    provider == "antigravity" && source == "cli" && !account_key.is_empty()
}

/// `PLUGIN_LIMIT_MODULE_ID` (plugins are not ported; kept so stored
/// settings that name one still parse the same way).
pub fn is_plugin_limit_module_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("plugin:") else { return false };
    let mut parts = rest.splitn(2, ':');
    let (Some(a), Some(b)) = (parts.next(), parts.next()) else { return false };
    let a_ok = a.len() >= 2
        && a.len() <= 40
        && a.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && a.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    let b_ok = !b.is_empty()
        && b.len() <= 32
        && b.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && b.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    a_ok && b_ok
}

/// `normalizeLimitProductId`: entitlement ids, independent of source,
/// region and account (`^[a-z][a-z0-9-]{0,63}$`).
pub fn normalize_product_id(value: &str) -> String {
    let id = value.trim().to_lowercase();
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok { id } else { String::new() }
}

/// `parseLimitProviders`: an explicit list keeps known ids in order, once;
/// `None` (omitted) means every provider with a quota.
pub fn parse_limit_providers(value: Option<&[String]>) -> Vec<&'static str> {
    match value {
        None => quota_provider_ids().collect(),
        Some(list) => {
            let mut out: Vec<&'static str> = Vec::new();
            for item in list {
                if let Some(entry) = catalog_entry(item.trim().to_lowercase().as_str())
                    && !out.contains(&entry.id)
                {
                    out.push(entry.id);
                }
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_order_and_labels() {
        assert_eq!(provider_ids().take(3).collect::<Vec<_>>(), ["claude", "codex", "opencode"]);
        assert_eq!(quota_provider_ids().count(), 36);
        assert!(!is_provider_id("cursor"), "Cursor merged into Grok");
        assert_eq!(provider_label("zai"), "GLM");
        assert_eq!(provider_settings_label("zai"), "Z.ai / GLM");
        assert_eq!(provider_settings_label("claude"), "Claude");
    }

    #[test]
    fn the_model_list_follows_opencode_and_stays_off() {
        assert_eq!(catalog_index(OPENCODE_FREE), catalog_index("opencode") + 1);
        assert!(is_model_list(OPENCODE_FREE) && !is_model_list("opencode"));
        assert!(!parse_limit_providers(None).contains(&OPENCODE_FREE), "never part of the implicit default");
        assert_eq!(parse_limit_providers(Some(&["OpenCodeFree".to_string()])), [OPENCODE_FREE]);
        // A saved order from before it existed.
        assert_eq!(
            complete_order(vec!["opencode", "claude"], ["claude", "codex", OPENCODE_FREE]),
            ["opencode", OPENCODE_FREE, "claude", "codex"]
        );
        assert_eq!(complete_order(vec!["claude"], [OPENCODE_FREE]), ["claude", OPENCODE_FREE]);
        assert_eq!(complete_order(vec![OPENCODE_FREE, "opencode"], provider_ids())[..2], [OPENCODE_FREE, "opencode"]);
    }

    #[test]
    fn client_mapping() {
        assert_eq!(provider_for_client("droid"), Some("factory"));
        assert_eq!(provider_for_client("Claude"), Some("claude"));
        assert_eq!(provider_for_client("gemini-cli"), None);
        assert_eq!(providers_for_detected_clients(["codex", "claude", "droid"]), ["claude", "codex", "factory"]);
    }

    #[test]
    fn product_ids_and_provider_lists() {
        assert_eq!(normalize_product_id(" Claude "), "claude");
        assert_eq!(normalize_product_id("1abc"), "");
        let list = vec!["codex".to_string(), "bogus".into(), "codex".into(), "CLAUDE".into()];
        assert_eq!(parse_limit_providers(Some(&list)), ["codex", "claude"]);
        assert_eq!(parse_limit_providers(Some(&[])), Vec::<&str>::new());
        assert!(is_plugin_limit_module_id("plugin:my-plugin:quota"));
        assert!(!is_plugin_limit_module_id("plugin:x:quota"));
    }
}
