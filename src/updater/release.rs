//! Pure update-check logic (upstream `src/shared/appUpdater.js` +
//! `renderer/appUpdatePresentation.js`): tag parsing, semver precedence, the
//! latest-release payload, error classification, cooldowns and availability.
//! Release notes (`extractReleaseNotes`, `releaseNoteGroupsForLocale`,
//! `splitReleaseNoteLead`) feed the footer update card.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

/// `REQUEST_TIMEOUT_MS`
pub const REQUEST_TIMEOUT_MS: u64 = 10_000;
/// `APP_UPDATE_BACKGROUND_COOLDOWN_MS`
pub const BACKGROUND_COOLDOWN_MS: i64 = 2 * 60 * 60 * 1000;
/// `APP_UPDATE_POLL_INTERVAL_MS`
pub const POLL_INTERVAL_MS: u64 = 60 * 60 * 1000;
/// `APP_UPDATE_OUTDATED_COOLDOWN_MS`
pub const OUTDATED_COOLDOWN_MS: i64 = POLL_INTERVAL_MS as i64;
/// `APP_UPDATE_STARTUP_DELAY_MS`
pub const STARTUP_DELAY_MS: u64 = 15_000;
/// `APP_UPDATE_COOLDOWN_SLACK_MS`
const COOLDOWN_SLACK_MS: i64 = 60_000;

/// A parsed `MAJOR.MINOR.PATCH[-PRE][+BUILD]` (`semver.valid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    core: [u64; 3],
    pre: Vec<String>,
}

fn numeric(part: &str) -> Option<u64> {
    let ok = !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()) && (part == "0" || !part.starts_with('0'));
    if ok { part.parse().ok() } else { None }
}

impl Version {
    pub fn parse(value: &str) -> Option<Version> {
        let value = value.trim();
        let (rest, _build) = match value.split_once('+') {
            Some((r, b)) if !b.is_empty() && b.split('.').all(|s| !s.is_empty()) => (r, Some(b)),
            Some(_) => return None,
            None => (value, None),
        };
        let (core, pre) = match rest.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (rest, None),
        };
        let nums: Vec<u64> = core.split('.').map(numeric).collect::<Option<_>>()?;
        let [a, b, c] = nums[..] else { return None };
        let pre = match pre {
            Some(p) => {
                let ids: Vec<String> = p.split('.').map(str::to_string).collect();
                let valid = ids.iter().all(|id| {
                    !id.is_empty()
                        && id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
                        && (!id.chars().all(|ch| ch.is_ascii_digit()) || numeric(id).is_some())
                });
                if !valid {
                    return None;
                }
                ids
            }
            None => Vec::new(),
        };
        Some(Version { core: [a, b, c], pre })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        self.core.cmp(&other.core).then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Equal,
            (true, false) => Greater,
            (false, true) => Less,
            (false, false) => {
                for (a, b) in self.pre.iter().zip(&other.pre) {
                    let ord = match (numeric(a), numeric(b)) {
                        (Some(x), Some(y)) => x.cmp(&y),
                        (Some(_), None) => Less,
                        (None, Some(_)) => Greater,
                        (None, None) => a.cmp(b),
                    };
                    if ord != Equal {
                        return ord;
                    }
                }
                self.pre.len().cmp(&other.pre.len())
            }
        })
    }
}

/// `semver.gt(a, b)` on two strings (invalid → false).
pub fn gt(a: &str, b: &str) -> bool {
    matches!((Version::parse(a), Version::parse(b)), (Some(a), Some(b)) if a > b)
}

/// `parseTag(tag)`: strip a leading `v`, keep valid semver.
pub fn parse_tag(tag: &str) -> Option<String> {
    let trimmed = tag.trim();
    let stripped = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
    Version::parse(stripped).map(|_| stripped.to_string())
}

