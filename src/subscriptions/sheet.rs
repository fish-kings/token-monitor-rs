//! The frame the subscription editor stands in — port of `#subscriptionSheet`
//! (`styles.css`, `app.js` `setSubscriptionSheetOpen` / `closeSubscriptionEditor`
//! / `morphSubscriptionSheet` and the grabber) and the Dashboard's drawer — and
//! the pieces it is made of: `subscriptionUi.reveal`, grouped rows, links,
//! buttons and number fields.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{InputState, MoveDown, MoveUp};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::app::TokenMonitor;
use crate::subscriptions::editor::EditorState;
use crate::theme::{self, alpha, ts};

#[cfg(feature = "driver")]
pub(crate) type Tappable = gpui_kit::base::test_support::Observed<Stateful<Div>>;
#[cfg(not(feature = "driver"))]
pub(crate) type Tappable = Stateful<Div>;

/// The accordion timing the sheet's height and its blocks share.
const MORPH: Duration = Duration::from_millis(250);

fn standard(t: f32) -> f32 {
    crate::shell::cubic_bezier(0.4, 0., 0.2, 1., t)
}

/// `cubic-bezier(0.32, 0.72, 0, 1)`: the sheet's slide.
fn slide_curve(t: f32) -> f32 {
    crate::shell::cubic_bezier(0.32, 0.72, 0., 1., t)
}

/// `cubic-bezier(0.22, 1, 0.36, 1)`: the drawer's.
fn drawer_curve(t: f32) -> f32 {
    crate::shell::cubic_bezier(0.22, 1., 0.36, 1., t)
}

#[derive(Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
    curve: fn(f32) -> f32,
}

impl Tween {
    fn rest(value: f32) -> Self {
        Tween { from: value, to: value, start: Instant::now(), duration: Duration::ZERO, curve: standard }
    }

    fn done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.start) >= self.duration
    }

    fn at(&self, now: Instant) -> f32 {
        if self.done(now) {
            return self.to;
        }
        let t = now.saturating_duration_since(self.start).as_secs_f32() / self.duration.as_secs_f32();
        self.from + (self.to - self.from) * (self.curve)(t)
    }

    /// Towards `to` from where it is now; at once with Reduce Motion.
    fn go(&mut self, to: f32, duration: Duration, curve: fn(f32) -> f32) {
        let now = Instant::now();
        let from = self.at(now);
        let still = theme::reduce_motion() || from == to;
        *self = Tween { from, to, start: now, duration: if still { Duration::ZERO } else { duration }, curve };
    }
}

/// `subscriptionUi.reveal`: one block easing its height open or shut.
struct Reveal {
    show: bool,
    /// 0 shut, 1 open.
    open: Tween,
    /// The block's own height, as last laid out, and the gap it takes along.
    full: Rc<Cell<f32>>,
    gap: f32,
}

