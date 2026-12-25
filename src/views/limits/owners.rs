//! Per-provider window layouts (`renderer/providers/<id>/windows.js
//! renderWindows`, dispatched by `limits/windowsView.js:733
//! renderProviderWindows`; `limits/windowOwners.js` maps `zaiteam` → `zai`,
//! `stepfun` → `alibaba`, `trae` → `workbuddy`, `typesafe` → `deepseek`).

use tm_core::limits::display::{credits_amount, credits_currency, credits_meter_percent, format_money, spend_window};
use tm_core::limits::usage_items::{is_window_hidden, usage_item_id};
use tm_core::limits::{LimitProvider, LimitWindow, WindowKind, WindowMetric};

use super::nodes::{
    Body, Ctx, Entry, Item, Windows, bare_window, credits_balance_value, expiry_date_label, format_compact,
    generic_credit_node, label_of, note_node, repair_window_pairs, reset_credits_node, spend_entries, spend_node,
    text_of, window_node,
};
use super::present::{antigravity_quota_window, antigravity_weekly_blocked_window, antigravity_window_visible};
use crate::i18n::t;

fn first_of(p: &LimitProvider, kind: WindowKind) -> Option<&LimitWindow> {
    p.windows.iter().find(|w| w.kind == kind)
}

fn all_of(p: &LimitProvider, kind: WindowKind) -> impl Iterator<Item = &LimitWindow> {
    p.windows.iter().filter(move |w| w.kind == kind)
}

fn credits_of(p: &LimitProvider) -> Option<&LimitWindow> {
    p.windows.iter().find(|w| w.is_credits())
}

fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|v| v.is_finite())
}

fn no_reset_if_empty(item: Item, w: &LimitWindow) -> Item {
    if w.resets_at.is_none() && w.reset_description.is_empty() { item.no_reset() } else { item }
}

/// `renderProviderWindows`: the provider's layout, minus the rows the user
/// hid (unless `show_all`, which the usage-item checklist reads).
pub(crate) fn render_windows(cx: &Ctx, p: &LimitProvider, show_all: bool) -> Windows {
    let mut out = Windows::default();
    let id = p.provider.trim().to_lowercase();
    match id.as_str() {
        "claude" => claude(cx, p, &mut out),
        "codex" => codex(cx, p, &mut out),
        "cursor" => cursor(cx, p, &mut out),
        "antigravity" => antigravity(cx, p, &mut out),
        "opencode" => opencode(cx, p, &mut out),
        "opencodefree" => super::free_models::model_rows(p, &mut out),
        "openrouter" => openrouter(cx, p, &mut out),
        "thirdparty" => thirdparty(cx, p, &mut out),
        "deepseek" | "typesafe" => deepseek(cx, p, &mut out),
        "mimo" => mimo(cx, p, &mut out),
        "grok" => grok(cx, p, &mut out),
        "copilot" => copilot(cx, p, &mut out),
        "zed" => zed(cx, p, &mut out),
        "zai" | "zaiteam" => zai(cx, p, &mut out),
        "volcengine" => volcengine(cx, p, &mut out),
        "devin" => devin(cx, p, &mut out),
        "factory" => factory(cx, p, &mut out),
        "kiro" => kiro(cx, p, &mut out),
        "qoder" => qoder(cx, p, &mut out),
        "workbuddy" | "trae" => workbuddy(cx, p, &mut out),
        "commandcode" => commandcode(cx, p, &mut out),
        "kimi" => kimi(cx, p, &mut out),
        "alibaba" | "stepfun" => alibaba(cx, p, &mut out),
        "ollama" => ollama(cx, p, &mut out, show_all),
        "hark" => hark(cx, p, &mut out),
        "hermes" => hermes(cx, p, &mut out),
        "manus" => manus(cx, p, &mut out),
        "mistral" => mistral(cx, p, &mut out),
        "notion" => notion(cx, p, &mut out),
        "cline" => cline(cx, p, &mut out),
        "muse" => generic(cx, p, &mut out, Policy { append_credits: Some(muse_credits), ..Policy::default() }),
        "minimax" => generic(cx, p, &mut out, Policy { omit_empty_reset: true, minimax: true, ..Policy::default() }),
        _ => generic(cx, p, &mut out, Policy::default()),
    }
    if !show_all {
        super::nodes::hide_usage_items(&mut out.items, &cx.prefs.hidden_set(&id));
    }
    out
}

/// `policy.appendCredits`: `true` when it drew the credits row itself.
type AppendCredits = fn(&Ctx, &LimitProvider, &LimitWindow, &mut Windows) -> bool;

/// `renderGenericWindows` options.
#[derive(Default)]
struct Policy {
    omit_empty_reset: bool,
    /// Hermes: every non-credit window in place of the weekly.
    hermes: bool,
    /// MiniMax: every weekly with its detail, then the spend row.
    minimax: bool,
    append_credits: Option<AppendCredits>,
}

/// `renderGenericWindows`.
fn generic(cx: &Ctx, p: &LimitProvider, out: &mut Windows, policy: Policy) {
    if let Some(session) = first_of(p, WindowKind::Session) {
        let mut item = window_node(cx, &p.provider, &label_of(p, session, ""), session, 0.95, None, "");
        if policy.omit_empty_reset && session.resets_at.is_none() && session.reset_description.is_empty() {
            item.no_reset = true;
        }
        out.push(item);
    }
    if policy.hermes {
        for w in p.windows.iter().filter(|w| !w.is_credits()) {
            let tone = if w.kind == WindowKind::Daily { 0.95 } else { 0.68 };
            out.push(window_node(cx, &p.provider, &label_of(p, w, ""), w, tone, None, ""));
        }
    } else if policy.minimax {
        for weekly in all_of(p, WindowKind::Weekly) {
            let detail = text_of(cx, p, weekly).detail;
            let mut item = window_node(cx, &p.provider, &label_of(p, weekly, ""), weekly, 0.68, None, &detail);
            if weekly.resets_at.is_none() && weekly.reset_description.is_empty() && detail.is_empty() {
                item.no_reset = true;
            }
            out.push(item);
        }
    } else if let Some(weekly) = first_of(p, WindowKind::Weekly) {
        out.push(window_node(cx, &p.provider, &label_of(p, weekly, ""), weekly, 0.68, None, ""));
    }
    for credits in p.windows.iter().filter(|w| w.is_credits()) {
        if policy.append_credits.is_some_and(|f| f(cx, p, credits, out)) {
            continue;
        }
        if let Some(item) = generic_credit_node(cx, p, credits) {
            out.push(item);
        }
    }
    if policy.minimax
        && let Some(item) = p.balance.as_ref().and_then(|b| spend_node(Some(b)))
    {
        out.push(item);
    }
    repair_window_pairs(&mut out.items);
}

// ---------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------

