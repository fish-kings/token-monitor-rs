//! The per-format summarizers of `serviceStatus.js`: every source's
//! severities map onto the Statuspage indicator vocabulary
//! (`none` < `minor` < `major` < `critical`) and a provider row.

use serde_json::Value;

use super::{Provider, iso, parse_ms};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentIssue {
    pub name: String,
    /// Statuspage component vocabulary (`degraded_performance`, …).
    pub status: String,
}

/// One summarized provider (`summarizeStatuspageProvider()`'s shape).
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderStatus {
    pub id: String,
    pub label: String,
    pub page_url: String,
    /// `ok` | `degraded` | `outage` | `unknown`
    pub status: String,
    pub indicator: String,
    pub description: String,
    pub checked_at: String,
    pub updated_at: String,
    pub component_issues: Vec<ComponentIssue>,
    pub incident_title: String,
    pub incident_count: usize,
    pub maintenance_count: usize,
    pub error: Option<String>,
}

fn normalize(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or("").trim().to_lowercase()
}

/// `providerTone(indicator)`
pub fn provider_tone(indicator: &str) -> &'static str {
    match indicator.trim().to_lowercase().as_str() {
        "none" => "ok",
        "minor" => "degraded",
        "major" | "critical" => "outage",
        _ => "unknown",
    }
}

fn rank(indicator: &str) -> u8 {
    match indicator {
        "minor" => 1,
        "major" => 2,
        "critical" => 3,
        _ => 0,
    }
}

/// `worstIndicator(left, right)`
fn worst<'a>(left: &'a str, right: &'a str) -> &'a str {
    if rank(right) > rank(left) { right } else { left }
}

/// `canonicalDescription(indicator)`
fn canonical_description(indicator: &str) -> &'static str {
    match indicator {
        "critical" => "Major Outage",
        "major" => "Partial Service Outage",
        "minor" => "Degraded Performance",
        _ => "All Systems Operational",
    }
}

/// `indicatorToComponentStatus(indicator)`
fn indicator_to_component_status(indicator: &str) -> &'static str {
    match indicator {
        "critical" => "major_outage",
        "major" => "partial_outage",
        _ => "degraded_performance",
    }
}

fn base(p: &Provider, checked_at: &str) -> ProviderStatus {
    ProviderStatus {
        id: p.id.into(),
        label: p.label.into(),
        page_url: p.page_url.into(),
        status: "unknown".into(),
        indicator: "unknown".into(),
        description: String::new(),
        checked_at: checked_at.into(),
        updated_at: String::new(),
        component_issues: Vec::new(),
        incident_title: String::new(),
        incident_count: 0,
        maintenance_count: 0,
        error: None,
    }
}

/// The failed row (`summarizeStatuspageProvider(provider, null, { error })`).
pub fn failed(p: &Provider, checked_at: &str, error: &str) -> ProviderStatus {
    let error = if error.is_empty() { "Unable to check status" } else { error };
    ProviderStatus { description: "Unable to check status".into(), error: Some(error.into()), ..base(p, checked_at) }
}

/// `activeItems(items, inactiveStatuses)`
fn active_items<'a>(items: Option<&'a Value>, inactive: &[&str]) -> Vec<&'a Value> {
    items
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| {
            let status = normalize(item.get("status"));
            !status.is_empty() && !inactive.contains(&status.as_str())
        })
        .collect()
}

const COMPONENT_NON_ISSUE: [&str; 2] = ["operational", "under_maintenance"];
const INACTIVE_INCIDENT: [&str; 3] = ["resolved", "completed", "postmortem"];
const INACTIVE_MAINTENANCE: [&str; 2] = ["completed", "canceled"];

/// `componentIssues(components)`
fn component_issues(components: Option<&Value>) -> Vec<ComponentIssue> {
    components
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|c| !COMPONENT_NON_ISSUE.contains(&normalize(c.get("status")).as_str()))
        .map(|c| {
            let name = c.get("name").and_then(Value::as_str).unwrap_or("").trim();
            let status = normalize(c.get("status"));
            ComponentIssue {
                name: if name.is_empty() { "Unknown".into() } else { name.into() },
                status: if status.is_empty() { "unknown".into() } else { status },
            }
        })
        .collect()
}

