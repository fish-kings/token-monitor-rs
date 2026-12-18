//! Why a limits attempt failed, for the diagnostic report only
//! (`limits/failureDetail.js`). Every field is an enum, an HTTP status or a
//! platform error code — never a URL, message or account value — so the
//! result can go into a redacted report as is.

use serde::{Deserialize, Serialize};

/// `FAILURE_KINDS`.
pub const FAILURE_KINDS: [&str; 8] =
    ["http", "challenge", "timeout", "network", "response", "error", "not-returned", "stale-windows"];

/// The facts a transport/provider error exposes (the Rust side of a JS
/// error's `code`, `httpStatus`, `limitStage`, `status`, `name`, `message`
/// and `cause`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FailureFacts {
    pub code: String,
    pub http_status: Option<u16>,
    /// `limitStage`: the step the error belongs to (`oauth-usage`, …).
    pub stage: String,
    /// The provider status the error carries (`timeout` is special).
    pub status: String,
    /// Response body could not be parsed (`SyntaxError`).
    pub parse_error: bool,
    /// Free text; only `net::ERR_*` codes are lifted out of it.
    pub message: String,
    pub cause: Option<Box<FailureFacts>>,
}

/// A redacted failure detail.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureDetail {
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
}

impl FailureDetail {
    pub fn kind(kind: &str) -> Self {
        FailureDetail { kind: kind.into(), ..Default::default() }
    }
}

const MAX_CAUSE_DEPTH: usize = 3;
const TIMEOUT_CODES: [&str; 2] = ["PROBE_TIMEOUT", "REQUEST_TIMEOUT"];
const CHALLENGE_CODES: [&str; 1] = ["CLAUDE_WEB_SOURCE_CHALLENGE"];
const NETWORK_TIMEOUT_CODES: [&str; 8] = [
    "ETIMEDOUT",
    "ESOCKETTIMEDOUT",
    "ERR_TIMED_OUT",
    "ERR_CONNECTION_TIMED_OUT",
    "ERR_NETWORK_TIMEOUT",
    "UND_ERR_CONNECT_TIMEOUT",
    "UND_ERR_HEADERS_TIMEOUT",
    "UND_ERR_BODY_TIMEOUT",
];

fn pattern_ok(value: &str, max_rest: usize, first: impl Fn(char) -> bool, rest: impl Fn(char) -> bool) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(first) && value.len() <= max_rest + 1 && chars.all(rest)
}

