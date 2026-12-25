//! The per-provider options under a Limits provider row (upstream
//! `renderLimitProviderCheckboxesNow`, `app.js:14209–15120`): the connection
//! card (`limits/connectionPresentation.js`, with Antigravity's quota-source
//! picker and confirmation, `antigravityConnectionControls`), the automatic
//! account list (`limits/automaticAccountList.js`), the visible usage items
//! checklist (`limitProviderUsageItemsList`), the provider settings list
//! (`LIMIT_PROVIDER_SETTINGS`), and the reading-devices indicator a disabled
//! row shows (`disabledLimitReadingDevices`).

use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;
use tm_core::limits::{LimitProvider, LimitStatus};
use tm_limits::accounts::{AccountSource, SourceKind, SourceRelation};

use super::super::controls::{item_desc, item_title, settings_item, switch};
use super::limits_registry;
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::settings::limits as keys;
use crate::theme::{self, alpha};

/// `MAX_LIMIT_READING_DEVICE_ICONS`.
const MAX_READING_DEVICE_ICONS: usize = 3;

/// One `LIMIT_PROVIDER_SETTINGS` entry.
struct ProviderSetting {
    key: &'static str,
    title: &'static str,
    desc: &'static str,
    /// `requiresConfiguredKey`: available only with this credential stored.
    requires: Option<&'static str>,
    /// Runs another tool's CLI: this app's opt-in (default off, rs key).
    rs_opt_in: bool,
}

/// `LIMIT_PROVIDER_SETTINGS` (`app.js:14883`). Claude's CLI fallback uses
/// this app's own opt-in key, default off (user decision 2026-12-23); the
/// Codex app-server fallback is the rewrite's matching opt-in.
fn provider_settings(id: &str) -> Vec<ProviderSetting> {
    let row = |key, title, desc| ProviderSetting { key, title, desc, requires: None, rs_opt_in: false };
    match id {
        "claude" => vec![
            ProviderSetting {
                requires: Some("claudeWebCookie"),
                ..row(
                    "claudePrepaidBalanceEnabled",
                    "settings.limits.prepaidBalance",
                    "settings.limits.prepaidBalanceDesc",
                )
            },
            ProviderSetting {
                rs_opt_in: true,
                ..row(
                    tm_limits::providers::claude::ALLOW_CLI_FALLBACK_SETTING,
                    "settings.limits.claudeCliFallback",
                    "settings.limits.rsClaudeCliFallbackNote",
                )
            },
        ],
        "codex" => vec![
            row(
                "codexResetForecastEnabled",
                "settings.limits.codexResetForecast",
                "settings.limits.codexResetForecastDesc",
            ),
            ProviderSetting {
                rs_opt_in: true,
                ..row(
                    tm_limits::providers::codex::ALLOW_APP_SERVER_SETTING,
                    "settings.limits.rsCodexAppServerFallback",
                    "settings.limits.rsCodexAppServerFallbackNote",
                )
            },
        ],
        "workbuddy" => vec![row(
            "workbuddyQuotaTotalEnabled",
            "settings.workbuddy.showQuotaTotal",
            "settings.workbuddy.showQuotaTotalDesc",
        )],
        "opencode" => vec![row(
            "opencodeLocalLimitsEnabled",
            "settings.limits.opencodeLocalLimits",
            "settings.limits.opencodeLocalLimitsDesc",
        )],
        _ => Vec::new(),
    }
}

/// Whether a provider has a `LIMIT_PROVIDER_SETTINGS` list.
pub(super) fn has_provider_settings(id: &str) -> bool {
    !provider_settings(id).is_empty()
}

/// A row of the usage-items checklist (`limitProviderUsageItemRows`).
pub(super) struct UsageRow {
    pub id: String,
    pub label: String,
    pub hidden: bool,
    /// Whether the records still draw it.
    pub available: bool,
}

/// One device in the reading-devices indicator.
struct ReadingDevice {
    local: bool,
    name: String,
    icon: &'static str,
}

/// `settings.limits.sources.<kind>`.
pub(super) fn source_label_key(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Cli => "settings.limits.sources.cli",
        SourceKind::Desktop => "settings.limits.sources.desktop",
        SourceKind::Web => "settings.limits.sources.web",
        SourceKind::ApiKey => "settings.limits.sources.apiKey",
        SourceKind::Env => "settings.limits.sources.env",
        SourceKind::File => "settings.limits.sources.file",
        SourceKind::OAuth => "settings.limits.sources.oauth",
    }
}

/// `.connection-source-item[data-kind]` icons.
pub(super) fn source_icon(kind: SourceKind) -> SharedString {
    match kind {
        SourceKind::Cli => ui_icon("sources", "terminal"),
        SourceKind::Desktop => ui_icon("sources", "monitor"),
        SourceKind::Web => ui_icon("sources", "globe"),
        SourceKind::ApiKey => ui_icon("actions", "key"),
        SourceKind::Env => ui_icon("sources", "variable"),
        SourceKind::File => ui_icon("sources", "file"),
        SourceKind::OAuth => ui_icon("sources", "lock"),
    }
}

