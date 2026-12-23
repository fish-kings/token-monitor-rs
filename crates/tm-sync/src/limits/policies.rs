//! Cross-device aggregation hooks of upstream `limits/providerPolicies.js`
//! (each provider's `corePolicy.js`): `aggregateKey`, `collapseKey`,
//! `freshnessKey`, `snapshotRank`, `preserveAccount`, `preserveStaleAccount`,
//! `isPlaceholder`, `carryObservation`, `suppressCandidates`, plus OpenCode's
//! Go/Zen component merge (`opencode/corePolicy.js` `createComponentPolicy`).
//!
//! Pure observation rules shared by the Hub and every client aggregation;
//! no collector or credential code. Window ordering stays in
//! `tm_core::limits::policy`.

use std::collections::HashSet;

use serde_json::{Value, json};
use tm_core::limits::catalog;
use tm_core::limits::model::{LimitProvider, LimitStatus, LimitWindow, WindowKind};

const QODER_DEFAULT_SLOT_KEY: &str = "sha256:c325fbf2f2b9a182e7edbdf6f2163efde2b6b8c460a7c93bcc607c8cf31a5b52";
const WORKBUDDY_PLACEHOLDER_KEYS: [&str; 2] = [
    "sha256:6ff2121c4f5c0196427ef836a66871994d1208557ff71d282c5ada1964378185",
    "sha256:89611f6e433217c45827d1bc99bcabe93a3dc58ff826efd996601ca74349348b",
];
const MAX_ACCOUNT_KEY_ALIASES: usize = 8;

fn locale_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    tm_core::projects::locale_cmp(a, b)
}

fn updated_ms(p: &LimitProvider) -> i64 {
    p.updated_at_ms().unwrap_or(0)
}

/// `isWorkbuddyPlaceholder` (`workbuddy/identity.js`).
pub fn is_placeholder(p: &LimitProvider) -> bool {
    p.provider == "workbuddy"
        && p.status != LimitStatus::Ok
        && p.account_name.is_empty()
        && p.account_email.is_empty()
        && WORKBUDDY_PLACEHOLDER_KEYS.contains(&p.account_key.as_str())
}

/// `isConfiguredProvider`.
pub fn configured(p: &LimitProvider) -> bool {
    !p.account_key.is_empty()
        && !matches!(p.status, LimitStatus::NotConfigured | LimitStatus::Disabled)
        && !is_placeholder(p)
}

/// `providerAggregateKey`.
pub fn aggregate_key(p: &LimitProvider) -> String {
    let id = if p.account_key.is_empty() { p.status.as_str() } else { p.account_key.as_str() };
    let key = format!("{}:{}", p.provider, id);
    match p.provider.as_str() {
        "alibaba" => format!("{key}:{}", p.region),
        "antigravity" => {
            let empty_sign_in =
                p.status == LimitStatus::NotConfigured && p.account_key.is_empty() && p.windows.is_empty();
            if empty_sign_in || (!p.account_email.is_empty() && configured(p)) {
                key
            } else {
                format!("{key}:device:{}", p.source_device_id)
            }
        }
        "muse" => {
            let source_key = format!("{key}:source:{}", p.source);
            if p.source == "web" { source_key } else { format!("{source_key}:device:{}", p.source_device_id) }
        }
        "qoder" => {
            let site_key = format!("{key}:site:{}", p.region);
            if p.account_key == QODER_DEFAULT_SLOT_KEY {
                format!("{site_key}:device:{}", p.source_device_id)
            } else {
                site_key
            }
        }
        _ => key,
    }
}

/// `preserveAccount`: keyed rows never collapse across accounts.
pub fn preserve_account(provider: &str) -> bool {
    matches!(provider, "copilot" | "minimax" | "workbuddy")
}