fn claude(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    if let Some(session) = first_of(p, WindowKind::Session) {
        out.push(window_node(cx, &p.provider, &label_of(p, session, ""), session, 0.95, None, ""));
    }
    for weekly in all_of(p, WindowKind::Weekly) {
        let item = window_node(cx, &p.provider, &label_of(p, weekly, ""), weekly, 0.68, None, "");
        // A model-scoped weekly has no partner.
        out.push(if weekly.label.is_empty() { item } else { item.wide() });
    }
    if let Some(credits) = spend_window(p) {
        let value = text_of(cx, p, credits).value;
        let item = window_node(cx, &p.provider, "Usage credits", credits, 0.5, value, "")
            .tag("spend", "Usage credits")
            .wide()
            .no_reset();
        out.push(item);
    }
    if let Some(item) = claude_balance_node(cx, p) {
        out.push(item);
    }
    let grants = p.reset_credits.as_ref().map(|r| r.grants.as_slice()).unwrap_or_default();
    let entries = (!grants.is_empty()).then(|| claude_reset_grant_rows(cx, grants));
    if let Some(item) = reset_credits_node(cx, p.reset_credits.as_ref(), entries) {
        out.push(item);
    }
}

/// `claudeResetClearLabel`.
fn claude_reset_clear_label(key: &str) -> String {
    match key {
        "five_hour" => "Session".into(),
        "seven_day" => "Weekly".into(),
        "seven_day_overage_included" => "Fable weekly".into(),
        "seven_day_opus" => "Opus weekly".into(),
        "seven_day_sonnet" => "Sonnet weekly".into(),
        "seven_day_oauth_apps" => "OAuth apps weekly".into(),
        "seven_day_cowork" => "Cowork weekly".into(),
        "seven_day_omelette" => "Omelette weekly".into(),
        other => other.replace('_', " ").trim().to_string(),
    }
}

/// `claudeResetGrantRows`.
fn claude_reset_grant_rows(cx: &Ctx, grants: &[tm_core::limits::model::ResetGrant]) -> Vec<Entry> {
    let mut rows = Vec::new();
    for (index, grant) in grants.iter().enumerate() {
        let ends = grant.ends_at.as_deref().and_then(tm_core::limits::util::parse_iso_ms);
        let remaining = if grant.paused == Some(true) {
            "Paused".to_string()
        } else {
            match ends {
                Some(at) if at - cx.now <= 0 => "Expired".into(),
                Some(at) => super::duration_text(at - cx.now),
                None => String::new(),
            }
        };
        if let Some(label) = grant.label.as_deref().filter(|l| !l.is_empty()) {
            rows.push(Entry::Full { text: label.into(), caption: true, heading: false, separated: index > 0 });
        }
        let expires = match ends {
            Some(at) => {
                [expiry_date_label(at), remaining].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
            }
            None if !remaining.is_empty() => remaining,
            None => "No expiry".into(),
        };
        rows.push(Entry::row(&["Expires", &expires]));
        let has_weekly = grant.clears.iter().any(|k| k == "seven_day");
        let clears: Vec<String> = grant
            .clears
            .iter()
            .filter(|k| *k != "seven_day_overage_included" || !has_weekly)
            .map(|k| claude_reset_clear_label(k))
            .filter(|s| !s.is_empty())
            .collect();
        if !clears.is_empty() {
            rows.push(Entry::row(&["Clears", &clears.join(" · ")]));
        }
        if grant.use_requires_limit == Some(true) {
            rows.push(Entry::row(&["Usable", "at a limit only"]));
        } else if grant.usable_now == Some(false) {
            rows.push(Entry::row(&["Usable", "not right now"]));
        }
    }
    rows
}

/// `claudeBalanceNode`: the prepaid balance with each grant's expiry.
fn claude_balance_node(cx: &Ctx, p: &LimitProvider) -> Option<Item> {
    if !cx.prefs.claude_prepaid_balance {
        return None;
    }
    let balance = p.balance.as_ref()?;
    let amount = finite(balance.amount)?;
    let currency = balance.currency.clone().unwrap_or_else(|| "USD".into());
    let grants: Vec<Entry> = balance
        .tranches
        .iter()
        .filter(|tr| tr.amount.is_finite())
        .map(|tr| {
            let money = format_money(Some(tr.amount), Some(tr.currency.as_deref().unwrap_or(&currency)));
            match tr.expires_at.as_deref().and_then(tm_core::limits::util::parse_iso_ms) {
                None => Entry::Row(vec![money, String::new(), "No expiry".into()]),
                Some(at) => {
                    let diff = at - cx.now;
                    let remaining = if diff <= 0 { "Expired".into() } else { super::duration_text(diff) };
                    Entry::Row(vec![money, expiry_date_label(at), remaining])
                }
            }
        })
        .collect();
    Some(note_node("Balance", &format_money(Some(amount), Some(&currency)), Some(grants)).tag("credits", "Balance"))
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

/// `codexCanonicalWindow`.
fn codex_canonical(p: &LimitProvider, kind: WindowKind) -> Option<&LimitWindow> {
    all_of(p, kind).find(|w| !w.additional && !w.is_credits())
}

/// `codexAdditionalWindowPeriodLabel`.
fn codex_period_label(w: &LimitWindow) -> String {
    if let Some(minutes) = w.window_minutes.filter(|m| m.is_finite() && *m > 0.0 && m.fract() == 0.0) {
        let m = minutes as i64;
        return if m == 30 * 24 * 60 {
            "Monthly".into()
        } else if m % (7 * 24 * 60) == 0 {
            let weeks = m / (7 * 24 * 60);
            if weeks == 1 { "Weekly".into() } else { format!("{weeks}-week") }
        } else if m % (24 * 60) == 0 {
            let days = m / (24 * 60);
            if days == 1 { "Daily".into() } else { format!("{days}-day") }
        } else if m % 60 == 0 {
            format!("{}-hour", m / 60)
        } else {
            format!("{m}-minute")
        };
    }
    match w.kind {
        WindowKind::Daily => "Daily",
        WindowKind::Weekly => "Weekly",
        WindowKind::Billing => "Monthly",
        WindowKind::Session => "Session",
    }
    .into()
}

/// `codexAdditionalWindowLabel`.
fn codex_additional_label(w: &LimitWindow, siblings: &[&LimitWindow]) -> String {
    let name = w.label.trim();
    let period = codex_period_label(w);
    if name.is_empty() {
        return if period.is_empty() { "Additional limit".into() } else { period };
    }
    let matching = siblings.iter().filter(|c| c.label.trim().eq_ignore_ascii_case(name)).count();
    // `codexAdditionalQuotaDisplayName`.
    let display = if name.eq_ignore_ascii_case("gpt-reserve") { "Luna Reserve".to_string() } else { name.to_string() };
    if matching > 1 && !period.is_empty() { format!("{display} · {period}") } else { display }
}

fn codex(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let session = codex_canonical(p, WindowKind::Session);
    let weekly = codex_canonical(p, WindowKind::Weekly);
    let monthly = codex_canonical(p, WindowKind::Billing);
    let additional: Vec<&LimitWindow> =
        if cx.prefs.show_codex_additional { p.windows.iter().filter(|w| w.additional).collect() } else { Vec::new() };
    if let Some(s) = session {
        let item = window_node(cx, &p.provider, &label_of(p, s, ""), s, 0.95, None, "");
        out.push(if weekly.is_none() && monthly.is_none() { item.wide() } else { item });
    }
    if let Some(w) = weekly {
        let item = window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.68, None, "");
        out.push(if session.is_none() && monthly.is_none() { item.wide() } else { item });
    }
    if let Some(m) = monthly {
        out.push(window_node(cx, &p.provider, &label_of(p, m, ""), m, 0.68, None, "").wide());
    }
    for extra in &additional {
        let label = codex_additional_label(extra, &additional);
        let mut relabelled = (*extra).clone();
        relabelled.label.clear();
        let item = window_node(cx, &p.provider, &label, &relabelled, 0.78, None, "")
            .tag(&usage_item_id(extra, &p.provider), &label)
            .wide();
        out.push(item);
    }
    for credits in p.windows.iter().filter(|w| w.is_credits()) {
        let value = credits_balance_value(p, Some(credits));
        if value.is_empty() {
            continue;
        }
        let label = label_of(p, credits, "Credits");
        out.push(note_node(&label, &value, None).tag("credits", &label));
    }
    if let Some(item) = reset_credits_node(cx, p.reset_credits.as_ref(), None) {
        out.push(item);
    }
}