/// The remembered latest release (`settings.appUpdate.lastKnownLatest`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Latest {
    pub version: String,
    pub tag: String,
    pub name: String,
    pub html_url: String,
    pub published_at: String,
    /// `releaseNotes`: per locale (`en`, `zh`, `zh-TW`, `ko`, `ja`).
    pub release_notes: Vec<(String, Vec<NoteGroup>)>,
    /// `releaseNoteHistory`: every release newer than the version that ran
    /// the check, newest first (`None` = never read).
    pub release_note_history: Option<Vec<HistoryEntry>>,
    /// `releaseHistoryTruncated`
    pub release_history_truncated: bool,
}

/// One `releaseNoteHistory` entry.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HistoryEntry {
    pub version: String,
    pub html_url: String,
    pub release_notes: Vec<(String, Vec<NoteGroup>)>,
}

/// `MAX_RELEASE_NOTE_HISTORY`
pub const MAX_RELEASE_NOTE_HISTORY: usize = 6;
/// Releases read per history request (one page).
const HISTORY_PAGE_SIZE: usize = 30;

/// The rewrite's release list (GitHub REST, unauthenticated, read-only).
/// Upstream reads the same releases through electron-updater's
/// `fullChangelog` feed, which this build does not have.
pub fn releases_api_url(repo: &str) -> String {
    format!("https://api.github.com/repos/{repo}/releases?per_page={HISTORY_PAGE_SIZE}")
}

/// `extractUpdaterReleaseHistory(value, latestVersion)` over the release
/// list: releases newer than `current` up to `latest`, newest first, at most
/// [`MAX_RELEASE_NOTE_HISTORY`], plus the truncation flag. Drafts and
/// pre-releases are not offered (electron-updater's default channel).
pub fn history_from_payload(
    payload: &Value,
    repo: &str,
    current: &str,
    latest: &str,
) -> Option<(Vec<HistoryEntry>, bool)> {
    let list = payload.as_array()?;
    let mut entries: Vec<(Version, HistoryEntry)> = Vec::new();
    for item in list {
        let flag = |k: &str| item.get(k).and_then(Value::as_bool).unwrap_or(false);
        if flag("draft") || flag("prerelease") {
            continue;
        }
        let Some(version) = item.get("tag_name").and_then(Value::as_str).and_then(parse_tag) else { continue };
        if gt(&version, latest) || !gt(&version, current) || entries.iter().any(|(_, e)| e.version == version) {
            continue;
        }
        let Some(parsed) = Version::parse(&version) else { continue };
        entries.push((
            parsed,
            HistoryEntry {
                html_url: format!("{}/tag/{}", releases_url(repo), encode_component(&format!("v{version}"))),
                release_notes: item.get("body").and_then(Value::as_str).map(extract_release_notes).unwrap_or_default(),
                version,
            },
        ));
    }
    if entries.is_empty() {
        return None;
    }
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    let truncated = entries.len() > MAX_RELEASE_NOTE_HISTORY;
    Some((entries.into_iter().take(MAX_RELEASE_NOTE_HISTORY).map(|(_, e)| e).collect(), truncated))
}

/// `latestForCurrentVersion(latest, currentVersion)`: a remembered history
/// keeps only the releases newer than the running version.
pub fn latest_for_current_version(latest: &Latest, current: &str) -> Latest {
    let mut out = latest.clone();
    if Version::parse(current).is_some()
        && let Some(history) = out.release_note_history.as_mut()
    {
        history.retain(|e| gt(&e.version, current));
    }
    out
}

/// `mergeLatestReleaseMetadata(existing, incoming)`: the same version keeps
/// the notes and history the incoming read lacks; the history and its
/// truncation flag travel together.
pub fn merge_latest(existing: Option<&Latest>, incoming: Latest) -> Latest {
    let Some(existing) = existing.filter(|e| e.version == incoming.version) else { return incoming };
    let mut out = incoming;
    if out.release_notes.is_empty() {
        out.release_notes = existing.release_notes.clone();
    }
    if out.release_note_history.is_none() {
        out.release_note_history = existing.release_note_history.clone();
        out.release_history_truncated = existing.release_history_truncated;
    }
    out
}