/// `scopeStatuspagePayload(payload, componentIds)`: a shared page's
/// aggregate cannot describe one product, so health and details follow the
/// declared components only.
fn scope_statuspage(payload: &Value, ids: &[&str]) -> Result<Value, String> {
    let in_scope = |c: &Value| c.get("id").and_then(Value::as_str).is_some_and(|id| ids.contains(&id));
    let components: Vec<Value> = payload
        .get("components")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|c| in_scope(c))
        .cloned()
        .collect();
    if ids.iter().any(|id| !components.iter().any(|c| c.get("id").and_then(Value::as_str) == Some(id))) {
        return Err("Missing status components".into());
    }
    let affects =
        |item: &&Value| item.get("components").and_then(Value::as_array).is_some_and(|list| list.iter().any(&in_scope));
    let incidents: Vec<Value> =
        active_items(payload.get("incidents"), &INACTIVE_INCIDENT).into_iter().filter(affects).cloned().collect();
    let maintenances: Vec<Value> = active_items(payload.get("scheduled_maintenances"), &INACTIVE_MAINTENANCE)
        .into_iter()
        .filter(affects)
        .cloned()
        .collect();
    let mut indicator = "none".to_string();
    for c in &components {
        let status = normalize(c.get("status"));
        let severity = if COMPONENT_NON_ISSUE.contains(&status.as_str()) {
            "none"
        } else if status == "major_outage" {
            "critical"
        } else if status == "partial_outage" {
            "major"
        } else {
            "minor"
        };
        indicator = worst(&indicator, severity).to_string();
    }
    for incident in &incidents {
        let impact = normalize(incident.get("impact"));
        let impact =
            if ["none", "minor", "major", "critical"].contains(&impact.as_str()) { impact } else { "minor".into() };
        indicator = worst(&indicator, &impact).to_string();
    }
    let mut out = payload.clone();
    out["status"] = serde_json::json!({ "indicator": indicator, "description": canonical_description(&indicator) });
    out["components"] = Value::Array(components);
    out["incidents"] = Value::Array(incidents);
    out["scheduled_maintenances"] = Value::Array(maintenances);
    Ok(out)
}

/// `summarizeStatuspageProvider(provider, payload, { checkedAt })`
pub fn statuspage(p: &Provider, payload: Option<&Value>, checked_at: &str) -> ProviderStatus {
    let Some(payload) = payload.filter(|v| v.is_object()) else {
        return failed(p, checked_at, "Unable to check status");
    };
    let scoped;
    let payload = if p.component_ids.is_empty() {
        payload
    } else {
        match scope_statuspage(payload, p.component_ids) {
            Ok(v) => {
                scoped = v;
                &scoped
            }
            Err(error) => return failed(p, checked_at, &error),
        }
    };
    let indicator = normalize(payload.pointer("/status/indicator"));
    let indicator = if indicator.is_empty() { "unknown".to_string() } else { indicator };
    let incidents = active_items(payload.get("incidents"), &INACTIVE_INCIDENT);
    let maintenances = active_items(payload.get("scheduled_maintenances"), &INACTIVE_MAINTENANCE);
    let description = payload.pointer("/status/description").and_then(Value::as_str).unwrap_or("").trim();
    let updated = payload
        .pointer("/page/updated_at")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| payload.pointer("/status/updated_at").and_then(Value::as_str))
        .unwrap_or("");
    ProviderStatus {
        status: provider_tone(&indicator).into(),
        description: if description.is_empty() { "Unknown".into() } else { description.into() },
        updated_at: updated.trim().into(),
        component_issues: component_issues(payload.get("components")),
        // The newest active incident's name (the page's headline).
        incident_title: incidents
            .first()
            .and_then(|i| i.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .into(),
        incident_count: incidents.len(),
        maintenance_count: maintenances.len(),
        indicator,
        ..base(p, checked_at)
    }
}

// ---- Atom feed (Flashcat-hosted pages) -------------------------------------

