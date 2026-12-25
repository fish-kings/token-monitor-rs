//! First-launch onboarding window (upstream `electron/onboardingWindow.mts`,
//! `onboardingState.mts`, `renderer/onboarding/{index.html, onboarding.js,
//! onboarding.css}`).
//!
//! A 680×520 frameless, rounded (20px) window with four steps — Arrival,
//! live Discovery, Desktop presence, Style & launch — plus the language
//! menu, Back / step dots / Skip / primary. Choices preview live (language,
//! presence, look) and are rolled back on Skip or close; finishing applies
//! the completion patch and reveals the main window (unless tray-only).
//! The gate (`shouldShowFirstLaunchOnboarding`) never interrupts an existing
//! install; `TOKEN_MONITOR_SHOW_ONBOARDING=1` / `--onboarding` replays it.

pub mod state;

use std::time::{Duration, Instant};

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::settings::Settings;
use crate::theme::alpha;
use state::{Appearance, Discovery, Mode, Selection};

/// `ONBOARDING_WIDTH` / `ONBOARDING_HEIGHT` / `ONBOARDING_CORNER_RADIUS`.
pub const WIDTH: f32 = 680.;
pub const HEIGHT: f32 = 520.;
pub const RADIUS: f32 = 20.;
/// `MAX_VISIBLE_BENTO_CARDS` / `MAX_ARRIVAL_ICONS`.
const MAX_BENTO: usize = 12;
const MAX_ARRIVAL_ICONS: usize = 7;

/// The language menu (`#langSelect`).
const LANGUAGES: [(&str, &str); 8] = [
    ("auto", ""),
    ("zh-TW", "繁體中文"),
    ("zh-CN", "简体中文"),
    ("en", "English"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("pt-BR", "Português (Brasil)"),
    ("es", "Español"),
];

/// `#collectionSelect`: (value, label key).
const COLLECTION: [(&str, &str); 5] = [
    ("live", "settings.collection.mode.live"),
    ("smart", "settings.collection.mode.smart"),
    ("300000", "settings.collection.interval.5m"),
    ("900000", "settings.collection.interval.15m"),
    ("1800000", "settings.collection.interval.30m"),
];

struct OnboardingGlobal(Option<AnyWindowHandle>);
impl Global for OnboardingGlobal {}

/// `onboardingController.isOpen()` → `open()` (focus it).
pub fn focus_if_open(cx: &mut App) -> bool {
    let Some(handle) = cx.try_global::<OnboardingGlobal>().and_then(|g| g.0) else { return false };
    handle.update(cx, |_, window, _| window.activate_window()).is_ok()
}

/// The gate inputs read before `Settings::load` writes anything: how many
/// keys the settings files held and how many usage artifacts exist.
pub struct GateInputs {
    pub saved_keys: Option<usize>,
    pub artifacts: usize,
    pub forced: bool,
}

pub fn gate_inputs() -> GateInputs {
    let forced = state::forced(
        std::env::var("TOKEN_MONITOR_SHOW_ONBOARDING").ok().as_deref(),
        &std::env::args().skip(1).collect::<Vec<_>>(),
    );
    let Some(dir) = crate::settings::shared_data_dir() else {
        return GateInputs { saved_keys: Some(0), artifacts: 0, forced };
    };
    let keys = |name: &str| -> Option<usize> {
        let bytes = std::fs::read(dir.join(name)).ok()?;
        Some(
            serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|v| v.as_object().map(|o| o.len()))
                .unwrap_or(1),
        )
    };
    let saved = match (keys(crate::settings::RS_FILE), keys(crate::settings::UPSTREAM_FILE)) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
    };
    GateInputs { saved_keys: saved, artifacts: state::existing_artifacts(&dir).len(), forced }
}

/// The startup decision: whether onboarding opens (and the main window
/// waits for it, `onboardingDeferredInitialReveal`). An existing install is
/// marked completed (`shouldPersistMigration`). Driver sessions only show it
/// when forced, so screenshots of an isolated `HOME` are not interrupted.
pub fn decide(settings: &mut Settings, inputs: &GateInputs) -> Option<Mode> {
    let gate = state::gate(settings, inputs.saved_keys, inputs.artifacts, inputs.forced);
    if gate.persist_migration {
        settings.appearance.onboarding_completed = true;
        settings.appearance.onboarding_version = state::ONBOARDING_VERSION;
        let _ = settings.save();
    }
    if crate::native::driver_session() && !inputs.forced {
        return None;
    }
    gate.show
}

/// `ensureOnboardingController().open({ mode })`.
pub fn open(monitor: Entity<TokenMonitor>, main: AnyWindowHandle, mode: Mode, cx: &mut App) {
    if focus_if_open(cx) {
        return;
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(WIDTH), px(HEIGHT)), cx))),
        titlebar: Some(TitlebarOptions {
            title: Some("Token Monitor".into()),
            appears_transparent: true,
            traffic_light_position: None,
        }),
        app_owns_titlebar_drag: true,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Blurred,
        show: true,
        focus: true,
        ..Default::default()
    };
    let opening = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_native_titlebar_visibility(false);
        cx.new(|cx| Onboarding::new(monitor, main, mode, window, cx))
    });
    cx.spawn(async move |cx| {
        if let Ok((handle, _)) = opening.await {
            cx.update(|cx| {
                cx.set_global(OnboardingGlobal(Some(handle)));
                cx.activate(true);
            });
        }
    })
    .detach();
}

/// Which select menu is open.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Language,
    Currency,
    Collection,
}

impl Menu {
    /// Its trigger's id.
    fn trigger(self) -> &'static str {
        match self {
            Menu::Language => "onboarding-language",
            Menu::Currency => "onboarding-currency",
            Menu::Collection => "onboarding-collection",
        }
    }
}

pub struct Onboarding {
    monitor: Entity<TokenMonitor>,
    main: AnyWindowHandle,
    mode: Mode,
    step: usize,
    selection: Selection,
    /// The settings before any preview (rolled back on Skip / close).
    snapshot: Settings,
    discovery: Discovery,
    liquid_glass: bool,
    system_dark: bool,
    finished: bool,
    /// `is-magic-exiting`: when the stage started leaving (240ms finish,
    /// 180ms skip).
    exiting: Option<(Instant, f32)>,
    menu: Option<Menu>,
    /// `is-entering`: when the current step appeared.
    entered: Instant,
    /// When each discovered tool first appeared (`is-new` spring).
    seen: Vec<(String, Instant)>,
    _observe: Subscription,
    _tick: Task<()>,
}

