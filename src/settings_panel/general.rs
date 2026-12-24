//! General section (`#generalSettingsDetails`, `index.html` 56–213): the
//! Preferences card (language, start at login), App Updates
//! (`src/updater/settings_panel.rs`), Integrations (`src/discord_rpc/`), the
//! Advanced accordion (network proxy with its source and error, Tokscale
//! status, Open Config, Replay setup) and the About card (identity, Star on
//! GitHub with the star count, Website / Report an issue / Diagnostics links,
//! `src/diagnostics/panel.rs`), plus the section summary.
//!
//! The rewrite's own links: Star on GitHub, its count and Report an issue use
//! the rewrite's release source (`appUpdateRepo`). Without one, the star
//! button opens upstream's repository (the project this app ports) without a
//! count, and Report an issue is hidden so rewrite bugs are not filed
//! upstream. Website is upstream's product site.

#[path = "about_star.rs"]
mod about_star;

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;
use tm_limits::http::{Request, Transport};

use super::controls::{SelectOption, group_header, item_title, note, page_card, settings_item};
use crate::app::TokenMonitor;
use crate::i18n::{self, LANGUAGES, t};
use crate::settings::defaults;
use crate::theme::{self, alpha};

/// `TOKEN_MONITOR_REPOSITORY_URL` / `TOKEN_MONITOR_WEBSITE_URL`.
const UPSTREAM_REPOSITORY_URL: &str = "https://github.com/Javis603/token-monitor";
const WEBSITE_URL: &str = "https://javis-ai.com/token-monitor/";
/// `openTokscaleLinkButton`
const TOKSCALE_URL: &str = "https://github.com/junhoyeo/tokscale";
/// `repositoryStars.js`: `REQUEST_TIMEOUT_MS`, `SUCCESS_TTL_MS`, `FAILURE_TTL_MS`.
const STARS_TIMEOUT_MS: u64 = 10_000;
const STARS_SUCCESS_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const STARS_FAILURE_TTL: Duration = Duration::from_secs(30 * 60);
/// `PROXY_SETTING_ERROR_CODES` + `save_failed` (each has copy).
#[cfg(test)]
pub const PROXY_ERROR_CODES: [&str; 6] = [
    "proxy_invalid_url",
    "proxy_unsupported_scheme",
    "proxy_credentials_unsupported",
    "proxy_bypass_unsupported",
    "proxy_bypass_too_long",
    "save_failed",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyField {
    Url,
    NoProxy,
}

/// `getTokscaleStatus()` as the card shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TokscaleStatus {
    pub supported: bool,
    /// `current.version`
    pub version: Option<String>,
    /// `bundledBuild` as `fork <commit:8>`.
    pub bundled_build: Option<String>,
}

/// Per-visit state of the General section.
#[derive(Default)]
pub struct GeneralPanelState {
    pub proxy_url: Option<Entity<InputState>>,
    pub no_proxy: Option<Entity<InputState>>,
    /// `networkProxyDrafts[field].dirty`
    dirty_url: bool,
    dirty_no_proxy: bool,
    /// `networkProxyError`: the last refused save, kept until that field is edited.
    proxy_error: Option<(ProxyField, &'static str)>,
    /// `#advancedSettingsGroup.expanded`
    advanced_open: bool,
    /// The process environment's proxy route, read when the panel opens.
    env_source_configured: bool,
    /// `state.tokscaleStatus`: `None` while checking.
    tokscale: Option<TokscaleStatus>,
    /// `refreshAboutStars()` ran for this visit.
    stars_requested: bool,
    pub(crate) _subscriptions: Vec<Subscription>,
}

/// `repositoryStars.js` cache plus the intro state (`aboutStarsIntroPlayed`).
#[derive(Default)]
struct StarsCache {
    repo: String,
    stars: Option<u64>,
    expires_at: Option<Instant>,
    pending: bool,
}

thread_local! {
    static STARS: RefCell<StarsCache> = RefCell::new(StarsCache::default());
}

fn with_stars<R>(f: impl FnOnce(&mut StarsCache) -> R) -> R {
    STARS.with(|s| f(&mut s.borrow_mut()))
}

/// `starsFromPayload(payload)`
pub fn stars_from_payload(payload: &Value) -> Option<u64> {
    let stars = payload.get("stargazers_count")?;
    // `Number.isSafeInteger(stars) && stars >= 0`
    stars.as_u64().filter(|n| *n <= 9_007_199_254_740_991)
}

/// The GitHub REST URL for `owner/name`.
pub fn repository_api_url(repo: &str) -> String {
    format!("https://api.github.com/repos/{repo}")
}

/// One read of the star count (blocking).
fn fetch_stars(transport: &dyn Transport, repo: &str) -> Option<u64> {
    let request = Request::get(repository_api_url(repo))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", format!("token-monitor-rs/{}", crate::updater::CURRENT_VERSION))
        .timeout_ms(STARS_TIMEOUT_MS);
    let response = transport.execute(&request, Duration::from_millis(STARS_TIMEOUT_MS)).ok()?;
    if !response.ok() {
        return None;
    }
    stars_from_payload(&serde_json::from_slice(&response.body).ok()?)
}

fn group_digits(digits: &str, separator: char) -> String {
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(c);
    }
    out
}

