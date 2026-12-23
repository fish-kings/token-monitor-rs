//! M8d: official service status pages (`electron/serviceStatus.js`), the
//! renderer helpers (`renderer/serviceStatusPresentation.js`) and the
//! provider order / visibility preferences
//! (`renderer/serviceStatusProviderPreferences.js`).
//!
//! Only the status endpoints upstream queries are fetched, through the
//! limits transport (`electronLimitsFetch`: app proxy, env / OS proxy).

pub mod prefs;
pub mod summarize;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tm_limits::http::{Request, Transport};

pub use summarize::{ComponentIssue, ProviderStatus};

/// `DEFAULT_CACHE_MS`
pub const CACHE_MS: i64 = 60_000;
/// `DEFAULT_ERROR_CACHE_MS`: a failed check is cached only briefly.
pub const ERROR_CACHE_MS: i64 = 10_000;
/// `DEFAULT_TIMEOUT_MS` (covers the body read too).
pub const TIMEOUT_MS: u64 = 5_000;
/// `SERVICE_STATUS_REFRESH_VALUES`; 0 = Manual.
pub const REFRESH_VALUES: [u64; 6] = [0, 60_000, 120_000, 300_000, 900_000, 1_800_000];

/// `USER_AGENT`
pub fn user_agent() -> String {
    format!("TokenMonitor/{} (+https://github.com/Javis603/token-monitor)", env!("CARGO_PKG_VERSION"))
}

/// The body shape a source answers with (`summaryFormat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Atlassian Statuspage `/api/v2/summary.json`.
    Statuspage,
    /// OpenCode's custom JSON.
    OpenCode,
    /// Instatus v3 summary.
    Instatus,
    /// A Flashcat-hosted page's Atom feed.
    AtomFeed,
}

/// One entry of `SERVICE_STATUS_PROVIDERS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provider {
    pub id: &'static str,
    pub label: &'static str,
    pub page_url: &'static str,
    pub summary_url: &'static str,
    pub format: Format,
    /// Scope a shared Statuspage to these components (GitHub → Copilot).
    pub component_ids: &'static [&'static str],
}

const fn statuspage(
    id: &'static str,
    label: &'static str,
    page_url: &'static str,
    summary_url: &'static str,
) -> Provider {
    Provider { id, label, page_url, summary_url, format: Format::Statuspage, component_ids: &[] }
}

/// `SERVICE_STATUS_PROVIDERS`, in the README tool order (also the
/// renderer's `SERVICE_STATUS_PLACEHOLDERS`).
pub const PROVIDERS: [Provider; 12] = [
    statuspage("claude", "Claude", "https://status.claude.com", "https://status.claude.com/api/v2/summary.json"),
    statuspage("openai", "OpenAI", "https://status.openai.com", "https://status.openai.com/api/v2/summary.json"),
    Provider {
        id: "opencode",
        label: "OpenCode",
        page_url: "https://status.opencode.ai",
        summary_url: "https://status.opencode.ai/api/status",
        format: Format::OpenCode,
        component_ids: &[],
    },
    statuspage("cursor", "Cursor", "https://status.cursor.com", "https://status.cursor.com/api/v2/summary.json"),
    statuspage(
        "factory",
        "Factory Droid",
        "https://status.factory.ai",
        "https://status.factory.ai/api/v2/summary.json",
    ),
    statuspage("kimi", "Kimi", "https://status.moonshot.cn", "https://status.moonshot.cn/api/v2/summary.json"),
    Provider {
        id: "github",
        label: "Copilot",
        page_url: "https://www.githubstatus.com",
        summary_url: "https://www.githubstatus.com/api/v2/summary.json",
        format: Format::Statuspage,
        // Copilot and Copilot AI Model Providers.
        component_ids: &["pjmpxvq2cmr2", "cnnb39dkkk82"],
    },
    Provider {
        id: "zed",
        label: "Zed",
        page_url: "https://status.zed.dev",
        summary_url: "https://status.zed.dev/v3/summary.json",
        format: Format::Instatus,
        component_ids: &[],
    },
    Provider {
        id: "deepseek",
        label: "DeepSeek",
        page_url: "https://status.deepseek.com",
        summary_url: "https://status.deepseek.com/feed.atom",
        format: Format::AtomFeed,
        component_ids: &[],
    },
    statuspage("devin", "Devin", "https://www.devinstatus.com", "https://www.devinstatus.com/api/v2/summary.json"),
    statuspage(
        "minimax",
        "MiniMax (China)",
        "https://status.minimaxi.com",
        "https://status.minimaxi.com/api/v2/summary.json",
    ),
    Provider {
        id: "minimax-intl",
        label: "MiniMax (International)",
        page_url: "https://status.minimax.io",
        summary_url: "https://status.minimax.io/feed.atom",
        format: Format::AtomFeed,
        component_ids: &[],
    },
];

