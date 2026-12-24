//! Claude's saved Web accounts in the saved-accounts panel
//! (`renderer/limits/providerOwners/claude.js` over `legacyAccountList` /
//! `accountSlotsPanel`, main's `electron/providers/claude/managedAccounts.js`):
//! any number of pasted Web sessions, each an owner slot in the rewrite's
//! store (`providers.claude.accountSlots`, the cookie in `owner.credential`),
//! which the runtime reads through `mergedOwnerAccounts`.
//!
//! A save runs upstream's `saveCredential` for Claude: the cookie's write-time
//! normalizer, the organization discovery (a choice is required when the
//! session reaches several), the save-time Web check, and only then the
//! store. A session from `CLAUDE_WEB_COOKIE` is listed as a fixed row.

use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;
use tm_limits::credentials::{CredentialVerdict, credential_verdict};
use tm_limits::providers::claude::OrganizationChoice;

use super::super::credential_env_present;
use super::{PickFn, PublicSlot, dyn_select, form, slot_key, store};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};

const ID: &str = "claude";

/// How a Claude save ended.
enum Outcome {
    Saved {
        slots: Vec<PublicSlot>,
        redacted: Value,
        status: String,
    },
    /// The session reaches several organizations and none is chosen.
    SelectionRequired,
    Required,
    InvalidFormat,
    Rejected,
    SlotLimit,
    Failed,
}