/// `decodeXmlEntities(value)`
fn decode_xml_entities(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(i) = rest.find("&#") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 2..];
        let (hex, digits) = match tail.strip_prefix(['x', 'X']) {
            Some(t) if tail.starts_with('x') => (true, t),
            _ => (false, tail),
        };
        let len = digits.find(';').filter(|n| {
            *n > 0 && digits[..*n].chars().all(|c| if hex { c.is_ascii_hexdigit() } else { c.is_ascii_digit() })
        });
        match len.and_then(|n| u32::from_str_radix(&digits[..n], if hex { 16 } else { 10 }).ok().map(|v| (n, v))) {
            Some((n, code)) => {
                out.extend(char::from_u32(code));
                rest = &digits[n + 1..];
            }
            None => {
                out.push_str("&#");
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// `<tag[\s>]` positions.
fn open_tags<'a>(text: &'a str, tag: &'a str) -> impl Iterator<Item = usize> + 'a {
    let needle = format!("<{tag}");
    text.match_indices(needle.clone().as_str())
        .map(|(i, _)| i)
        .filter(move |i| text[i + needle.len()..].starts_with(|c: char| c.is_whitespace() || c == '>'))
        .collect::<Vec<_>>()
        .into_iter()
}

/// `(<tag[^>]*>([\s\S]*?)</tag>)` → the inner text of the first match.
fn element<'a>(block: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut from = 0;
    while let Some(i) = block[from..].find(&open).map(|i| i + from) {
        let after = &block[i + open.len()..];
        // `[^>]*>` also accepts `<titlefoo>`; keep the regex's leniency.
        if let Some(gt) = after.find('>') {
            let inner = &after[gt + 1..];
            if let Some(end) = inner.find(&close) {
                return Some(&inner[..end]);
            }
        }
        from = i + open.len();
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
struct FeedEntry {
    title: String,
    updated: String,
    status: String,
    components: Vec<String>,
}

/// `parseFeedEntries(feedText)`
fn parse_feed_entries(text: &str) -> Result<Vec<FeedEntry>, String> {
    if open_tags(text, "feed").next().is_none() || !feed_closes(text) {
        return Err("Unexpected feed content".into());
    }
    // `/<entry[\s>][\s\S]*?<\/entry>/g`
    let mut blocks = Vec::new();
    let mut from = 0;
    for start in open_tags(text, "entry") {
        if start < from {
            continue;
        }
        if let Some(end) = text[start..].find("</entry>") {
            let stop = start + end + "</entry>".len();
            blocks.push(&text[start..stop]);
            from = stop;
        } else {
            break;
        }
    }
    if blocks.is_empty() {
        return Err("No feed entries".into());
    }
    if open_tags(text, "entry").count() != blocks.len() {
        return Err("Incomplete feed entry".into());
    }
    Ok(blocks
        .into_iter()
        .map(|block| {
            let title = decode_xml_entities(element(block, "title").unwrap_or("")).trim().to_string();
            let updated = element(block, "updated").unwrap_or("").trim().to_string();
            let summary = decode_xml_entities(element(block, "summary").unwrap_or(""));
            FeedEntry { title, updated, status: feed_status(&summary), components: feed_components(&summary) }
        })
        .collect())
}

/// `/<\/feed\s*>\s*$/`
fn feed_closes(text: &str) -> bool {
    let t = text.trim_end();
    t.strip_suffix('>').map(str::trim_end).and_then(|t| t.strip_suffix("</feed")).is_some()
}

/// `/Status:<\/strong>\s*([a-z_]+)/i` (lowercased)
fn feed_status(summary: &str) -> String {
    let lower = summary.to_lowercase();
    let Some(i) = lower.find("status:</strong>") else { return String::new() };
    lower[i + "status:</strong>".len()..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_lowercase() || *c == '_')
        .collect()
}

/// `/Affected components:<\/strong>([^<]*)/` split on commas.
fn feed_components(summary: &str) -> Vec<String> {
    let Some(i) = summary.find("Affected components:</strong>") else { return Vec::new() };
    let rest = &summary[i + "Affected components:</strong>".len()..];
    let list = &rest[..rest.find('<').unwrap_or(rest.len())];
    list.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

const INACTIVE_FEED_EVENT: [&str; 5] = ["resolved", "completed", "postmortem", "canceled", "cancelled"];

/// `FEED_OUTAGE_TITLE` (bilingual).
fn feed_outage(title: &str) -> bool {
    let lower = title.to_lowercase();
    ["outage", "unavailable", "not available", "中断", "不可用", "宕机"].iter().any(|w| lower.contains(w))
}

/// `FEED_MAINTENANCE_TITLE`
fn feed_maintenance(title: &str) -> bool {
    let lower = title.to_lowercase();
    lower.contains("maintenance") || lower.contains("维护")
}

/// `summarizeAtomFeedProvider(provider, feedText, { checkedAt })`
pub fn atom_feed(p: &Provider, text: &str, checked_at: &str) -> ProviderStatus {
    let mut entries = match parse_feed_entries(text) {
        Ok(e) => e,
        Err(error) => return failed(p, checked_at, &error),
    };
    entries.sort_by_key(|e| std::cmp::Reverse(parse_ms(&e.updated)));
    // Unknown statuses stay active on purpose: drift must read as trouble.
    let events: Vec<&FeedEntry> =
        entries.iter().filter(|e| !INACTIVE_FEED_EVENT.contains(&e.status.as_str())).collect();
    let incidents: Vec<&FeedEntry> = events.iter().copied().filter(|e| !feed_maintenance(&e.title)).collect();
    let maintenances = events.iter().filter(|e| feed_maintenance(&e.title)).count();
    let outage = incidents.iter().any(|e| feed_outage(&e.title));
    let indicator = if incidents.is_empty() {
        "none"
    } else if outage {
        "major"
    } else {
        "minor"
    };
    // Outage incidents first, so a component keeps its higher severity.
    let mut issues: Vec<ComponentIssue> = Vec::new();
    let ordered =
        incidents.iter().filter(|e| feed_outage(&e.title)).chain(incidents.iter().filter(|e| !feed_outage(&e.title)));
    for incident in ordered {
        let status = if feed_outage(&incident.title) { "partial_outage" } else { "degraded_performance" };
        for name in &incident.components {
            if !issues.iter().any(|i| &i.name == name) {
                issues.push(ComponentIssue { name: name.clone(), status: status.into() });
            }
        }
    }
    ProviderStatus {
        status: provider_tone(indicator).into(),
        indicator: indicator.into(),
        description: if indicator == "none" {
            "All Systems Operational".into()
        } else if outage {
            "Partial Service Outage".into()
        } else {
            "Degraded Performance".into()
        },
        updated_at: entries.first().map(|e| e.updated.trim().to_string()).unwrap_or_default(),
        component_issues: issues,
        incident_title: incidents.first().map(|e| e.title.clone()).unwrap_or_default(),
        incident_count: incidents.len(),
        maintenance_count: maintenances,
        ..base(p, checked_at)
    }
}

// ---- Instatus v3 ------------------------------------------------------------

/// `INSTATUS_IMPACT_TO_INDICATOR`
fn instatus_impact(impact: &str) -> Option<&'static str> {
    match impact {
        "majoroutage" => Some("critical"),
        "partialoutage" => Some("major"),
        "degradedperformance" => Some("minor"),
        _ => None,
    }
}

/// `INSTATUS_PAGE_TO_INDICATOR`
fn instatus_page(status: &str) -> Option<&'static str> {
    match status {
        "up" | "undermaintenance" => return Some("none"),
        "hasissues" => return Some("minor"),
        _ => {}
    }
    let rest = ["all", "some", "one"].iter().find_map(|p| status.strip_prefix(p))?;
    match rest {
        "undermaintenance" => Some("none"),
        "degradedperformance" | "minoroutage" => Some("minor"),
        "partialoutage" => Some("major"),
        "majoroutage" => Some("critical"),
        _ => None,
    }
}

/// `summarizeInstatusProvider(provider, payload, { checkedAt })`
pub fn instatus(p: &Provider, payload: &Value, checked_at: &str) -> ProviderStatus {
    let run = || -> Result<ProviderStatus, String> {
        if !payload.is_object() {
            return Err("Unexpected payload".into());
        }
        let page = normalize(payload.pointer("/page/status"));
        let mut indicator = instatus_page(&page).ok_or("Unexpected page status")?;
        for key in ["activeIncidents", "activeMaintenances"] {
            if payload.get(key).is_some_and(|v| !v.is_array()) {
                return Err(format!("Unexpected {key}"));
            }
        }
        let incidents: Vec<(&str, String, String)> = payload
            .get("activeIncidents")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|i| {
                (
                    instatus_impact(&normalize(i.get("impact"))).unwrap_or("minor"),
                    i.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string(),
                    i.get("updatedAt").and_then(Value::as_str).unwrap_or("").trim().to_string(),
                )
            })
            .collect();
        for (i, _, _) in &incidents {
            indicator = worst(indicator, i);
        }
        let headline = incidents.iter().find(|(i, title, _)| *i == indicator && !title.is_empty());
        Ok(ProviderStatus {
            status: provider_tone(indicator).into(),
            indicator: indicator.into(),
            description: canonical_description(indicator).into(),
            updated_at: headline.map(|h| h.2.clone()).unwrap_or_default(),
            incident_title: headline.map(|h| h.1.clone()).unwrap_or_default(),
            incident_count: incidents.len(),
            maintenance_count: payload.get("activeMaintenances").and_then(Value::as_array).map_or(0, Vec::len),
            ..base(p, checked_at)
        })
    };
    run().unwrap_or_else(|e| failed(p, checked_at, &e))
}

// ---- OpenCode ---------------------------------------------------------------

/// `openCodeStatusToIndicator(status)`: unknown non-operational → minor.
fn opencode_indicator(status: &str) -> &'static str {
    match status.trim().to_lowercase().as_str() {
        "operational" => "none",
        "partial_outage" => "major",
        "major_outage" | "full_outage" | "outage" => "critical",
        _ => "minor",
    }
}