impl Onboarding {
    fn new(
        monitor: Entity<TokenMonitor>,
        main: AnyWindowHandle,
        mode: Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let liquid_glass = crate::native::glass::liquid_glass_supported();
        let system_dark = !matches!(window.appearance(), WindowAppearance::Light | WindowAppearance::VibrantLight);
        let snapshot = monitor.read(cx).settings.clone();
        let selection = state::initial_selection(&snapshot, mode, liquid_glass, system_dark);
        let observe = cx.observe(&monitor, |this, _, cx| {
            this.refresh_discovery(cx);
            cx.notify();
        });
        // `onboarding:scan-progress`: the collector's ticks arrive through the
        // observed monitor; the timer settles the scanning phase.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                if this.update(cx, |this, cx| this.refresh_discovery(cx)).is_err() {
                    break;
                }
            }
        });
        // A native close is a cancel (`win.on('closed')` → `onCancel`).
        window.on_window_should_close(cx, |window, cx| {
            if let Some(this) = window.root::<Onboarding>().flatten() {
                this.update(cx, |this, cx| this.cancel(window, cx, false));
            }
            true
        });
        let mut this = Onboarding {
            monitor,
            main,
            mode,
            step: 0,
            selection,
            snapshot,
            discovery: Discovery::default(),
            liquid_glass,
            system_dark,
            finished: false,
            exiting: None,
            menu: None,
            entered: Instant::now(),
            seen: Vec::new(),
            _observe: observe,
            _tick: tick,
        };
        this.refresh_discovery(cx);
        if mode == Mode::FirstLaunch {
            this.preview_appearance(cx);
        }
        this
    }

    /// `getLatestDiscovery()` from the live summary and limits.
    fn refresh_discovery(&mut self, cx: &mut Context<Self>) {
        let m = self.monitor.read(cx);
        let next = if m.placeholder_data() {
            // Still fetching the scanner: the demo tools are not this Mac's.
            state::discover(&Default::default(), &[], m.scanner_failed)
        } else {
            let complete = matches!(m.data, crate::app::DataState::Live | crate::app::DataState::Demo);
            state::discover(&m.summary, &m.limits.summary.providers, complete)
        };
        if next != self.discovery {
            for tool in &next.tools {
                if !self.seen.iter().any(|(id, _)| *id == tool.client_id) {
                    self.seen.push((tool.client_id.clone(), Instant::now()));
                }
            }
            self.discovery = next;
            cx.notify();
        }
    }

    fn dark(&self) -> bool {
        match self.selection.appearance {
            Appearance::Dark => true,
            Appearance::Light => false,
            Appearance::System => self.system_dark,
        }
    }

    /// Run `f` on the main window's monitor (previews and the final patch).
    fn with_monitor(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut TokenMonitor, &mut Window, &mut Context<TokenMonitor>) + 'static,
    ) {
        let monitor = self.monitor.clone();
        let _ = self.main.update(cx, move |_, window, cx| monitor.update(cx, |m, cx| f(m, window, cx)));
    }

    /// `onPreviewLanguage`
    fn select_language(&mut self, language: &str, cx: &mut Context<Self>) {
        self.selection.language = language.to_string();
        self.menu = None;
        let language = language.to_string();
        self.with_monitor(cx, move |m, window, cx| {
            m.settings.language = language.clone();
            crate::i18n::set_language(&language);
            m.language_changed(window, cx);
        });
        cx.notify();
    }

    /// `onPreviewPresence`: notch, edge dock and tray follow the cards.
    fn toggle_presence(&mut self, key: &str, cx: &mut Context<Self>) {
        self.selection.presence = state::toggle_presence(&self.selection.presence, key);
        let p = self.selection.presence.clone();
        self.with_monitor(cx, move |m, window, cx| {
            m.settings.notch.enabled = cfg!(target_os = "macos") && p.notch;
            m.settings.edge_dock.enabled = p.edge_dock;
            m.settings.window.show_tray_icon = p.tray;
            m.settings.window.normalize();
            m.apply_window_settings(window, cx);
            cx.notify();
        });
        cx.notify();
    }

    /// `onPreviewAppearance`: the main window's material and palette.
    fn preview_appearance(&mut self, cx: &mut Context<Self>) {
        let (selection, mode, lg, dark) = (self.selection.clone(), self.mode, self.liquid_glass, self.system_dark);
        self.with_monitor(cx, move |m, window, cx| {
            state::apply_appearance(&mut m.settings, &selection, mode, lg, dark);
            m.settings.appearance.apply(window, cx);
            cx.notify();
        });
        cx.notify();
    }

    fn go_to(&mut self, step: usize, cx: &mut Context<Self>) {
        let step = step.min(3);
        if step != self.step {
            self.step = step;
            self.menu = None;
            self.entered = Instant::now();
            cx.notify();
        }
    }

    /// `finishWithMagicExit` / `skipOnboarding`: the stage fades, shrinks
    /// to 95% and lifts 4px (240ms, 180ms for Skip) before the window goes;
    /// immediate under Reduce Motion.
    fn exit_then(&mut self, complete: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.exiting.is_some() || self.finished {
            return;
        }
        let ms = if complete { 240. } else { 180. };
        if crate::theme::reduce_motion() {
            if complete {
                self.complete(window, cx)
            } else {
                self.cancel(window, cx, true)
            }
            return;
        }
        self.exiting = Some((Instant::now(), ms));
        self.menu = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(ms as u64)).await;
            let _ =
                this.update_in(
                    cx,
                    |this, window, cx| {
                        if complete { this.complete(window, cx) } else { this.cancel(window, cx, true) }
                    },
                );
        })
        .detach();
    }

    /// `onboarding:complete` → `onComplete`.
    fn complete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let (selection, mode, lg, dark) = (self.selection.clone(), self.mode, self.liquid_glass, self.system_dark);
        let snapshot = self.snapshot.clone();
        self.with_monitor(cx, move |m, window, cx| {
            // Start from the pre-preview settings so only the patch lands.
            let mut next = snapshot;
            next.source = m.settings.source.clone();
            next.rs_path = m.settings.rs_path.clone();
            let show_main = state::apply_completion(&mut next, &selection, mode, lg, dark);
            let collection_changed = (next.collection_mode.clone(), next.collection_interval_ms)
                != (m.settings.collection_mode.clone(), m.settings.collection_interval_ms);
            m.settings = next;
            crate::i18n::set_language(&m.settings.language);
            m.language_changed(window, cx);
            m.apply_currency();
            m.settings.appearance.apply(window, cx);
            m.apply_window_settings(window, cx);
            m.save_settings();
            if collection_changed {
                m.restart_collector(cx);
            }
            if show_main && !m.settings.window.tray_mode {
                m.show_main_window(window, cx);
            }
            cx.notify();
        });
        window.remove_window();
    }

    /// `onboarding:skip` / native close → `onCancel`: previews roll back; a
    /// first launch is still marked completed (with the chosen language).
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>, remove: bool) {
        if self.finished {
            return;
        }
        self.finished = true;
        let mode = self.mode;
        let language = self.selection.language.clone();
        let snapshot = self.snapshot.clone();
        self.with_monitor(cx, move |m, window, cx| {
            let mut next = snapshot;
            next.source = m.settings.source.clone();
            next.rs_path = m.settings.rs_path.clone();
            if mode == Mode::FirstLaunch {
                next.appearance.onboarding_completed = true;
                next.appearance.onboarding_version = state::ONBOARDING_VERSION;
                next.language = language;
            }
            m.settings = next;
            crate::i18n::set_language(&m.settings.language);
            m.language_changed(window, cx);
            m.settings.appearance.apply(window, cx);
            m.apply_window_settings(window, cx);
            if mode == Mode::FirstLaunch {
                m.save_settings();
                if !m.settings.window.tray_mode {
                    m.show_main_window(window, cx);
                }
            }
            cx.notify();
        });
        if remove {
            window.remove_window();
        }
    }
}