/// `historyWindowVisible` (Codex): hidden additional pools have no history.
pub(crate) fn history_window_visible(cx: &Ctx, provider: &str, w: &LimitWindow) -> bool {
    !(provider == "codex" && !cx.prefs.show_codex_additional && w.additional)
}

// ---------------------------------------------------------------------------
// The rest, in windowOwners.js order
// ---------------------------------------------------------------------------

fn cursor(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    out.single_column = true;
    for w in &p.windows {
        let text = text_of(cx, p, w);
        let label = label_of(p, w, "Quota");
        let mut relabelled = w.clone();
        relabelled.label = label.clone();
        let item = window_node(cx, &p.provider, &label, &relabelled, 0.68, text.value, &text.detail)
            .tag(&usage_item_id(w, &p.provider), &label)
            .wide();
        out.push(item);
    }
}

/// `antigravityQuotaGroups`: `Gemini`, `Claude/GPT`, `Gemini 4 Argon` first.
fn antigravity_groups(p: &LimitProvider) -> Vec<(String, Vec<(&LimitWindow, &'static str)>)> {
    let entries: Vec<Option<(String, &'static str, &LimitWindow)>> = p
        .windows
        .iter()
        .filter(|w| matches!(w.kind, WindowKind::Session | WindowKind::Weekly))
        .map(|w| antigravity_quota_window(w).map(|(g, period)| (g, period, w)))
        .collect();
    if entries.is_empty() || entries.iter().any(Option::is_none) {
        return Vec::new();
    }
    let mut groups: Vec<(String, Vec<(&LimitWindow, &'static str)>)> = Vec::new();
    for (group, period, w) in entries.into_iter().flatten() {
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, list)) => list.push((w, period)),
            None => groups.push((group, vec![(w, period)])),
        }
    }
    let order = ["Gemini", "Claude/GPT", "Gemini 4 Argon"];
    let rank = |label: &str| order.iter().position(|o| *o == label).unwrap_or(order.len());
    groups.sort_by_key(|(label, _)| rank(label));
    groups
}

fn antigravity(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let groups = antigravity_groups(p);
    if !groups.is_empty() {
        out.single_column = true;
        for (title, entries) in groups {
            let mut items = Vec::new();
            for (w, period) in entries {
                let tone = if w.kind == WindowKind::Session { 0.95 } else { 0.78 };
                let mut shown = antigravity_weekly_blocked_window(w, &p.windows);
                shown.label = period.to_string();
                items.push(
                    window_node(cx, &p.provider, period, &shown, tone, None, "")
                        .tag(&usage_item_id(w, &p.provider), &format!("{title} · {period}")),
                );
            }
            // `.limit-window-group-items > .limit-window:only-child` spans.
            if items.len() == 1 {
                items[0].wide = true;
            }
            out.push(Item::new(Body::Group { title, items }).wide());
        }
    } else {
        for w in all_of(p, WindowKind::Weekly).filter(|w| antigravity_window_visible(w)) {
            out.push(window_node(cx, &p.provider, &label_of(p, w, "Weekly"), w, 0.78, None, "").wide());
        }
    }
}

fn opencode(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let session = first_of(p, WindowKind::Session);
    let weekly = first_of(p, WindowKind::Weekly);
    let balance_window = credits_of(p);
    let monthly = p
        .windows
        .iter()
        .find(|w| w.kind == WindowKind::Billing && !balance_window.is_some_and(|b| std::ptr::eq(*w, b)));
    if let Some(s) = session {
        out.push(window_node(cx, &p.provider, &label_of(p, s, ""), s, 0.95, None, ""));
    }
    if let Some(w) = weekly {
        out.push(window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.68, None, ""));
    }
    if let Some(m) = monthly {
        out.push(window_node(cx, &p.provider, &label_of(p, m, ""), m, 0.5, None, "").wide());
    }
    let amount = match balance_window {
        Some(b) => credits_amount(p, Some(b)),
        None => finite(p.balance_usd),
    };
    if let Some(amount) = amount {
        let label = match balance_window {
            Some(b) => label_of(p, b, "Balance"),
            None => "Balance".into(),
        };
        let item = window_node(
            cx,
            &p.provider,
            &label,
            &bare_window(WindowKind::Billing, false),
            0.68,
            Some(super::nodes::format_limit_amount(amount)),
            "",
        )
        .tag("credits", &label)
        .wide();
        out.push(item);
    }
}

/// `openrouterCreditsWindow`.
fn openrouter_credits_window(p: &LimitProvider) -> Option<&LimitWindow> {
    p.windows
        .iter()
        .find(|w| w.metric == Some(WindowMetric::Credits))
        .or_else(|| p.windows.iter().find(|w| w.metric.is_none() && w.label == "Credits"))
}

fn openrouter(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let balance = p.balance.as_ref();
    let currency = balance.and_then(|b| b.currency.clone()).unwrap_or_else(|| "USD".into());
    let credits = openrouter_credits_window(p);
    if let Some(amount) = balance.and_then(|b| finite(b.amount)) {
        let mut shown = match credits {
            Some(c) => c.clone(),
            None if amount == 0.0 => {
                let mut w = bare_window(WindowKind::Billing, true);
                w.used_percent = Some(100.0);
                w.remaining_percent = Some(0.0);
                w
            }
            None => bare_window(WindowKind::Billing, false),
        };
        shown.label = "Balance".into();
        out.push(
            window_node(
                cx,
                &p.provider,
                "Balance",
                &shown,
                0.95,
                Some(format_money(Some(amount), Some(&currency))),
                "",
            )
            .tag("credits", "Balance")
            .wide()
            .no_reset(),
        );
    }
    for w in p.windows.iter().filter(|w| !credits.is_some_and(|c| std::ptr::eq(*w, c))) {
        let has_meter = w.show_meter;
        let detail = match (has_meter, finite(w.remaining), finite(w.limit)) {
            (true, Some(r), Some(l)) => {
                format!("{} left · {} total", format_money(Some(r), Some("USD")), format_money(Some(l), Some("USD")))
            }
            _ => String::new(),
        };
        let value = (!has_meter).then(|| if w.detail.is_empty() { "—".to_string() } else { w.detail.clone() });
        let label = if w.label.is_empty() { "Usage" } else { &w.label };
        let item = window_node(cx, &p.provider, label, w, if has_meter { 0.85 } else { 0.6 }, value, &detail).wide();
        out.push(if has_meter { item } else { item.no_reset() });
    }
    if let Some(item) = spend_node(balance) {
        out.push(item);
    }
}