fn is_manual(kind: SourceKind) -> bool {
    matches!(kind, SourceKind::ApiKey | SourceKind::Web)
}

/// Whether a provider reads a local login (`cli` / `desktop` / `oauth` /
/// `file` sources): the "Auto detect" pill and the automatic account list.
pub(super) fn has_automatic_source(sources: &[AccountSource]) -> bool {
    sources
        .iter()
        .any(|s| matches!(s.kind, SourceKind::Cli | SourceKind::Desktop | SourceKind::OAuth | SourceKind::File))
}

/// `accountsFromReadings` (`limits/automaticAccountList.js:17–60`): the
/// readings that name an account (or answer ok), one per account key (a
/// fresh reading wins), minus `represented` keys; Claude keeps only its
/// OAuth / CLI lanes (line 22).
pub(super) fn accounts_from_readings<'a>(
    id: &str,
    readings: &[&'a LimitProvider],
    represented: &[String],
) -> Vec<&'a LimitProvider> {
    let mut keyed: Vec<&LimitProvider> = Vec::new();
    for row in readings.iter().copied().filter(|r| {
        r.provider == id
            && r.status != LimitStatus::NotConfigured
            && !represented.contains(&r.account_key)
            && (!r.account_key.is_empty() || r.status == LimitStatus::Ok)
            && (id != "claude" || matches!(r.source.as_str(), "oauth" | "cli"))
    }) {
        if row.account_key.is_empty() {
            keyed.push(row);
            continue;
        }
        match keyed.iter().position(|k| k.account_key == row.account_key) {
            Some(i) if keyed[i].stale && !row.stale => keyed[i] = row,
            Some(_) => {}
            None => keyed.push(row),
        }
    }
    keyed
}

/// Whether a provider's options list the accounts read from local logins:
/// the standalone automatic list (no account group or form, A:14465–14481),
/// a saved-accounts panel (its environment / discovered rows), or an owner
/// that lists them itself (Claude `claudeAutomaticAccounts`, claude.js:109;
/// OpenCode's detected account, opencode.js:367; MiMo Desktop, mimo.js:29).
/// MiniMax lists only its API keys (`rows.filter(row => row.source ===
/// 'api')`, minimax.js:30).
pub(super) fn automatic_list_shown(id: &str) -> bool {
    use super::slots::{PanelKind, panel_kind};
    let Some(decl) = limits_registry().get(id).map(|p| p.declaration()) else { return false };
    match panel_kind(id) {
        Some(PanelKind::Slots | PanelKind::Opencode | PanelKind::Mimo) => true,
        Some(PanelKind::Minimax | PanelKind::Thirdparty | PanelKind::Cursor) => false,
        None => has_automatic_source(&decl.sources),
    }
}

/// `isFresh`.
fn is_fresh(reading: &LimitProvider) -> bool {
    reading.status == LimitStatus::Ok && !reading.stale
}

/// `sourceForReading`: the declared source a reading came through.
pub(super) fn source_for_reading<'a>(
    sources: &'a [AccountSource],
    reading: &LimitProvider,
) -> Option<&'a AccountSource> {
    if sources.len() == 1 {
        return sources.first();
    }
    let detail = reading.source_detail.trim().to_lowercase();
    let source = reading.source.trim().to_lowercase();
    if detail.is_empty() && source.is_empty() {
        return None;
    }
    // Copilot's pasted and environment tokens report `api` for its `oauth` lane.
    let source = if source == "api" && reading.provider == "copilot" { "oauth".to_string() } else { source };
    let declared = sources.iter().find(|s| s.id == source);
    if source == "rpc" && declared.is_some_and(|d| d.kind == SourceKind::Desktop) {
        return declared;
    }
    (!detail.is_empty()).then(|| sources.iter().find(|s| s.id == detail)).flatten().or(declared)
}

/// `antigravityQuotaSourceNeedsConfirmation`.
pub(super) fn antigravity_needs_confirmation(current: &str, next: &str) -> bool {
    if next == current || next == "cli" {
        return false;
    }
    if current == "oauth" && next == "auto" {
        return false;
    }
    next == "auto" || next == "oauth"
}

/// A plain button (`.settings-actions button`).
pub(super) fn action_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id.into())
        .test_support()
        .flex_none()
        .px(px(9.))
        .py(px(4.))
        .border_1()
        .border_color(theme::line())
        .rounded(px(6.))
        .text_size(theme::ts(10.))
        .text_color(theme::text())
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .cursor_pointer()
        .hover(|s| s.border_color(theme::line_strong()))
        .child(label.into())
}

impl TokenMonitor {
    /// A limits setting with its upstream default.
    pub(crate) fn limit_flag(&self, key: &str) -> bool {
        keys::flag(&self.settings.limits_provider_settings, key)
    }

    /// Save one limits setting by its upstream key; the Limits surfaces
    /// re-read it, and `reconfigure` pushes it to the runtime.
    pub(crate) fn set_limit_setting(&mut self, key: &str, value: Value, reconfigure: bool, cx: &mut Context<Self>) {
        self.settings.limits_provider_settings.insert(key.to_string(), value.clone());
        self.save_settings();
        self.limits.prefs = self.limits.prefs.with(key, Some(value));
        if reconfigure {
            self.reconfigure_limits();
        }
        cx.notify();
    }