/// `summarizeOpenCodeProvider(provider, payload, { checkedAt })`
pub fn opencode(p: &Provider, payload: &Value, checked_at: &str) -> ProviderStatus {
    let run = || -> Result<ProviderStatus, String> {
        if !payload.is_object() {
            return Err("Unexpected payload".into());
        }
        let status =
            payload.get("status").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or("Missing status")?;
        if payload.get("components").is_some_and(|v| !v.is_array()) {
            return Err("Unexpected components".into());
        }
        let mut indicator = opencode_indicator(status);
        let mut issues = Vec::new();
        let mut reasons: Vec<String> = Vec::new();
        for c in payload.get("components").and_then(Value::as_array).into_iter().flatten() {
            let service = c.get("service").and_then(Value::as_str).filter(|s| !s.trim().is_empty());
            let (Some(service), Some(status)) = (service, c.get("status").and_then(Value::as_str)) else {
                return Err("Unexpected component entry".into());
            };
            let i = opencode_indicator(status);
            indicator = worst(indicator, i);
            if i != "none" {
                issues.push(ComponentIssue {
                    name: service.trim().into(),
                    status: indicator_to_component_status(i).into(),
                });
                let reason = normalize(c.get("reason"));
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
        }
        let updated = payload.get("updatedAt").and_then(Value::as_f64).filter(|v| v.is_finite() && *v > 0.0);
        Ok(ProviderStatus {
            status: provider_tone(indicator).into(),
            indicator: indicator.into(),
            // A common cause only when every affected service reports it.
            description: if reasons.len() == 1 && reasons[0] == "upstream" {
                "Upstream provider issues".into()
            } else {
                canonical_description(indicator).into()
            },
            updated_at: updated.map(|ms| iso(ms as i64)).unwrap_or_default(),
            component_issues: issues,
            ..base(p, checked_at)
        })
    };
    run().unwrap_or_else(|e| failed(p, checked_at, &e))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::service_status::provider;

    const AT: &str = "2026-12-23T00:00:00.000Z";

    #[::core::prelude::v1::test]
    fn statuspage_counts_active_items_only() {
        let p = provider("claude").unwrap();
        let payload = json!({
            "page": { "updated_at": "2026-12-22T10:00:00Z" },
            "status": { "indicator": "minor", "description": "Partially Degraded Service" },
            "components": [
                { "name": "API", "status": "degraded_performance" },
                { "name": "Console", "status": "operational" },
                { "name": "Docs", "status": "under_maintenance" },
            ],
            "incidents": [
                { "name": "Elevated errors on Claude Haiku", "status": "investigating" },
                { "name": "Old", "status": "resolved" },
            ],
            "scheduled_maintenances": [{ "status": "scheduled" }, { "status": "completed" }],
        });
        let s = statuspage(p, Some(&payload), AT);
        assert_eq!((s.status.as_str(), s.indicator.as_str()), ("degraded", "minor"));
        assert_eq!(
            s.component_issues,
            vec![ComponentIssue { name: "API".into(), status: "degraded_performance".into() }]
        );
        assert_eq!((s.incident_count, s.maintenance_count), (1, 1));
        assert_eq!(s.incident_title, "Elevated errors on Claude Haiku");
        assert_eq!(s.updated_at, "2026-12-22T10:00:00Z");
        assert!(statuspage(p, None, AT).error.is_some());
    }

    #[::core::prelude::v1::test]
    fn github_is_scoped_to_copilot_components() {
        let p = provider("github").unwrap();
        let payload = json!({
            "status": { "indicator": "major", "description": "Partial System Outage" },
            "components": [
                { "id": "pjmpxvq2cmr2", "name": "Copilot", "status": "operational" },
                { "id": "cnnb39dkkk82", "name": "Copilot AI Model Providers", "status": "partial_outage" },
                { "id": "actions", "name": "Actions", "status": "major_outage" },
            ],
            "incidents": [
                { "name": "Actions down", "status": "investigating", "impact": "critical", "components": [{ "id": "actions" }] },
            ],
        });
        let s = statuspage(p, Some(&payload), AT);
        assert_eq!(s.indicator, "major");
        assert_eq!(s.description, "Partial Service Outage");
        assert_eq!(s.incident_count, 0, "an Actions incident is out of scope");
        let missing = json!({ "status": {}, "components": [{ "id": "pjmpxvq2cmr2", "status": "operational" }] });
        assert_eq!(statuspage(p, Some(&missing), AT).error.as_deref(), Some("Missing status components"));
    }

    #[::core::prelude::v1::test]
    fn atom_feed_reads_live_events() {
        let p = provider("deepseek").unwrap();
        let entry = |title: &str, updated: &str, status: &str, comps: &str| {
            format!(
                "<entry><title type=\"html\">{title}</title><updated>{updated}</updated><summary type=\"html\">&lt;p&gt;&lt;strong&gt;Status:&lt;/strong&gt; {status}&lt;/p&gt;&lt;p&gt;&lt;strong&gt;Affected components:&lt;/strong&gt;{comps}&lt;/p&gt;</summary></entry>"
            )
        };
        let feed = format!(
            "<?xml version=\"1.0\"?><feed xmlns=\"http://www.w3.org/2005/Atom\">{}{}{}</feed>\n",
            entry("API 部分不可用（API Partially Unavailable）", "2026-12-22T10:00:00Z", "investigating", " API, Web"),
            entry("Slow chat", "2026-12-22T11:00:00Z", "identified", " Web, App"),
            entry("Old", "2026-12-20T11:00:00Z", "resolved", " API"),
        );
        let s = atom_feed(p, &feed, AT);
        assert_eq!(s.indicator, "major");
        assert_eq!(s.incident_count, 2);
        assert_eq!(s.incident_title, "Slow chat", "newest first");
        assert_eq!(s.updated_at, "2026-12-22T11:00:00Z");
        let names: Vec<(&str, &str)> =
            s.component_issues.iter().map(|i| (i.name.as_str(), i.status.as_str())).collect();
        assert_eq!(names, [("API", "partial_outage"), ("Web", "partial_outage"), ("App", "degraded_performance")]);
        assert!(atom_feed(p, "<feed></feed>", AT).error.is_some(), "no entries is not healthy");
        assert!(atom_feed(p, "<feed><entry><title>x</title>", AT).error.is_some());
        assert_eq!(decode_xml_entities("&#x4E2D;&#25991;&amp;&lt;"), "中文&<");
    }

    #[::core::prelude::v1::test]
    fn instatus_and_opencode_map_onto_indicators() {
        let zed = provider("zed").unwrap();
        let s = instatus(zed, &json!({ "page": { "status": "HASISSUES" } }), AT);
        assert_eq!(s.indicator, "minor");
        let s = instatus(
            zed,
            &json!({ "page": { "status": "UP" }, "activeIncidents": [{ "name": "Outage", "impact": "MAJOROUTAGE", "updatedAt": "x" }], "activeMaintenances": [{}] }),
            AT,
        );
        assert_eq!((s.indicator.as_str(), s.incident_title.as_str(), s.maintenance_count), ("critical", "Outage", 1));
        assert!(instatus(zed, &json!({ "page": { "status": "WEIRD" } }), AT).error.is_some());

        let oc = provider("opencode").unwrap();
        let s = opencode(
            oc,
            &json!({ "status": "operational", "updatedAt": 1000, "components": [
                { "service": "Zen", "status": "degraded", "reason": "upstream" },
                { "service": "Console", "status": "operational" },
            ] }),
            AT,
        );
        assert_eq!((s.indicator.as_str(), s.description.as_str()), ("minor", "Upstream provider issues"));
        assert_eq!(s.updated_at, "1970-01-01T00:00:01.000Z");
        assert!(
            opencode(oc, &json!({ "status": "operational", "components": [{ "status": "x" }] }), AT).error.is_some()
        );
    }
}