/// `preserveStaleAccount`: a known account survives a fresh sibling.
pub fn preserve_stale_account(p: &LimitProvider) -> bool {
    match p.provider.as_str() {
        "copilot" | "minimax" => true,
        "qoder" => !p.account_key.is_empty() && !matches!(p.status, LimitStatus::NotConfigured | LimitStatus::Disabled),
        "workbuddy" => !is_placeholder(p),
        _ => false,
    }
}

/// A provider's own `collapseKey` (`None` falls through to the defaults).
fn policy_collapse_key(p: &LimitProvider, key: String) -> Option<String> {
    match p.provider.as_str() {
        "antigravity" => Some(key),
        "muse" => Some(if p.source == "web" { format!("{}:source:web", p.provider) } else { key }),
        "qoder" => preserve_stale_account(p).then_some(key),
        _ => None,
    }
}

/// `providerCollapseKey(provider, multiAccount)`.
pub fn collapse_key(p: &LimitProvider, multi_account: bool) -> String {
    if !p.account_key.is_empty() && (multi_account || preserve_account(&p.provider)) {
        return aggregate_key(p);
    }
    if let Some(key) = policy_collapse_key(p, aggregate_key(p)).filter(|k| !k.is_empty()) {
        return key;
    }
    let portable = catalog::catalog_entry(&p.provider).is_some_and(|e| e.portable_account_key);
    if portable && configured(p) {
        return aggregate_key(p);
    }
    p.provider.clone()
}

/// `providerFreshnessKey`.
pub fn freshness_key(p: &LimitProvider) -> String {
    match p.provider.as_str() {
        "minimax" | "muse" => format!("{}:{}", p.provider, p.source),
        "opendesign" if !p.account_key.is_empty() => format!("opendesign:{}", p.account_key),
        _ => p.provider.clone(),
    }
}

/// `providerFreshnessLane`: the freshness key without its account part.
pub fn freshness_lane(p: &LimitProvider) -> String {
    if p.account_key.is_empty() {
        return freshness_key(p);
    }
    let mut keyless = p.clone();
    keyless.account_key.clear();
    freshness_key(&keyless)
}

/// `providerWindowRank` (`snapshotRank`).
fn window_rank(p: &LimitProvider) -> usize {
    let count = p.windows.len();
    match p.provider.as_str() {
        "codex" => usize::from(count > 0),
        "opencode" => count,
        _ => 0,
    }
}

/// `betterProvider`: true when `candidate` wins.
fn candidate_wins(current: &LimitProvider, candidate: &LimitProvider) -> bool {
    if current.stale != candidate.stale {
        return current.stale;
    }
    let rank = candidate.status.rank() as i32 - current.status.rank() as i32;
    if rank != 0 {
        return rank > 0;
    }
    let windows = window_rank(candidate) as i64 - window_rank(current) as i64;
    if windows != 0 {
        return windows > 0;
    }
    updated_ms(candidate) >= updated_ms(current)
}

/// `carryProviderBalance`.
fn carry_balance(mut winner: LimitProvider, loser: &LimitProvider) -> LimitProvider {
    if winner.balance.is_some() || loser.balance.is_none() || loser.stale {
        return winner;
    }
    winner.balance = loser.balance.clone();
    if let Some(credits) = loser.windows.iter().find(|w| w.is_credits())
        && !winner.windows.iter().any(LimitWindow::is_credits)
    {
        winner.windows.push(credits.clone());
    }
    winner
}

/// `normalizeAccountKeyAliases(values, accountKey)`.
pub fn normalize_account_key_aliases<'a>(values: impl IntoIterator<Item = &'a str>, account_key: &str) -> Vec<String> {
    let canonical = account_key.trim();
    let mut out: Vec<String> = values
        .into_iter()
        .map(str::trim)
        .filter(|v| !v.is_empty() && *v != canonical && v.encode_utf16().count() <= 128)
        .map(str::to_string)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    out.truncate(MAX_ACCOUNT_KEY_ALIASES);
    out
}