/// `formatAboutStars(stars)`: grouped below 10,000, else
/// `Intl.NumberFormat(locale, { notation: 'compact', maximumFractionDigits: 1 })`.
pub fn format_about_stars(stars: u64, locale: &str) -> String {
    let decimal = if matches!(locale, "pt-BR" | "es") { ',' } else { '.' };
    if stars < 10_000 {
        let digits = stars.to_string();
        return match locale {
            // es: minimumGroupingDigits 2, so four digits stay ungrouped.
            "es" => digits,
            "pt-BR" => group_digits(&digits, '.'),
            _ => group_digits(&digits, ','),
        };
    }
    // (divisor, suffix, space before suffix)
    let units: &[(f64, &str, bool)] = match locale {
        "zh-CN" => &[(1e8, "亿", false), (1e4, "万", false)],
        "ja" => &[(1e8, "億", false), (1e4, "万", false)],
        "zh-TW" => &[(1e8, "億", false), (1e4, "萬", false)],
        "ko" => &[(1e8, "억", false), (1e4, "만", false)],
        "pt-BR" => &[(1e9, "bi", true), (1e6, "mi", true), (1e3, "mil", true)],
        "es" => &[(1e9, "mil M", true), (1e6, "M", true), (1e3, "mil", true)],
        _ => &[(1e9, "B", false), (1e6, "M", false), (1e3, "K", false)],
    };
    let value = stars as f64;
    let (divisor, suffix, space) =
        units.iter().copied().find(|(d, _, _)| value >= *d).unwrap_or(units[units.len() - 1]);
    let scaled = (value / divisor * 10.).round() / 10.;
    let mut number = format!("{scaled:.1}");
    if number.ends_with(".0") {
        number.truncate(number.len() - 2);
    }
    let number = number.replace('.', &decimal.to_string());
    if space { format!("{number}\u{a0}{suffix}") } else { format!("{number}{suffix}") }
}

/// `versionText(value)` from a `tokscale --version` line.
pub fn tokscale_version_from_output(output: &str) -> Option<String> {
    output
        .split(|c: char| c.is_whitespace())
        .map(|w| w.trim_start_matches(['v', 'V']))
        .find(|w| crate::updater::release::Version::parse(w).is_some())
        .map(str::to_string)
}

/// `readTokscaleBundledBuild(manifest)`: declared build metadata.
pub fn bundled_build(manifest: &tm_collector::vendored::Manifest) -> Option<String> {
    if manifest.mode().ok()? != "override" {
        return None;
    }
    let commit = &manifest.commit;
    if commit.len() != 40 || !commit.chars().all(|c| c.is_ascii_hexdigit()) || manifest.release_tag.is_empty() {
        return None;
    }
    Some(format!("fork {}", &commit[..8]))
}

/// `getTokscaleStatus()` (blocking: runs the scanner's `--version`).
fn tokscale_status(bin: Option<PathBuf>) -> TokscaleStatus {
    use tm_collector::vendored::{self, Manifest};
    let manifest = Manifest::builtin();
    if manifest.entry(&vendored::runtime_platform_key()).is_none() {
        return TokscaleStatus { supported: false, ..Default::default() };
    }
    let version = bin.and_then(|b| vendored::smoke_test(&b).ok()).and_then(|out| tokscale_version_from_output(&out));
    TokscaleStatus { supported: true, version, bundled_build: bundled_build(&manifest) }
}

/// `.settings-actions button`
fn action_button(id: &'static str, label: SharedString) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .flex()
        .flex_none()
        .items_center()
        .h(px(28.))
        .px(px(10.))
        .border_1()
        .border_color(theme::line())
        .rounded(px(7.))
        .text_size(theme::ts(11.))
        .text_color(theme::text())
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .cursor_pointer()
        .hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
        .child(label)
}