fn notes_to_json(notes: &[(String, Vec<NoteGroup>)]) -> Value {
    Value::Object(
        notes
            .iter()
            .map(|(locale, groups)| {
                (
                    locale.clone(),
                    json!(groups.iter().map(|g| json!({ "title": g.title, "items": g.items })).collect::<Vec<_>>()),
                )
            })
            .collect(),
    )
}

fn notes_from_json(value: Option<&Value>) -> Vec<(String, Vec<NoteGroup>)> {
    value
        .and_then(Value::as_object)
        .map(|notes| {
            notes
                .iter()
                .map(|(locale, groups)| {
                    let groups = groups
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|g| NoteGroup {
                            title: g["title"].as_str().unwrap_or("").to_string(),
                            items: g["items"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|i| i.as_str().map(str::to_string))
                                .collect(),
                        })
                        .collect();
                    (locale.clone(), groups)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// One `### Title` section of release notes.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteGroup {
    pub title: String,
    pub items: Vec<String>,
}

/// `MAX_RELEASE_BODY_CHARS` / `MAX_RELEASE_NOTE_GROUPS` / `_ITEMS` / `_ITEM_CHARS`.
const MAX_RELEASE_BODY_CHARS: usize = 1024 * 1024;
const MAX_RELEASE_NOTE_GROUPS: usize = 4;
const MAX_RELEASE_NOTE_ITEMS: usize = 40;
const MAX_RELEASE_NOTE_ITEM_CHARS: usize = 600;
const NOTE_LOCALES: [&str; 5] = ["en", "zh", "zh-TW", "ko", "ja"];

/// `truncateReleaseNoteText`
fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

/// `plainReleaseNoteText`: markdown links / images / code / bold reduced to
/// text, HTML tags dropped, whitespace collapsed, trailing `(#123)` removed.
pub fn plain_release_note_text(value: &str, max: usize) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let find = |from: usize, c: char| chars[from..].iter().position(|x| *x == c).map(|p| p + from);
    while i < chars.len() {
        let c = chars[i];
        // HTML markup (`textOutsideHtmlMarkup`): `<tag …>` dropped.
        if c == '<'
            && chars.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic() || *n == '/' || *n == '!')
            && let Some(end) = find(i, '>').filter(|e| e - i <= 1024)
        {
            i = end + 1;
            continue;
        }
        // `![alt](url)` / `[text](url)` → the text.
        let link_start = if c == '!' && chars.get(i + 1) == Some(&'[') { Some(i + 1) } else { (c == '[').then_some(i) };
        if let Some(open) = link_start
            && let Some(close) = find(open, ']')
            && chars.get(close + 1) == Some(&'(')
            && let Some(paren) = find(close + 1, ')')
        {
            out.extend(&chars[open + 1..close]);
            i = paren + 1;
            continue;
        }
        // `code`, **bold**, __bold__ → the inner text.
        if c == '`'
            && let Some(end) = find(i + 1, '`').filter(|e| *e > i + 1)
        {
            out.extend(&chars[i + 1..end]);
            i = end + 1;
            continue;
        }
        if (c == '*' || c == '_') && chars.get(i + 1) == Some(&c) {
            let pair = [c, c];
            if let Some(end) = (i + 2..chars.len().saturating_sub(1)).find(|k| chars[*k..*k + 2] == pair)
                && end > i + 2
            {
                out.extend(&chars[i + 2..end]);
                i = end + 2;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    // Collapse whitespace; none after full-width punctuation.
    let mut text = String::new();
    for word in out.split_whitespace() {
        if !text.is_empty() && !text.ends_with(['：', '。', '！', '？']) {
            text.push(' ');
        }
        text.push_str(word);
    }
    truncate_chars(strip_trailing_pr_refs(&text), max)
}

/// `TRAILING_PULL_REQUEST_REFERENCES_RE`: a trailing `(#12, #34)` / `（#12、#34）`.
fn strip_trailing_pr_refs(text: &str) -> &str {
    let trimmed = text.trim_end();
    let (open, close) = if trimmed.ends_with(')') {
        ('(', ')')
    } else if trimmed.ends_with('）') {
        ('（', '）')
    } else {
        return trimmed;
    };
    let Some(start) = trimmed.rfind(open) else { return trimmed };
    let inner = &trimmed[start + open.len_utf8()..trimmed.len() - close.len_utf8()];
    let refs_ok = !inner.trim().is_empty()
        && inner.split([',', '、', '，']).all(|part| {
            let part = part.trim();
            part.strip_prefix('#').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        });
    if refs_ok { trimmed[..start].trim_end() } else { trimmed }
}

/// `parseReleaseNoteGroups(section)`
fn parse_release_note_groups(section: &str) -> Vec<NoteGroup> {
    let mut groups: Vec<NoteGroup> = Vec::new();
    let mut current: Option<NoteGroup> = None;
    let mut count = 0;
    let finish = |current: Option<NoteGroup>, groups: &mut Vec<NoteGroup>| {
        if let Some(g) = current
            && !g.title.is_empty()
            && !g.items.is_empty()
            && groups.len() < MAX_RELEASE_NOTE_GROUPS
        {
            groups.push(g);
        }
    };
    for line in section.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix("### ") {
            finish(current.take(), &mut groups);
            let heading = heading.trim().trim_end_matches('#').trim();
            current = (groups.len() < MAX_RELEASE_NOTE_GROUPS)
                .then(|| NoteGroup { title: plain_release_note_text(heading, 80), items: Vec::new() });
            continue;
        }
        let bullet = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* "));
        let (Some(bullet), Some(group)) = (bullet, current.as_mut()) else { continue };
        if count >= MAX_RELEASE_NOTE_ITEMS {
            continue;
        }
        let text = plain_release_note_text(bullet.trim(), MAX_RELEASE_NOTE_ITEM_CHARS);
        if !text.is_empty() {
            group.items.push(text);
            count += 1;
        }
    }
    finish(current, &mut groups);
    groups
}

/// `extractReleaseNotes(body)`: the `<!-- app-update-notes:<locale>:start -->`
/// … `:end -->` sections of a release body.
pub fn extract_release_notes(body: &str) -> Vec<(String, Vec<NoteGroup>)> {
    let body: String = body.chars().take(MAX_RELEASE_BODY_CHARS).collect();
    let mut notes = Vec::new();
    for locale in NOTE_LOCALES {
        let start_marker = format!("<!-- app-update-notes:{locale}:start -->");
        let end_marker = format!("<!-- app-update-notes:{locale}:end -->");
        let Some(start) = body.find(&start_marker) else { continue };
        let content = &body[start + start_marker.len()..];
        let Some(end) = content.find(&end_marker) else { continue };
        let groups = parse_release_note_groups(&content[..end]);
        if !groups.is_empty() {
            notes.push((locale.to_string(), groups));
        }
    }
    notes
}

/// `releaseNoteGroupsForLocale(notes, locale)` with its fallbacks.
pub fn release_note_groups_for_locale<'a>(notes: &'a [(String, Vec<NoteGroup>)], locale: &str) -> &'a [NoteGroup] {
    let order: &[&str] = match locale {
        "zh-TW" => &["zh-TW", "zh", "en"],
        "zh-CN" => &["zh", "en"],
        "ko" => &["ko", "en", "zh"],
        "ja" => &["ja", "en", "zh"],
        _ => &["en", "zh"],
    };
    order
        .iter()
        .find_map(|key| notes.iter().find(|(l, g)| l == key && !g.is_empty()).map(|(_, g)| g.as_slice()))
        .unwrap_or(&[])
}

/// `splitReleaseNoteLead(item)`: `RELEASE_NOTE_LEAD_RE`
/// (`^([^。．.!?！？:：]{1,40}?[:：])\s*(\S[\s\S]*)$`).
pub fn split_release_note_lead(item: &str) -> (Option<&str>, &str) {
    for (count, (i, c)) in item.char_indices().enumerate() {
        if count > 40 {
            break;
        }
        if c == ':' || c == '：' {
            let end = i + c.len_utf8();
            let body = item[end..].trim_start();
            if count >= 1 && !body.is_empty() {
                return (Some(&item[..end]), body);
            }
            break;
        }
        if "。．.!?！？".contains(c) {
            break;
        }
    }
    (None, item)
}

impl Latest {
    pub fn to_json(&self) -> Value {
        let mut out = json!({
            "version": self.version,
            "tag": self.tag,
            "name": self.name,
            "htmlUrl": self.html_url,
            "publishedAt": self.published_at,
            "releaseNotes": notes_to_json(&self.release_notes),
        });
        if let Some(history) = &self.release_note_history {
            out["releaseNoteHistory"] = Value::Array(
                history
                    .iter()
                    .map(|e| {
                        let mut entry = json!({ "version": e.version, "htmlUrl": e.html_url });
                        if !e.release_notes.is_empty() {
                            entry["releaseNotes"] = notes_to_json(&e.release_notes);
                        }
                        entry
                    })
                    .collect(),
            );
            out["releaseHistoryTruncated"] = json!(self.release_history_truncated);
        }
        out
    }

    pub fn from_json(value: &Value) -> Option<Latest> {
        let s = |k: &str| value.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let version = parse_tag(&s("version"))?;
        let release_note_history = value.get("releaseNoteHistory").and_then(Value::as_array).map(|list| {
            list.iter()
                .filter_map(|e| {
                    Some(HistoryEntry {
                        version: e.get("version").and_then(Value::as_str).and_then(parse_tag)?,
                        html_url: e.get("htmlUrl").and_then(Value::as_str).unwrap_or("").to_string(),
                        release_notes: notes_from_json(e.get("releaseNotes")),
                    })
                })
                .collect()
        });
        Some(Latest {
            version,
            tag: s("tag"),
            name: s("name"),
            html_url: s("htmlUrl"),
            published_at: s("publishedAt"),
            release_notes: notes_from_json(value.get("releaseNotes")),
            release_history_truncated: release_note_history.is_some()
                && value.get("releaseHistoryTruncated").and_then(Value::as_bool).unwrap_or(false),
            release_note_history,
        })
    }
}

/// `RELEASES_URL` for `owner/name`.
pub fn releases_url(repo: &str) -> String {
    format!("https://github.com/{repo}/releases")
}

/// `RELEASES_LATEST_URL`
pub fn latest_url(repo: &str) -> String {
    format!("{}/latest", releases_url(repo))
}

/// `encodeURIComponent` for a tag.
fn encode_component(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `parseLatestReleasePayload(payload)` (GitHub's release JSON).
pub fn parse_latest_payload(payload: &Value, repo: &str) -> Option<Latest> {
    let tag = payload.get("tag_name").and_then(Value::as_str).unwrap_or("");
    let version = parse_tag(tag)?;
    let name = payload.get("name").and_then(Value::as_str).filter(|n| !n.trim().is_empty()).unwrap_or(tag);
    Some(Latest {
        version,
        tag: tag.to_string(),
        name: name.to_string(),
        html_url: format!("{}/tag/{}", releases_url(repo), encode_component(tag)),
        published_at: payload.get("published_at").and_then(Value::as_str).unwrap_or("").to_string(),
        release_notes: payload.get("body").and_then(Value::as_str).map(extract_release_notes).unwrap_or_default(),
        ..Default::default()
    })
}

/// `classifyAppUpdateError(error)` kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    RateLimited,
    Timeout,
    Network,
    GithubUnavailable,
    Metadata,
    Unknown,
}

/// `classifyAppUpdateError` over what a failed request tells us.
pub fn classify_error(status: Option<u16>, text: &str) -> ErrorKind {
    let hay = text.to_lowercase();
    let rate = hay.contains("rate limit") || hay.contains("ratelimit") || hay.contains("rate-limit");
    if status == Some(429) || rate {
        return ErrorKind::RateLimited;
    }
    if ["abort", "timeout", "timed out", "timedout", "etimedout", "timed_out"].iter().any(|k| hay.contains(k)) {
        return ErrorKind::Timeout;
    }
    let network = [
        "enotfound",
        "eai_again",
        "econnrefused",
        "econnreset",
        "fetch failed",
        "network",
        "socket hang up",
        "dns",
        "connect",
        "connection",
    ];
    if network.iter().any(|k| hay.contains(k)) {
        return ErrorKind::Network;
    }
    if status.is_some_and(|s| s >= 500) {
        return ErrorKind::GithubUnavailable;
    }
    if hay.contains("payload missing") || hay.contains("metadata missing") || hay.contains("invalid payload") {
        return ErrorKind::Metadata;
    }
    ErrorKind::Unknown
}

/// `appUpdateErrorMessageKey(kind)`
pub fn error_message_key(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::GithubUnavailable => "settings.appUpdate.githubUnavailable",
        ErrorKind::Metadata => "settings.appUpdate.metadataError",
        ErrorKind::RateLimited => "settings.appUpdate.rateLimited",
        ErrorKind::Timeout => "settings.appUpdate.timeout",
        ErrorKind::Network | ErrorKind::Unknown => "settings.appUpdate.githubError",
    }
}

/// `deriveAppUpdateAvailability` (no download phase: nothing installs here).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Availability {
    pub has_update: bool,
    pub dismissed: bool,
    pub show_update_notice: bool,
}