/// The blocks of one editor step, by name.
#[derive(Clone, Default)]
pub(crate) struct Reveals(Rc<RefCell<HashMap<&'static str, Reveal>>>);

/// What a block looks like in this frame.
pub(crate) struct Revealing {
    open: f32,
    moving: bool,
    full: Rc<Cell<f32>>,
    gap: f32,
}

impl Reveals {
    /// `settled`: a step's blocks stand as they are when it comes in.
    pub(crate) fn settle(&self) {
        self.0.borrow_mut().clear();
    }

    /// Show or hide the block `key`; `None` when there is nothing of it to
    /// draw. `gap` is its parent's, which opens with it.
    pub(crate) fn block(&self, key: &'static str, show: bool, gap: f32, window: &mut Window) -> Option<Revealing> {
        let now = Instant::now();
        let mut blocks = self.0.borrow_mut();
        let block = blocks.entry(key).or_insert_with(|| Reveal {
            show,
            open: Tween::rest(f32::from(u8::from(show))),
            full: Default::default(),
            gap,
        });
        if block.show != show {
            block.show = show;
            block.open.go(f32::from(u8::from(show)), MORPH, standard);
        }
        let moving = !block.open.done(now);
        if moving {
            window.request_animation_frame();
        }
        (moving || show).then(|| Revealing { open: block.open.at(now), moving, full: block.full.clone(), gap })
    }

    /// How much taller the content gets once every block is where it goes.
    fn remaining(&self) -> f32 {
        let now = Instant::now();
        self.0.borrow().values().map(|b| (b.open.to - b.open.at(now)) * (b.full.get() + b.gap)).sum()
    }
}

impl Revealing {
    pub(crate) fn wrap(self, content: impl IntoElement) -> AnyElement {
        let full = self.full;
        let shown = px(full.get() * self.open);
        let inner = div().relative().flex_none().w_full().child(content).child(measure(full));
        if !self.moving {
            return inner.into_any_element();
        }
        div()
            .flex()
            .flex_col()
            .w_full()
            .h(shown)
            .mt(px(-self.gap * (1. - self.open)))
            .overflow_hidden()
            .opacity(self.open)
            .child(inner)
            .into_any_element()
    }
}

/// Keeps the height of the element it is laid over in `height`.
fn measure(height: Rc<Cell<f32>>) -> impl IntoElement {
    canvas(move |bounds, _, _| height.set(bounds.size.height.into()), |_, _, _, _| {}).absolute().inset_0()
}

/// A pull on the grabber: where it began and how far down it is.
struct Pull {
    from: Pixels,
    by: f32,
}

/// Where the sheet is: sliding in or out, growing, or in the hand.
struct Motion {
    /// 0 in place, 1 out of sight.
    slide: Tween,
    /// Laid out once, so it can start to slide in.
    entered: bool,
    height: Tween,
    /// The height it is on its way to, and the window's it was fitted into.
    target: Option<(f32, f32)>,
    pull: Option<Pull>,
    /// The service picker was up in the last frame: what is typed into its
    /// search resizes the sheet without easing.
    picker: bool,
    content: Rc<Cell<f32>>,
    footer: Rc<Cell<f32>>,
}

impl Default for Motion {
    fn default() -> Self {
        Motion {
            slide: Tween::rest(1.),
            entered: false,
            height: Tween::rest(0.),
            target: None,
            pull: None,
            picker: false,
            content: Default::default(),
            footer: Default::default(),
        }
    }
}

impl Motion {
    /// `morphSubscriptionSheet`: the content is laid out at its new height and
    /// the sheet eases to it. Whether it moved.
    fn fit(&mut self, natural: f32, window_height: f32, ease: bool) -> bool {
        let to = natural.min(window_height * 0.88);
        let ease = match self.target {
            Some((was, _)) if (was - to).abs() < 0.5 => return false,
            Some((_, window)) => ease && window == window_height && self.pull.is_none(),
            None => false,
        };
        if ease {
            self.height.go(to, MORPH, standard);
        } else {
            self.height = Tween::rest(to);
        }
        self.target = Some((to, window_height));
        true
    }
}

/// The controls outside the sheet that open it, so that focus can go back.
#[derive(Default)]
struct Openers {
    handles: HashMap<String, FocusHandle>,
    /// The ones drawn in this frame, and where.
    drawn: HashSet<String>,
    bounds: HashMap<String, Bounds<Pixels>>,
}

/// A sheet that is on its way out.
struct Closing {
    editor: EditorState,
    /// Focus was in it, so it goes back to what opened it.
    restore: Option<bool>,
}

#[derive(Default)]
pub(crate) struct SheetFrame {
    motion: Rc<RefCell<Motion>>,
    openers: Rc<RefCell<Openers>>,
    /// `subscriptionDrawerOpener`: what the Dashboard's drawer came from.
    opener: Option<FocusHandle>,
    closing: Option<Box<Closing>>,
    /// The record whose row is to stay in sight above the sheet.
    keep: Option<String>,
    scroll: Option<(ScrollHandle, Tween)>,
    /// A press held on a number field's arrow.
    pub(crate) stepping: Option<Task<()>>,
}

impl SheetFrame {
    /// The focus of a control that opens the sheet, drawn in this frame.
    pub(crate) fn opener(&self, key: impl Into<String>, cx: &App) -> FocusHandle {
        let key = key.into();
        let mut openers = self.openers.borrow_mut();
        openers.drawn.insert(key.clone());
        openers.handles.entry(key).or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0)).clone()
    }

    /// [`Self::opener`] for a record's row, which also says where it is.
    pub(crate) fn opener_row(&self, key: String, cx: &App) -> (FocusHandle, impl IntoElement + use<>) {
        let focus = self.opener(key.clone(), cx);
        let (openers, ring) = (self.openers.clone(), focus.clone());
        let place = canvas(
            move |bounds, _, _| {
                openers.borrow_mut().bounds.insert(key, bounds);
            },
            // `outline: 2px solid rgba(var(--accent-rgb), 0.35); outline-offset: -2px`
            move |bounds, (), window, _| {
                if ring.is_focused(window) && window.last_input_was_keyboard() {
                    let color = alpha(theme::accent_rgb(), 0.35);
                    window.paint_quad(quad(bounds, px(8.), transparent_black(), px(2.), color, BorderStyle::Solid));
                }
            },
        )
        .absolute()
        .inset_0();
        (focus, place)
    }

    /// A sheet opens, or the open one moves to `keep`'s record.
    pub(crate) fn open(&mut self, moved: bool, keep: Option<String>, drawer: bool, window: &Window, cx: &App) {
        self.closing = None;
        self.keep = keep.filter(|_| !drawer);
        if moved {
            return;
        }
        self.opener = window.focused(cx);
        let mut motion = self.motion.borrow_mut();
        // One still on its way out comes back from where it is.
        if motion.entered {
            let (duration, curve) = slide_timing(drawer);
            motion.slide.go(0., duration, curve);
        }
    }

    pub(crate) fn close(&mut self, editor: EditorState, drawer: bool) {
        self.stepping = None;
        self.scroll = None;
        self.closing = Some(Box::new(Closing { editor, restore: None }));
        let (duration, curve) = slide_timing(drawer);
        self.motion.borrow_mut().slide.go(1., duration, curve);
    }
}