pub fn provider(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

/// `new Date(ms).toISOString()`
pub fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// `Date.parse(iso) || 0`
pub fn parse_ms(value: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(value.trim()).map(|d| d.timestamp_millis()).unwrap_or(0)
}

/// `{ key, checkedAt, providers }`
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub key: String,
    pub checked_at: String,
    pub providers: Vec<ProviderStatus>,
}

/// `fetchBodyWithTimeout` + the matching summarizer.
pub fn check_provider(transport: &dyn Transport, p: &Provider, checked_at: &str) -> ProviderStatus {
    let request = Request::get(p.summary_url).header("User-Agent", user_agent()).timeout_ms(TIMEOUT_MS);
    let body = transport.execute(&request, Duration::from_millis(TIMEOUT_MS)).map_err(|e| e.message.clone()).and_then(
        |response| {
            if !response.ok() {
                return Err(format!("HTTP {}", response.status));
            }
            Ok(response)
        },
    );
    match body {
        Err(error) => summarize::failed(p, checked_at, &error),
        Ok(response) => match p.format {
            Format::AtomFeed => summarize::atom_feed(p, &response.text(), checked_at),
            format => match serde_json::from_slice::<Value>(&response.body) {
                Err(e) => summarize::failed(p, checked_at, &e.to_string()),
                Ok(json) => match format {
                    Format::Instatus => summarize::instatus(p, &json, checked_at),
                    Format::OpenCode => summarize::opencode(p, &json, checked_at),
                    _ => summarize::statuspage(p, Some(&json), checked_at),
                },
            },
        },
    }
}

/// `createServiceStatusClient()`: one cached snapshot for a provider set.
pub struct Client {
    transport: Arc<dyn Transport>,
    cache: Mutex<Option<(Snapshot, i64)>>,
}

impl Client {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self { transport, cache: Mutex::new(None) }
    }

    /// `getServiceStatus({ force, providerIds })` (blocking; the sources are
    /// fetched in parallel).
    pub fn get(&self, force: bool, provider_ids: Option<&[String]>, now: i64) -> Snapshot {
        let wanted: Vec<&'static Provider> =
            PROVIDERS.iter().filter(|p| provider_ids.is_none_or(|ids| ids.iter().any(|id| id == p.id))).collect();
        let mut sorted: Vec<&str> = wanted.iter().map(|p| p.id).collect();
        sorted.sort_unstable();
        let key = sorted.join(",");
        if !force
            && let Some((cached, until)) = self.cache.lock().ok().and_then(|c| c.clone())
            && cached.key == key
            && now < until
        {
            return cached;
        }
        let checked_at = iso(now);
        let providers: Vec<ProviderStatus> = std::thread::scope(|scope| {
            let handles: Vec<_> = wanted
                .iter()
                .map(|p| {
                    let (transport, checked_at) = (&self.transport, &checked_at);
                    scope.spawn(move || check_provider(transport.as_ref(), p, checked_at))
                })
                .collect();
            handles
                .into_iter()
                .zip(&wanted)
                .map(|(h, p)| h.join().unwrap_or_else(|_| summarize::failed(p, &checked_at, "Unable to check status")))
                .collect()
        });
        let any_error = providers.iter().any(|p| p.error.is_some());
        let snapshot = Snapshot { key, checked_at, providers };
        if let Ok(mut cache) = self.cache.lock() {
            *cache = Some((snapshot.clone(), now + if any_error { ERROR_CACHE_MS } else { CACHE_MS }));
        }
        snapshot
    }
}

// ---- serviceStatusPresentation.js ------------------------------------------

fn is_han(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x2E99 | 0x2E9B..=0x2EF3 | 0x2F00..=0x2FD5 | 0x3005 | 0x3007 | 0x3021..=0x3029
        | 0x3038..=0x303B | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x323AF)
}

/// `/^(.*?)\s*[（(]([^（）]*)[）)]\s*$/u` → (head, inner).
fn split_bilingual(text: &str) -> Option<(&str, &str)> {
    let end = text.trim_end();
    let close = end.chars().last().filter(|c| *c == ')' || *c == '）')?;
    let body = &end[..end.len() - close.len_utf8()];
    // The leftmost opening paren whose remainder holds no full-width paren.
    body.char_indices().filter(|(_, c)| *c == '(' || *c == '（').find_map(|(i, c)| {
        let inner = &body[i + c.len_utf8()..];
        (!inner.contains(['（', '）'])).then(|| (body[..i].trim_end(), inner))
    })
}

