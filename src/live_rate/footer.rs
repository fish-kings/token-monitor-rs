//! The main window's live-rate surfaces (renderer `app.js`):
//! - `#liveTokenRate` (`renderLiveTokenRate`): the opt-in footer reading
//!   (`showLiveTokenRate`), click switches tok/s ↔ TPM, hover opens the
//!   `#liveTokenRateCard` popover with the full card;
//! - `#tokenRateReveal` (`renderTitleTokenRate`): the period-average rate
//!   revealed beside the compact Σ title on hover, click switches the unit,
//!   a sustained hold runs the boost (`createTokenRateBoostController`).

use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::tracker::{BoostController, BoostPhase, Counters, token_burn_per_minute, token_rate_per_second};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};

#[derive(Default)]
struct FooterState {
    /// `#liveTokenRateCard:popover-open`
    card_open: bool,
    hover_button: bool,
    hover_card: bool,
    /// `liveTokenRateRenderedRevision` + when `.is-fresh` started.
    rendered_revision: u64,
    fresh_at: Option<Instant>,
    boost: BoostController,
    epoch: Option<Instant>,
    /// The projection expiry a repaint is already scheduled for.
    wake_at: Option<i64>,
    /// `.app-title-mark:hover` / `.live-dot:hover` (the reveal is a sibling).
    mark_hovered: bool,
    /// The reveal's open target and when its transition started.
    reveal_open: bool,
    reveal_at: Option<Instant>,
}

thread_local! {
    static STATE: RefCell<FooterState> = RefCell::new(FooterState::default());
}