fn slide_timing(drawer: bool) -> (Duration, fn(f32) -> f32) {
    if drawer { (Duration::from_millis(190), drawer_curve) } else { (Duration::from_millis(250), slide_curve) }
}

/// What the frame is told about the step it holds.
pub(crate) struct SheetParts {
    pub content: AnyElement,
    pub footer: Option<AnyElement>,
    /// The picker's search and the head keep clear of ×, which sits here.
    pub close_top: f32,
    pub picker: bool,
    pub scroll: ScrollHandle,
    pub focus: FocusHandle,
    pub reveals: Reveals,
    /// The drawer's own head: the service, and its plan.
    pub title: (SharedString, SharedString),
}

impl TokenMonitor {
    /// The surface whose controls opened the sheet.
    pub(crate) fn sheet_surface(&self) -> &'static str {
        if self.settings_open {
            "settings"
        } else if self.dashboard.open {
            "dash"
        } else {
            "page"
        }
    }

    /// `restoreFocus`: back to the control the sheet was opened from. A record
    /// that is gone, or folded away, has no row; Add stands in its place.
    fn sheet_return_focus(&self, id: Option<&str>) -> Option<FocusHandle> {
        let frame = &self.subscriptions.frame;
        let openers = frame.openers.borrow();
        let drawn = |key: &str| openers.drawn.contains(key).then(|| openers.handles.get(key).cloned()).flatten();
        let surface = self.sheet_surface();
        let add = || drawn(&format!("{surface}:add"));
        if surface == "dash" {
            let opener = frame.opener.as_ref().filter(|opener| {
                openers.handles.iter().any(|(key, handle)| handle == *opener && openers.drawn.contains(key))
            });
            return opener.cloned().or_else(add);
        }
        id.and_then(|id| drawn(&format!("{surface}:{id}"))).or_else(add)
    }

    /// `#subscriptionSheet`: the sheet over the window, or the Dashboard's
    /// drawer; also while it slides away.
    pub(crate) fn render_subscription_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let sheet = self.render_sheet_frame(window, cx);
        self.subscriptions.frame.openers.borrow_mut().drawn.clear();
        sheet
    }

    fn render_sheet_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let now = Instant::now();
        let drawer = self.dashboard.open && !self.settings_open;
        let closing = self.subscriptions.frame.closing.is_some();
        if closing {
            let gone = self.subscriptions.frame.motion.borrow().slide.done(now);
            let state = self.subscriptions.frame.closing.as_mut()?;
            let sheet = &state.editor.sheet_focus;
            let within = sheet.contains_focused(window, cx);
            let restore = *state.restore.get_or_insert(within);
            if gone {
                // Focus the user has moved elsewhere meanwhile stays there.
                let restore = restore && (within || window.focused(cx).is_none());
                let id = state.editor.editing.clone();
                self.subscriptions.frame.closing = None;
                self.subscriptions.frame.motion = Default::default();
                if restore && let Some(focus) = self.sheet_return_focus(id.as_deref()) {
                    cx.defer_in(window, move |_, window, cx| window.focus(&focus, cx));
                }
                return None;
            }
            // The steps draw from the open editor.
            let state = self.subscriptions.frame.closing.take()?;
            self.subscriptions.editor = Some(state.editor);
            let parts = self.sheet_parts(window, cx);
            let editor = self.subscriptions.editor.take()?;
            self.subscriptions.frame.closing = Some(Box::new(Closing { editor, restore: state.restore }));
            return Some(self.sheet_frame(parts?, drawer, true, window, cx));
        }
        let parts = self.sheet_parts(window, cx)?;
        self.keep_edited_row(window);
        Some(self.sheet_frame(parts, drawer, false, window, cx))
    }

    /// The row being edited stays in sight above the sheet, so it is clear
    /// which record is open (`setSubscriptionSheetOpen`).
    fn keep_edited_row(&mut self, window: &mut Window) {
        let frame = &mut self.subscriptions.frame;
        let target = frame.motion.borrow().target;
        if let (Some(key), Some((height, window_height))) = (&frame.keep, target) {
            let row = frame.openers.borrow().bounds.get(key).copied();
            let scroll = if self.settings_open { &self.settings_panel.scroll } else { &self.subscriptions.view.scroll };
            let overlap = row.map_or(0., |row| f32::from(row.bottom()) - (window_height - height - 12.));
            if overlap > 0. {
                let at = f32::from(scroll.offset().y);
                let to = (at - overlap).max(-f32::from(scroll.max_offset().y));
                let mut tween = Tween::rest(at);
                tween.go(to, Duration::from_millis(300), drawer_curve);
                frame.scroll = Some((scroll.clone(), tween));
            }
            frame.keep = None;
        }
        if let Some((scroll, tween)) = &frame.scroll {
            let now = Instant::now();
            scroll.set_offset(point(scroll.offset().x, px(tween.at(now))));
            window.request_animation_frame();
            if tween.done(now) {
                frame.scroll = None;
            }
        }
    }

    fn sheet_frame(
        &mut self,
        parts: SheetParts,
        drawer: bool,
        closing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now = Instant::now();
        let inert = closing || self.subscriptions.busy;
        let window_height = f32::from(window.viewport_size().height);
        let motion = self.subscriptions.frame.motion.clone();
        let mut m = motion.borrow_mut();
        if !m.entered && (drawer || m.target.is_some()) {
            m.entered = true;
            let (duration, curve) = slide_timing(drawer);
            m.slide.go(0., duration, curve);
        }
        // The first frame lays the sheet out below the window.
        if !m.entered || !m.slide.done(now) || !m.height.done(now) {
            window.request_animation_frame();
        }
        let away = m.slide.at(now);
        let height = m.target.map(|_| m.height.at(now));
        let pulled = m.pull.as_ref().map_or(0., |p| p.by);
        let down = away * 1.05 * height.unwrap_or(window_height) + pulled;
        let pulling = m.pull.is_some();
        // Typing in the picker's search does not ease; what a press does, does.
        let ease = !(m.picker && parts.picker);
        m.picker = parts.picker;
        let (content_height, footer_height) = (m.content.clone(), m.footer.clone());
        drop(m);

        let close = icon_button("subs-sheet-close", cx)
            .aria_label(crate::i18n::t("subscriptions.summary.close"))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_subscription_sheet(cx)));
        let gutter = if drawer { 16. } else { 14. };
        let body = div()
            .id("subscription-sheet-body")
            .test_support()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&parts.scroll)
            .child(
                div()
                    .relative()
                    .flex_none()
                    .px(px(gutter))
                    .pt(px(if drawer { 14. } else { 22. }))
                    // The step's last block and the footer keep the editor's gap.
                    .pb(px(if parts.footer.is_some() { 12. } else { 14. }))
                    .child(parts.content)
                    .child(measure(content_height.clone())),
            );
        // `.subs-editor-footer`
        let footer = parts.footer.map(|footer| {
            div()
                .relative()
                .flex_none()
                .border_t_1()
                .border_color(alpha(theme::line_rgb(), 0.1))
                .bg(alpha(theme::glass_rgb(), 0.55))
                .when(!drawer, |el| el.rounded_b(px(14.)))
                .px(px(gutter))
                .pt(px(10.))
                .pb(px(14.))
                .child(footer)
                .child(measure(footer_height.clone()))
        });
        let has_footer = footer.is_some();
        let reveals = parts.reveals;
        let fit = {
            let motion = motion.clone();
            canvas(
                move |_, window, _| {
                    let footer = if has_footer { footer_height.get() } else { 0. };
                    let natural = 1. + content_height.get() + footer + reveals.remaining();
                    if motion.borrow_mut().fit(natural, window_height, ease) {
                        window.request_animation_frame();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        let panel = div()
            .id("subscription-sheet")
            .test_support()
            .absolute()
            .flex()
            .flex_col()
            .border_1()
            .bg(alpha(theme::glass_rgb(), 0.97))
            .shadow_lg()
            .on_click(|_, _, cx| cx.stop_propagation());
        let panel = if drawer {
            // `.dash-drawer`
            let (title, subtitle) = parts.title;
            panel
                .top(px(48.))
                .right(px(14. - 14. * away))
                .bottom(px(14.))
                .w(px(410.))
                .max_w(relative(0.96))
                .rounded(px(14.))
                .border_color(alpha(theme::line_rgb(), 0.18))
                .opacity(1. - away)
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .px(px(16.))
                        .py(px(14.))
                        .border_b_1()
                        .border_color(theme::line())
                        .child(
                            div()
                                .min_w_0()
                                .child(
                                    div().truncate().text_size(ts(14.)).font_weight(FontWeight::SEMIBOLD).child(title),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(ts(11.))
                                        .text_color(theme::readable_muted())
                                        .child(subtitle),
                                ),
                        )
                        .child(close),
                )
                .child(body)
                .children(footer)
        } else {
            panel
                .left_0()
                .right_0()
                .bottom(px(-down))
                .map(|el| match height {
                    Some(height) => el.h(px(height)),
                    None => el.max_h(relative(0.88)),
                })
                .border_b_0()
                .border_color(alpha(theme::line_rgb(), 0.22))
                .rounded_t(px(16.))
                .rounded_b(px(14.))
                .child(body)
                .children(footer)
                .child(fit)
                // × scrolls with the first line it stands beside.
                .child(div().absolute().right(px(14.)).top(px(parts.close_top) + parts.scroll.offset().y).child(close))
                // `.subscription-sheet-grabber`
                .child(
                    div()
                        .id("subscription-sheet-grabber")
                        .test_support()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(20.))
                        .flex()
                        .justify_center()
                        .pt(px(7.))
                        .map(|el| if pulling { el.cursor_grabbing() } else { el.cursor_grab() })
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, press: &MouseDownEvent, _, cx| {
                                this.subscriptions.frame.motion.borrow_mut().pull =
                                    Some(Pull { from: press.position.y, by: 0. });
                                cx.notify();
                            }),
                        )
                        .child(div().w(px(36.)).h(px(4.)).rounded(px(2.)).bg(alpha(theme::line_rgb(), 0.28))),
                )
                .when(pulling, |el| el.child(self.follow_pull(cx)))
        };
        let panel = panel
            .when(inert, |el| el.child(div().id("subs-editor-inert").absolute().inset_0().occlude()))
            .focus_trap("subscription-sheet", &parts.focus);
        div()
            .id("subscription-sheet-backdrop")
            .absolute()
            .inset_0()
            .overflow_hidden()
            .occlude()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_subscription_sheet(cx)))
            // `.subscription-sheet-scrim`
            .child(div().absolute().inset_0().rounded(px(14.)).bg(rgba(0x0000_0029)).opacity(1. - away))
            .child(panel)
            .into_any_element()
    }

    /// The grabber in the hand: the sheet follows it down, and let go past a
    /// short threshold it closes (`app.js`).
    fn follow_pull(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let entity = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let this = entity.clone();
                window.on_mouse_event(move |at: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let _ = this.update(cx, |this, cx| {
                        if let Some(pull) = this.subscriptions.frame.motion.borrow_mut().pull.as_mut() {
                            pull.by = f32::from(at.position.y - pull.from).max(0.);
                        }
                        cx.notify();
                    });
                });
                let this = entity.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let _ = this.update(cx, |this, cx| {
                        let closes = {
                            let mut m = this.subscriptions.frame.motion.borrow_mut();
                            let Some(pull) = m.pull.take() else { return };
                            // On from where the hand let go.
                            let height = m.target.map_or(1., |(height, _)| height).max(1.);
                            m.slide = Tween::rest(pull.by / (1.05 * height));
                            let closes = pull.by > 80.;
                            if !closes {
                                let (duration, curve) = slide_timing(false);
                                m.slide.go(0., duration, curve);
                            }
                            closes
                        };
                        if closes {
                            this.close_subscription_sheet(cx);
                        }
                        cx.notify();
                    });
                });
            },
        )
        .absolute()
        .size_0()
    }

    /// `<input type="number">` with the arrows Chromium shows on hover and
    /// focus: a press steps, holding repeats, and so do the arrow keys.
    pub(crate) fn number_field(
        &self,
        id: &'static str,
        input: &Entity<InputState>,
        spec: NumberSpec,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focused = input.read(cx).focus_handle(cx).is_focused(window);
        let arrow = |up: bool| {
            let field = input.clone();
            let name = format!("{id}-{}", if up { "up" } else { "down" });
            div()
                .id(SharedString::from(name))
                .test_support()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.1)))
                .active(|s| s.bg(alpha(theme::overlay_rgb(), 0.18)))
                .cursor_default()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        field.update(cx, |s, cx| s.focus(window, cx));
                        step_field(&field, spec, up, window, cx);
                        // `kSpinButtonInitialDelay` / `…RepeatInterval`
                        let field = field.clone();
                        this.subscriptions.frame.stepping = Some(cx.spawn_in(window, async move |_, cx| {
                            let mut wait = 500;
                            loop {
                                cx.background_executor().timer(Duration::from_millis(wait)).await;
                                wait = 100;
                                if cx.update(|window, cx| step_field(&field, spec, up, window, cx)).is_err() {
                                    return;
                                }
                            }
                        }));
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, _, _| this.subscriptions.frame.stepping = None),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, _, _| this.subscriptions.frame.stepping = None),
                )
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    svg()
                        .path(crate::assets::ui_icon("actions", "chevron-down"))
                        .size(px(8.))
                        .text_color(theme::readable_muted())
                        .when(up, |el| el.with_transformation(Transformation::rotate(radians(std::f32::consts::PI)))),
                )
        };
        let (key_up, key_down) = (input.clone(), input.clone());
        field_frame(focused)
            .id(id)
            .group(id)
            .capture_action(move |_: &MoveUp, window, cx| {
                cx.stop_propagation();
                step_field(&key_up, spec, true, window, cx);
            })
            .capture_action(move |_: &MoveDown, window, cx| {
                cx.stop_propagation();
                step_field(&key_down, spec, false, window, cx);
            })
            .child(div().flex_1().min_w_0().child(field_value(input)))
            .child(
                div()
                    .flex_none()
                    .w(px(15.))
                    .h(px(20.))
                    .ml(px(2.))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(px(3.))
                    .bg(alpha(theme::overlay_rgb(), 0.06))
                    .when(!focused, |el| el.opacity(0.).group_hover(id, |s| s.opacity(1.)))
                    .child(arrow(true))
                    .child(arrow(false)),
            )
            .into_any_element()
    }
}