pub fn availability(current: &str, latest: Option<&Latest>, dismissed: Option<&str>) -> Availability {
    let has_update = latest.is_some_and(|l| gt(&l.version, current));
    let dismissed = has_update && latest.map(|l| l.version.as_str()) == dismissed;
    Availability { has_update, dismissed, show_update_notice: has_update && !dismissed }
}

/// `shouldSkipAppUpdateCheck`
pub fn should_skip(
    force: bool,
    last_checked_at: Option<&str>,
    latest: Option<&Latest>,
    dismissed: Option<&str>,
    current: &str,
    now: DateTime<Utc>,
) -> bool {
    if force {
        return false;
    }
    let Some(last) = last_checked_at.and_then(|s| DateTime::parse_from_rfc3339(s).ok()) else { return false };
    let a = availability(current, latest, dismissed);
    let cooldown = if a.has_update && !a.dismissed { OUTDATED_COOLDOWN_MS } else { BACKGROUND_COOLDOWN_MS };
    (now - last.with_timezone(&Utc)).num_milliseconds() < cooldown - COOLDOWN_SLACK_MS
}

/// The outcome of one check (`checkLatestRelease`'s result).
#[derive(Debug, Clone, PartialEq)]
pub enum CheckResult {
    Ok { newer: bool, latest: Latest },
    Failed { kind: ErrorKind, message: String },
}