fn with<R>(f: impl FnOnce(&mut FooterState) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// A monotonic millisecond clock for the boost (`performance.now()`).
fn clock_ms() -> f64 {
    with(|s| s.epoch.get_or_insert_with(Instant::now).elapsed().as_secs_f64() * 1000.0)
}

const FRESH_MS: u128 = 650;
/// The reveal's `18ch` cap at 10px and its 180ms transition.
const REVEAL_MAX_W: f32 = 108.;
const REVEAL_S: f32 = 0.18;

/// CSS `ease` (`cubic-bezier(0.25, 0.1, 0.25, 1)`).
fn ease(t: f32) -> f32 {
    let (x1, y1, x2, y2) = (0.25f32, 0.1f32, 0.25f32, 1.0f32);
    let bez = |a: f32, b: f32, u: f32| 3. * a * u * (1. - u).powi(2) + 3. * b * u * u * (1. - u) + u.powi(3);
    // Solve x(u) = t by bisection, then read y(u).
    let (mut lo, mut hi) = (0f32, 1f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.;
        if bez(x1, x2, mid) < t { lo = mid } else { hi = mid }
    }
    bez(y1, y2, (lo + hi) / 2.)
}

impl TokenMonitor {
    /// `currentTokenRateValue()`: the selected period's average.
    fn title_token_rate(&self) -> (f64, bool) {
        let p = self.current_period();
        let mut c = Counters::new(p.timed_tokens as f64, p.timed_output_tokens as f64, p.timed_duration_ms as f64);
        if p.timed_duration_ms == 0
            && let Some((tokens, output, duration)) = super::demo_period_counters(chrono::Utc::now().timestamp_millis())
        {
            c = Counters::new(tokens, output, duration);
        }
        let burn = self.token_rate_burn();
        (if burn { token_burn_per_minute(&c) } else { token_rate_per_second(&c) }, burn)
    }

    /// `#tokenRateReveal` (`renderTitleTokenRate`); `None` outside the
    /// compact title states, where the element takes no room.
    pub(crate) fn render_token_rate_reveal(&self, compact: bool, room: f32, window: &Window) -> Option<AnyElement> {
        if !compact {
            return None;
        }
        let (rate, burn) = self.title_token_rate();
        let now = clock_ms();
        let snapshot = with(|s| {
            s.boost.refresh(rate, burn, now);
            if !s.boost.step(now) {
                return None;
            }
            s.boost.snapshot(now)
        });
        if snapshot.is_some() {
            window.request_animation_frame();
        }
        let display = snapshot.map_or(rate, |b| b.display_rate);
        let shown_burn = snapshot.map_or(burn, |b| b.burn);
        // `tokenRateText`: a sub-0.5 rate is no data.
        let text = if display.round() > 0.0 {
            t_with(
                if shown_burn { "home.tokenRateBurn" } else { "home.tokenRate" },
                &[("value", &tm_core::compact::format(display))],
            )
            .to_string()
        } else {
            String::new()
        };
        let phase = snapshot.map(|b| b.phase);
        // The open state's colour and opacity; `None` = collapsed.
        let open = match phase {
            Some(BoostPhase::Boosting) => Some((theme::accent(), 0.96)),
            Some(BoostPhase::Settling) => Some((theme::text(), 0.82)),
            None if !text.is_empty() && with(|s| s.mark_hovered) => Some((theme::text(), 0.82)),
            None => None,
        };
        // `transition: max-width / color / opacity 180ms ease`.
        let progress = with(|s| {
            let target = open.is_some();
            if s.reveal_open != target {
                s.reveal_open = target;
                let reverse = s.reveal_at.map_or(1.0, |at| (at.elapsed().as_secs_f32() / REVEAL_S).min(1.0));
                // A reversal mid-way starts from where the last one stopped.
                s.reveal_at = Some(Instant::now() - Duration::from_secs_f32((1.0 - reverse) * REVEAL_S));
            }
            if crate::theme::reduce_motion() {
                return 1.0;
            }
            s.reveal_at.map_or(1.0, |at| (at.elapsed().as_secs_f32() / REVEAL_S).min(1.0))
        });
        if progress < 1.0 {
            window.request_animation_frame();
        }
        let eased = ease(progress);
        let shown = if open.is_some() { eased } else { 1.0 - eased };
        let (color, opacity) = open.unwrap_or((theme::text(), 0.82));
        // Beside the macOS window buttons the row can be shorter than the
        // reading: it shrinks to fit, then ends in an ellipsis.
        let size = theme::ts(10.);
        let face = Font { weight: FontWeight::MEDIUM, ..font(theme::ui_font()) };
        let natural = f32::from(crate::app::text_width(window, &text, face, size));
        let size = if natural > room { (size * (room / natural)).max(px(7.)) } else { size };
        let el = div()
            .id("token-rate-reveal")
            .test_support()
            .min_w_0()
            .ml(px(6.))
            .truncate()
            .text_size(size)
            .font_weight(FontWeight::MEDIUM)
            .line_height(relative(1.))
            // `max-width: 18ch` (10px text).
            .max_w(px(REVEAL_MAX_W * shown))
            .text_color(if open.is_some() || shown > 0.0 { color } else { theme::muted() })
            .opacity(opacity * shown)
            .child(text);
        Some(el.into_any_element())
    }

    /// The Σ mark + live dot hit area (`.app-title-mark` / `.live-dot`):
    /// hover reveals the rate, a press holds the boost, a click switches
    /// the unit. Only the compact title states take pointer input.
    pub(crate) fn title_mark_input(&self, el: Div, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let el = el.id("app-title-mark").test_support();
        if !compact {
            return el.into_any_element();
        }
        // Inline upstream: the mark keeps its width beside the reveal.
        el.flex_none()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let (rate, burn) = this.title_token_rate();
                    let reduced = crate::theme::reduce_motion();
                    let now = clock_ms();
                    if with(|s| s.boost.start(rate, burn, true, reduced, now)) {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    let (rate, _) = this.title_token_rate();
                    let now = clock_ms();
                    with(|s| s.boost.release(rate, now));
                    cx.notify();
                }),
            )
            .on_hover(cx.listener(|_, hovered: &bool, _, cx| {
                with(|s| s.mark_hovered = *hovered);
                // Leaving the mark cancels a hold but keeps a release settling.
                if !hovered {
                    with(|s| s.boost.cancel(true, true));
                }
                cx.notify();
            }))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if with(|s| s.boost.consume_click()) {
                    return;
                }
                with(|s| s.boost.cancel(false, false));
                this.toggle_token_rate_mode(cx);
            }))
            .into_any_element()
    }

    /// `#liveTokenRate` + `#liveTokenRateCard`; `None` while the setting is
    /// off or something obscures the footer centre
    /// (`syncLiveTokenRateFooterState`).
    pub(crate) fn render_live_token_rate(&mut self, obscured: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.settings.appearance.show_live_token_rate || self.settings_open {
            with(|s| s.card_open = false);
            return None;
        }
        if obscured {
            with(|s| s.card_open = false);
            return None;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let projected = self.desktop_live_rates(now);
        // `scheduleDesktopLiveRateExpiry`: repaint when the reading idles or clears.
        if let Some(at) = projected.expires_at.filter(|at| *at > now)
            && with(|s| {
                s.wake_at != Some(at) && {
                    s.wake_at = Some(at);
                    true
                }
            })
        {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis((at - now + 20).max(1000) as u64)).await;
                with(|s| s.wake_at = None);
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        let reading = projected.desktop;
        let burn = self.token_rate_burn();
        let details = super::describe(reading.sample.as_ref(), burn);
        let idle = reading.sample.as_ref().is_none_or(|s| s.idle);
        // `.is-fresh`: a new revision flashes the icon.
        let fresh = with(|s| {
            match reading.sample.as_ref() {
                None => s.rendered_revision = 0,
                Some(sample) if !sample.idle && sample.revision != s.rendered_revision => {
                    s.rendered_revision = sample.revision;
                    s.fresh_at = Some(Instant::now());
                }
                _ => {}
            }
            if idle {
                s.fresh_at = None;
            }
            s.fresh_at.map(|at| at.elapsed().as_millis()).filter(|ms| *ms < FRESH_MS)
        });
        if fresh.is_some() {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(FRESH_MS as u64)).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        // The icon's `live-token-rate-flash` scale curve.
        let flash = fresh.map_or(1.0, |ms| {
            let p = ms as f32 / FRESH_MS as f32;
            if p < 0.42 { 0.86 + (1.13 - 0.86) * (p / 0.42) } else { 1.13 - 0.13 * ((p - 0.42) / 0.58) }
        });
        let scope = t(
            if self.settings.sync.hub_mode.is_shared() && self.settings.appearance.live_token_rate_scope != "device" {
                "settings.appearance.liveTokenRateScopeAll"
            } else {
                "settings.appearance.liveTokenRateScopeDevice"
            },
        );
        let label_key = match (idle && reading.sample.is_some(), burn) {
            (true, true) => "home.liveTokenRate.burnIdleTitle",
            (true, false) => "home.liveTokenRate.speedIdleTitle",
            (false, true) => "home.liveTokenRate.burnTitle",
            (false, false) => "home.liveTokenRate.speedTitle",
        };
        let label = t_with(label_key, &[("value", &details.reading), ("scope", &scope)]);
        let button = div()
            .id("live-token-rate")
            .test_support()
            .absolute()
            .left(relative(0.5))
            .ml(px(-58.))
            .w(px(116.))
            .h(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .h_full()
                    .max_w(px(116.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .px(px(7.))
                    .rounded(px(7.))
                    .text_color(theme::text())
                    .when(idle, |el| el.opacity(0.52))
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.055)))
                    .child(
                        svg()
                            .path(crate::assets::ui_icon("actions", "zap"))
                            .size(px(14. * flash))
                            .flex_none()
                            .text_color(theme::accent()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::ts(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(details.reading.clone()),
                    )
                    .child(div().absolute().size_0().overflow_hidden().child(label)),
            )
            .on_hover(cx.listener(|_, hovered: &bool, _, cx| {
                with(|s| {
                    s.hover_button = *hovered;
                    s.card_open = s.hover_button || s.hover_card;
                });
                cx.notify();
            }))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                with(|s| s.boost.cancel(false, false));
                this.toggle_token_rate_mode(cx);
            }));
        let open = with(|s| s.card_open);
        let card = open.then(|| {
            let width = (self.viewport_width - 24.).min(282.);
            let body = super::card::render("live-token-rate-card", &details, &reading.history, now, 1.0, {
                let entity = cx.entity().downgrade();
                move |_, cx| {
                    if let Some(entity) = entity.upgrade() {
                        entity.update(cx, |this, cx| this.toggle_token_rate_mode(cx));
                    }
                }
            });
            deferred(
                div().absolute().left(relative(0.5)).ml(px(-width / 2.)).bottom(px(30. + 5.)).child(
                    div()
                        .id("live-token-rate-card")
                        .test_support()
                        .occlude()
                        .w(px(width))
                        .max_h(px(420.))
                        .overflow_y_scroll()
                        .border_1()
                        .border_color(alpha(theme::line_rgb(), 0.22))
                        .rounded(px(7.))
                        .bg(alpha(theme::glass_rgb(), 0.9))
                        .shadow_lg()
                        .map(crate::native::glass_chrome::popup)
                        .px(px(14.))
                        .pt(px(12.))
                        .pb(px(10.))
                        .on_hover(cx.listener(|_, hovered: &bool, _, cx| {
                            with(|s| {
                                s.hover_card = *hovered;
                                s.card_open = s.hover_button || s.hover_card;
                            });
                            cx.notify();
                        }))
                        .child(body),
                ),
            )
        });
        Some(div().absolute().inset_0().child(button).children(card).into_any_element())
    }
}