/// What a number field accepts: `min`, `max` and the decimals of `step`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NumberSpec {
    pub min: f64,
    pub max: f64,
    pub decimals: u32,
}

fn step_field(input: &Entity<InputState>, spec: NumberSpec, up: bool, window: &mut Window, cx: &mut App) {
    input.update(cx, |s, cx| {
        if let Some(next) = step_number(&s.value(), spec, up) {
            s.set_value(next, window, cx);
        }
    });
}

/// `stepUp` / `stepDown`: to the next multiple of the step, within the bounds.
/// Text that is no number counts as zero. `None` when it stays.
fn step_number(value: &str, spec: NumberSpec, up: bool) -> Option<String> {
    let scale = 10f64.powi(spec.decimals as i32);
    let now = value.trim().parse::<f64>().ok().filter(|v| v.is_finite());
    let steps = now.unwrap_or(0.) * scale;
    let whole = (steps - steps.round()).abs() < 1e-6;
    let next = match (whole, up) {
        (true, true) => steps.round() + 1.,
        (true, false) => steps.round() - 1.,
        (false, true) => steps.ceil(),
        (false, false) => steps.floor(),
    };
    let next = next.clamp((spec.min * scale).ceil(), (spec.max * scale).floor());
    // A bound does not turn a step round.
    if now.is_some() && ((up && next < steps) || (!up && next > steps)) {
        return None;
    }
    let next = (next / scale).to_string();
    (next != value).then_some(next)
}