/// `{ label, plan }` of an organization option (`renderClaudeOrganizationChoices`).
fn choice_label(choice: &OrganizationChoice) -> SharedString {
    let plan = {
        let mut chars = choice.plan.chars();
        chars.next().map(|f| f.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default()
    };
    let name = if choice.name.is_empty() { choice.id.clone() } else { choice.name.clone() };
    [name, plan].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ").into()
}

/// The save-time check's best Web row: its status and identity.
fn web_probe(rows: &[Value]) -> (String, store::ClaudeIdentity) {
    let live: Vec<&Value> = rows.iter().filter(|r| r.get("removed") != Some(&Value::Bool(true))).collect();
    let text = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let web: Vec<&Value> = live.iter().copied().filter(|r| text(r, "source") == "web").collect();
    let pool = if web.is_empty() { live } else { web };
    let row = pool.iter().find(|r| text(r, "status") == "ok").or(pool.first()).copied();
    let Some(row) = row else { return ("unavailable".into(), store::ClaudeIdentity::default()) };
    let status = Some(text(row, "status")).filter(|s| !s.is_empty()).unwrap_or_else(|| "unavailable".into());
    let identity = store::ClaudeIdentity {
        account_key: text(row, "accountKey"),
        account_email: text(row, "accountEmail"),
        account_name: text(row, "accountName"),
        account_label: text(row, "accountLabel"),
    };
    (status, identity)
}

impl TokenMonitor {
    /// The session `CLAUDE_WEB_COOKIE` provides (`id: 'legacy'` with
    /// `claudeWebLegacyCookieSource === 'env'`): listed, renamable, never
    /// paused, replaced or removed here.
    pub(super) fn claude_env_row(&self, saved: &[PublicSlot]) -> Option<PublicSlot> {
        if !credential_env_present(ID, "claudeWebCookie") {
            return None;
        }
        let reading = self.local_limit_readings(ID).into_iter().find(|r| {
            r.source == "web"
                && !r.account_key.is_empty()
                && !saved
                    .iter()
                    .any(|s| slot_key(ID, s) == r.account_key || s.account_key_aliases.contains(&r.account_key))
        });
        let name = reading
            .map(|r| if r.account_email.is_empty() { r.account_name.clone() } else { r.account_email.clone() })
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| t("settings.slots.environment").to_string());
        Some(PublicSlot {
            id: "legacy".into(),
            enabled: true,
            account_key: reading.map(|r| r.account_key.clone()).unwrap_or_default(),
            account_key_aliases: reading.map(|r| r.account_key_aliases.clone()).unwrap_or_default(),
            account_name: name,
            fingerprint: "legacy".into(),
            source: "environment",
            ..Default::default()
        })
    }

    /// `claudeWebCookieConfigured`: a saved Web account, a fixed-lane cookie
    /// not yet moved into the list, or the environment's.
    pub(in super::super) fn claude_web_configured(&self) -> bool {
        let limits = &self.settings_panel.limits;
        limits.presence.get("claudeWebCookie").copied().unwrap_or(false)
            || credential_env_present(ID, "claudeWebCookie")
            || limits.panels.slots.get(ID).is_some_and(|p| !p.slots.is_empty())
    }

    /// `#claudeWebOrganizationRow`: hidden until organizations are known.
    pub(super) fn claude_organization_row(
        &self,
        selects: &std::collections::HashMap<String, String>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let choices = &self.settings_panel.limits.claude_choices;
        if choices.is_empty() {
            return None;
        }
        let selected = selects.get("claudeWebOrganizationId").cloned().unwrap_or_default();
        let value = if choices.iter().any(|c| c.id == selected) {
            selected
        } else if selected.is_empty() && choices.len() == 1 {
            choices[0].id.clone()
        } else {
            String::new()
        };
        let mut options: Vec<(String, SharedString)> = vec![(String::new(), t("settings.claude.organizationChoose"))];
        options.extend(choices.iter().map(|c| (c.id.clone(), choice_label(c))));
        let pick: PickFn = std::rc::Rc::new(move |this, value, _, cx| {
            if let Some(editor) = this.settings_panel.limits.panels.slots.get_mut(ID).and_then(|p| p.editor.as_mut()) {
                editor.selects.insert("claudeWebOrganizationId".into(), value.to_string());
            }
            cx.notify();
        });
        Some(self.editor_row(
            t("settings.claude.organization"),
            dyn_select(self, "limit-slot-field-claude-claudeWebOrganizationId".into(), &value, options, pick, cx),
        ))
    }

    /// `saveAccount(values)` (`managedAccounts.js:93–103`) over
    /// `saveCredential` (`credentialCommands.js:107–231`).
    pub(super) fn submit_claude_editor(&mut self, as_new: bool, cx: &mut Context<Self>) {
        let Some(editor) = self.settings_panel.limits.panels.slots.get_mut(ID).and_then(|p| p.editor.as_mut()) else {
            return;
        };
        editor.verdict = None;
        editor.different = false;
        let raw = editor.inputs.get("claudeWebCookie").map(|i| i.read(cx).value().to_string()).unwrap_or_default();
        let mut selection = editor.selects.get("claudeWebOrganizationId").cloned().unwrap_or_default();
        let replacing = if as_new { None } else { editor.replacing.clone() };
        let label = editor.name.read(cx).value().trim().to_string();
        let choices_now = self.settings_panel.limits.claude_choices.clone();
        if selection.is_empty() && choices_now.len() == 1 {
            selection = choices_now[0].id.clone();
        }
        let activate = !self.enabled_limit_ids().contains(&ID);
        let mut base = self.settings.limits_config().settings;
        for key in ["claudeAccountSlots", "claudeManagedAccounts", "claudeAmbientAccounts"] {
            base.remove(key);
        }
        self.settings_panel.limits.panels.slots.entry(ID).or_default().busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (outcome, choices) = cx
                .background_executor()
                .spawn(async move {
                    let mut choices: Vec<OrganizationChoice> = Vec::new();
                    let Ok(normalized) = tm_limits::accounts::normalize_account_field("claudeWebCookie", &raw) else {
                        return (Outcome::InvalidFormat, choices);
                    };
                    let mut cookie = normalized.trim().to_string();
                    if cookie.is_empty() {
                        let blank = raw.trim().is_empty();
                        return (if blank { Outcome::Required } else { Outcome::InvalidFormat }, choices);
                    }
                    // `discover`: the organizations this session reaches.
                    let renewed = std::cell::RefCell::new(String::new());
                    let ctx = store::probe_context();
                    let on_renewed = |_: &str, next: &str| {
                        *renewed.borrow_mut() = next.to_string();
                        true
                    };
                    match tm_limits::providers::claude::list_claude_web_organizations(&ctx, &cookie, &on_renewed) {
                        Err(e) if !credential_verdict(e.provider_status().as_str()).saves() => {
                            return (Outcome::Rejected, choices);
                        }
                        Err(_) => {}
                        Ok(found) => choices = found,
                    }
                    if !choices.is_empty() {
                        if choices.len() == 1 && selection.is_empty() {
                            selection = choices[0].id.clone();
                        }
                        if !choices.iter().any(|c| c.id == selection) {
                            return (Outcome::SelectionRequired, choices);
                        }
                    }
                    let renewed = renewed.into_inner();
                    if !renewed.is_empty() {
                        cookie =
                            tm_limits::accounts::normalize_account_field("claudeWebCookie", &renewed).unwrap_or(cookie);
                    }
                    // The Web check of this session alone (the fixed lane's
                    // scope keeps the local OAuth / CLI lane out of it).
                    let Some(provider) = super::limits_registry().get(ID) else { return (Outcome::Failed, choices) };
                    let mut settings = base;
                    settings.insert("claudeWebCookie".into(), Value::String(cookie.clone()));
                    settings.insert("claudeWebOrganizationId".into(), Value::String(selection.clone()));
                    let scope = tm_core::limits::scope::RefreshScope {
                        provider: ID.into(),
                        account_id: "legacy".into(),
                        ..Default::default()
                    };
                    let (status, identity) = match store::probe_rows(provider, settings, Some(scope)) {
                        Ok(rows) => web_probe(&rows),
                        Err(e) => (e.provider_status().as_str().to_string(), store::ClaudeIdentity::default()),
                    };
                    if !credential_verdict(&status).saves() {
                        return (Outcome::Rejected, choices);
                    }
                    let Some(store_handle) = crate::views::limits::credential_store() else {
                        return (Outcome::Failed, choices);
                    };
                    let records = store::read_slots(store_handle, ID);
                    let next = match store::upsert_claude_slot(
                        records,
                        &cookie,
                        &selection,
                        &identity,
                        replacing.as_deref(),
                        &label,
                    ) {
                        Ok((next, _)) => next,
                        Err(store::SaveRefusal::SlotLimit) => return (Outcome::SlotLimit, choices),
                        Err(_) => return (Outcome::Failed, choices),
                    };
                    if store::write_slots(store_handle, ID, next.clone()).is_err() {
                        return (Outcome::Failed, choices);
                    }
                    let decl = provider.declaration();
                    let outcome = Outcome::Saved {
                        slots: store::public_slots(decl, &next),
                        redacted: store::redacted_records(decl, &next),
                        status,
                    };
                    (outcome, choices)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let label = tm_core::limits::catalog::provider_settings_label(ID).to_string();
                let message = |kind: &str, fallback: &str| {
                    let key = form(ID).and_then(|f| f["messages"][kind].as_str()).unwrap_or(fallback).to_string();
                    t_with(&key, &[("provider", &label)])
                };
                if !choices.is_empty() {
                    this.settings_panel.limits.claude_choices = choices;
                }
                let verdict = match outcome {
                    Outcome::Saved { slots, redacted, status } => {
                        this.apply_slots(ID, slots, redacted);
                        let panel = this.settings_panel.limits.panels.slots.entry(ID).or_default();
                        panel.busy = false;
                        panel.editor = None;
                        // `indeterminate`: saved; the next reading confirms it.
                        panel.message = (credential_verdict(&status) == CredentialVerdict::Indeterminate).then(|| {
                            let throttled = status == "rateLimited" || status == "sourceRateLimited";
                            t_with(
                                if throttled {
                                    "settings.common.credentialSavedRateLimited"
                                } else {
                                    "settings.common.credentialSavedUnconfirmed"
                                },
                                &[("provider", &label)],
                            )
                        });
                        this.settings_panel.limits.claude_choices.clear();
                        if activate || !this.settings.limits_enabled {
                            this.activate_limit_provider(ID);
                        }
                        this.reconfigure_limits();
                        this.refresh_limit_provider(ID, "credential-save");
                        cx.notify();
                        return;
                    }
                    Outcome::SelectionRequired => t("settings.claude.organizationRequired"),
                    Outcome::Required => message("required", "settings.common.credentialRequired"),
                    Outcome::InvalidFormat => message("invalidFormat", "settings.common.credentialInvalidFormat"),
                    Outcome::Rejected => message("rejected", "settings.common.credentialRejected"),
                    Outcome::SlotLimit => t_with(
                        "settings.slots.slotLimit",
                        &[("limit", &tm_limits::account_slots::MAX_ACCOUNT_SLOTS.to_string())],
                    ),
                    Outcome::Failed => {
                        t("settings.claude.saveFailed").replace("{message}", &t("settings.common.error")).into()
                    }
                };
                let panel = this.settings_panel.limits.panels.slots.entry(ID).or_default();
                panel.busy = false;
                if let Some(editor) = panel.editor.as_mut() {
                    editor.verdict = Some(verdict);
                }
                cx.notify();
            });
        })
        .detach();
    }
}