// ------------------------------------------------------------ palette

/// The stage palette (`:root` dark / `[data-polarity="light"]`).
#[derive(Clone, Copy)]
struct Ink {
    glass: u32,
    overlay: u32,
    panel: u32,
    text: u32,
    muted: u32,
    accent: u32,
    accent_ink: u32,
    light: bool,
}

impl Onboarding {
    fn ink(&self) -> Ink {
        let dark = self.dark();
        let accent = state::accent_hex(self.selection.accent_id, dark);
        if dark {
            Ink {
                glass: 0x121212,
                overlay: 0xecebe8,
                panel: 0x1e1e1e,
                text: 0xecebe8,
                muted: 0xa3a19f,
                accent,
                accent_ink: 0x121212,
                light: false,
            }
        } else {
            Ink {
                glass: 0xffffff,
                overlay: 0x1f1e1c,
                panel: 0xffffff,
                text: 0x1f1e1c,
                muted: 0x54524e,
                accent,
                accent_ink: 0xffffff,
                light: true,
            }
        }
    }
}

fn hex(v: u32) -> Rgba {
    rgb(v)
}

// ------------------------------------------------------------ render

impl Render for Onboarding {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ink = self.ink();
        let entering = (self.entered.elapsed().as_secs_f32() * 1000. / 280.).clamp(0., 1.);
        let entering =
            if crate::theme::reduce_motion() { 1. } else { crate::shell::cubic_bezier(0.22, 1., 0.36, 1., entering) };
        // The Step 2 card stagger runs ~425ms after the step appears.
        let staggering = self.step == 2 && self.entered.elapsed() < Duration::from_millis(450);
        if staggering
            || entering < 1.
            || self.seen.iter().any(|(_, at)| at.elapsed() < Duration::from_millis(600))
            || !self.discovery.complete
        {
            window.request_animation_frame();
        }
        let body = match self.step {
            0 => self.render_arrival(ink, cx),
            1 => self.render_discovery(ink),
            2 => self.render_presence(ink, cx),
            _ => self.render_look(ink, cx),
        };
        // `.stage.is-magic-exiting`: opacity 0, scale(0.95) translateY(-4px).
        let exit = self.exiting.map_or(0., |(at, ms)| {
            window.request_animation_frame();
            crate::shell::cubic_bezier(0.22, 1., 0.36, 1., (at.elapsed().as_secs_f32() * 1000. / ms).clamp(0., 1.))
        });
        let (inset_x, inset_y) = (WIDTH * 0.025 * exit, HEIGHT * 0.025 * exit);
        // `.stage`
        div()
            .id("onboarding-stage")
            .relative()
            .size_full()
            .when(exit > 0., |el| {
                el.opacity(1. - exit).mx(px(inset_x)).mt(px(inset_y - 4. * exit)).mb(px(inset_y + 4. * exit))
            })
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(RADIUS))
            .border_1()
            .border_color(alpha(ink.overlay, 0.12))
            .bg(alpha(ink.glass, if ink.light { 0.72 } else { 0.35 }))
            .font_family(crate::theme::ui_font())
            .text_color(hex(ink.text))
            .text_size(px(13.))
            .child(self.render_topbar(ink, cx))
            .child(
                // `.stage-body`
                div().flex_1().min_h_0().flex().flex_col().pt(px(6.)).px(px(26.)).pb(px(14.)).overflow_hidden().child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .opacity(entering)
                        .top(px(8. * (1. - entering)))
                        .child(body),
                ),
            )
            .child(self.render_footer(ink, cx))
            .children(self.render_menu(ink, cx))
    }
}