/// The characters a number field takes.
pub(crate) fn numeric_text(text: &str) -> bool {
    text.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
}

// ---------------------------------------------------------------------------
// The editor's pieces (`.subs-editor …`), a size larger in the drawer.
// ---------------------------------------------------------------------------

thread_local! {
    static DRAWER: Cell<bool> = const { Cell::new(false) };
    static FOCUS: RefCell<HashMap<SharedString, FocusHandle>> = Default::default();
}

pub(crate) fn set_drawer(drawer: bool) {
    DRAWER.set(drawer);
}

pub(crate) fn in_drawer() -> bool {
    DRAWER.get()
}

/// A length or font size in the sheet, and in the Dashboard's drawer.
pub(crate) fn either(sheet: f32, drawer: f32) -> f32 {
    if in_drawer() { drawer } else { sheet }
}

/// The focus of the control `id` in the sheet: one Tab stop each.
pub(crate) fn control_focus(id: impl Into<SharedString>, cx: &App) -> FocusHandle {
    FOCUS.with(|focus| {
        focus.borrow_mut().entry(id.into()).or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0)).clone()
    })
}

/// Something to press in the sheet: a Tab stop of its own, Enter and Space
/// press it, and keyboard focus rings it (`.subs-editor :is(button,
/// [role="radio"]):focus-visible`).
pub(crate) fn sheet_control(id: impl Into<SharedString>, radius: f32, cx: &App) -> Tappable {
    ringed_control(id, radius, 1., cx)
}