fn thirdparty(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let balance = p.balance.as_ref();
    let currency = balance.and_then(|b| b.currency.clone()).unwrap_or_else(|| "USD".into());
    let quota = credits_of(p);
    let label = quota.map(|q| q.label.clone()).filter(|l| !l.is_empty()).unwrap_or_else(|| "Balance".into());
    if let Some(amount) = balance.and_then(|b| finite(b.amount)) {
        let meter = quota.and_then(|q| credits_meter_percent(p, q, true));
        let mut shown = quota.cloned().unwrap_or_else(|| bare_window(WindowKind::Billing, false));
        shown.label = label.clone();
        if let Some(m) = meter {
            shown.remaining_percent = Some(m);
            shown.show_meter = true;
        }
        out.push(
            window_node(cx, &p.provider, &label, &shown, 0.95, Some(format_money(Some(amount), Some(&currency))), "")
                .tag("credits", &label)
                .wide()
                .no_reset(),
        );
    } else if let Some(q) = quota.filter(|q| !q.show_meter && !q.detail.is_empty()) {
        let value = if q.detail.eq_ignore_ascii_case("unlimited") {
            t("settings.thirdparty.unlimited").to_string()
        } else {
            q.detail.clone()
        };
        let mut shown = q.clone();
        shown.label = label.clone();
        out.push(
            window_node(cx, &p.provider, &label, &shown, 0.95, Some(value), "")
                .tag("credits", &label)
                .wide()
                .no_reset(),
        );
    }
    if let Some(item) = third_party_spend_node(p, quota) {
        out.push(item);
    }
}

/// `Number(n).toLocaleString()` for counts.
fn count_text(n: f64) -> String {
    super::nodes::group_digits(n.max(0.0).trunc() as u64)
}

/// `thirdPartySpendNode`.
fn third_party_spend_node(p: &LimitProvider, quota: Option<&LimitWindow>) -> Option<Item> {
    let balance = p.balance.as_ref();
    let usage = p.usage_summary.as_ref();
    let currency = balance.and_then(|b| b.currency.clone()).unwrap_or_else(|| "USD".into());
    let money = |v: f64| format_money(Some(v), Some(&currency));
    let mut entries: Vec<(String, String)> = Vec::new();
    if let Some(total) = quota.and_then(|q| finite(q.limit)) {
        entries.push((t("settings.thirdparty.totalQuota").into(), money(total)));
    }
    if let Some(requests) = balance.and_then(|b| finite(b.request_count)) {
        entries.push((t("settings.thirdparty.requests").into(), count_text(requests)));
    }
    if let Some(group) = balance.map(|b| b.quota_group.trim()).filter(|g| !g.is_empty()) {
        entries.push((t("settings.thirdparty.group").into(), group.into()));
    }
    if let Some(at) = balance.and_then(|b| b.expires_at.as_deref()).and_then(tm_core::limits::util::parse_iso_ms) {
        entries.push((t("settings.thirdparty.expires").into(), local_date(at)));
    }
    if let Some(u) = usage {
        let mut count = |key: &str, v: Option<u64>| {
            if let Some(v) = v {
                entries.push((t(key).into(), count_text(v as f64)));
            }
        };
        count("settings.thirdparty.monthRequests", u.requests);
        count("settings.thirdparty.monthTokens", u.total_tokens);
        count("settings.thirdparty.inputTokens", u.input_tokens);
        count("settings.thirdparty.outputTokens", u.output_tokens);
        let cache = u.cache_read_tokens.unwrap_or(0) + u.cache_creation_tokens.unwrap_or(0);
        if cache > 0 {
            count("settings.thirdparty.cacheTokens", Some(cache));
        }
        if let Some(ms) = finite(u.average_duration_ms) {
            let text = if ms < 1000.0 {
                format!("{} ms", ms.round() as i64)
            } else if ms < 10_000.0 {
                format!("{:.1} s", ms / 1000.0)
            } else {
                format!("{:.0} s", ms / 1000.0)
            };
            entries.push((t("settings.thirdparty.avgResponse").into(), text));
        }
        if let Some(cost) = finite(u.standard_cost) {
            entries.push((t("settings.thirdparty.standardCost").into(), money(cost)));
        }
    }
    let new_api = p.adapter_id == "newapi-account";
    let spend_values: Vec<(&str, f64)> = spend_entries(balance)
        .into_iter()
        .filter(|(label, _)| new_api || *label == "Month" || *label == "All time")
        .collect();
    let spend_rows: Vec<(String, String)> = spend_values.iter().map(|(l, v)| (l.to_string(), money(*v))).collect();
    if spend_rows.is_empty() && entries.is_empty() {
        return None;
    }
    let preferred: Vec<&(&str, f64)> = if new_api {
        spend_values.iter().filter(|(l, _)| *l == "Today" || *l == "Month").collect()
    } else {
        spend_values.iter().collect()
    };
    let summary_values: Vec<&(&str, f64)> =
        if preferred.is_empty() { spend_values.iter().take(2).collect() } else { preferred };
    let summary = summary_values.iter().map(|(l, v)| format!("{l} {}", money(*v))).collect::<Vec<_>>().join(" · ");
    let period_details: Vec<&(String, String)> =
        if new_api && spend_rows.len() > summary_values.len() { spend_rows.iter().collect() } else { Vec::new() };
    let mut detail: Vec<Entry> = entries.iter().map(|(l, v)| Entry::Row(vec![l.clone(), v.clone()])).collect();
    if !entries.is_empty() && !period_details.is_empty() {
        detail.push(Entry::Full { text: String::new(), caption: false, heading: false, separated: true });
    }
    detail.extend(period_details.into_iter().map(|(l, v)| Entry::Row(vec![l.clone(), v.clone()])));
    let label = if summary.is_empty() { "Details" } else { "Spend" };
    Some(note_node(label, &summary, Some(detail)).tag("spend", label))
}

/// `Date#toLocaleDateString()`.
fn local_date(at: i64) -> String {
    use chrono::{Datelike, TimeZone};
    let d = chrono::Local.timestamp_millis_opt(at).single().unwrap_or_default();
    match crate::i18n::resolved_language() {
        "en" => format!("{}/{}/{}", d.month(), d.day(), d.year()),
        "es" | "pt-BR" => format!("{}/{}/{}", d.day(), d.month(), d.year()),
        "ko" => format!("{}. {}. {}.", d.year(), d.month(), d.day()),
        _ => format!("{}/{}/{}", d.year(), d.month(), d.day()),
    }
}

fn deepseek(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let Some(balance) = p.balance.as_ref() else { return };
    let currency = balance.currency.as_deref();
    let credits = credits_of(p);
    let typesafe = p.provider == "typesafe";
    let next_grant = typesafe
        .then(|| {
            balance.tranches.iter().find(|g| {
                g.expires_at.as_deref().and_then(tm_core::limits::util::parse_iso_ms).is_some_and(|at| at > cx.now)
            })
        })
        .flatten();
    let boundary = if typesafe {
        next_grant.and_then(|g| g.expires_at.clone())
    } else {
        credits.and_then(|c| c.resets_at.clone())
    };
    let expiring = match (next_grant, balance.amount) {
        (Some(g), Some(amount)) if (g.amount - amount).abs() >= 0.005 => {
            format_money(Some(g.amount), Some(g.currency.as_deref().or(currency).unwrap_or("USD")))
        }
        (Some(g), None) => format_money(Some(g.amount), Some(g.currency.as_deref().or(currency).unwrap_or("USD"))),
        _ => String::new(),
    };
    let mut shown = bare_window(WindowKind::Billing, true);
    shown.remaining_percent = credits.and_then(|c| credits_meter_percent(p, c, true));
    shown.resets_at = boundary.clone();
    shown.boundary_kind = credits.and_then(|c| c.boundary_kind.clone());
    let item =
        window_node(cx, &p.provider, "Balance", &shown, 0.95, Some(format_money(balance.amount, currency)), &expiring)
            .tag("credits", "Balance")
            .wide();
    out.push(if boundary.is_none() { item.no_reset() } else { item });
    let spend = if typesafe { typesafe_spend_node(p) } else { spend_node(Some(balance)) };
    if let Some(item) = spend {
        out.push(item);
    }
}