impl Onboarding {
    /// `.stage-topbar`: drag region + the language menu.
    fn render_topbar(&self, ink: Ink, cx: &mut Context<Self>) -> impl IntoElement {
        let current = LANGUAGES
            .iter()
            .find(|(code, _)| *code == self.selection.language)
            .map(
                |(code, label)| {
                    if *code == "auto" { t("settings.language.auto").to_string() } else { label.to_string() }
                },
            )
            .unwrap_or_else(|| self.selection.language.clone());
        div()
            .id("onboarding-topbar")
            .flex_none()
            .h(px(44.))
            .pt(px(12.))
            .px(px(16.))
            .flex()
            .items_center()
            .justify_end()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .child(
                div()
                    .id("onboarding-language")
                    .test_support()
                    .map(|el| crate::ui::popover_trigger(el, Menu::Language.trigger()))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(26.))
                    .px(px(9.))
                    .rounded(px(8.))
                    .text_size(px(12.))
                    .text_color(hex(ink.muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(ink.overlay, 0.07)).text_color(hex(ink.text)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.menu = if this.menu == Some(Menu::Language) { None } else { Some(Menu::Language) };
                        cx.notify();
                    }))
                    .child(svg().path("icons/onboarding/globe.svg").size(px(13.)).text_color(hex(ink.muted)))
                    .child(current)
                    .child(
                        svg()
                            .path(crate::assets::ui_icon("actions", "chevron-down"))
                            .size(px(11.))
                            .text_color(hex(ink.muted)),
                    ),
            )
    }

    /// `.stage-footer`: Back · step dots · Skip + primary.
    fn render_footer(&self, ink: Ink, cx: &mut Context<Self>) -> impl IntoElement {
        let step = self.step;
        let primary_key = match step {
            0 => "onboarding.action.start",
            3 => "onboarding.action.enter",
            _ => "onboarding.action.continue",
        };
        let ghost = |id: &'static str, label: SharedString| {
            div()
                .id(id)
                .test_support()
                .h(px(30.))
                .px(px(11.))
                .flex()
                .items_center()
                .rounded(px(8.))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(hex(ink.muted))
                .cursor_pointer()
                .hover(|s| s.bg(alpha(ink.overlay, 0.07)).text_color(hex(ink.text)))
                .child(label)
        };
        div()
            .flex_none()
            .h(px(58.))
            .px(px(24.))
            .flex()
            .items_center()
            .border_t_1()
            .border_color(alpha(ink.overlay, 0.09))
            .child(div().flex_1().when(step > 0, |el| {
                el.child(
                    ghost("onboarding-back", t("onboarding.action.back")).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.go_to(this.step.saturating_sub(1), cx)),
                    ),
                )
            }))
            .child(
                // `.step-dots`
                div().flex().items_center().gap(px(6.)).children((0..4).map(|i| {
                    let active = i == step;
                    div()
                        .id(("onboarding-dot", i))
                        .test_support()
                        .p(px(3.))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.go_to(i, cx)))
                        .child(div().h(px(6.)).w(px(if active { 18. } else { 6. })).rounded_full().bg(if active {
                            hex(ink.accent)
                        } else {
                            alpha(ink.overlay, 0.22)
                        }))
                })),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(6.))
                    .when(!(step == 3 && self.mode != Mode::Replay), |el| {
                        el.child(ghost("onboarding-skip", t("onboarding.action.skip")).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.exit_then(false, window, cx)),
                        ))
                    })
                    .child(
                        // `.primary-btn`
                        div()
                            .id("onboarding-primary")
                            .test_support()
                            .h(px(32.))
                            .px(px(15.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .rounded(px(9.))
                            .bg(hex(ink.accent))
                            .text_color(hex(
                                if state::accent_hex(self.selection.accent_id, true) == 0xecebe8 || ink.light {
                                    ink.accent_ink
                                } else {
                                    0xffffff
                                },
                            ))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.9))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                if this.step < 3 {
                                    this.go_to(this.step + 1, cx);
                                } else {
                                    this.exit_then(true, window, cx);
                                }
                            }))
                            .child(t(primary_key))
                            .child("→"),
                    ),
            )
    }

    /// STEP 0: Arrival.
    fn render_arrival(&self, ink: Ink, _cx: &mut Context<Self>) -> AnyElement {
        static ICON: std::sync::LazyLock<std::sync::Arc<Image>> = std::sync::LazyLock::new(|| {
            std::sync::Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!("../../assets/onboarding/app-icon.png").to_vec(),
            ))
        });
        let tools = &self.discovery.tools;
        let scanning = tools.is_empty() && !self.discovery.complete;
        let shown: Vec<_> = tools.iter().take(MAX_ARRIVAL_ICONS).collect();
        let overflow = tools.len().saturating_sub(shown.len());
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .child(
                // `.arrival-hero`
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .child(img(ImageSource::Image(ICON.clone())).size(px(88.)))
                    .child(
                        div()
                            .text_size(px(29.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(relative(1.15))
                            .child("Token Monitor"),
                    )
                    .child(
                        div()
                            .max_w(px(400.))
                            .text_size(px(14.))
                            .text_color(hex(ink.muted))
                            .line_height(relative(1.45))
                            .text_center()
                            .child(t("onboarding.welcome.tagline")),
                    )
                    .child(
                        // `.arrival-detected`
                        div()
                            .mt(px(8.))
                            .h(px(28.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(6.))
                            .children(shown.iter().map(|tool| tool_icon(&tool.client_id, 16., ink)))
                            .when(overflow > 0, |el| {
                                el.child(
                                    div().text_size(px(11.)).text_color(hex(ink.muted)).child(format!("+{overflow}")),
                                )
                            })
                            .when(scanning, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(7.))
                                        .text_size(px(12.))
                                        .text_color(hex(ink.muted))
                                        .child(div().size(px(6.)).rounded_full().bg(hex(ink.accent)).opacity(pulse()))
                                        .child(t("onboarding.welcome.scanning")),
                                )
                            }),
                    ),
            )
            .child(
                // `.privacy-line`
                div()
                    .mb(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(11.))
                    .text_color(hex(ink.muted))
                    .opacity(0.64)
                    .child(svg().path("icons/onboarding/lock.svg").size(px(12.)).text_color(hex(ink.muted)))
                    .child(t("onboarding.welcome.privacy")),
            )
            .into_any_element()
    }

    /// STEP 1: Live Discovery.
    fn render_discovery(&self, ink: Ink) -> AnyElement {
        let d = &self.discovery;
        let n = d.tools.len();
        let subtitle = if n > 0 && d.complete {
            t_with("onboarding.discovery.completeSubtitle", &[("count", &n.to_string())])
        } else if n > 0 {
            t_with("onboarding.discovery.partialSubtitle", &[("count", &n.to_string())])
        } else if d.complete {
            t("onboarding.discovery.emptySubtitle")
        } else {
            t("onboarding.discovery.scanningSubtitle")
        };
        let chip = |value: String, label: SharedString| {
            div()
                .flex()
                .items_baseline()
                .gap(px(4.))
                .py(px(5.))
                .px(px(10.))
                .rounded(px(8.))
                .bg(alpha(ink.overlay, 0.055))
                .border_1()
                .border_color(alpha(ink.overlay, 0.1))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .font_features(crate::ui::tabular_nums())
                        .child(value),
                )
                .child(div().text_size(px(11.)).text_color(hex(ink.muted)).child(label))
        };
        let (units, locale) = tm_core::compact::active();
        let header = div()
            .flex_none()
            .flex()
            .items_start()
            .justify_between()
            .gap(px(12.))
            .mb(px(14.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(step_title(t("onboarding.discovery.title")))
                            // `.live-pulse-badge` (steady once done)
                            .child(div().size(px(7.)).rounded_full().bg(hex(0x34c759)).opacity(if d.complete {
                                1.
                            } else {
                                pulse()
                            })),
                    )
                    .child(step_subtitle(subtitle, ink)),
            )
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .flex_none()
                    .child(chip(n.to_string(), t("onboarding.discovery.toolsUnit")))
                    .when(d.limits_count > 0, |el| {
                        el.child(chip(d.limits_count.to_string(), t("onboarding.discovery.limitsUnit")))
                    })
                    .child(chip(
                        tm_core::compact::format_tokens(d.total_tokens_month as f64, units, &locale),
                        t("onboarding.discovery.tokensUnit"),
                    )),
            );
        let content: AnyElement = if n == 0 {
            // Radar while scanning, the calm empty state once complete.
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(radar(ink, !d.complete))
                .when(d.complete, |el| {
                    el.child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t("onboarding.discovery.emptyTitle")),
                    )
                    .child(
                        div().text_size(px(12.)).text_color(hex(ink.muted)).child(t("onboarding.discovery.emptyNote")),
                    )
                })
                .into_any_element()
        } else {
            let overflow = n > MAX_BENTO;
            let visible: Vec<_> =
                if overflow { d.tools.iter().take(MAX_BENTO - 1).collect() } else { d.tools.iter().collect() };
            let columns = if n <= 4 { 2 } else { 3 };
            let total = d.total_tokens_month.max(1) as f64;
            let mut cards: Vec<AnyElement> = visible
                .iter()
                .enumerate()
                .map(|(i, tool)| {
                    let born = self.seen.iter().find(|(id, _)| *id == tool.client_id).map(|(_, at)| *at);
                    let spring = born.map_or(1., |at| crate::shell::bar_progress(at, (i as f32) * 28., 420.));
                    bento_card(tool, total, ink, units, &locale).opacity(spring).into_any_element()
                })
                .collect();
            if overflow {
                let rest: Vec<_> = d.tools.iter().skip(MAX_BENTO - 1).collect();
                cards.push(
                    bento_shell(ink)
                        .items_center()
                        .justify_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .gap(px(4.))
                                .children(rest.iter().take(4).map(|t| tool_icon(&t.client_id, 14., ink))),
                        )
                        .child(div().text_size(px(12.)).text_color(hex(ink.muted)).child(format!(
                            "+{} {}",
                            rest.len(),
                            t("onboarding.discovery.moreTools")
                        )))
                        .into_any_element(),
                );
            }
            let mut rows: Vec<AnyElement> = Vec::new();
            let mut iter = cards.into_iter().peekable();
            while iter.peek().is_some() {
                let row: Vec<AnyElement> = iter.by_ref().take(columns).collect();
                let missing = columns - row.len();
                rows.push(
                    div()
                        .flex()
                        .gap(px(10.))
                        .children(row.into_iter().map(|c| div().flex_1().min_w_0().child(c)))
                        .children((0..missing).map(|_| div().flex_1()))
                        .into_any_element(),
                );
            }
            div().flex_1().flex().flex_col().justify_center().gap(px(10.)).children(rows).into_any_element()
        };
        div().flex_1().flex().flex_col().child(header).child(content).into_any_element()
    }

    /// STEP 2: Desktop presence.
    fn render_presence(&self, ink: Ink, cx: &mut Context<Self>) -> AnyElement {
        let pol = if ink.light { "light" } else { "dark" };
        let notch_scene = if has_hardware_notch() { "notch-hardware" } else { "notch-pill" };
        let tray_scene = if cfg!(target_os = "windows") { "tray-win" } else { "tray-mac" };
        let p = &self.selection.presence;
        let mut cards: Vec<(&'static str, &'static str, SharedString, bool, bool)> =
            vec![("mainWidget", "main-widget", t("onboarding.presence.widget"), p.main_widget, true)];
        cards.push(("notch", notch_scene, t("onboarding.presence.notch"), p.notch, cfg!(target_os = "macos")));
        cards.push((
            "edgeDock",
            "edge-dock",
            t("onboarding.presence.edgeDock"),
            p.edge_dock,
            cfg!(any(target_os = "macos", target_os = "windows")),
        ));
        cards.push(("tray", tray_scene, t("onboarding.presence.tray"), p.tray, true));
        let card_els: Vec<AnyElement> = cards
            .into_iter()
            .enumerate()
            .map(|(index, (key, scene, title, on, available))| {
                let path: SharedString = format!("icons/onboarding/{scene}-{pol}.svg").into();
                // `cardStaggerIn`: 320ms, 35ms apart, rising 7px.
                let stagger = if crate::theme::reduce_motion() {
                    1.
                } else {
                    let t = (self.entered.elapsed().as_secs_f32() * 1000. - index as f32 * 35.) / 320.;
                    crate::shell::cubic_bezier(0.22, 1., 0.36, 1., t.clamp(0., 1.))
                };
                div()
                    .id(SharedString::from(format!("presence-{key}")))
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(px(13.))
                    .bg(alpha(ink.overlay, 0.04))
                    .border_1()
                    .border_color(if on { alpha(ink.accent, 0.78) } else { alpha(ink.overlay, 0.12) })
                    .top(px(7. * (1. - stagger)))
                    .when(on, |el| el.shadow_md())
                    // `.visual-card:hover`: a stronger edge and a lifted shadow.
                    .when(!on && available, |el| el.hover(|s| s.border_color(alpha(ink.overlay, 0.26)).shadow_md()))
                    .opacity(stagger * if available { 1. } else { 0.45 })
                    .when(available, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_presence(key, cx)))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .child(img(path).size_full().object_fit(ObjectFit::Cover)),
                    )
                    .child(
                        // `.visual-card-footer`
                        div()
                            .flex_none()
                            .h(px(36.))
                            .px(px(11.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .bg(alpha(ink.panel, 0.64))
                            .border_t_1()
                            .border_color(alpha(ink.overlay, 0.1))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(title),
                            )
                            .child(check_badge(on, ink)),
                    )
                    .into_any_element()
            })
            .collect();
        let mut iter = card_els.into_iter();
        let row1: Vec<AnyElement> = iter.by_ref().take(2).collect();
        let row2: Vec<AnyElement> = iter.collect();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .child(div().flex_none().mb(px(14.)).child(step_title(t("onboarding.presence.title"))))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(div().flex_1().min_h_0().flex().gap(px(12.)).children(row1))
                    .child(div().flex_1().min_h_0().flex().gap(px(12.)).children(row2)),
            )
            .into_any_element()
    }

    /// STEP 3: Style & launch.
    fn render_look(&self, ink: Ink, cx: &mut Context<Self>) -> AnyElement {
        let materials = state::material_choices(self.liquid_glass);
        let option = |id: SharedString, label: SharedString, checked: bool, art: AnyElement| {
            div()
                .id(id)
                .test_support()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .p(px(6.))
                .rounded(px(10.))
                .border_1()
                .border_color(if checked { alpha(ink.accent, 0.78) } else { alpha(ink.overlay, 0.1) })
                .bg(alpha(ink.overlay, if checked { 0.07 } else { 0.035 }))
                .cursor_pointer()
                .hover(|s| s.bg(alpha(ink.overlay, 0.08)))
                .child(art)
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(if checked { hex(ink.text) } else { hex(ink.muted) })
                        .child(label),
                )
        };
        let material_row = div().flex().gap(px(8.)).children(materials.into_iter().map(|m| {
            let checked = self.selection.material == m;
            option(
                SharedString::from(format!("material-{m}")),
                t(state::material_label_key(m)),
                checked,
                material_art(m, ink),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if this.selection.material != m {
                    this.selection.material = m;
                    this.selection.appearance_touched = true;
                    this.selection.material_touched = true;
                    this.preview_appearance(cx);
                }
            }))
        }));
        let appearance_row = div().flex().gap(px(8.)).children(
            [
                (Appearance::System, "system", "onboarding.look.appearanceAuto"),
                (Appearance::Dark, "dark", "onboarding.look.appearanceDark"),
                (Appearance::Light, "light", "onboarding.look.appearanceLight"),
            ]
            .into_iter()
            .map(|(a, id, key)| {
                option(
                    SharedString::from(format!("appearance-{id}")),
                    t(key),
                    self.selection.appearance == a,
                    appearance_art(a),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.selection.appearance = a;
                    this.selection.appearance_touched = true;
                    this.preview_appearance(cx);
                }))
            }),
        );
        let swatches =
            div().flex().gap(px(10.)).children(state::ACCENT_SWATCHES.iter().map(|(id, dark_hex, light_hex, _)| {
                let id: &'static str = id;
                let checked = self.selection.accent_id == id;
                let color = if ink.light { *light_hex } else { *dark_hex };
                div()
                    .id(SharedString::from(format!("accent-{id}")))
                    .test_support()
                    .size(px(22.))
                    .rounded_full()
                    .p(px(2.))
                    .border_2()
                    .border_color(if checked { hex(ink.text).into() } else { transparent_black() })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.selection.accent_id = id;
                        this.selection.appearance_touched = true;
                        this.preview_appearance(cx);
                    }))
                    .child(
                        div()
                            .size_full()
                            .rounded_full()
                            .bg(hex(color))
                            .border_1()
                            .border_color(alpha(ink.overlay, 0.2)),
                    )
            }));
        let collection_value = match self.selection.collection_mode.as_str() {
            "interval" => self.selection.collection_interval_ms.to_string(),
            "smart" => "smart".into(),
            _ => "live".into(),
        };
        let collection_label =
            COLLECTION.iter().find(|(v, _)| *v == collection_value).map(|(_, k)| t(k)).unwrap_or_default();
        let pill_card = |id: &'static str, icon: &'static str, label: SharedString, value: SharedString, menu: Menu| {
            div()
                .id(id)
                .test_support()
                .map(|el| crate::ui::popover_trigger(el, menu.trigger()))
                .flex_1()
                .min_w_0()
                .h(px(40.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(10.))
                .bg(alpha(ink.overlay, 0.045))
                .border_1()
                .border_color(alpha(ink.overlay, 0.1))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.menu = if this.menu == Some(menu) { None } else { Some(menu) };
                    cx.notify();
                }))
                .child(svg().path(icon).size(px(14.)).text_color(hex(ink.muted)))
                .child(div().flex_1().min_w_0().text_size(px(12.)).child(label))
                .child(div().text_size(px(12.)).text_color(hex(ink.muted)).truncate().child(value))
                .child(
                    svg()
                        .path(crate::assets::ui_icon("actions", "chevron-down"))
                        .size(px(11.))
                        .text_color(hex(ink.muted)),
                )
        };
        let login_on = self.selection.start_at_login;
        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(step_title(t("onboarding.look.title")))
            .child(
                div()
                    .flex()
                    .gap(px(16.))
                    .child(picker_section(t("onboarding.look.material"), material_row, ink))
                    .child(picker_section(t("onboarding.look.appearance"), appearance_row, ink)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(section_label(t("onboarding.look.accent"), ink))
                    .child(swatches),
            )
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(pill_card(
                        "onboarding-collection",
                        "icons/onboarding/pulse.svg",
                        t("onboarding.look.collection"),
                        collection_label,
                        Menu::Collection,
                    ))
                    .child(pill_card(
                        "onboarding-currency",
                        "icons/onboarding/currency.svg",
                        t("settings.currency.label"),
                        self.selection.currency.clone().into(),
                        Menu::Currency,
                    )),
            )
            .child(
                div()
                    .id("onboarding-login")
                    .test_support()
                    .h(px(40.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(10.))
                    .bg(alpha(ink.overlay, 0.045))
                    .border_1()
                    .border_color(alpha(ink.overlay, 0.1))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.selection.start_at_login = !this.selection.start_at_login;
                        cx.notify();
                    }))
                    .child(svg().path("icons/onboarding/power.svg").size(px(14.)).text_color(hex(ink.muted)))
                    .child(div().flex_1().text_size(px(12.)).child(t("onboarding.look.startAtLogin")))
                    .child(
                        // `.switch-track`
                        div()
                            .w(px(30.))
                            .h(px(18.))
                            .rounded_full()
                            .p(px(2.))
                            .flex()
                            .when(login_on, |el| el.justify_end())
                            .bg(if login_on { hex(ink.accent) } else { alpha(ink.overlay, 0.18) })
                            .child(div().size(px(14.)).rounded_full().bg(hex(if login_on {
                                ink.accent_ink
                            } else {
                                0xffffff
                            }))),
                    ),
            )
            .into_any_element()
    }

    /// The open select menu (language, collection, currency).
    fn render_menu(&self, ink: Ink, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu?;
        let items: Vec<(String, SharedString, bool)> = match menu {
            Menu::Language => LANGUAGES
                .iter()
                .map(|(code, label)| {
                    let text = if *code == "auto" { t("settings.language.auto") } else { SharedString::from(*label) };
                    (code.to_string(), text, self.selection.language == *code)
                })
                .collect(),
            Menu::Collection => {
                let current = match self.selection.collection_mode.as_str() {
                    "interval" => self.selection.collection_interval_ms.to_string(),
                    other => other.to_string(),
                };
                COLLECTION.iter().map(|(v, k)| (v.to_string(), t(k), current == *v)).collect()
            }
            Menu::Currency => tm_core::currency::CURRENCIES
                .iter()
                .map(|c| {
                    (
                        c.code.to_string(),
                        SharedString::from(format!("{} {}", c.code, c.symbol)),
                        self.selection.currency == c.code,
                    )
                })
                .collect(),
        };
        let anchor = match menu {
            Menu::Language => div().absolute().top(px(44.)).right(px(16.)),
            Menu::Collection => div().absolute().bottom(px(58. + 14. + 52. + 46.)).left(px(26.)),
            Menu::Currency => div().absolute().bottom(px(58. + 14. + 52. + 46.)).right(px(26.)),
        };
        Some(
            deferred(
                anchor.child(
                    div()
                        .id("onboarding-menu")
                        .occlude()
                        .w(px(220.))
                        .max_h(px(260.))
                        .overflow_y_scroll()
                        .p(px(4.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .rounded(px(11.))
                        .border_1()
                        .border_color(alpha(ink.overlay, 0.16))
                        .bg(alpha(ink.glass, 0.97))
                        .shadow_lg()
                        .map(|el| {
                            crate::ui::popover_outside(
                                el,
                                menu.trigger(),
                                cx.listener(|this, _, _, cx| {
                                    this.menu = None;
                                    cx.notify();
                                }),
                            )
                        })
                        .children(items.into_iter().map(|(value, label, current)| {
                            div()
                                .id(SharedString::from(format!("onboarding-menu-{value}")))
                                .test_support()
                                .h(px(28.))
                                .px(px(8.))
                                .flex()
                                .items_center()
                                .rounded(px(7.))
                                .text_size(px(12.))
                                .text_color(if current { hex(ink.text) } else { hex(ink.muted) })
                                .when(current, |el| el.bg(alpha(ink.overlay, 0.08)))
                                .hover(|s| s.bg(alpha(ink.overlay, 0.07)).text_color(hex(ink.text)))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    match menu {
                                        Menu::Language => this.select_language(&value, cx),
                                        Menu::Collection => {
                                            match value.as_str() {
                                                "live" | "smart" => this.selection.collection_mode = value.clone(),
                                                ms => {
                                                    this.selection.collection_mode = "interval".into();
                                                    this.selection.collection_interval_ms =
                                                        ms.parse().unwrap_or(300_000);
                                                }
                                            }
                                            this.selection.collection_touched = true;
                                        }
                                        Menu::Currency => this.selection.currency = value.clone(),
                                    }
                                    this.menu = None;
                                    cx.notify();
                                }))
                                .child(label)
                        })),
                ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

// ------------------------------------------------------------ pieces

/// A 0.35–1 opacity breathing pulse (`scan-status-dot` / `live-pulse-badge`).
fn pulse() -> f32 {
    if crate::theme::reduce_motion() {
        return 1.;
    }
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f32()).unwrap_or(0.);
    0.35 + 0.65 * (0.5 + 0.5 * (t * std::f32::consts::PI / 0.8).sin())
}

fn step_title(text: SharedString) -> impl IntoElement {
    div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).line_height(relative(1.25)).child(text)
}

fn step_subtitle(text: SharedString, ink: Ink) -> impl IntoElement {
    div().mt(px(2.)).text_size(px(12.)).text_color(hex(ink.muted)).line_height(relative(1.3)).child(text)
}

fn section_label(text: SharedString, ink: Ink) -> impl IntoElement {
    div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(hex(ink.muted)).child(text)
}

fn picker_section(label: SharedString, grid: impl IntoElement, ink: Ink) -> impl IntoElement {
    div().flex_1().min_w_0().flex().flex_col().gap(px(8.)).child(section_label(label, ink)).child(grid)
}

/// `hasMacHardwareNotch()`: a screen with a top safe-area inset.
fn has_hardware_notch() -> bool {
    cfg!(target_os = "macos") && crate::notch::screen::read_screens().native.iter().any(|s| s.safe_top > 0.)
}

/// `.check-badge`
fn check_badge(on: bool, ink: Ink) -> impl IntoElement {
    div()
        .size(px(17.))
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(if on { hex(ink.accent) } else { alpha(ink.overlay, 0.25) })
        .when(on, |el| el.bg(hex(ink.accent)))
        .child(svg().path(crate::assets::ui_icon("actions", "check")).size(px(11.)).text_color(if on {
            hex(ink.accent_ink)
        } else {
            transparent_black().into()
        }))
}

/// `row-icon row-icon-<id> ink-icon`: the tool's mark in the stage ink.
fn tool_icon(id: &str, size: f32, ink: Ink) -> AnyElement {
    let icon = tm_core::catalog::client(id)
        .map(|v| crate::assets::brand_icon(v.icon))
        .unwrap_or_else(|| crate::assets::brand_icon("token-monitor"));
    svg().path(icon).size(px(size)).flex_none().text_color(hex(ink.text)).into_any_element()
}

fn bento_shell(ink: Ink) -> Div {
    div()
        .h(px(64.))
        .flex()
        .flex_col()
        .justify_between()
        .p(px(10.))
        .rounded(px(11.))
        .bg(alpha(ink.overlay, 0.045))
        .border_1()
        .border_color(alpha(ink.overlay, 0.1))
}

/// `.tool-bento-card`
fn bento_card(tool: &state::Tool, total: f64, ink: Ink, units: tm_core::compact::Units, locale: &str) -> Div {
    let tokens: SharedString = if tool.month_tokens > 0 {
        tm_core::compact::format_tokens(tool.month_tokens as f64, units, locale).into()
    } else if tool.has_balance {
        t("onboarding.discovery.balanceTag")
    } else {
        t("onboarding.discovery.quotaTag")
    };
    let head = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(
            div().flex().items_center().gap(px(6.)).min_w_0().child(tool_icon(&tool.client_id, 14., ink)).child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .child(tool.display_name.clone()),
            ),
        )
        .child(div().flex_none().text_size(px(12.)).font_features(crate::ui::tabular_nums()).child(tokens));
    let sub: AnyElement = match (tool.has_limits, tool.remaining_percent) {
        (true, Some(pct)) => {
            let label = if tool.accounts > 1 {
                format!(
                    "{} · {pct}%",
                    t_with("onboarding.discovery.accountsTag", &[("count", &tool.accounts.to_string())])
                )
            } else {
                format!("{pct}%")
            };
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .h(px(4.))
                        .rounded_full()
                        .bg(alpha(ink.overlay, 0.12))
                        .child(div().h_full().w(relative(pct as f32 / 100.)).rounded_full().bg(hex(ink.text))),
                )
                .child(div().text_size(px(11.)).text_color(hex(ink.muted)).child(label))
                .into_any_element()
        }
        _ => {
            let label = if tool.has_balance {
                t("onboarding.discovery.balanceTag")
            } else if tool.accounts > 1 {
                t_with("onboarding.discovery.accountsTag", &[("count", &tool.accounts.to_string())])
            } else if tool.has_limits {
                t("onboarding.discovery.quotaTag")
            } else {
                t("onboarding.discovery.tokensUnit")
            };
            let share = (tool.month_tokens > 0).then(|| {
                let share = (tool.month_tokens as f64 / total * 100.).clamp(0., 100.);
                if share >= 1. {
                    format!("{}%", share.round())
                } else if share >= 0.1 {
                    format!("{share:.1}%")
                } else {
                    "<0.1%".to_string()
                }
            });
            div()
                .flex()
                .justify_between()
                .text_size(px(11.))
                .text_color(hex(ink.muted))
                .child(label)
                .children(share)
                .into_any_element()
        }
    };
    bento_shell(ink).child(head).child(sub)
}