    /// This device's readings of a provider (`strictLocalProviderStatuses`).
    pub(super) fn local_limit_readings(&self, id: &str) -> Vec<&LimitProvider> {
        self.limits.summary.providers.iter().filter(|p| p.provider == id).collect()
    }

    /// `.limit-provider-settings-list`.
    pub(super) fn render_limit_provider_settings_list(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let settings = provider_settings(id);
        if settings.is_empty() {
            return None;
        }
        let presence = &self.settings_panel.limits.presence;
        let rows = settings.into_iter().enumerate().map(|(index, setting)| {
            let available = setting.requires.is_none_or(|key| {
                if key == "claudeWebCookie" {
                    self.claude_web_configured()
                } else {
                    presence.get(key).copied().unwrap_or(false)
                }
            });
            let stored = if setting.rs_opt_in {
                self.settings.limits_provider_settings.get(setting.key).and_then(Value::as_bool).unwrap_or(false)
            } else {
                self.limit_flag(setting.key)
            };
            let on = available && stored;
            let key = setting.key;
            let control =
                switch(SharedString::from(format!("limit-setting-{id}-{key}")), on, !available).when(available, |el| {
                    el.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_limit_setting(key, Value::Bool(!on), true, cx);
                        if key == "codexResetForecastEnabled" {
                            this.maybe_fetch_codex_forecast(cx);
                        }
                    }))
                });
            // Only WorkBuddy's quota-total row carries a reset (`canReset`).
            let reset: Option<(&'static str, super::super::controls::OnAct)> =
                (key == "workbuddyQuotaTotalEnabled" && stored).then_some((
                    "reset-workbuddy-quota-total",
                    (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                        this.set_limit_setting("workbuddyQuotaTotalEnabled", Value::Bool(false), true, cx)
                    }) as super::super::controls::OnAct,
                ));
            div()
                .flex()
                .flex_col()
                .when(!available, |el| el.opacity(0.55))
                .child(settings_item(item_title(t(setting.title), reset, cx), control, index > 0))
                .child(item_desc(t(setting.desc)))
                .into_any_element()
        });
        Some(div().flex().flex_col().children(rows).into_any_element())
    }

    /// `limitProviderUsageItemRows`: what the provider's card draws (an
    /// unfiltered render of its records), plus hidden items it no longer
    /// draws, marked unavailable.
    pub(super) fn limit_usage_item_rows(&self, id: &str) -> Vec<UsageRow> {
        use crate::views::limits::nodes::{Body, Ctx, Item};
        let prefs = &self.limits.prefs;
        let ctx = Ctx {
            prefs,
            used: self.settings.show_limit_used,
            now: tm_core::limits::util::now_ms(),
            show_codex_forecast: false,
        };
        fn collect(items: &[Item], out: &mut Vec<(String, String)>) {
            for item in items {
                if let Some((id, label)) = &item.usage
                    && !out.iter().any(|(i, _)| i == id)
                {
                    out.push((id.clone(), label.clone()));
                }
                if let Body::Group { items, .. } = &item.body {
                    collect(items, out);
                }
            }
        }
        let mut drawn: Vec<(String, String)> = Vec::new();
        for record in self.displayed_limits().providers.iter().filter(|p| p.provider == id) {
            let windows = crate::views::limits::owners::render_windows(&ctx, record, true);
            collect(&windows.items, &mut drawn);
            for (item, label) in crate::views::limits::owners::extra_usage_items(record) {
                match drawn.iter_mut().find(|(i, _)| *i == item) {
                    Some(entry) => entry.1 = label,
                    None => drawn.push((item, label)),
                }
            }
        }
        let hidden = prefs.hidden_set(id);
        let fallback = |item: &str| tm_core::limits::usage_items::usage_item_fallback_label(id, item);
        let mut rows: Vec<UsageRow> = drawn
            .iter()
            .map(|(item, label)| UsageRow {
                id: item.clone(),
                label: if label.is_empty() { fallback(item) } else { label.clone() },
                hidden: hidden.contains(item),
                available: true,
            })
            .collect();
        for item in &hidden {
            if drawn.iter().any(|(i, _)| i == item) {
                continue;
            }
            let label = fallback(item);
            rows.push(UsageRow {
                id: item.clone(),
                label: if label.is_empty() { item.clone() } else { label },
                hidden: true,
                available: false,
            });
        }
        rows
    }

    /// `limitProviderUsageItemsList`.
    pub(super) fn render_limit_usage_items(
        &self,
        id: &'static str,
        rows: Vec<UsageRow>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let any_hidden = rows.iter().any(|r| r.hidden);
        let head = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(t("settings.limits.usageItems")))
            .when(any_hidden, |el| {
                el.child(
                    div()
                        .id(SharedString::from(format!("limit-usage-items-restore-{id}")))
                        .test_support()
                        .size(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_color(theme::muted())
                        .hover(|s| s.text_color(theme::text()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let next = tm_core::limits::usage_items::restore_usage_item_defaults(
                                &this.limits.prefs.hidden_items,
                                id,
                            );
                            this.commit_hidden_items(next, cx);
                        }))
                        .child(svg().path(ui_icon("actions", "undo-2")).size(px(10.)).text_color(theme::muted())),
                )
            });
        let list = rows.into_iter().map(|row| {
            let item = row.id.clone();
            let shown = !row.hidden;
            let text = if row.available {
                row.label.clone()
            } else {
                t_with("settings.limits.usageItemUnavailable", &[("item", &row.label)]).to_string()
            };
            div()
                .id(SharedString::from(format!("limit-usage-item-{id}-{}", row.id)))
                .test_support()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_h(px(28.))
                .min_w_0()
                .text_size(theme::ts(11.))
                .text_color(if row.available { theme::text() } else { theme::muted() })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let next = tm_core::limits::usage_items::set_usage_item_hidden(
                        &this.limits.prefs.hidden_items,
                        id,
                        &item,
                        shown,
                    );
                    this.commit_hidden_items(next, cx);
                }))
                .child(checkbox(shown))
                .child(div().min_w_0().truncate().child(text))
        });
        div().flex().flex_col().gap(px(4.)).child(head).child(div().flex().flex_col().children(list)).into_any_element()
    }

    /// `commitLimitProviderHiddenItems`.
    fn commit_hidden_items(&mut self, next: tm_core::limits::usage_items::HiddenItems, cx: &mut Context<Self>) {
        let value = serde_json::to_value(&next).unwrap_or(Value::Object(Default::default()));
        self.set_limit_setting("limitProviderHiddenItems", value, false, cx);
    }

    /// `limitProviderConnectionDetail` → `createConnectionCard`.
    pub(super) fn render_limit_connection_card(&self, id: &'static str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let registry = limits_registry();
        let decl = registry.get(id)?.declaration();
        let mut sources: Vec<AccountSource> = decl.sources.clone();
        if sources.is_empty() {
            return None;
        }
        let mut readings: Vec<&LimitProvider> =
            if self.enabled_limit_ids().contains(&id) { self.local_limit_readings(id) } else { Vec::new() };
        let antigravity_mode = (id == "antigravity").then(|| {
            keys::normalize_antigravity_quota_source(
                self.settings.limits_provider_settings.get(keys::ANTIGRAVITY_QUOTA_SOURCE),
            )
        });
        if let Some(mode) = antigravity_mode.filter(|m| *m != "auto") {
            sources.retain(|s| s.id == mode);
            readings.retain(|r| r.source == mode);
        }
        let alternatives: Vec<&AccountSource> =
            sources.iter().filter(|s| s.relation != SourceRelation::Complement).collect();
        let complements: Vec<&AccountSource> =
            sources.iter().filter(|s| s.relation == SourceRelation::Complement).collect();
        let manual: Vec<&AccountSource> = sources.iter().filter(|s| is_manual(s.kind)).collect();
        let primary = manual
            .iter()
            .find(|s| s.kind == SourceKind::ApiKey)
            .copied()
            .or_else(|| (sources.len() == 1).then(|| manual.first().copied()).flatten());
        let automatic = primary.is_none() || alternatives.len() > 1 || sources.iter().any(|s| !is_manual(s.kind));
        let mixed = automatic && !complements.is_empty() && alternatives.len() <= 1;
        let summary = if mixed {
            "settings.limits.sources.mixedSummary"
        } else if automatic {
            if alternatives.len() > 1 {
                "settings.limits.sources.auto"
            } else {
                "settings.limits.sources.detectSummary"
            }
        } else if primary.is_some_and(|p| p.kind == SourceKind::ApiKey) {
            "settings.limits.sources.manualApi"
        } else {
            "settings.limits.sources.manualWeb"
        };
        let fresh: Vec<&&LimitProvider> = readings.iter().filter(|r| is_fresh(r)).collect();
        let live: Vec<&'static str> =
            fresh.iter().filter_map(|r| source_for_reading(&sources, r).map(|s| s.id)).collect();
        let idle = fresh.is_empty() && live.is_empty();
        let ordered: Vec<&AccountSource> = alternatives.iter().chain(complements.iter()).copied().collect();
        let list = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_x(px(5.))
            .gap_y(px(2.))
            .text_size(theme::ts(10.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if idle { theme::muted() } else { theme::readable_muted() })
            .children(ordered.iter().enumerate().map(|(index, source)| {
                let is_live = live.contains(&source.id);
                let color = if is_live {
                    theme::accent()
                } else if live.is_empty() {
                    if idle { theme::muted() } else { theme::readable_muted() }
                } else {
                    theme::muted()
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .when(index > 0, |el| {
                        el.child(div().opacity(0.45).child(if source.relation == SourceRelation::Complement {
                            "+"
                        } else {
                            "›"
                        }))
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .text_color(color)
                            .when(!live.is_empty() && !is_live, |el| el.opacity(0.72))
                            .child(svg().path(source_icon(source.kind)).size(px(11.)).flex_none().text_color(color))
                            .when(live.is_empty() || is_live, |el| el.child(t(source_label_key(source.kind)))),
                    )
            }));
        let copy = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .text_size(theme::ts(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .line_height(relative(1.4))
                    .text_color(theme::text())
                    .child(t("settings.limits.connection.title")),
            )
            .map(|el| match antigravity_mode {
                Some(mode) => el.child(div().mt(px(6.)).child(self.render_antigravity_source_select(mode, cx))),
                None => el.child(
                    div()
                        .mt(px(3.))
                        .text_size(theme::ts(9.5))
                        .line_height(relative(1.4))
                        .text_color(theme::muted())
                        .child(t(summary)),
                ),
            });
        let notice = antigravity_mode.and_then(|_| self.render_antigravity_confirm(cx));
        Some(
            div()
                .id(SharedString::from(format!("limit-connection-{id}")))
                .px(px(12.))
                .py(px(9.))
                .border_1()
                .border_color(theme::line())
                .rounded(px(12.))
                .bg(alpha(theme::overlay_rgb(), 0.025))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(copy)
                        .child(div().flex().flex_col().items_end().gap(px(3.)).min_w_0().child(list)),
                )
                .children(notice)
                .into_any_element(),
        )
    }

    /// `#antigravityQuotaSourceSelect`.
    fn render_antigravity_source_select(&self, current: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let options = ["cli", "auto", "oauth"]
            .into_iter()
            .map(|value| {
                super::super::controls::SelectOption::new(
                    value,
                    t(&format!("settings.limits.antigravityQuotaSource.{value}")),
                )
                .described(t(&format!("settings.limits.antigravityQuotaSource.{value}Desc")))
            })
            .collect();
        self.render_select(
            "antigravity-quota-source",
            current,
            options,
            |this, value, _, cx| this.pick_antigravity_source(value, cx),
            cx,
        )
        .into_any_element()
    }

    fn pick_antigravity_source(&mut self, next: &str, cx: &mut Context<Self>) {
        let current = keys::normalize_antigravity_quota_source(
            self.settings.limits_provider_settings.get(keys::ANTIGRAVITY_QUOTA_SOURCE),
        );
        let next = keys::normalize_antigravity_quota_source(Some(&Value::String(next.into())));
        if antigravity_needs_confirmation(current, next) {
            self.settings_panel.limits.antigravity_pending = Some(next);
            cx.notify();
            return;
        }
        self.settings_panel.limits.antigravity_pending = None;
        self.set_antigravity_source(next, cx);
    }

    fn set_antigravity_source(&mut self, value: &'static str, cx: &mut Context<Self>) {
        self.set_limit_setting(keys::ANTIGRAVITY_QUOTA_SOURCE, Value::String(value.into()), true, cx);
        self.refresh_limit_provider("antigravity", "settings");
    }

    /// `.limit-provider-confirm-notice`.
    fn render_antigravity_confirm(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pending = self.settings_panel.limits.antigravity_pending?;
        let message = if pending == "oauth" {
            "settings.limits.antigravityQuotaSource.confirmOauth"
        } else {
            "settings.limits.antigravityQuotaSource.confirmAuto"
        };
        Some(
            div()
                .mt(px(10.))
                .px(px(10.))
                .py(px(8.))
                .border_1()
                .border_color(rgba(0xffb02e52))
                .rounded(px(8.))
                .bg(rgba(0xffb02e14))
                .child(
                    div()
                        .mb(px(8.))
                        .text_size(theme::ts(10.))
                        .line_height(relative(1.45))
                        .text_color(theme::text())
                        .child(t(message)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(
                            action_button(
                                "antigravity-quota-source-confirm",
                                t("settings.limits.antigravityQuotaSource.confirmAction"),
                            )
                            .border_color(alpha(theme::accent_rgb(), 0.4))
                            .text_color(theme::accent())
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if this.settings_panel.limits.antigravity_pending == Some(pending) {
                                    this.settings_panel.limits.antigravity_pending = None;
                                    this.set_antigravity_source(pending, cx);
                                }
                            })),
                        )
                        .child(action_button("antigravity-quota-source-cancel", t("settings.common.cancel")).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.settings_panel.limits.antigravity_pending = None;
                                cx.notify();
                            }),
                        )),
                )
                .into_any_element(),
        )
    }

    /// `disabledLimitReadingDevices` for one provider: this device when it
    /// has a fresh reading, then synced devices that do.
    fn limit_reading_devices(&self, id: &str) -> Vec<ReadingDevice> {
        let fresh = |rows: &[Value]| {
            rows.iter().any(|r| {
                r["provider"].as_str() == Some(id)
                    && r["status"].as_str() == Some("ok")
                    && r["stale"] != Value::Bool(true)
            })
        };
        let local_id = self.settings.device_id.clone().unwrap_or_default();
        let icon_for = |device_id: &str, detected: &str| -> &'static str {
            let saved = self.settings.sync.device_icon_override(device_id);
            let kind = if saved == "auto" || saved.is_empty() { detected } else { saved };
            tm_core::device::DeviceKind::normalize(kind).icon_path()
        };
        let mut out = Vec::new();
        // A model list is no account a device reads.
        if tm_core::limits::catalog::is_model_list(id) {
            return out;
        }
        if self.limits.summary.providers.iter().any(|p| p.provider == id && is_fresh(p)) {
            out.push(ReadingDevice {
                local: true,
                name: t("settings.sync.panel.thisDevice").to_string(),
                icon: icon_for(&local_id, "desktop"),
            });
        }
        if !local_id.is_empty() {
            let mut remote: Vec<ReadingDevice> = Vec::new();
            for device in self.sync.device_rows() {
                let device_id = device["deviceId"].as_str().unwrap_or("").trim();
                if device_id.is_empty() || device_id == local_id {
                    continue;
                }
                let rows = device["limits"]["providers"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                if fresh(rows) {
                    remote.push(ReadingDevice {
                        local: false,
                        name: crate::live_rate::tracker::device_label(device),
                        icon: icon_for(device_id, device["deviceKind"].as_str().unwrap_or("desktop")),
                    });
                }
            }
            remote.sort_by(|a, b| a.name.cmp(&b.name));
            out.extend(remote);
        }
        out.sort_by_key(|d| !d.local);
        out
    }

    /// `#limitProviderReadingDevices-<id>`: up to three device icons and a
    /// `+n` overflow; the hover lists "Readings available" and each device.
    pub(super) fn render_limit_reading_devices(&self, id: &'static str) -> Option<AnyElement> {
        let devices = self.limit_reading_devices(id);
        if devices.is_empty() {
            return None;
        }
        let overflow = devices.len().saturating_sub(MAX_READING_DEVICE_ICONS);
        use crate::views::limits::nodes::Entry;
        let entries: Vec<Entry> = std::iter::once(Entry::Full {
            text: t("settings.limits.readingsFrom").to_string(),
            caption: true,
            heading: false,
            separated: false,
        })
        .chain(devices.iter().map(|d| Entry::full(d.name.clone())))
        .collect();
        let trigger =
            div()
                .id(SharedString::from(format!("limit-provider-reading-devices-{id}")))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(3.))
                .text_color(theme::muted())
                .hover(|s| s.text_color(theme::text()))
                .children(devices.iter().take(MAX_READING_DEVICE_ICONS).map(|d| {
                    svg().path(SharedString::from(d.icon)).size(px(11.)).flex_none().text_color(theme::muted())
                }))
                .when(overflow > 0, |el| {
                    el.child(div().text_size(theme::ts(9.)).line_height(relative(1.)).child(format!("+{overflow}")))
                });
        Some(crate::views::limits::render::with_tooltip(trigger, entries, None, false).into_any_element())
    }

    /// `TokenMonitorAutomaticAccountList` (`accountsFromReadings`): the
    /// accounts this device reads from local logins, read-only rows with
    /// their status and the lane they came through.
    pub(super) fn render_automatic_accounts(&self, id: &'static str) -> Option<AnyElement> {
        let rows = self.automatic_account_rows(id, &[]);
        (!rows.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .border_1()
                .border_color(alpha(theme::line_rgb(), 0.13))
                .rounded(px(8.))
                .children(rows)
                .into_any_element()
        })
    }

    /// `accountsFromReadings` over this device's readings.
    pub(super) fn automatic_accounts(&self, id: &str, represented: &[String]) -> Vec<&LimitProvider> {
        accounts_from_readings(id, &self.local_limit_readings(id), represented)
    }

    /// `summary()` of an automatic list: `(linked, total)`.
    pub(super) fn automatic_summary(&self, id: &str, represented: &[String]) -> (usize, usize) {
        let rows = self.automatic_accounts(id, represented);
        let linked = rows.iter().filter(|r| r.status == LimitStatus::Ok && !r.stale).count();
        (linked, rows.len())
    }

    /// The automatic rows, minus readings a saved account owns
    /// (`represented`).
    pub(super) fn automatic_account_rows(&self, id: &'static str, represented: &[String]) -> Vec<AnyElement> {
        let Some(decl) = limits_registry().get(id).map(|p| p.declaration()) else { return Vec::new() };
        let label = tm_core::limits::catalog::provider_settings_label(id).to_string();
        let keyed = self.automatic_accounts(id, represented);
        let mask = self.limits.prefs.mask_emails;
        let rows = keyed.into_iter().enumerate().map(|(index, row)| {
            let name = if !row.account_email.is_empty() && !row.account_key.is_empty() {
                if mask {
                    crate::views::limits::present::mask_email_address(&row.account_email)
                } else {
                    row.account_email.clone()
                }
            } else if !row.account_name.is_empty() {
                row.account_name.clone()
            } else {
                label.clone()
            };
            let source = if row.source_detail == "unknown" {
                String::new()
            } else {
                let found = if row.source_detail == "app" {
                    decl.sources.iter().find(|s| s.kind == SourceKind::Desktop)
                } else {
                    decl.sources
                        .iter()
                        .find(|s| s.id == row.source_detail)
                        .or_else(|| decl.sources.iter().find(|s| s.id == row.source))
                };
                found.map(|s| t(source_label_key(s.kind)).to_string()).unwrap_or_default()
            };
            let (status, tone) = slot_status(row, true);
            account_row(
                SharedString::from(format!("limit-automatic-{id}-{index}")),
                found_icon(decl, row),
                name,
                source,
                status,
                tone,
            )
        });
        rows.collect()
    }
}