/// Typesafe's `spendNode`: the month's tokens.
fn typesafe_spend_node(p: &LimitProvider) -> Option<Item> {
    let usage = p.usage_summary.as_ref()?;
    if usage.period != "month" {
        return None;
    }
    let total = usage.total_tokens?;
    let (units, locale) = tm_core::compact::active();
    let threshold = tm_core::compact::threshold(units, &locale) as f64;
    let count = |v: u64| super::nodes::group_digits(v);
    let brief = |v: u64| if (v as f64).abs() >= threshold { format_compact(v as f64) } else { count(v) };
    let mut details = Vec::new();
    if let Some(today) = usage.today_tokens {
        details.push(Entry::Row(vec![t("settings.typesafe.today").into(), count(today)]));
    }
    if let Some(week) = usage.week_tokens {
        details.push(Entry::Row(vec![t("settings.typesafe.lastSevenDays").into(), count(week)]));
    }
    let separated = !details.is_empty();
    details.push(Entry::Full { text: t("settings.typesafe.month").into(), caption: true, heading: false, separated });
    details.push(Entry::Row(vec![t("settings.typesafe.tokens").into(), count(total)]));
    if let Some(v) = usage.input_tokens {
        details.push(Entry::Row(vec![t("settings.thirdparty.inputTokens").into(), count(v)]));
    }
    if let Some(v) = usage.output_tokens {
        details.push(Entry::Row(vec![t("settings.thirdparty.outputTokens").into(), count(v)]));
    }
    if let Some(v) = usage.requests {
        details.push(Entry::Row(vec![t("settings.thirdparty.requests").into(), count(v)]));
    }
    if let Some(cost) = finite(usage.standard_cost) {
        let text = if cost > 0.0 && cost < 0.00005 { "<$0.0001".into() } else { format!("${cost:.4}") };
        details.push(Entry::Row(vec![t("settings.typesafe.estimatedSpend").into(), text]));
    }
    let mut summary = Vec::new();
    if let Some(today) = usage.today_tokens {
        summary.push(format!("Today {}", brief(today)));
    }
    summary.push(format!("Month {}", brief(total)));
    Some(note_node("Tokens", &summary.join(" · "), Some(details)).tag("spend", "Tokens"))
}

/// `mimoTokenPlanWindowFromBalance`.
fn mimo_token_plan(balance: Option<&tm_core::limits::ProviderBalance>) -> Option<LimitWindow> {
    let b = balance?;
    if b.plan_status.as_deref() == Some("expired") {
        return None;
    }
    let (used, limit, percent) = (finite(b.plan_used), finite(b.plan_limit), finite(b.plan_percent));
    if used.is_none() && limit.is_none() && percent.is_none() {
        return None;
    }
    let resolved = percent.map(|p| p.clamp(0.0, 100.0)).or_else(|| match (used, limit) {
        (Some(u), Some(l)) if l > 0.0 => Some((u / l * 100.0).clamp(0.0, 100.0)),
        _ => None,
    });
    let mut w = LimitWindow::new(WindowKind::Billing);
    w.label = "Token Plan".into();
    w.used = used;
    w.limit = limit;
    w.remaining = used.zip(limit).map(|(u, l)| (l - u).max(0.0));
    w.used_percent = resolved;
    w.remaining_percent = resolved.map(|r| (100.0 - r).clamp(0.0, 100.0));
    Some(w)
}

fn mimo(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let quota: Vec<&LimitWindow> = p.windows.iter().filter(|w| !w.is_credits()).collect();
    for w in &quota {
        let item = window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.68, None, "").wide();
        out.push(no_reset_if_empty(item, w));
    }
    let balance = p.balance.as_ref();
    if !quota.iter().any(|w| !w.label.trim().is_empty()) {
        if let Some(plan) = mimo_token_plan(balance) {
            let label = if plan.label.is_empty() { "Token Plan".to_string() } else { plan.label.clone() };
            out.push(window_node(cx, &p.provider, &label, &plan, 0.68, None, "").wide().no_reset());
        } else if balance.and_then(|b| b.plan_status.as_deref()) == Some("expired") {
            let mut tag = LimitWindow::new(WindowKind::Billing);
            tag.label = "Token Plan".into();
            out.push(
                window_node(
                    cx,
                    &p.provider,
                    "Token Plan",
                    &bare_window(WindowKind::Billing, false),
                    0.68,
                    Some(t("limits.mimo.planExpired").into()),
                    "",
                )
                .tag(&usage_item_id(&tag, "mimo"), "Token Plan")
                .wide()
                .no_reset(),
            );
        }
    }
    let credits = credits_of(p);
    let amount = credits_amount(p, credits);
    let currency = credits_currency(p, credits);
    let gift = balance.and_then(|b| finite(b.gift_balance));
    let cash = balance.and_then(|b| finite(b.cash_balance));
    if amount.is_some() || gift.is_some() || cash.is_some() {
        let mut details = Vec::new();
        if let Some(g) = gift {
            details.push(Entry::row(&["Gift", &format_money(Some(g), Some(&currency))]));
        }
        if let Some(c) = cash {
            details.push(Entry::row(&["Cash", &format_money(Some(c), Some(&currency))]));
        }
        let text = format_money(amount, Some(&currency));
        let text = if text.is_empty() { "—".to_string() } else { text };
        let meter = credits.and_then(|c| credits_meter_percent(p, c, true));
        let shown = match meter {
            Some(m) => {
                let mut w = bare_window(WindowKind::Billing, true);
                w.remaining_percent = Some(m);
                w
            }
            None => bare_window(WindowKind::Billing, false),
        };
        let mut item = window_node(cx, &p.provider, "Balance", &shown, 0.68, Some(text), "")
            .tag("credits", "Balance")
            .wide()
            .no_reset();
        if !details.is_empty()
            && let Body::Window(w) = &mut item.body
        {
            w.value_info = Some(details);
        }
        out.push(item);
        if let Some(spend) = spend_node(balance) {
            out.push(spend);
        }
    }
}

fn grok(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    if let Some(m) = first_of(p, WindowKind::Billing) {
        out.push(window_node(cx, &p.provider, &label_of(p, m, ""), m, 0.68, None, "").wide());
    }
}

fn copilot(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    for b in all_of(p, WindowKind::Billing) {
        let item = window_node(cx, &p.provider, &label_of(p, b, ""), b, 0.68, None, "").wide();
        out.push(no_reset_if_empty(item, b));
    }
}