pub(crate) fn ringed_control(id: impl Into<SharedString>, radius: f32, ring: f32, cx: &App) -> Tappable {
    let id = id.into();
    let focus = control_focus(id.clone(), cx);
    div()
        .id(id)
        .test_support()
        .relative()
        .track_focus(&focus)
        .cursor_pointer()
        .rounded(px(radius))
        .child(crate::ui::focus_ring(&focus, radius, ring, 2.))
}

/// `[data-icon]::before`: a mark in the label's colour, hover included.
fn action_icon(icon: &str, group: SharedString, color: Rgba, hover: Rgba) -> Svg {
    svg()
        .path(crate::assets::ui_icon("actions", icon))
        .flex_none()
        .size(px(12.))
        .text_color(color)
        .group_hover(group, move |s| s.text_color(hover))
}

/// `.subs-sheet-link`
pub(crate) fn sheet_link(id: &'static str, label: impl Into<SharedString>, icon: &str, cx: &App) -> Tappable {
    sheet_control(id, 6., cx)
        .role(Role::Button)
        .group(id)
        .flex_none()
        .flex()
        .items_center()
        .gap(px(5.))
        .px(px(6.))
        .py(px(3.))
        .whitespace_nowrap()
        .text_size(ts(either(10., 11.5)))
        .text_color(theme::readable_muted())
        .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)).text_color(theme::text()))
        .when(!icon.is_empty(), |el| el.child(action_icon(icon, id.into(), theme::readable_muted(), theme::text())))
        .child(label.into())
}