/// `checkLatestRelease` after the request: status + body to a result.
pub fn check_from_response(status: u16, body: &[u8], current: &str, repo: &str) -> CheckResult {
    if !(200..300).contains(&status) {
        let message = format!("GitHub responded {status}");
        return CheckResult::Failed { kind: classify_error(Some(status), &message), message };
    }
    let Some(latest) = serde_json::from_slice::<Value>(body).ok().and_then(|p| parse_latest_payload(&p, repo)) else {
        return CheckResult::Failed { kind: ErrorKind::Metadata, message: "Release payload missing or invalid".into() };
    };
    let current = if Version::parse(current).is_some() { current } else { "0.0.0" };
    CheckResult::Ok { newer: gt(&latest.version, current), latest }
}

/// A configured release source: `owner/name` (GitHub's rules, loosely).
pub fn valid_repo(value: &str) -> bool {
    let mut parts = value.trim().split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else { return false };
    let ok = |s: &str| {
        !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    ok(owner) && ok(name) && name != "." && name != ".."
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn semver_precedence() {
        assert!(gt("1.0.0", "1.0.0-rc.1"));
        assert!(gt("1.0.0-rc.10", "1.0.0-rc.2"));
        assert!(gt("1.0.0-beta", "1.0.0-alpha.1"));
        assert!(gt("0.10.0", "0.9.9"));
        assert!(!gt("1.0.0", "1.0.0+build.5"));
        assert!(!gt("01.0.0", "0.0.1"), "leading zeros are invalid");
        assert_eq!(parse_tag("v1.2.3"), Some("1.2.3".into()));
        assert_eq!(parse_tag("release-1"), None);
    }

    #[::core::prelude::v1::test]
    fn parses_github_release_fixture() {
        let body = json!({
            "tag_name": "v0.2.0", "name": " ", "published_at": "2026-12-01T00:00:00Z", "body": "notes"
        });
        let r = check_from_response(200, body.to_string().as_bytes(), "0.1.0", "me/token-monitor-rs");
        let CheckResult::Ok { newer, latest } = r else { panic!("{r:?}") };
        assert!(newer);
        assert_eq!(latest.name, "v0.2.0");
        assert_eq!(latest.html_url, "https://github.com/me/token-monitor-rs/releases/tag/v0.2.0");
        assert_eq!(Latest::from_json(&latest.to_json()), Some(latest));
        let r = check_from_response(200, br#"{"tag_name":"nightly"}"#, "0.1.0", "me/x");
        assert!(matches!(r, CheckResult::Failed { kind: ErrorKind::Metadata, .. }));
        let r = check_from_response(503, b"", "0.1.0", "me/x");
        assert!(matches!(r, CheckResult::Failed { kind: ErrorKind::GithubUnavailable, .. }));
        let r = check_from_response(429, b"", "0.1.0", "me/x");
        assert!(matches!(r, CheckResult::Failed { kind: ErrorKind::RateLimited, .. }));
        assert_eq!(classify_error(None, "operation timed out"), ErrorKind::Timeout);
        assert_eq!(classify_error(None, "error trying to connect: dns error"), ErrorKind::Network);
    }

    #[::core::prelude::v1::test]
    fn release_notes_extract_per_locale() {
        let body = "intro\n<!-- app-update-notes:en:start -->\n### New\n- **Pill**: shows [notes](http://x) (#12)\n- `code` item\n### Empty\n<!-- app-update-notes:en:end -->\n<!-- app-update-notes:zh:start -->\n### 新\n- 项目\n<!-- app-update-notes:zh:end -->";
        let notes = extract_release_notes(body);
        assert_eq!(notes.len(), 2);
        let en = release_note_groups_for_locale(&notes, "en");
        assert_eq!(en.len(), 1, "a heading without items is dropped");
        assert_eq!(en[0].items, vec!["Pill: shows notes", "code item"]);
        assert_eq!(release_note_groups_for_locale(&notes, "zh-CN")[0].title, "新");
        assert_eq!(split_release_note_lead("Pill: shows notes"), (Some("Pill:"), "shows notes"));
        let latest = Latest {
            version: "1.0.0".into(),
            tag: "v1.0.0".into(),
            name: String::new(),
            html_url: String::new(),
            published_at: String::new(),
            release_notes: notes.clone(),
            ..Default::default()
        };
        assert_eq!(Latest::from_json(&latest.to_json()).unwrap().release_notes, notes);
    }

    #[::core::prelude::v1::test]
    fn cooldowns_and_availability() {
        let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z").unwrap().with_timezone(&Utc);
        let newer = Latest {
            version: "0.2.0".into(),
            tag: "v0.2.0".into(),
            name: "v0.2.0".into(),
            html_url: String::new(),
            published_at: String::new(),
            release_notes: Vec::new(),
            ..Default::default()
        };
        let a = availability("0.1.0", Some(&newer), None);
        assert!(a.has_update && a.show_update_notice);
        assert!(!availability("0.1.0", Some(&newer), Some("0.2.0")).show_update_notice);
        let ninety = "2026-12-22T10:30:00Z";
        // Up to date: a 2 h cooldown; an available update: 1 h.
        assert!(should_skip(false, Some(ninety), None, None, "0.1.0", now));
        assert!(!should_skip(false, Some(ninety), Some(&newer), None, "0.1.0", now));
        assert!(!should_skip(true, Some(ninety), None, None, "0.1.0", now));
        assert!(!should_skip(false, None, None, None, "0.1.0", now));
    }

    fn listed(tag: &str, body: &str) -> Value {
        json!({ "tag_name": tag, "body": body, "draft": false, "prerelease": false })
    }

    #[::core::prelude::v1::test]
    fn history_keeps_releases_between_current_and_latest() {
        let notes =
            "<!-- app-update-notes:en:start -->\n### Fixes\n- **Goose:** fixed\n<!-- app-update-notes:en:end -->";
        let mut list = vec![
            listed("v0.9.0", notes),
            listed("v0.1.0", notes),
            listed("v1.2.0", notes),
            listed("v0.8.1", ""),
            json!({ "tag_name": "v0.8.0", "draft": true }),
            json!({ "tag_name": "v0.7.0", "prerelease": true }),
            listed("v0.9.0", ""),
            listed("not-a-version", ""),
        ];
        for minor in 2..=6 {
            list.push(listed(&format!("v0.{minor}.0"), ""));
        }
        let (h, truncated) = history_from_payload(&Value::Array(list), "me/rs", "0.1.0", "0.9.0").unwrap();
        let versions: Vec<_> = h.iter().map(|e| e.version.as_str()).collect();
        assert_eq!(versions, ["0.9.0", "0.8.1", "0.6.0", "0.5.0", "0.4.0", "0.3.0"]);
        assert!(truncated);
        assert_eq!(h[0].html_url, "https://github.com/me/rs/releases/tag/v0.9.0");
        assert_eq!(h[0].release_notes[0].1[0].title, "Fixes");
        assert_eq!(history_from_payload(&json!([listed("v0.1.0", "")]), "me/rs", "0.1.0", "0.9.0"), None);
        assert_eq!(history_from_payload(&json!({}), "me/rs", "0.1.0", "0.9.0"), None);

        // Persisted with `lastKnownLatest`, filtered for the running version, merged by version.
        let latest = Latest {
            version: "0.9.0".into(),
            release_note_history: Some(h.clone()),
            release_history_truncated: true,
            ..Default::default()
        };
        let back = Latest::from_json(&latest.to_json()).unwrap();
        assert_eq!(back, latest);
        let current = latest_for_current_version(&back, "0.5.0");
        assert_eq!(current.release_note_history.unwrap().len(), 3);
        let fresh = Latest { version: "0.9.0".into(), ..Default::default() };
        let merged = merge_latest(Some(&latest), fresh.clone());
        assert_eq!(merged.release_note_history.as_ref().map(Vec::len), Some(6));
        assert!(merged.release_history_truncated);
        let other = merge_latest(Some(&latest), Latest { version: "1.0.0".into(), ..Default::default() });
        assert_eq!(other.release_note_history, None);
        assert_eq!(Latest::from_json(&fresh.to_json()).unwrap().release_note_history, None);
    }

    #[::core::prelude::v1::test]
    fn repo_validation() {
        assert!(valid_repo("someone/token-monitor-rs"));
        assert!(!valid_repo("someone"));
        assert!(!valid_repo("a/b/c"));
        assert!(!valid_repo("a/.."));
        assert!(!valid_repo("https://github.com/a/b"));
    }
}