fn zed(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    for b in all_of(p, WindowKind::Billing) {
        let unlimited =
            b.limit_id.as_deref() == Some("zed.edit-predictions") && b.detail.trim().eq_ignore_ascii_case("unlimited");
        let label = if b.label.is_empty() { "Token Spend" } else { &b.label };
        let item = window_node(cx, &p.provider, label, b, 0.95, None, &text_of(cx, p, b).detail).wide();
        out.push(if unlimited { item.no_reset() } else { item });
    }
}

fn zai(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let session = first_of(p, WindowKind::Session);
    let weekly = first_of(p, WindowKind::Weekly);
    let billing: Vec<&LimitWindow> = all_of(p, WindowKind::Billing).collect();
    let daily: Vec<&LimitWindow> = all_of(p, WindowKind::Daily).collect();
    let plan_buckets: Vec<&&LimitWindow> =
        billing.iter().filter(|w| w.limit_id.is_some() && w.metric.is_none()).collect();
    let monthly: Vec<&&LimitWindow> = billing.iter().filter(|w| w.metric.is_none() && w.limit_id.is_none()).collect();
    let balance = p.windows.iter().find(|w| w.metric == Some(WindowMetric::Credits));
    let mut nodes = Vec::new();
    if let Some(s) = session {
        nodes.push(window_node(cx, &p.provider, &label_of(p, s, ""), s, 0.95, None, ""));
    }
    for (i, w) in daily.iter().enumerate() {
        let label = if !w.label.is_empty() {
            w.label.clone()
        } else if daily.len() > 1 {
            format!("Daily {}", i + 1)
        } else {
            "Daily".into()
        };
        nodes.push(window_node(cx, &p.provider, &label, w, 0.78, None, &text_of(cx, p, w).detail));
    }
    if let Some(w) = weekly {
        nodes.push(window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.68, None, ""));
    }
    for w in plan_buckets {
        let label = if w.label.is_empty() { "Start Plan" } else { &w.label };
        nodes.push(window_node(cx, &p.provider, label, w, 0.68, None, &text_of(cx, p, w).detail));
    }
    if nodes.len() % 2 == 1
        && let Some(last) = nodes.last_mut()
    {
        last.wide = true;
    }
    out.items.extend(nodes);
    for w in monthly {
        let label = if w.label.is_empty() { "MCP" } else { &w.label };
        out.push(window_node(cx, &p.provider, label, w, 0.68, None, &w.detail).wide());
    }
    if let Some(b) = balance {
        let mut shown = bare_window(WindowKind::Billing, true);
        shown.remaining_percent = credits_meter_percent(p, b, true);
        out.push(
            window_node(
                cx,
                &p.provider,
                "Balance",
                &shown,
                0.95,
                Some(format_money(b.remaining, b.currency.as_deref())),
                "",
            )
            .tag("credits", "Balance")
            .wide()
            .no_reset(),
        );
        if let Some(item) = p.balance.as_ref().and_then(|b| spend_node(Some(b))) {
            out.push(item);
        }
    }
}

fn volcengine(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let mut nodes = Vec::new();
    if let Some(s) = first_of(p, WindowKind::Session) {
        nodes.push(window_node(cx, &p.provider, &label_of(p, s, ""), s, 0.95, None, ""));
    }
    if let Some(d) = first_of(p, WindowKind::Daily) {
        nodes.push(window_node(cx, &p.provider, &label_of(p, d, ""), d, 0.78, None, ""));
    }
    if let Some(w) = first_of(p, WindowKind::Weekly) {
        nodes.push(window_node(cx, &p.provider, "Weekly", w, 0.68, None, ""));
    }
    if let Some(m) = first_of(p, WindowKind::Billing) {
        nodes.push(window_node(cx, &p.provider, &label_of(p, m, ""), m, 0.68, None, ""));
    }
    if nodes.len() % 2 == 1
        && let Some(last) = nodes.last_mut()
    {
        last.wide = true;
    }
    out.items.extend(nodes);
}

/// Devin's and Factory's extra-usage balance.
fn extra_usage_balance(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let Some(b) = credits_of(p) else { return };
    let Some(amount) = credits_amount(p, Some(b)) else { return };
    let mut shown = b.clone();
    shown.show_meter = false;
    let currency = b.currency.clone().or_else(|| p.balance.as_ref().and_then(|x| x.currency.clone()));
    out.push(
        window_node(
            cx,
            &p.provider,
            &label_of(p, b, "Extra usage balance"),
            &shown,
            0.68,
            Some(format_money(Some(amount), currency.as_deref())),
            "",
        )
        .wide()
        .no_reset(),
    );
}

fn devin(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let mut nodes = Vec::new();
    if let Some(d) = first_of(p, WindowKind::Daily) {
        nodes.push(window_node(cx, &p.provider, &label_of(p, d, ""), d, 0.95, None, ""));
    }
    if let Some(w) = first_of(p, WindowKind::Weekly) {
        nodes.push(window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.68, None, ""));
    }
    if nodes.len() == 1 {
        nodes[0].wide = true;
    }
    out.items.extend(nodes);
    extra_usage_balance(cx, p, out);
}

fn factory(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let balance = credits_of(p);
    let quota: Vec<&LimitWindow> = p.windows.iter().filter(|w| !balance.is_some_and(|b| std::ptr::eq(*w, b))).collect();
    for additional in [false, true] {
        let pool: Vec<&&LimitWindow> = quota.iter().filter(|w| w.additional == additional).collect();
        let mut rate: Vec<Item> = pool
            .iter()
            .filter(|w| w.kind != WindowKind::Billing)
            .map(|w| {
                let tone = if w.kind == WindowKind::Session { 0.95 } else { 0.68 };
                window_node(cx, &p.provider, &label_of(p, w, ""), w, tone, None, "")
            })
            .collect();
        if rate.len() % 2 == 1
            && let Some(last) = rate.last_mut()
        {
            last.wide = true;
        }
        out.items.extend(rate);
        for w in pool.iter().filter(|w| w.kind == WindowKind::Billing) {
            out.push(window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.5, None, "").wide());
        }
    }
    extra_usage_balance(cx, p, out);
}

fn kiro(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    for b in all_of(p, WindowKind::Billing) {
        if !b.show_meter {
            let label = if b.label.is_empty() { "Overage" } else { &b.label };
            out.push(window_node(cx, &p.provider, label, b, 0.6, text_of(cx, p, b).value, "").wide().no_reset());
        } else {
            let label = if b.label.is_empty() { "Credits" } else { &b.label };
            out.push(window_node(cx, &p.provider, label, b, 0.68, None, &text_of(cx, p, b).detail).wide());
        }
    }
}

fn qoder(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    for b in all_of(p, WindowKind::Billing) {
        let label = if b.label.is_empty() { "Credits" } else { &b.label };
        out.push(window_node(cx, &p.provider, label, b, 0.68, None, &text_of(cx, p, b).detail).wide());
    }
}

fn workbuddy(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let credits = first_of(p, WindowKind::Billing);
    let value = credits_balance_value(p, credits);
    let Some(c) = credits.filter(|_| !value.is_empty()) else { return };
    let mut shown = c.clone();
    if shown.label.is_empty() {
        shown.label = "Credits".into();
    }
    let item = window_node(cx, &p.provider, &shown.label.clone(), &shown, 0.95, Some(value), "")
        .tag(&usage_item_id(c, &p.provider), &shown.label)
        .wide();
    out.push(no_reset_if_empty(item, &shown));
    if let Some(item) = spend_node(p.balance.as_ref()) {
        out.push(item);
    }
}