fn found_icon(decl: &tm_limits::accounts::AccountDeclaration, row: &LimitProvider) -> Option<SharedString> {
    source_for_reading(&decl.sources, row).map(|s| source_icon(s.kind))
}

/// `accountStatus` for a reading: the status words and their tone.
pub(super) fn slot_status(reading: &LimitProvider, enabled: bool) -> (SharedString, Rgba) {
    if !enabled {
        return (t("settings.slots.paused"), theme::muted());
    }
    if reading.action_required == "keychainAccess" && !reading.stale {
        return (t("settings.limits.status.rsKeychainAccess"), theme::yellow());
    }
    match reading.status {
        LimitStatus::Disabled => (t("settings.limits.status.disabled"), theme::muted()),
        LimitStatus::Unauthorized => (t("settings.limits.status.signInAgain"), theme::red()),
        LimitStatus::RateLimited => (t("settings.limits.status.limited"), theme::yellow()),
        LimitStatus::SourceRateLimited => (t("settings.limits.status.usageApiLimited"), theme::yellow()),
        _ if reading.stale => (t("settings.slots.stale"), theme::yellow()),
        LimitStatus::Ok => (t("settings.slots.connected"), theme::success()),
        _ => (t("settings.slots.unavailable"), theme::muted()),
    }
}