/// `^[a-z][a-z0-9-]{0,31}$`
pub fn valid_stage(value: &str) -> bool {
    pattern_ok(value, 31, |c| c.is_ascii_lowercase(), |c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn valid_source(value: &str) -> bool {
    pattern_ok(value, 15, |c| c.is_ascii_lowercase(), |c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// `^[A-Z][A-Z0-9_]{1,47}$`
pub fn valid_code(value: &str) -> bool {
    value.len() >= 2
        && pattern_ok(
            value,
            47,
            |c| c.is_ascii_uppercase(),
            |c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_',
        )
}

fn is_network_code(code: &str) -> bool {
    const PREFIXES: [&str; 6] = ["ECONN", "EAI_", "UND_ERR_", "ERR_TLS_", "CERT_", "UNABLE_TO_"];
    const EXACT: [&str; 9] = [
        "ENOTFOUND",
        "ETIMEDOUT",
        "EHOSTUNREACH",
        "ENETUNREACH",
        "ENETDOWN",
        "EPIPE",
        "EPROTO",
        "DEPTH_ZERO_SELF_SIGNED_CERT",
        "SELF_SIGNED_CERT_IN_CHAIN",
    ];
    let upper_tail = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_uppercase() || c == '_');
    EXACT.contains(&code) || PREFIXES.iter().any(|p| code.strip_prefix(p).is_some_and(upper_tail))
}

fn network_code(facts: &FailureFacts) -> String {
    if let Some(pos) = facts.message.find("net::ERR_") {
        let lifted: String = facts.message[pos + 5..]
            .chars()
            .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
            .collect();
        return if valid_code(&lifted) { lifted } else { String::new() };
    }
    if is_network_code(&facts.code) { facts.code.clone() } else { String::new() }
}

fn with_stage(mut d: FailureDetail, stage: &str) -> FailureDetail {
    if !stage.is_empty() {
        d.stage = stage.into();
    }
    d
}

fn classify(facts: &FailureFacts, depth: usize) -> FailureDetail {
    let stage = if valid_stage(&facts.stage) { facts.stage.as_str() } else { "" };
    let code = if valid_code(&facts.code) { facts.code.as_str() } else { "" };
    if TIMEOUT_CODES.contains(&code) || NETWORK_TIMEOUT_CODES.contains(&code) || facts.status == "timeout" {
        let mut d = FailureDetail::kind("timeout");
        if NETWORK_TIMEOUT_CODES.contains(&code) {
            d.code = code.into();
        }
        return with_stage(d, stage);
    }
    let http = facts.http_status.filter(|s| (100..=599).contains(s));
    if CHALLENGE_CODES.contains(&code) {
        return with_stage(FailureDetail { http_status: http, ..FailureDetail::kind("challenge") }, stage);
    }
    if http.is_some() {
        return with_stage(FailureDetail { http_status: http, ..FailureDetail::kind("http") }, stage);
    }
    let network = network_code(facts);
    if NETWORK_TIMEOUT_CODES.contains(&network.as_str()) {
        return with_stage(FailureDetail { code: network, ..FailureDetail::kind("timeout") }, stage);
    }
    if !network.is_empty() {
        return with_stage(FailureDetail { code: network, ..FailureDetail::kind("network") }, stage);
    }
    if facts.parse_error {
        return with_stage(FailureDetail::kind("response"), stage);
    }
    if let Some(cause) = facts.cause.as_deref()
        && depth < MAX_CAUSE_DEPTH
    {
        let inner = classify(cause, depth + 1);
        if inner.kind != "error" || !inner.code.is_empty() {
            let s = if stage.is_empty() { inner.stage.clone() } else { stage.to_string() };
            return FailureDetail { stage: s, ..inner };
        }
        if !inner.stage.is_empty() {
            let s = if stage.is_empty() { inner.stage } else { stage.to_string() };
            return FailureDetail { code: code.into(), stage: s, ..FailureDetail::kind("error") };
        }
    }
    with_stage(FailureDetail { code: code.into(), ..FailureDetail::kind("error") }, stage)
}

/// `limitFailureDetail(error, { source, stage })`.
pub fn failure_detail(facts: &FailureFacts, source: &str, stage: &str) -> FailureDetail {
    let mut d = classify(facts, 0);
    if d.stage.is_empty() && valid_stage(stage) {
        d.stage = stage.into();
    }
    if valid_source(source) {
        d.source = source.into();
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_without_leaking_text() {
        let http = FailureFacts { http_status: Some(503), stage: "oauth-usage".into(), ..Default::default() };
        assert_eq!(
            failure_detail(&http, "oauth", ""),
            FailureDetail {
                kind: "http".into(),
                source: "oauth".into(),
                stage: "oauth-usage".into(),
                http_status: Some(503),
                code: "".into()
            }
        );
        let timeout = FailureFacts { code: "REQUEST_TIMEOUT".into(), ..Default::default() };
        assert_eq!(failure_detail(&timeout, "", "").kind, "timeout");
        let net = FailureFacts { code: "ECONNRESET".into(), ..Default::default() };
        assert_eq!(failure_detail(&net, "", "").code, "ECONNRESET");
        let chromium =
            FailureFacts { message: "failed: net::ERR_CONNECTION_TIMED_OUT at https://x".into(), ..Default::default() };
        let d = failure_detail(&chromium, "", "");
        assert_eq!((d.kind.as_str(), d.code.as_str()), ("timeout", "ERR_CONNECTION_TIMED_OUT"));
        let wrapped = FailureFacts {
            stage: "web-usage".into(),
            cause: Some(Box::new(FailureFacts { code: "ENOTFOUND".into(), ..Default::default() })),
            ..Default::default()
        };
        let d = failure_detail(&wrapped, "BAD SOURCE", "");
        assert_eq!((d.kind.as_str(), d.stage.as_str(), d.source.as_str()), ("network", "web-usage", ""));
        let fs = FailureFacts { code: "ENOENT".into(), ..Default::default() };
        assert_eq!(
            failure_detail(&fs, "", "credentials"),
            FailureDetail {
                kind: "error".into(),
                stage: "credentials".into(),
                code: "ENOENT".into(),
                ..Default::default()
            }
        );
        assert!(valid_stage("cli-usage") && !valid_stage("Cli"));
    }
}