/// The looks of a button at the sheet's foot.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ButtonLook {
    /// `.subs-editor-primary`
    Primary,
    /// `.subs-editor-button.is-quiet`
    Quiet,
    /// `.subs-editor-button.is-icon-only.is-danger`
    DangerIcon,
    /// `.subs-editor-button.is-danger.is-armed`
    Armed,
}

pub(crate) fn sheet_button(
    id: &'static str,
    label: impl Into<SharedString>,
    icon: &str,
    look: ButtonLook,
    cx: &App,
) -> Tappable {
    let label = label.into();
    let accent = |a: f32| alpha(theme::accent_rgb(), a);
    let muted = theme::readable_muted();
    let (color, hover) = match look {
        ButtonLook::Primary => (theme::text(), theme::text()),
        ButtonLook::Quiet => (muted, theme::text()),
        ButtonLook::DangerIcon => (muted, theme::red()),
        ButtonLook::Armed => (theme::red(), theme::red()),
    };
    let border = match look {
        ButtonLook::Primary => accent(0.5),
        ButtonLook::Armed => Rgba { a: 0.45, ..theme::red() },
        _ => transparent_black().into(),
    };
    let fill = match look {
        ButtonLook::Primary => Some(accent(0.22)),
        ButtonLook::Armed => None,
        _ => Some(alpha(theme::overlay_rgb(), 0.07)),
    };
    sheet_control(id, 7., cx)
        .role(Role::Button)
        .group(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .map(|el| {
            if look == ButtonLook::DangerIcon {
                el.p(px(7.))
            } else {
                el.px(px(either(9., 11.))).py(px(either(6., 5.)))
            }
        })
        .border_1()
        .border_color(border)
        .when(look == ButtonLook::Primary, |el| el.bg(accent(0.14)))
        .whitespace_nowrap()
        .text_size(ts(either(10., 11.5)))
        .text_color(color)
        .hover(move |s| {
            let s = s.text_color(hover);
            match fill {
                Some(fill) => s.bg(fill),
                None => s,
            }
        })
        .when(!icon.is_empty(), |el| el.child(action_icon(icon, id.into(), color, hover)))
        .children((!label.is_empty() && look != ButtonLook::DangerIcon).then_some(label))
}

/// `.icon-button`: the sheet's ×.
fn icon_button(id: &'static str, cx: &App) -> Tappable {
    ringed_control(id, 7., 2., cx)
        .role(Role::Button)
        .flex_none()
        .w(px(34.))
        .h(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(theme::line())
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
        .text_size(px(14.))
        .line_height(px(14.))
        .child("×")
}

/// `.subs-sheet`: a grouped list of label | value rows.
pub(crate) fn sheet_box() -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .rounded(px(10.))
        .border_1()
        .border_color(theme::line())
        .bg(alpha(theme::overlay_rgb(), 0.02))
}

/// A row that is not the first of its sheet.
pub(crate) fn divided(row: impl IntoElement) -> AnyElement {
    div().border_t_1().border_color(theme::row_divider()).child(row).into_any_element()
}

pub(crate) fn sheet_group(rows: impl Iterator<Item = AnyElement>) -> Div {
    sheet_box().children(rows.enumerate().map(|(i, row)| if i > 0 { divided(row) } else { row }))
}

/// `.subs-sheet-row`
pub(crate) fn sheet_row(label: impl Into<SharedString>, control: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(10.))
        .py(px(3.))
        .min_h(px(either(36., 38.)))
        // `.subs-sheet-label`
        .child(
            div()
                .min_w(ts(either(57.2, 62.4)))
                .flex_none()
                .whitespace_nowrap()
                .text_size(ts(either(11., 12.)))
                .text_color(theme::readable_muted())
                .child(label.into()),
        )
        .child(div().flex_1().min_w_0().flex().justify_end().child(control))
        .into_any_element()
}