/// Session + weekly that pair only when both exist (Command Code, Kimi).
fn paired_session_weekly(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let s = first_of(p, WindowKind::Session);
    let w = first_of(p, WindowKind::Weekly);
    if let Some(s) = s {
        let item = window_node(cx, &p.provider, &label_of(p, s, ""), s, 0.95, None, "");
        out.push(if w.is_none() { item.wide() } else { item });
    }
    if let Some(w) = w {
        let item = window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.68, None, "");
        out.push(if s.is_none() { item.wide() } else { item });
    }
}

fn commandcode(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    paired_session_weekly(cx, p, out);
    for c in all_of(p, WindowKind::Billing) {
        let item = window_node(cx, &p.provider, &label_of(p, c, ""), c, 0.5, None, &text_of(cx, p, c).detail).wide();
        out.push(if c.show_meter { item } else { item.no_reset() });
    }
}

fn kimi(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    paired_session_weekly(cx, p, out);
    if let Some(m) = first_of(p, WindowKind::Billing) {
        out.push(window_node(cx, &p.provider, &label_of(p, m, ""), m, 0.5, None, &text_of(cx, p, m).detail).wide());
    }
}

fn alibaba(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let b = first_of(p, WindowKind::Billing);
    let s = first_of(p, WindowKind::Session);
    let w = first_of(p, WindowKind::Weekly);
    if let Some(b) = b {
        out.push(window_node(cx, &p.provider, &label_of(p, b, ""), b, 0.68, None, "").wide());
    }
    if let Some(s) = s {
        let item = window_node(cx, &p.provider, &label_of(p, s, ""), s, 0.95, None, "");
        out.push(if w.is_none() { item.wide() } else { item });
    }
    if let Some(w) = w {
        out.push(window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.68, None, ""));
    }
}

fn ollama(cx: &Ctx, p: &LimitProvider, out: &mut Windows, show_all: bool) {
    let hidden = |w: &LimitWindow| !show_all && is_window_hidden(&cx.prefs.hidden_items, "ollama", w);
    let spent = spend_window(p);
    let visible_spend = spent.filter(|s| !hidden(s));
    let mut has_wallet = false;
    let s = first_of(p, WindowKind::Session);
    let w = first_of(p, WindowKind::Weekly);
    if let Some(s) = s {
        let item = window_node(cx, &p.provider, &label_of(p, s, ""), s, 0.95, None, "");
        out.push(if w.is_none() { item.wide() } else { item });
    }
    if let Some(w) = w {
        out.push(window_node(cx, &p.provider, "Weekly", w, 0.68, None, ""));
    }
    for m in all_of(p, WindowKind::Billing).filter(|w| w.metric.is_none()) {
        out.push(window_node(cx, &p.provider, &label_of(p, m, ""), m, 0.95, None, "").wide());
    }
    for c in p.windows.iter().filter(|w| w.is_credits() && w.show_meter) {
        let Some(amount) = credits_amount(p, Some(c)) else { continue };
        let mut shown = c.clone();
        shown.remaining_percent = credits_meter_percent(p, c, c.show_meter);
        let item = window_node(
            cx,
            &p.provider,
            &label_of(p, c, "Balance"),
            &shown,
            0.95,
            Some(format_money(Some(amount), Some(&credits_currency(p, Some(c))))),
            "",
        )
        .wide();
        out.push(no_reset_if_empty(item, c));
    }
    for wallet in p.windows.iter().filter(|w| w.is_credits() && !w.show_meter) {
        if hidden(wallet) {
            continue;
        }
        let Some(amount) = credits_amount(p, Some(wallet)) else { continue };
        let mut details = Vec::new();
        if let Some(sp) = visible_spend
            && let Some(used) = finite(sp.used)
        {
            let label = if sp.label.is_empty() { "Monthly credits used" } else { &sp.label };
            details.push(Entry::row(&[label, &format_money(Some(used), sp.currency.as_deref())]));
        }
        if !wallet.reset_description.is_empty() {
            details.push(Entry::full(wallet.reset_description.clone()));
        }
        let label = label_of(p, wallet, "Credit balance");
        let value = format_money(Some(amount), Some(&credits_currency(p, Some(wallet))));
        out.push(note_node(&label, &value, Some(details)).tag("credits", &label));
        has_wallet = true;
    }
    if !has_wallet
        && let Some(sp) = spent
        && let Some(used) = finite(sp.used)
    {
        let mut shown = sp.clone();
        shown.show_meter = false;
        let label = if sp.label.is_empty() { "Monthly credits used" } else { &sp.label };
        out.push(
            window_node(
                cx,
                &p.provider,
                label,
                &shown,
                0.68,
                Some(format_money(Some(used), sp.currency.as_deref())),
                "",
            )
            .wide()
            .no_reset(),
        );
    }
}

/// Ollama's `extraUsageItems`: spending stays selectable when the wallet
/// folds it into a tooltip.
pub(crate) fn extra_usage_items(p: &LimitProvider) -> Vec<(String, String)> {
    if p.provider != "ollama" {
        return Vec::new();
    }
    match spend_window(p).filter(|s| s.used.is_some_and(f64::is_finite)) {
        Some(s) => {
            vec![("spend".into(), if s.label.is_empty() { "Monthly credits used".into() } else { s.label.clone() })]
        }
        None => Vec::new(),
    }
}

fn hark(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    for w in p
        .windows
        .iter()
        .filter(|w| w.metric != Some(WindowMetric::Spend) && matches!(w.kind, WindowKind::Daily | WindowKind::Billing))
    {
        out.push(window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.78, None, &text_of(cx, p, w).detail));
    }
    for spend in p.windows.iter().filter(|w| w.metric == Some(WindowMetric::Spend)) {
        let Some(value) = text_of(cx, p, spend).value else { continue };
        let label = if spend.label.is_empty() { "Top-up" } else { &spend.label };
        out.push(note_node(label, &value, None).tag(&usage_item_id(spend, &p.provider), label));
    }
    repair_window_pairs(&mut out.items);
}

fn hermes(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    generic(cx, p, out, Policy { hermes: true, ..Policy::default() });
}

fn manus(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let balance = credits_of(p);
    let mut quota: Vec<Item> = p
        .windows
        .iter()
        .filter(|w| {
            !balance.is_some_and(|b| std::ptr::eq(*w, b)) && matches!(w.kind, WindowKind::Daily | WindowKind::Billing)
        })
        .map(|w| window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.78, None, ""))
        .collect();
    if quota.len() == 1 {
        quota[0].wide = true;
    }
    out.items.extend(quota);
    if let Some(b) = balance {
        let value = credits_balance_value(p, Some(b));
        if !value.is_empty() {
            let label = if b.label.is_empty() { "Credits" } else { &b.label };
            out.push(note_node(label, &value, None).tag("credits", label));
        }
    }
}

fn mistral(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    for w in p.windows.iter().filter(|w| !w.is_credits()) {
        out.push(window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.78, None, &text_of(cx, p, w).detail).wide());
    }
    for wallet in p.windows.iter().filter(|w| w.is_credits()) {
        let value = credits_balance_value(p, Some(wallet));
        if value.is_empty() {
            continue;
        }
        let label = label_of(p, wallet, "Balance");
        out.push(note_node(&label, &value, None).tag("credits", &label));
    }
}