/// The status icon beside `.slot-status` words.
pub(super) fn status_icon(status: &str) -> Option<SharedString> {
    let connected = t("settings.slots.connected");
    let paused = t("settings.slots.paused");
    let stale = t("settings.slots.stale");
    let checking = t("settings.slots.checking");
    Some(if status == connected.as_ref() {
        ui_icon("actions", "check")
    } else if status == paused.as_ref() {
        ui_icon("actions", "pause")
    } else if status == stale.as_ref() {
        ui_icon("actions", "clock")
    } else if status == checking.as_ref() {
        ui_icon("actions", "spinner")
    } else if status == t("settings.limits.status.disabled").as_ref() {
        ui_icon("actions", "circle-minus")
    } else {
        ui_icon("actions", "circle-exclamation-point")
    })
}

/// `.slot-row` without controls: source icon, name and secondary line,
/// status.
pub(super) fn account_row(
    id: SharedString,
    icon: Option<SharedString>,
    name: String,
    secondary: String,
    status: SharedString,
    tone: Rgba,
) -> AnyElement {
    div()
        .id(id)
        .test_support()
        .flex()
        .items_center()
        .gap(px(8.))
        .min_h(px(44.))
        .px(px(10.))
        .py(px(6.))
        .border_b_1()
        .border_color(theme::row_divider())
        .child(
            div()
                .w(px(20.))
                .flex_none()
                .flex()
                .justify_center()
                .children(icon.map(|path| svg().path(path).size(px(11.)).text_color(theme::muted()))),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(div().text_size(theme::ts(11.)).text_color(theme::text()).truncate().child(name))
                .when(!secondary.is_empty(), |el| {
                    el.child(div().text_size(theme::ts(9.5)).text_color(theme::muted()).truncate().child(secondary))
                }),
        )
        .child(status_cell(status, tone))
        .into_any_element()
}