/// `.subs-editor-label`
pub(crate) fn section_label(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(ts(either(10., 11.)))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::readable_muted())
        .child(text.into())
}

/// `.subs-editor-input`: borderless until hovered or focused.
fn field_frame(focused: bool) -> Div {
    let lit = alpha(theme::overlay_rgb(), 0.05);
    div()
        .w_full()
        .min_w_0()
        .h(px(either(28., 30.)))
        .flex()
        .items_center()
        .px(px(5.))
        .border_1()
        .rounded(px(6.))
        .border_color(if focused { theme::line_strong() } else { transparent_black().into() })
        .when(focused, |el| el.bg(lit))
        .hover(move |s| s.bg(lit))
}

fn field_value(input: &Entity<InputState>) -> impl IntoElement {
    crate::ui::field_input(input, px(20.)).text_size(ts(either(12., 12.5))).text_align(TextAlign::Right)
}

/// A text field at the value end of a row.
pub(crate) fn field_text(input: &Entity<InputState>, window: &Window, cx: &App) -> AnyElement {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    field_frame(focused).child(field_value(input)).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn a_number_field_steps_like_the_browsers() {
        let money = NumberSpec { min: 0., max: f64::MAX, decimals: 2 };
        let step = |v: &str, up| step_number(v, money, up);
        assert_eq!(step("19.99", true).as_deref(), Some("20"));
        assert_eq!(step("20", false).as_deref(), Some("19.99"));
        // Off the grid it goes to the next step, not past it.
        assert_eq!(step("1.005", true).as_deref(), Some("1.01"));
        assert_eq!(step("1.005", false).as_deref(), Some("1"));
        assert_eq!(step("", true).as_deref(), Some("0.01"));
        assert_eq!(step("", false).as_deref(), Some("0"));
        assert_eq!(step("0", false), None);
        assert_eq!(step("-3", false), None);

        let months = NumberSpec { min: 1., max: 24., decimals: 0 };
        assert_eq!(step_number("1", months, false), None);
        assert_eq!(step_number("1", months, true).as_deref(), Some("2"));
        assert_eq!(step_number("24", months, true), None);
        assert_eq!(step_number("30", months, false).as_deref(), Some("24"));
        assert_eq!(step_number("", months, true).as_deref(), Some("1"));
        assert!(numeric_text("-1.5e3") && !numeric_text("12a") && !numeric_text("一"));
    }

    #[::core::prelude::v1::test]
    fn the_sheet_fits_its_content_up_to_most_of_the_window() {
        let mut m = Motion::default();
        assert!(m.fit(300., 900., true));
        // The first height, a resized window and typing do not ease.
        assert_eq!(m.height.at(Instant::now()), 300.);
        assert!(!m.fit(300.2, 900., true));
        assert!(m.fit(2000., 900., false));
        assert_eq!(m.height.at(Instant::now()), 792.);
        assert!(m.fit(2000., 500., true));
        assert_eq!(m.height.at(Instant::now()), 440.);
        // A step or a block does.
        m.fit(200., 500., true);
        assert_eq!((m.height.from, m.height.to), (440., 200.));
        assert_eq!(m.height.at(m.height.start), if theme::reduce_motion() { 200. } else { 440. });
        assert_eq!(m.height.at(m.height.start + MORPH), 200.);
    }
}