/// `deepseekText(value, language, component)`: pick the published wording
/// of a bilingual Flashduty title without translating free text.
pub fn deepseek_text(value: &str, language: &str, component: bool) -> String {
    let text = value.trim();
    let Some((head, inner)) = split_bilingual(text) else { return text.to_string() };
    if !head.chars().any(is_han) || inner.chars().any(is_han) {
        return text.to_string();
    }
    if language == "zh-CN" {
        return head.trim().to_string();
    }
    let english = inner.trim();
    if !component {
        return english.to_string();
    }
    // "DeepSeek V4 Pro API服务(API Service)" keeps the model's identity.
    let prefix = head.split(is_han).next().unwrap_or("").trim();
    let mut words: Vec<&str> = prefix.split_whitespace().collect();
    if prefix.is_empty() {
        words.clear();
    }
    if words.last().is_some_and(|w| Some(*w) == english.split_whitespace().next()) {
        words.pop();
    }
    words.push(english);
    words.into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// `localizeProvider(provider, language)`
pub fn localize_provider(provider: &ProviderStatus, language: &str) -> ProviderStatus {
    if provider.id != "deepseek" {
        return provider.clone();
    }
    let description = if language == "zh-CN" {
        match provider.description.as_str() {
            "All Systems Operational" => "所有系统运行正常".to_string(),
            "Partial Service Outage" => "部分服务中断".to_string(),
            "Degraded Performance" => "服务性能下降".to_string(),
            "Unable to check status" => "无法查询状态".to_string(),
            other => other.to_string(),
        }
    } else {
        provider.description.clone()
    };
    ProviderStatus {
        incident_title: deepseek_text(&provider.incident_title, language, false),
        description,
        component_issues: provider
            .component_issues
            .iter()
            .map(|i| ComponentIssue { name: deepseek_text(&i.name, language, true), status: i.status.clone() })
            .collect(),
        ..provider.clone()
    }
}

/// `affectedComponentNames(issues).all`
pub fn affected_component_names(issues: &[ComponentIssue]) -> Vec<String> {
    issues.iter().map(|i| i.name.trim().to_string()).filter(|n| !n.is_empty()).collect()
}

/// `statusHeadline(provider)`: the active incident's name, else the
/// overall description.
pub fn status_headline(provider: &ProviderStatus) -> String {
    let incident = provider.incident_title.trim();
    if incident.is_empty() { provider.description.trim().to_string() } else { incident.to_string() }
}

/// `agoBucket(ms)` → (`seconds` | `minutes` | `hours`, value).
pub fn ago_bucket(ms: i64) -> (&'static str, i64) {
    let total = ms.max(0) / 1000;
    if total < 60 {
        ("Seconds", total)
    } else if total < 3600 {
        ("Minutes", total / 60)
    } else {
        ("Hours", total / 3600)
    }
}

/// `SERVICE_STATUS_ICON_ALIASES`: the vendor mark for a status id.
pub fn icon_id(id: &str) -> &str {
    match id {
        "openai" => "codex",
        "github" => "copilot",
        "minimax-intl" => "minimax",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn deepseek_wording_follows_the_language() {
        let title = "API服务部分中断（API Service Partially Unavailable）";
        assert_eq!(deepseek_text(title, "zh-CN", false), "API服务部分中断");
        assert_eq!(deepseek_text(title, "en", false), "API Service Partially Unavailable");
        assert_eq!(deepseek_text("DeepSeek V4 Pro API服务(API Service)", "en", true), "DeepSeek V4 Pro API Service");
        // The last prefix word repeats the English label's first word.
        assert_eq!(deepseek_text("DeepSeek V4 API服务(API Service)", "en", true), "DeepSeek V4 API Service");
        assert_eq!(deepseek_text("Plain (note)", "en", false), "Plain (note)");
    }

    #[::core::prelude::v1::test]
    fn ago_buckets_and_iso() {
        assert_eq!(ago_bucket(59_999), ("Seconds", 59));
        assert_eq!(ago_bucket(61_000), ("Minutes", 1));
        assert_eq!(ago_bucket(7_200_000), ("Hours", 2));
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(parse_ms("1970-01-01T00:00:01.000Z"), 1000);
    }

    #[::core::prelude::v1::test]
    fn client_caches_by_provider_set() {
        let fixture = tm_limits::http::FixtureTransport::default();
        let client = Client::new(Arc::new(fixture));
        let ids = vec!["claude".to_string()];
        let first = client.get(false, Some(&ids), 1000);
        assert_eq!(first.providers.len(), 1);
        assert_eq!(first.providers[0].status, "unknown", "no fixture → failed check");
        // A failed set is cached for ERROR_CACHE_MS only.
        assert_eq!(client.get(false, Some(&ids), 2000).checked_at, first.checked_at);
        assert_ne!(client.get(false, Some(&ids), 1000 + ERROR_CACHE_MS).checked_at, first.checked_at);
    }
}