/// `.slot-status`.
pub(super) fn status_cell(status: SharedString, tone: Rgba) -> Div {
    let icon = status_icon(&status);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .max_w(px(150.))
        .text_size(theme::ts(11.))
        .text_color(tone)
        .children(icon.map(|path| svg().path(path).size(px(12.)).flex_none().text_color(tone)))
        .child(div().min_w_0().truncate().child(status))
}

/// `.slot-status.slot-<status>`: the icon follows the status id, so a
/// connected row may show its lane ("CLI") beside the check.
pub(super) fn status_cell_id(status_id: &str, text: SharedString, tone: Rgba) -> Div {
    let icon = match status_id {
        "connected" => ui_icon("actions", "check"),
        "paused" => ui_icon("actions", "pause"),
        "stale" => ui_icon("actions", "clock"),
        "checking" => ui_icon("actions", "spinner"),
        "disabled" => ui_icon("actions", "circle-minus"),
        _ => ui_icon("actions", "circle-exclamation-point"),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .max_w(px(150.))
        .text_size(theme::ts(11.))
        .text_color(tone)
        .child(svg().path(icon).size(px(12.)).flex_none().text_color(tone))
        .child(div().min_w_0().truncate().child(text))
}

/// A checkbox glyph (`.client-checkbox > input`).
pub(super) fn checkbox(on: bool) -> Div {
    div()
        .size(px(13.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .border_1()
        .map(|el| {
            if on {
                el.border_color(alpha(theme::accent_rgb(), 0.7)).bg(alpha(theme::accent_rgb(), 0.88))
            } else {
                el.border_color(theme::line_strong())
            }
        })
        .when(on, |el| {
            el.child(svg().path(ui_icon("actions", "check")).size(px(10.)).text_color(rgb(theme::panel_rgb())))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every provider that reads a local login lists that account (or its
    /// owner deliberately does not: MiniMax, minimax.js:30).
    #[::core::prelude::v1::test]
    fn local_logins_produce_automatic_rows() {
        let expected = [
            "claude",
            "codex",
            "opencode",
            "hermes",
            "antigravity",
            "cline",
            "factory",
            "grok",
            "mimo",
            "muse",
            "zai",
            "kiro",
            "workbuddy",
            "volcengine",
            "trae",
            "alibaba",
            "manus",
            "hark",
        ];
        let registry = super::super::limits_registry();
        let mut automatic: Vec<&str> = Vec::new();
        for provider in registry.iter() {
            let decl = provider.declaration();
            let Some(lane) = decl.sources.iter().find(|s| {
                matches!(s.kind, SourceKind::Cli | SourceKind::Desktop | SourceKind::OAuth | SourceKind::File)
            }) else {
                continue;
            };
            let id = provider.id();
            if id == "minimax" {
                assert!(!automatic_list_shown(id), "minimax lists API keys only");
                continue;
            }
            automatic.push(id);
            assert!(automatic_list_shown(id), "{id}: automatic list hidden");
            let reading = tm_core::limits::model::normalize_limit_provider(&serde_json::json!({
                "provider": id, "status": "ok", "source": lane.id, "accountKey": format!("{id}-local"),
                "accountEmail": "me@example.com",
            }))
            .unwrap();
            let rows = accounts_from_readings(id, &[&reading], &[]);
            assert_eq!(rows.len(), 1, "{id}: no automatic row for its {} lane", lane.id);
            assert!(accounts_from_readings(id, &[&reading], &[format!("{id}-local")]).is_empty());
        }
        for id in expected {
            assert!(automatic.contains(&id), "{id} not auto-detected");
        }
        // Web / API-key-only providers have no local login to detect.
        for id in ["gemini", "qoder", "kimi", "deepseek", "openrouter"] {
            let decl = registry.get(id).unwrap().declaration();
            assert!(!has_automatic_source(&decl.sources), "{id}");
        }
        // Claude's Web lane is its saved session, not an automatic account.
        let web = tm_core::limits::model::normalize_limit_provider(&serde_json::json!({
            "provider": "claude", "status": "ok", "source": "web", "accountKey": "w",
        }))
        .unwrap();
        assert!(accounts_from_readings("claude", &[&web], &[]).is_empty());
    }

    /// The Copilot CLI's login is an automatic row through the CLI lane; a
    /// refused keychain read says so instead of asking to sign in again.
    #[::core::prelude::v1::test]
    fn copilot_cli_login_row() {
        let decl = limits_registry().get("copilot").unwrap().declaration();
        let reading = |value: Value| tm_core::limits::model::normalize_limit_provider(&value).unwrap();
        let cli = reading(serde_json::json!({
            "provider": "copilot", "status": "ok", "source": "cli", "accountKey": "k", "accountName": "octocat",
        }));
        assert_eq!(source_for_reading(&decl.sources, &cli).unwrap().kind, SourceKind::Cli);
        assert_eq!(accounts_from_readings("copilot", &[&cli], &[]).len(), 1);
        assert_eq!(slot_status(&cli, true).0, t("settings.slots.connected"));
        let denied = reading(serde_json::json!({
            "provider": "copilot", "status": "unauthorized", "source": "cli", "accountKey": "k",
            "actionRequired": "keychainAccess",
        }));
        assert_eq!(slot_status(&denied, true).0, t("settings.limits.status.rsKeychainAccess"));
        assert_eq!(
            crate::views::limits::present::provider_status_key(&denied, false).0,
            "settings.limits.status.rsKeychainAccess"
        );
        assert_eq!(
            crate::views::limits::present::failure_label(&denied),
            t("settings.limits.status.rsKeychainAccess").to_string()
        );
        // A token from the environment keeps its lane; no login, no row.
        let api = reading(serde_json::json!({ "provider": "copilot", "status": "ok", "source": "api" }));
        assert_eq!(source_for_reading(&decl.sources, &api).unwrap().kind, SourceKind::OAuth);
        let none = reading(serde_json::json!({ "provider": "copilot", "status": "notConfigured", "source": "api" }));
        assert!(accounts_from_readings("copilot", &[&none], &[]).is_empty());
    }

    #[::core::prelude::v1::test]
    fn antigravity_confirmation_rules() {
        assert!(!antigravity_needs_confirmation("cli", "cli"));
        assert!(!antigravity_needs_confirmation("oauth", "cli"));
        assert!(antigravity_needs_confirmation("cli", "auto"));
        assert!(antigravity_needs_confirmation("cli", "oauth"));
        assert!(!antigravity_needs_confirmation("oauth", "auto"));
        assert!(antigravity_needs_confirmation("auto", "oauth"));
    }
}