fn notion(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let mut quota: Vec<Item> = p
        .windows
        .iter()
        .filter(|w| matches!(w.kind, WindowKind::Session | WindowKind::Billing))
        .map(|w| {
            let tone = if w.kind == WindowKind::Session { 0.95 } else { 0.68 };
            window_node(cx, &p.provider, &label_of(p, w, ""), w, tone, None, &text_of(cx, p, w).detail)
        })
        .collect();
    if quota.len() == 1 {
        quota[0].wide = true;
    }
    out.items.extend(quota);
}

fn cline(cx: &Ctx, p: &LimitProvider, out: &mut Windows) {
    let billing: Vec<&LimitWindow> = all_of(p, WindowKind::Billing).collect();
    let monthly = billing.iter().find(|w| !w.is_credits() && w.metric != Some(WindowMetric::Spend));
    let credits = billing.iter().find(|w| w.is_credits());
    let spend = billing.iter().find(|w| w.metric == Some(WindowMetric::Spend));
    if let Some(s) = first_of(p, WindowKind::Session) {
        out.push(window_node(cx, &p.provider, &label_of(p, s, ""), s, 0.95, None, ""));
    }
    if let Some(w) = first_of(p, WindowKind::Weekly) {
        out.push(window_node(cx, &p.provider, &label_of(p, w, ""), w, 0.68, None, ""));
    }
    if let Some(m) = monthly {
        out.push(window_node(cx, &p.provider, &label_of(p, m, ""), m, 0.5, None, "").wide());
    }
    if let Some(c) = credits {
        let value = credits_balance_value(p, Some(c));
        if !value.is_empty() {
            let spend_value = spend
                .and_then(|s| finite(s.used))
                .map(|u| format_money(Some(u), spend.and_then(|s| s.currency.as_deref())));
            let label = if c.label.is_empty() { "Credits" } else { &c.label };
            let entries = spend_value.map(|v| vec![Entry::row(&["Month spent", &v])]);
            out.push(note_node(label, &value, entries).tag("credits", label));
        }
    }
}

/// Muse's `appendCredits`: the token balance it reports as text.
fn muse_credits(_cx: &Ctx, p: &LimitProvider, credits: &LimitWindow, out: &mut Windows) -> bool {
    let Some(token_text) = credits.reset_description.strip_suffix(" tokens left") else { return false };
    let parsed = parse_abbreviated(token_text);
    let summary = parsed.map(format_compact).unwrap_or_else(|| token_text.to_string());
    let label = "Additional tokens";
    out.push(note_node(label, &summary, None).tag(&usage_item_id(credits, &p.provider), label));
    true
}

/// `/^(\d+(?:\.\d+)?)([KMB])?$/i`.
fn parse_abbreviated(text: &str) -> Option<f64> {
    let (number, multiplier) = match text.chars().last()? {
        'k' | 'K' => (&text[..text.len() - 1], 1e3),
        'm' | 'M' => (&text[..text.len() - 1], 1e6),
        'b' | 'B' => (&text[..text.len() - 1], 1e9),
        _ => (text, 1.0),
    };
    let valid = !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit() || c == '.')
        && number.matches('.').count() <= 1
        && !number.starts_with('.')
        && !number.ends_with('.');
    valid.then(|| number.parse::<f64>().ok()).flatten().map(|n| n * multiplier)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::limits::prefs::LimitViewPrefs;
    use serde_json::json;

    fn provider(value: serde_json::Value) -> LimitProvider {
        tm_core::limits::model::normalize_limit_provider(&value).unwrap()
    }

    fn render(p: &LimitProvider) -> Windows {
        let prefs = LimitViewPrefs::default();
        let cx = Ctx { prefs: &prefs, used: false, now: 1_765_000_000_000, show_codex_forecast: false };
        render_windows(&cx, p, false)
    }

    #[::core::prelude::v1::test]
    fn claude_layout() {
        let p = provider(json!({ "provider": "claude", "status": "ok", "windows": [
            { "kind": "session", "usedPercent": 10 },
            { "kind": "weekly", "usedPercent": 20 },
            { "kind": "weekly", "label": "Fable only", "usedPercent": 5 },
            { "kind": "billing", "metric": "spend", "label": "Usage credits", "used": 2.35, "limit": 20 }
        ], "balance": { "amount": 12.5, "currency": "USD" },
           "resetCredits": { "availableCount": 2, "expirations": ["2025-12-10T00:00:00Z", "2025-12-20T00:00:00Z"] } }));
        let w = render(&p);
        let wide: Vec<bool> = w.items.iter().map(|i| i.wide).collect();
        assert_eq!(wide, [false, false, true, true, true, true]);
        let Body::Window(credits) = &w.items[3].body else { panic!() };
        assert_eq!(credits.value, "$2.35 / $20.00");
        let Body::Note { summary, .. } = &w.items[4].body else { panic!() };
        assert_eq!(summary, "$12.50");
        let Body::ResetCredits { value, timeline, .. } = &w.items[5].body else { panic!() };
        assert_eq!(value, "2 resets");
        assert_eq!(timeline.len(), 2);
    }

    #[::core::prelude::v1::test]
    fn codex_weekly_only_spans_and_additional_labels() {
        let p = provider(json!({ "provider": "codex", "status": "ok", "windows": [
            { "kind": "weekly", "usedPercent": 43 },
            { "kind": "weekly", "label": "gpt-reserve", "additional": true, "usedPercent": 1, "windowMinutes": 10080 }
        ] }));
        let w = render(&p);
        assert!(w.items[0].wide);
        let Body::Window(extra) = &w.items[1].body else { panic!() };
        assert_eq!(extra.label, "Luna Reserve");
    }

    #[::core::prelude::v1::test]
    fn openrouter_balance_and_spend() {
        let p = provider(json!({ "provider": "openrouter", "status": "ok",
            "balance": { "amount": 8, "currency": "USD", "todaySpend": 1, "monthSpend": 4, "allTimeSpend": 30 } }));
        let w = render(&p);
        let Body::Window(balance) = &w.items[0].body else { panic!() };
        assert_eq!(balance.value, "$8.00");
        let Body::Note { label, summary, entries } = &w.items.last().unwrap().body else { panic!() };
        assert_eq!(label, "Spend");
        assert_eq!(summary, "Today $1.00 · Month $4.00");
        assert_eq!(entries.as_ref().unwrap().len(), 3);
    }

    #[::core::prelude::v1::test]
    fn hidden_items_are_dropped() {
        let p = provider(json!({ "provider": "claude", "status": "ok", "windows": [
            { "kind": "session", "usedPercent": 10 }, { "kind": "weekly", "usedPercent": 20 }
        ] }));
        let saved = json!({ "limitProviderHiddenItems": { "claude": [usage_item_id(&p.windows[1], "claude")] } });
        let prefs = LimitViewPrefs::from_json(saved.as_object().unwrap());
        let cx = Ctx { prefs: &prefs, used: false, now: 0, show_codex_forecast: false };
        let w = render_windows(&cx, &p, false);
        assert_eq!(w.items.len(), 1);
        assert!(w.items[0].wide);
        assert_eq!(parse_abbreviated("1.5M"), Some(1_500_000.0));
    }
}