/// `.radar-core`: rings, a sweep while scanning, Σ in the centre.
fn radar(ink: Ink, sweeping: bool) -> impl IntoElement {
    let angle = if sweeping && !crate::theme::reduce_motion() {
        let t =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f32()).unwrap_or(0.);
        (t / 2.4).fract()
    } else {
        0.
    };
    let ring = |d: f32, a: f32| {
        div()
            .absolute()
            .size(px(d))
            .left(px((140. - d) / 2.))
            .top(px((140. - d) / 2.))
            .rounded_full()
            .border_1()
            .border_color(alpha(ink.overlay, a))
    };
    div()
        .relative()
        .size(px(140.))
        .child(ring(140., 0.08))
        .child(ring(100., 0.11))
        .child(ring(60., 0.15))
        .when(sweeping, |el| {
            el.child(
                div()
                    .absolute()
                    .left(px(70. + 64. * (angle * std::f32::consts::TAU).cos() - 3.))
                    .top(px(70. + 64. * (angle * std::f32::consts::TAU).sin() - 3.))
                    .size(px(6.))
                    .rounded_full()
                    .bg(hex(ink.accent))
                    .opacity(0.8),
            )
        })
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(22.))
                .font_weight(FontWeight::BOLD)
                .child("Σ"),
        )
}