/// `.inline-link` with its leading mask icon (`.about-settings-link::before`).
fn inline_link(
    id: &'static str,
    label: SharedString,
    icon: Option<SharedString>,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .text_size(theme::ts(10.))
        .text_color(theme::blue())
        .cursor_pointer()
        .hover(|s| s.text_color(theme::text()))
        .children(icon.map(|path| svg().path(path).size(px(11.)).flex_none().text_color(theme::blue())))
        .child(label)
}

/// `.advanced-settings-block` (rule between blocks).
fn advanced_block(first: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .when(!first, |el| el.mt(px(12.)).pt(px(12.)).border_t_1().border_color(alpha(theme::line_rgb(), 0.075)))
}

/// `.settings-group-header.maintenance-header`: title left, detail right.
fn maintenance_header(title: SharedString, detail: SharedString) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .min_h(px(14.))
        .text_size(theme::ts(9.))
        .opacity(0.9)
        .text_color(theme::muted())
        .child(div().flex_none().child(title.to_uppercase()))
        .child(div().min_w_0().text_right().child(detail.to_uppercase()))
}

/// `.maintenance-version-item`
fn version_item(label: SharedString, value: SharedString, id: &'static str) -> Div {
    div()
        .flex()
        .items_baseline()
        .justify_between()
        .gap(px(12.))
        .min_w_0()
        .text_size(theme::ts(10.))
        .line_height(relative(1.35))
        .text_color(theme::muted())
        .child(label)
        .child(
            div()
                .id(id)
                .test_support()
                .min_w_0()
                .text_size(theme::ts(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .child(value),
        )
}

/// A labelled text field (`#networkProxyGroup label` + input).
fn text_field(label: SharedString, input: Option<&Entity<InputState>>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .min_w_0()
        .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(label))
        .child(
            div()
                .min_w_0()
                .px(px(8.))
                .py(px(5.))
                .border_1()
                .border_color(theme::line())
                .rounded(px(6.))
                .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                .children(input.map(|input| {
                    Styled::h(
                        Input::new(input).appearance(false).bordered(false).text_size(theme::ts(11.)).px_0().py_0(),
                        px(16.),
                    )
                })),
        )
}

impl TokenMonitor {
    /// Panel open: the proxy fields, the environment's proxy route and the
    /// Tokscale status (`refreshTokscaleStatus`); the star count is asked
    /// again on this visit (`refreshAboutStars`).
    pub(crate) fn open_general_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = &mut self.settings_panel.general;
        state.proxy_error = None;
        state.dirty_url = false;
        state.dirty_no_proxy = false;
        state.stars_requested = false;
        state.env_source_configured = tm_limits::http::resolve_proxy_config(&tm_limits::process_env()).is_configured();
        let values = [
            (ProxyField::Url, self.settings.appearance.proxy_url.clone(), SharedString::from("http://127.0.0.1:7890")),
            (ProxyField::NoProxy, self.settings.appearance.no_proxy.clone(), t("settings.proxy.noProxyPlaceholder")),
        ];
        for (field, value, placeholder) in values {
            let slot = match field {
                ProxyField::Url => &mut state.proxy_url,
                ProxyField::NoProxy => &mut state.no_proxy,
            };
            match slot {
                Some(input) => input.update(cx, |s, cx| {
                    s.set_value(value, window, cx);
                    s.set_placeholder(placeholder, window, cx);
                }),
                None => {
                    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value));
                    let sub =
                        cx.subscribe_in(
                            &input,
                            window,
                            move |this, input, event: &InputEvent, window, cx| match event {
                                InputEvent::Change => this.mark_network_proxy_draft(field, cx),
                                InputEvent::PressEnter { .. } => this.save_network_proxy_setting(field, None, cx),
                                InputEvent::Blur => {
                                    this.save_network_proxy_setting(field, Some((input.clone(), window)), cx)
                                }
                                _ => {}
                            },
                        );
                    state._subscriptions.push(sub);
                    *slot = Some(input);
                }
            }
        }
        state.tokscale = None;
        let bin = self.tokscale.as_ref().map(|t| t.path().to_path_buf());
        cx.spawn(async move |this, cx| {
            let status = cx.background_executor().spawn(async move { tokscale_status(bin) }).await;
            let _ = this.update(cx, |this, cx| {
                this.settings_panel.general.tokscale = Some(status);
                cx.notify();
            });
        })
        .detach();
    }

    /// `markNetworkProxyDraft(field)`
    fn mark_network_proxy_draft(&mut self, field: ProxyField, cx: &mut Context<Self>) {
        let state = &mut self.settings_panel.general;
        let input = match field {
            ProxyField::Url => &state.proxy_url,
            ProxyField::NoProxy => &state.no_proxy,
        };
        let saved = match field {
            ProxyField::Url => &self.settings.appearance.proxy_url,
            ProxyField::NoProxy => &self.settings.appearance.no_proxy,
        };
        // `set_value` on open also reports a change; only an edit is a draft.
        let edited = input.as_ref().is_some_and(|i| i.read(cx).value() != saved.as_str());
        match field {
            ProxyField::Url => state.dirty_url |= edited,
            ProxyField::NoProxy => state.dirty_no_proxy |= edited,
        }
        if edited && state.proxy_error.is_some_and(|(f, _)| f == field) {
            state.proxy_error = None;
            cx.notify();
        }
    }

    /// `saveNetworkProxySetting(field)` (the input's `change`: Enter or
    /// blur). A refused value stays in the field with its error; a saved one
    /// is stored normalized (`normalizeProxyUrl` / `normalizeNoProxy`) and,
    /// once the field is left, shown that way.
    fn save_network_proxy_setting(
        &mut self,
        field: ProxyField,
        resync: Option<(Entity<InputState>, &mut Window)>,
        cx: &mut Context<Self>,
    ) {
        let state = &self.settings_panel.general;
        let dirty = match field {
            ProxyField::Url => state.dirty_url,
            ProxyField::NoProxy => state.dirty_no_proxy,
        };
        let input = match field {
            ProxyField::Url => state.proxy_url.clone(),
            ProxyField::NoProxy => state.no_proxy.clone(),
        };
        let Some(input) = input else { return };
        if !dirty {
            return;
        }
        let raw = input.read(cx).value().to_string();
        let result = match field {
            ProxyField::Url => match tm_limits::http::proxy_url_error(&raw) {
                "" => Ok(tm_limits::http::normalize_proxy_url(&raw)),
                code => Err(code),
            },
            ProxyField::NoProxy => match tm_limits::http::no_proxy_error(&raw) {
                "" => tm_limits::http::normalize_no_proxy(&raw),
                code => Err(code),
            },
        };
        let code = match result {
            Err(code) => Some(code),
            Ok(value) => {
                let target = match field {
                    ProxyField::Url => &mut self.settings.appearance.proxy_url,
                    ProxyField::NoProxy => &mut self.settings.appearance.no_proxy,
                };
                let previous = std::mem::replace(target, value);
                match self.settings.save() {
                    Ok(()) => None,
                    Err(_) => {
                        let target = match field {
                            ProxyField::Url => &mut self.settings.appearance.proxy_url,
                            ProxyField::NoProxy => &mut self.settings.appearance.no_proxy,
                        };
                        *target = previous;
                        Some("save_failed")
                    }
                }
            }
        };
        let state = &mut self.settings_panel.general;
        match field {
            ProxyField::Url => state.dirty_url = code.is_some(),
            ProxyField::NoProxy => state.dirty_no_proxy = code.is_some(),
        }
        state.proxy_error = match code {
            Some(code) => Some((field, code)),
            None if state.proxy_error.is_some_and(|(f, _)| f == field) => None,
            None => state.proxy_error,
        };
        if code.is_none()
            && let Some((input, window)) = resync
        {
            let saved = match field {
                ProxyField::Url => self.settings.appearance.proxy_url.clone(),
                ProxyField::NoProxy => self.settings.appearance.no_proxy.clone(),
            };
            input.update(cx, |s, cx| s.set_value(saved, window, cx));
        }
        cx.notify();
    }

    /// `refreshAboutStars()`: the cached count, else one read of the
    /// rewrite's repository (only with a release source).
    fn refresh_about_stars(&mut self, cx: &mut Context<Self>) {
        if self.settings_panel.general.stars_requested {
            return;
        }
        self.settings_panel.general.stars_requested = true;
        let Some(repo) = self.settings.app_update.repo.clone() else { return };
        let fresh = with_stars(|s| {
            if s.repo != repo {
                *s = StarsCache { repo: repo.clone(), ..Default::default() };
            }
            s.pending || s.expires_at.is_some_and(|at| Instant::now() < at)
        });
        // Driver builds only: `TOKEN_MONITOR_STARS_FIXTURE=<n>` stands in for
        // the GitHub read, so the count can be checked without the network.
        #[cfg(feature = "driver")]
        if let Some(n) = std::env::var("TOKEN_MONITOR_STARS_FIXTURE").ok().and_then(|v| v.trim().parse().ok()) {
            with_stars(|s| {
                s.stars = Some(n);
                s.expires_at = Some(Instant::now() + STARS_SUCCESS_TTL);
            });
            return;
        }
        if fresh || crate::native::driver_session() {
            return;
        }
        let transport = Arc::new(tm_limits::http::HttpClient::for_env(&tm_limits::process_env()));
        with_stars(|s| s.pending = true);
        cx.spawn(async move |this, cx| {
            let repo_for_fetch = repo.clone();
            let stars = cx.background_executor().spawn(async move { fetch_stars(&*transport, &repo_for_fetch) }).await;
            with_stars(|s| {
                s.pending = false;
                if s.repo != repo {
                    return;
                }
                // A failed refresh keeps showing the last count.
                match stars {
                    Some(n) => {
                        s.stars = Some(n);
                        s.expires_at = Some(Instant::now() + STARS_SUCCESS_TTL);
                    }
                    None => s.expires_at = Some(Instant::now() + STARS_FAILURE_TTL),
                }
            });
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// `settingsSectionSummary('general')`: what is in effect (start at
    /// login, automatic updates, proxy), else the version.
    pub(crate) fn general_settings_summary(&self) -> SharedString {
        // `automaticAppUpdateControlState(...).checked`: this build has no
        // install support, so automatic updates are never in effect.
        let install_supported = false;
        let parts: Vec<SharedString> = [
            (crate::native::autostart::supported() && self.settings.window.start_at_login)
                .then(|| t("settings.startup.startAtLogin")),
            (install_supported && self.settings.app_update.automatic).then(|| t("settings.summary.autoUpdate")),
            (!self.settings.appearance.proxy_url.trim().is_empty()).then(|| t("settings.summary.proxy")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if parts.is_empty() {
            return format!("v{}", crate::updater::CURRENT_VERSION).into();
        }
        parts.iter().map(|p| p.as_ref()).collect::<Vec<&str>>().join(" · ").into()
    }

    pub(crate) fn render_general_section(&mut self, cx: &mut Context<Self>) -> Div {
        let options = LANGUAGES
            .iter()
            .map(|l| SelectOption::new(l.code, if l.code == "auto" { t(l.label_key) } else { l.native.into() }))
            .collect();
        let language = self.settings.language.clone();
        let reset = (language != defaults::LANGUAGE).then_some((
            "reset-language",
            (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_language_setting(defaults::LANGUAGE, window, cx)
            }) as super::controls::OnAct,
        ));
        let title = item_title(t("settings.language.label"), reset, cx);
        let select = self.render_select(
            "language-select",
            &language,
            options,
            |this, value, window, cx| this.set_language_setting(value, window, cx),
            cx,
        );
        // `.settings-subgroup.settings-page-card.settings-general-preferences`
        div()
            .flex()
            .flex_col()
            .pt(px(2.))
            .child(
                page_card()
                    .mt(px(6.))
                    .child(group_header(t("settings.general.preferences")))
                    .child(settings_item(title, select, false).mt(px(4.)))
                    .child(self.render_start_at_login(cx)),
            )
            // `.app-update-settings` (`src/updater/settings_panel.rs`).
            .child(self.render_app_update_card(cx))
            // Integrations (`src/discord_rpc/`).
            .child(self.render_integrations_card(cx).mt(px(10.)))
            .child(self.render_advanced_settings(cx).mt(px(10.)))
            .child(self.render_about_card(cx).mt(px(10.)))
    }

    /// `#advancedSettingsGroup`: the accordion with the proxy, Tokscale,
    /// Open Config and Replay setup blocks.
    fn render_advanced_settings(&mut self, cx: &mut Context<Self>) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
        let open = self.settings_panel.general.advanced_open;
        let toggle = div()
            .id("advanced-settings-toggle")
            .test_support()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .min_h(px(14.))
            .cursor_pointer()
            .text_size(theme::ts(9.))
            .text_color(theme::muted())
            .hover(|s| s.text_color(theme::text()))
            .child(div().opacity(0.9).child(t("settings.advanced.title").to_uppercase()))
            .child(
                // `.advanced-settings-meta`
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .min_w_0()
                    .child(
                        // `.settings-subgroup-summary`
                        div()
                            .max_w(px(150.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(theme::ts(9.5))
                            .line_height(relative(1.25))
                            .text_color(theme::readable_muted())
                            .child(t("settings.advanced.summary")),
                    )
                    .child(
                        svg()
                            .path(crate::assets::ui_icon("actions", "chevron-down"))
                            .size(px(12.))
                            .flex_none()
                            .text_color(theme::muted())
                            .with_transformation(Transformation::rotate(radians(if open {
                                std::f32::consts::PI
                            } else {
                                0.
                            }))),
                    ),
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                let state = &mut this.settings_panel.general;
                state.advanced_open = !state.advanced_open;
                cx.notify();
            }));
        let body = open.then(|| {
            div()
                .id("advanced-settings-details")
                .test_support()
                .mt(px(8.))
                .flex()
                .flex_col()
                .min_w_0()
                .child(self.render_network_proxy(true))
                .children(self.render_tokscale_status(cx))
                .child(self.render_open_config(cx))
                .child(self.render_replay_onboarding(cx))
        });
        page_card().id("advanced-settings").test_support().child(toggle).children(body)
    }

    /// `#networkProxyGroup` (`syncNetworkProxyControls`).
    fn render_network_proxy(&self, first: bool) -> Div {
        let state = &self.settings_panel.general;
        let appearance = &self.settings.appearance;
        let source = match tm_limits::http::effective_app_proxy(&appearance.proxy_url, &appearance.no_proxy) {
            Some(p) if p.invalid => "invalid",
            Some(_) => "setting",
            None if state.env_source_configured => "environment",
            None => "system",
        };
        let error = state.proxy_error.map(|(_, code)| t(&format!("settings.proxy.error.{code}")));
        advanced_block(first)
            .gap(px(8.))
            .child(maintenance_header(t("settings.proxy.title"), t(&format!("settings.proxy.source.{source}"))))
            .child(text_field(t("settings.proxy.url"), state.proxy_url.as_ref()))
            .child(text_field(t("settings.proxy.noProxy"), state.no_proxy.as_ref()))
            .child(note(t("settings.proxy.note")))
            .children(error.map(|text| {
                // `.hub-status.error`
                div()
                    .id("proxy-url-error")
                    .test_support()
                    .w_full()
                    .px(px(8.))
                    .py(px(6.))
                    .border_1()
                    .border_color(alpha(0xf47788, 0.42))
                    .rounded(px(6.))
                    .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                    .text_size(theme::ts(10.))
                    .line_height(relative(1.4))
                    .text_color(theme::red())
                    .child(text)
            }))
    }

    /// `#tokscaleGroup` (`renderTokscaleStatus`): hidden where tokscale has
    /// no build for this platform.
    fn render_tokscale_status(&self, cx: &mut Context<Self>) -> Option<Div> {
        let status = self.settings_panel.general.tokscale.clone();
        if status.as_ref().is_some_and(|s| !s.supported) {
            return None;
        }
        let installed: SharedString = match status.as_ref().and_then(|s| s.version.as_deref()) {
            Some(v) => format!("v{v}").into(),
            None if status.is_some() => t("settings.tokscale.versionUnknown"),
            None => t("settings.common.checking"),
        };
        let build = status.and_then(|s| s.bundled_build);
        Some(
            advanced_block(false)
                .gap(px(8.))
                .child(maintenance_header("Tokscale".into(), t("settings.tokscale.source")))
                .child(
                    // `.maintenance-version-grid`
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .py(px(2.))
                        .child(version_item(t("settings.tokscale.installed"), installed, "tokscale-installed"))
                        .children(build.map(|b| {
                            version_item(t("settings.tokscale.bundledBuild"), b.into(), "tokscale-bundled-build")
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_baseline()
                        .gap_x(px(4.))
                        .text_size(theme::ts(10.))
                        .line_height(relative(1.45))
                        .text_color(theme::muted())
                        .child(div().w_full().child(t("settings.tokscale.noteBefore")))
                        .child(
                            inline_link("open-tokscale-link", t("settings.tokscale.learnMore"), None)
                                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.open_url(TOKSCALE_URL))),
                        ),
                ),
        )
    }

    /// `.advanced-config-row`: note + `Open Config` (`openUserData`: the
    /// data folder holding the rewrite's `rs-settings.json`).
    fn render_open_config(&self, cx: &mut Context<Self>) -> Div {
        let code = div()
            .px(px(3.))
            .rounded(px(3.))
            .bg(alpha(theme::overlay_rgb(), 0.08))
            .font_family("Menlo")
            .text_size(theme::ts(9.5))
            .text_color(theme::text())
            .child(crate::settings::RS_FILE);
        advanced_block(false).child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x(px(4.))
                        .text_size(theme::ts(10.))
                        .line_height(relative(1.45))
                        .text_color(theme::muted())
                        .child(t("settings.advanced.note"))
                        .child(code),
                )
                .child(action_button("open-config", t("settings.advanced.openConfig")).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        let dir = this
                            .settings
                            .rs_path
                            .as_ref()
                            .and_then(|p| p.parent().map(PathBuf::from))
                            .or_else(crate::settings::shared_data_dir);
                        if let Some(dir) = dir {
                            let _ = std::fs::create_dir_all(&dir);
                            cx.open_with_system(&dir);
                        }
                    },
                ))),
        )
    }

    /// `.advanced-config-row`: `Replay setup` (`onboarding:replay`).
    fn render_replay_onboarding(&self, cx: &mut Context<Self>) -> Div {
        advanced_block(false).child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .min_w_0()
                .child(note(t("settings.general.onboardingTitle")).min_w_0())
                .child(action_button("replay-onboarding", t("settings.general.replayOnboarding")).on_click(
                    cx.listener(|_, _: &ClickEvent, window, cx| {
                        let monitor = cx.entity();
                        let main = window.window_handle();
                        cx.defer(move |cx| {
                            crate::onboarding::open(monitor, main, crate::onboarding::state::Mode::Replay, cx)
                        });
                    }),
                )),
        )
    }

    /// `.about-settings`: identity, description, Star on GitHub (+ count),
    /// links and the Diagnostics details.
    fn render_about_card(&mut self, cx: &mut Context<Self>) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
        static ICON: std::sync::LazyLock<Arc<Image>> = std::sync::LazyLock::new(|| {
            Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!("../../assets/onboarding/app-icon.png").to_vec(),
            ))
        });
        self.refresh_about_stars(cx);
        let repo = self.settings.app_update.repo.clone();
        let repository_url = repo.as_deref().map(|r| format!("https://github.com/{r}"));
        let stars = with_stars(|s| (repo.as_deref() == Some(s.repo.as_str())).then_some(s.stars).flatten());
        let identity = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .min_w_0()
            .child(img(ImageSource::Image(ICON.clone())).size(px(36.)).flex_none().rounded(px(9.)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .min_w_0()
                    .child(
                        div()
                            .text_size(theme::ts(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child("Token Monitor"),
                    )
                    .child(
                        div()
                            .id("about-version")
                            .test_support()
                            .text_size(theme::ts(9.5))
                            .text_color(theme::muted())
                            .child(format!("v{}", crate::updater::CURRENT_VERSION)),
                    ),
            );
        let count = stars.map(|n| {
            let text = format_about_stars(n, i18n::resolved_language());
            // `.about-settings-star-count` (display font, regular weight).
            div()
                .id("about-star-count")
                .test_support()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.))
                .h(px(22.))
                .px(px(8.))
                .rounded(px(6.))
                .bg(alpha(theme::overlay_rgb(), 0.07))
                .font_family(theme::display_font())
                .font_weight(FontWeight::NORMAL)
                .text_color(theme::text())
                .child(about_star::icon())
                .child(
                    div()
                        .id("about-star-count-value")
                        .test_support()
                        .child(about_star::count_value(&text, theme::ts(11.))),
                )
        });
        let has_count = count.is_some();
        // `button.about-settings-star`
        let accent = theme::accent_rgb();
        let star = div()
            .id("open-repository")
            .test_support()
            .relative()
            .flex()
            .w_full()
            .min_h(px(32.))
            .mt(px(4.))
            .items_center()
            .gap(px(8.))
            .pl(px(10.))
            .pr(px(6.))
            .rounded(px(9.))
            .bg(linear_gradient(
                180.,
                linear_color_stop(alpha(accent, 0.14), 0.),
                linear_color_stop(alpha(accent, 0.04), 1.),
            ))
            .text_size(theme::ts(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .cursor_pointer()
            // Shadow, sheen and ring (`about_star.rs`).
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| about_star::paint_back(window, bounds, accent, has_count),
                )
                .absolute()
                .inset_0(),
            )
            .child(
                // `.about-settings-star-label`
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_center()
                    .gap(px(7.))
                    .text_color(theme::accent())
                    .child(svg().path(crate::assets::brand_icon("github")).size(px(13.)).text_color(theme::accent()))
                    .child(t("settings.about.star")),
            )
            .children(count)
            .child(
                canvas(|_, _, _| {}, |bounds, _, window, _| about_star::paint_front(window, bounds))
                    .absolute()
                    .inset_0(),
            )
            .on_hover(cx.listener(|_, hovered: &bool, _, cx| {
                about_star::set_hovered(*hovered);
                cx.notify();
            }))
            .on_click({
                let url = repository_url.clone().unwrap_or_else(|| UPSTREAM_REPOSITORY_URL.to_string());
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    about_star::celebrate(has_count);
                    cx.open_url(&url);
                    cx.notify();
                })
            });
        let issues_url = repository_url.map(|u| format!("{u}/issues/new/choose"));
        let links = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(14.))
            .gap_y(px(6.))
            .child(
                inline_link(
                    "open-website",
                    t("settings.about.website"),
                    Some(crate::assets::ui_icon("sources", "globe")),
                )
                .on_click(|_, _, cx| cx.open_url(WEBSITE_URL)),
            )
            .children(issues_url.map(|url| {
                inline_link(
                    "report-issue",
                    t("settings.about.reportIssue"),
                    Some(crate::assets::ui_icon("actions", "bug")),
                )
                .on_click(move |_, _, cx| cx.open_url(&url))
            }))
            .child(self.render_diagnostics_link(cx));
        page_card()
            .id("about-settings")
            .test_support()
            .gap(px(8.))
            .child(identity)
            .child(note(t("settings.about.description")))
            .child(star)
            .child(links)
            .children(self.render_diagnostics_details(cx))
    }

    /// `#startupGroup`: disabled (with its "packaged builds" note) where no
    /// login item can be registered (`loginItemSupported`).
    fn render_start_at_login(&mut self, cx: &mut Context<Self>) -> Div {
        let supported = crate::native::autostart::supported();
        let on = supported && self.settings.window.start_at_login;
        let reset = on.then_some((
            "reset-start-at-login",
            (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_start_at_login(false, window, cx)
            }) as super::controls::OnAct,
        ));
        let toggle = super::controls::switch("start-at-login-switch", on, !supported).when(supported, |el| {
            el.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_start_at_login(!on, window, cx)))
        });
        settings_item(item_title(t("settings.startup.startAtLogin"), reset, cx), toggle, true).child(
            super::controls::item_desc(t(if supported {
                "settings.startup.launchAtSignIn"
            } else {
                "settings.startup.available"
            })),
        )
    }

    /// `languageInput` change: apply and save.
    fn set_language_setting(&mut self, code: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.language = i18n::normalize_language(code).to_string();
        i18n::set_language(&self.settings.language);
        self.save_settings();
        self.language_changed(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn stars_payload_and_format() {
        assert_eq!(stars_from_payload(&json!({ "stargazers_count": 1234 })), Some(1234));
        assert_eq!(stars_from_payload(&json!({ "stargazers_count": -1 })), None);
        assert_eq!(stars_from_payload(&json!({ "stargazers_count": 1.5 })), None);
        assert_eq!(stars_from_payload(&json!({})), None);
        assert_eq!(format_about_stars(0, "en"), "0");
        assert_eq!(format_about_stars(1234, "en"), "1,234");
        assert_eq!(format_about_stars(1234, "es"), "1234");
        assert_eq!(format_about_stars(1234, "pt-BR"), "1.234");
        assert_eq!(format_about_stars(12_345, "en"), "12.3K");
        assert_eq!(format_about_stars(12_000, "en"), "12K");
        assert_eq!(format_about_stars(1_250_000, "en"), "1.3M");
        assert_eq!(format_about_stars(12_345, "zh-CN"), "1.2万");
        assert_eq!(format_about_stars(12_345, "zh-TW"), "1.2萬");
        assert_eq!(format_about_stars(12_345, "ko"), "1.2만");
        assert_eq!(format_about_stars(12_345, "pt-BR"), "12,3\u{a0}mil");
    }

    #[::core::prelude::v1::test]
    fn tokscale_status_parts() {
        assert_eq!(tokscale_version_from_output("tokscale 4.26.1"), Some("4.26.1".into()));
        assert_eq!(tokscale_version_from_output("v1.2.3"), Some("1.2.3".into()));
        assert_eq!(tokscale_version_from_output("tokscale"), None);
        let manifest = tm_collector::vendored::Manifest::builtin();
        assert_eq!(bundled_build(&manifest), Some(format!("fork {}", &manifest.commit[..8])));
        let other =
            tm_collector::vendored::Manifest::parse(r#"{"mode":"upstream","commit":"x","releaseTag":"t"}"#).unwrap();
        assert_eq!(bundled_build(&other), None);
    }

    #[::core::prelude::v1::test]
    fn proxy_error_codes_have_copy() {
        for code in PROXY_ERROR_CODES {
            let key = format!("settings.proxy.error.{code}");
            assert_ne!(t(&key).as_ref(), key, "{key}");
        }
    }
}