/// A provider's `carryObservation(winner, loser)`.
fn carry_observation(mut winner: LimitProvider, loser: &LimitProvider) -> LimitProvider {
    match winner.provider.as_str() {
        "minimax" => {
            if loser.provider == "minimax"
                && !winner.account_key.is_empty()
                && winner.account_key == loser.account_key
                && !winner.region.is_empty()
                && winner.region == loser.region
                && winner.related_account_key.is_empty()
                && !loser.related_account_key.is_empty()
            {
                winner.related_account_key = loser.related_account_key.clone();
            }
            winner
        }
        "qoder" => {
            if winner.account_key != loser.account_key
                || winner.region != loser.region
                || !(winner.account_key_portable || loser.account_key_portable)
            {
                return winner;
            }
            let aliases = normalize_account_key_aliases(
                winner.account_key_aliases.iter().chain(&loser.account_key_aliases).map(String::as_str),
                &winner.account_key,
            );
            winner.account_key_portable = true;
            if !aliases.is_empty() {
                winner.account_key_aliases = aliases;
            }
            winner
        }
        _ => winner,
    }
}

/// `pickBetterProvider(current, candidate, multiAccount)`.
pub fn pick_better_provider(
    current: Option<LimitProvider>,
    candidate: LimitProvider,
    multi_account: bool,
) -> LimitProvider {
    let Some(current) = current else { return candidate };
    let (winner, loser) =
        if candidate_wins(&current, &candidate) { (candidate, current) } else { (current, candidate) };
    if multi_account && winner.account_key != loser.account_key {
        return winner;
    }
    let balanced = carry_balance(winner, &loser);
    carry_observation(balanced, &loser)
}