/// `.mini-thumb-art.mini-mat-<material>`
fn material_art(material: &str, ink: Ink) -> AnyElement {
    let (bg, a) = match material {
        "solid" => (ink.glass, 0.96),
        "liquid-glass-clear" => (ink.overlay, 0.08),
        "liquid-glass" => (ink.overlay, 0.16),
        _ => (ink.glass, 0.55),
    };
    div()
        .w_full()
        .h(px(40.))
        .rounded(px(7.))
        .bg(linear_gradient(135., linear_color_stop(rgb(0x5a7fb5), 0.), linear_color_stop(rgb(0xc98b6b), 1.)))
        .p(px(7.))
        .child(div().size_full().rounded(px(5.)).bg(alpha(bg, a)).border_1().border_color(alpha(ink.overlay, 0.2)))
        .into_any_element()
}

/// `.mini-appearance-auto|dark|light`
fn appearance_art(appearance: Appearance) -> AnyElement {
    let win = |light: bool| {
        div().flex_1().h_full().bg(rgb(if light { 0xf2f2f0 } else { 0x1c1c1c })).p(px(5.)).child(
            div()
                .w(relative(0.6))
                .h(px(3.))
                .rounded_full()
                .bg(rgb(if light { 0x1f1e1c } else { 0xecebe8 }))
                .opacity(0.6),
        )
    };
    let art = div().w_full().h(px(40.)).rounded(px(7.)).overflow_hidden().flex();
    match appearance {
        Appearance::System => art.child(win(true)).child(win(false)),
        Appearance::Dark => art.child(win(false)),
        Appearance::Light => art.child(win(true)),
    }
    .into_any_element()
}