/// A provider's `suppressCandidates(rows, multiAccount, configured)`: the
/// indexes of rows the second pass drops.
pub fn suppress_candidates(provider: &str, rows: &[&LimitProvider], multi_account: bool) -> Vec<usize> {
    let pick = |keep: &dyn Fn(&LimitProvider) -> bool| -> Vec<usize> {
        rows.iter().enumerate().filter(|(_, r)| keep(r)).map(|(i, _)| i).collect()
    };
    match provider {
        "minimax" => {
            let sources: HashSet<&str> =
                rows.iter().filter(|r| !r.account_key.is_empty()).map(|r| r.source.as_str()).collect();
            pick(&|r: &LimitProvider| {
                r.account_key.is_empty()
                    && (sources.contains(r.source.as_str()) || (!sources.is_empty() && r.source.is_empty()))
            })
        }
        "opendesign" => {
            if !rows.iter().any(|r| configured(r)) {
                return Vec::new();
            }
            pick(&|r: &LimitProvider| {
                !(multi_account && !r.account_key.is_empty())
                    && matches!(r.status, LimitStatus::NotConfigured | LimitStatus::Disabled)
            })
        }
        "qoder" => {
            let portable: Vec<&&LimitProvider> =
                rows.iter().filter(|r| r.account_key_portable && configured(r)).collect();
            pick(&|r: &LimitProvider| {
                if r.account_key_portable || r.account_key.is_empty() || r.account_key == QODER_DEFAULT_SLOT_KEY {
                    return false;
                }
                let matches: Vec<&&&LimitProvider> = portable
                    .iter()
                    .filter(|a| a.region == r.region && a.account_key_aliases.contains(&r.account_key))
                    .collect();
                matches.len() == 1 && matches[0].status == LimitStatus::Ok && (!matches[0].stale || r.stale)
            })
        }
        "workbuddy" => {
            if rows.iter().any(|r| !r.account_key.is_empty() && !is_placeholder(r)) {
                pick(&|r: &LimitProvider| is_placeholder(r))
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- OpenCode

/// `openCodeWindowKey`.
fn opencode_window_key(w: &LimitWindow) -> String {
    format!("{}:{}:{}", w.kind.as_str(), w.metric.map(|m| m.as_str()).unwrap_or(""), w.label)
}

/// `openCodeWindowSourceRank`: a server reading outranks a local estimate.
fn window_source_rank(w: &LimitWindow) -> u8 {
    match w.source.as_deref() {
        Some("web") => 2,
        Some("local") => 1,
        _ => 0,
    }
}

/// `openCodeIdentityKeys`.
fn identity_keys(p: &LimitProvider) -> Vec<String> {
    if p.provider != "opencode" {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for key in [&p.account_key, &p.web_account_key].into_iter().chain(&p.account_key_aliases) {
        let key = key.trim();
        if !key.is_empty() && !out.iter().any(|k| k == key) {
            out.push(key.to_string());
        }
    }
    out
}

/// `groupOpenCodeCandidates`: candidates that share any identity key.
pub fn group_opencode_candidates(candidates: Vec<LimitProvider>) -> Vec<Vec<LimitProvider>> {
    let mut groups: Vec<(Vec<LimitProvider>, HashSet<String>)> = Vec::new();
    for candidate in candidates {
        let keys: HashSet<String> = identity_keys(&candidate).into_iter().collect();
        let matching: Vec<usize> =
            (0..groups.len()).filter(|i| keys.iter().any(|k| groups[*i].1.contains(k))).collect();
        if matching.is_empty() {
            groups.push((vec![candidate], keys));
            continue;
        }
        let mut members = vec![candidate];
        let mut ids = keys;
        for i in &matching {
            members.extend(groups[*i].0.iter().cloned());
            ids.extend(groups[*i].1.iter().cloned());
        }
        for i in matching.into_iter().rev() {
            groups.remove(i);
        }
        groups.push((members, ids));
    }
    groups.into_iter().map(|(members, _)| members).collect()
}

fn windows_json(p: &LimitProvider) -> Value {
    Value::Array(p.windows.iter().map(LimitWindow::to_value).collect())
}

/// `openCodeProviderTieBreakKey`.
fn tie_break_key(p: &LimitProvider) -> String {
    json!([p.source_device_id, p.source, p.account_label, windows_json(p), p.balance_usd]).to_string()
}

/// `betterOpenCodeProvider`: true when `candidate` wins.
fn opencode_candidate_wins(current: &LimitProvider, candidate: &LimitProvider) -> bool {
    if current.stale != candidate.stale {
        return current.stale;
    }
    let rank = candidate.status.rank() as i32 - current.status.rank() as i32;
    if rank != 0 {
        return rank > 0;
    }
    let at = updated_ms(candidate) - updated_ms(current);
    if at != 0 {
        return at > 0;
    }
    let windows = window_rank(candidate) as i64 - window_rank(current) as i64;
    if windows != 0 {
        return windows > 0;
    }
    locale_cmp(&tie_break_key(candidate), &tie_break_key(current)) == std::cmp::Ordering::Greater
}

/// `betterOpenCodeWindow` over `(window, provider index)` entries.
fn opencode_window_wins(
    current: (&LimitWindow, usize),
    candidate: (&LimitWindow, usize),
    providers: &[LimitProvider],
) -> bool {
    let source = window_source_rank(candidate.0) as i32 - window_source_rank(current.0) as i32;
    if source != 0 {
        return source > 0;
    }
    // Legacy component order within one observation stands.
    if current.1 == candidate.1 && window_source_rank(current.0) == 0 && window_source_rank(candidate.0) == 0 {
        return false;
    }
    let (cp, kp) = (&providers[current.1], &providers[candidate.1]);
    let at = updated_ms(kp) - updated_ms(cp);
    if at != 0 {
        return at > 0;
    }
    let key = |w: &LimitWindow, p: &LimitProvider| json!([p.source_device_id, w.to_value()]).to_string();
    locale_cmp(&key(candidate.0, kp), &key(current.0, cp)) == std::cmp::Ordering::Greater
}

/// `mergeOpenCodeProviderComponents(candidates)`: one OpenCode account's
/// best Go/Zen window per component across devices.
pub fn merge_opencode_components(candidates: &[LimitProvider]) -> Option<LimitProvider> {
    let mut winner: Option<&LimitProvider> = None;
    for candidate in candidates {
        winner = Some(match winner {
            Some(current) if !opencode_candidate_wins(current, candidate) => current,
            _ => candidate,
        });
    }
    let winner = winner?;
    if winner.provider != "opencode" {
        return Some(winner.clone());
    }
    let eligible: Vec<LimitProvider> = candidates
        .iter()
        .filter(|p| !((p.stale && !winner.stale) || (p.status != LimitStatus::Ok && winner.status == LimitStatus::Ok)))
        .cloned()
        .collect();
    // Map insertion order, like upstream's `entries`.
    let mut entries: Vec<(String, (usize, usize))> = Vec::new();
    for (pi, provider) in eligible.iter().enumerate() {
        for (wi, window) in provider.windows.iter().enumerate() {
            let key = opencode_window_key(window);
            match entries.iter_mut().find(|(k, _)| *k == key) {
                Some((_, slot)) => {
                    let current = (&eligible[slot.0].windows[slot.1], slot.0);
                    if opencode_window_wins(current, (window, pi), &eligible) {
                        *slot = (pi, wi);
                    }
                }
                None => entries.push((key, (pi, wi))),
            }
        }
    }
    let order = |k: WindowKind| WindowKind::ORDER.iter().position(|o| *o == k).unwrap_or(usize::MAX);
    let mut windows: Vec<LimitWindow> =
        entries.iter().map(|(_, (pi, wi))| eligible[*pi].windows[*wi].clone()).collect();
    windows.sort_by(|a, b| order(a.kind).cmp(&order(b.kind)).then_with(|| locale_cmp(&a.label, &b.label)));
    let balance_provider = eligible.iter().filter(|p| p.balance_usd.is_some()).min_by(|a, b| {
        updated_ms(b).cmp(&updated_ms(a)).then_with(|| locale_cmp(&tie_break_key(b), &tie_break_key(a)))
    });
    let balance_usd = balance_provider.map_or(winner.balance_usd, |p| p.balance_usd);
    let has_web = windows.iter().any(|w| w.source.as_deref() == Some("web")) || balance_usd.is_some();
    let any_local = windows.iter().any(|w| w.source.as_deref() == Some("local"));
    let components: Vec<&LimitProvider> = entries.iter().map(|(_, (pi, _))| &eligible[*pi]).collect();
    let quota_source = components.first().map(|p| p.source.as_str()).unwrap_or("");
    let same_usage_source =
        matches!(quota_source, "api" | "oauth") && components.iter().all(|p| p.source == quota_source);
    let merged_source = if any_local {
        "local".to_string()
    } else if same_usage_source {
        quota_source.to_string()
    } else if has_web {
        "web".to_string()
    } else {
        winner.source.clone()
    };
    let mut web_keys: Vec<String> = candidates
        .iter()
        .map(|p| p.web_account_key.trim().to_string())
        .filter(|k| !k.is_empty())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    web_keys.sort();
    let roots: Vec<&String> = web_keys
        .iter()
        .filter(|key| {
            !candidates.iter().any(|p| {
                !p.web_account_key.is_empty() && &p.web_account_key != *key && p.account_key_aliases.contains(key)
            })
        })
        .collect();
    let canonical = if roots.len() == 1 { roots[0].clone() } else { web_keys.first().cloned().unwrap_or_default() };
    let account_key = if canonical.is_empty() { winner.account_key.clone() } else { canonical.clone() };
    let all_keys: Vec<String> = candidates.iter().flat_map(identity_keys).collect();
    let aliases = normalize_account_key_aliases(all_keys.iter().map(String::as_str), &account_key);
    let mut merged = winner.clone();
    merged.account_key = account_key;
    if !canonical.is_empty() {
        merged.web_account_key = canonical;
    }
    if !aliases.is_empty() {
        merged.account_key_aliases = aliases;
    }
    merged.source = merged_source;
    merged.windows = windows;
    merged.balance_usd = balance_usd;
    Some(merged)
}
