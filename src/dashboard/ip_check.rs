//! The Dashboard's "IP 检测" tab (rewrite only): the cards of
//! ip.net.coffee's address page in this app's look. The checks and the rules
//! are `crate::ip_check`; this is their timer and their page.

use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Tab, ui};
use crate::app::{TokenMonitor, demo_mode_requested};
use crate::assets::ui_icon;
use crate::i18n::{resolved_language, t, t_with};
use crate::ip_check::model::{self, Chip, Human, Scene, Scenes, Text, Tone, Traffic};
use crate::ip_check::{self, AddressLine, CheckError, Details, Page, Step, Trigger, regions};
use crate::settings_panel::controls::SelectOption;
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;
use crate::views::limits::nodes::Entry;
use crate::views::limits::render::{info_node, with_tooltip};

/// How often a hidden page looks whether it shows again.
const HIDDEN_POLL: Duration = Duration::from_secs(1);

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// `14:05:09`, local.
fn clock_label(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| at.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
        .unwrap_or_default()
}

// ----------------------------------------------------------------- colours

/// A tone's text colour and the tint behind it.
fn tone_colors(tone: Tone, light: bool) -> (u32, u32, f32) {
    match (tone, light) {
        (Tone::Ok, true) => (0x0d5c27, 0x1f9d4d, 0.16),
        (Tone::Info, true) => (0x1f4d8a, 0x2f74cc, 0.14),
        (Tone::Warn, true) => (0x5e4600, 0xd9a400, 0.20),
        (Tone::Alert, true) => (0x8a4000, 0xe07800, 0.18),
        (Tone::Bad, true) => (0x992626, 0xd13b3b, 0.15),
        (Tone::Ok, false) => (0xa5e6be, 0x4fc07d, 0.18),
        (Tone::Info, false) => (0xa3d0fa, 0x5aa5ee, 0.18),
        (Tone::Warn, false) => (0xf1d973, 0xe0bd3c, 0.16),
        (Tone::Alert, false) => (0xf7b98f, 0xf0914f, 0.18),
        (Tone::Bad, false) => (0xffa9b4, 0xf0596d, 0.20),
        // The theme's own colours: see `ink` and `tint`.
        (Tone::Neutral, _) => (0, 0, 0.),
    }
}

fn ink(tone: Tone) -> Rgba {
    match tone {
        Tone::Neutral => theme::readable_muted(),
        _ => rgb(tone_colors(tone, theme::is_light()).0),
    }
}

fn tint(tone: Tone) -> Rgba {
    match tone {
        Tone::Neutral => alpha(theme::overlay_rgb(), 0.07),
        _ => {
            let (_, tint, a) = tone_colors(tone, theme::is_light());
            alpha(tint, a)
        }
    }
}

// ------------------------------------------------------------------- parts

fn tip(text: impl Into<String>) -> Vec<Entry> {
    vec![Entry::full(text)]
}

fn info(id: &'static str, text: &Text) -> Option<AnyElement> {
    info_node(SharedString::from(format!("ip-info-{id}")), tip(text.show().to_string()))
}

fn chip(chip: &Chip) -> Div {
    div()
        .flex_none()
        .max_w_full()
        .px(px(8.))
        .py(px(2.5))
        .rounded_full()
        .bg(tint(chip.tone))
        .text_color(ink(chip.tone))
        .text_size(ts(10.5))
        .line_height(ts(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(chip.text.show())
}

/// A chip and its ⓘ.
fn chip_with_info(id: &'static str, value: &Chip) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(4.))
        .min_w_0()
        .child(chip(value))
        .children(value.tip.as_ref().and_then(|text| info(id, text)))
        .into_any_element()
}

fn card(title: &'static str, rows: Vec<Div>) -> Div {
    let last = rows.len().saturating_sub(1);
    ui::glass_card().flex().flex_col().child(ui::section_title(t(title)).mb(px(4.))).children(
        rows.into_iter()
            .enumerate()
            .map(move |(i, row)| row.when(i < last, |el| el.border_b_1().border_color(theme::row_divider()))),
    )
}

/// A row's name with its ⓘ.
fn name(label: SharedString, id: &'static str, help: Option<&'static str>) -> Div {
    div()
        .flex()
        .flex_none()
        .max_w_full()
        .items_center()
        .gap(px(4.))
        .text_size(ts(11.5))
        .text_color(theme::readable_muted())
        .child(label)
        .children(help.and_then(|key| info(id, &Text::Key(key))))
}

fn row_base() -> Div {
    div().w_full().flex().items_center().justify_between().gap(px(10.)).min_h(px(33.)).py(px(5.))
}

/// A row whose value moves below the name where both do not fit.
fn row(label: &'static str, help: Option<&'static str>, value: impl IntoElement) -> Div {
    row_base().flex_wrap().gap_y(px(4.)).child(name(t(label), label, help)).child(
        div().ml_auto().min_w_0().max_w_full().flex().flex_wrap().items_center().justify_end().gap(px(6.)).child(value),
    )
}

/// A row with one text, cut to the room there is; hovering shows it whole.
fn text_row(label: &'static str, value: impl Into<SharedString>, full: impl Into<String>) -> Div {
    let (value, full) = (value.into(), full.into());
    row_base().child(name(t(label), label, None).flex_shrink_1()).child(with_tooltip(
        div()
            .id(SharedString::from(format!("ip-value-{label}")))
            .flex_1()
            .min_w(px(60.))
            .truncate()
            .text_right()
            .text_size(ts(12.))
            .text_color(theme::text())
            .font_features(tabular_nums())
            .child(value),
        if full == "-" { Vec::new() } else { tip(full) },
        None,
        false,
    ))
}

fn plain_row(label: &'static str, value: Option<String>) -> Div {
    let value = value.unwrap_or_else(|| "-".into());
    text_row(label, value.clone(), value)
}

fn chip_row(label: &'static str, help: Option<&'static str>, value: &Chip) -> Div {
    row(label, help, chip_with_info(value_id(label), value))
}

/// The ⓘ beside a value, apart from the one beside its row's name.
fn value_id(label: &'static str) -> &'static str {
    match label {
        "ipCheck.row.abuse" => "value-abuse",
        "ipCheck.row.rpki" => "value-rpki",
        "ipCheck.row.proxyState" => "value-proxy",
        "ipCheck.row.native" => "value-native",
        _ => "value",
    }
}

fn flag(code: &str, size: f32) -> Option<Div> {
    Some(div().flex_none().text_size(ts(size)).line_height(relative(1.)).child(regions::flag(code)?))
}

/// `.gauge`: 0–100 from red over amber to green, with the score marked.
fn score_bar(score: Option<f64>, width: f32) -> Div {
    let (red, amber, green) = (rgb(0xd13b3b), rgb(0xe9b43a), rgb(0x1f8f4a));
    let half = |from: Rgba, to: Rgba| {
        div().h_full().flex_1().bg(linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.)))
    };
    let marker = score.map(|s| {
        div()
            .absolute()
            .left(relative((s.clamp(0., 100.) / 100.) as f32))
            .ml(px(-2.5))
            .top(px(-5.))
            .w(px(5.))
            .h(px(18.))
            .rounded(px(2.5))
            .border_1()
            .border_color(rgb(theme::glass_rgb()))
            .bg(theme::text())
    });
    // Below this the outer two would run into the ends' words.
    let ticks: &[f32] = if width >= 300. { &[25., 50., 75.] } else { &[50.] };
    div()
        .w(px(width))
        .flex_none()
        .pt(px(5.))
        .child(
            div()
                .relative()
                .h(px(8.))
                .flex()
                .child(half(red, amber).rounded_l(px(4.)))
                .child(half(amber, green).rounded_r(px(4.)))
                .children(marker),
        )
        .child(
            div()
                .relative()
                .mt(px(6.))
                .h(ts(12.))
                .text_size(ts(9.))
                .line_height(ts(12.))
                .whitespace_nowrap()
                .text_color(theme::readable_muted())
                .child(div().absolute().left_0().child(t("ipCheck.scale.risky")))
                .children(ticks.iter().map(|at| {
                    div()
                        .absolute()
                        .left(relative(at / 100.))
                        .ml(px(-15.))
                        .w(px(30.))
                        .text_center()
                        .child(at.to_string())
                }))
                .child(div().absolute().right_0().child(t("ipCheck.scale.trusted"))),
        )
}

/// `ringHtml`: ten marks, as many of them lit as the score.
fn ring(scene: &Scene) -> Div {
    let score = scene.score;
    let lit = ink(if score >= 5 { Tone::Ok } else { Tone::Alert });
    let unlit = alpha(theme::line_rgb(), if theme::is_light() { 0.16 } else { 0.2 });
    let marks = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let center = bounds.center();
            let radius = f32::from(bounds.size.width) / 2. - 2.;
            let at = |turn: f32| {
                let angle = (turn - 0.25) * std::f32::consts::TAU;
                point(center.x + px(radius * angle.cos()), center.y + px(radius * angle.sin()))
            };
            for i in 0..10u8 {
                let from = (f32::from(i) + 0.12) / 10.;
                let mut path = PathBuilder::stroke(px(3.));
                path.move_to(at(from));
                for step in 1..=4 {
                    path.line_to(at(from + 0.076 * step as f32 / 4.));
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, if i < score { lit } else { unlit });
                }
            }
        },
    )
    .absolute()
    .inset_0();
    let figure = div()
        .text_size(ts(12.))
        .line_height(relative(1.))
        .font_family(theme::display_font())
        .font_weight(FontWeight::BOLD)
        .text_color(if scene.blocked { theme::readable_muted() } else { theme::text() })
        .child(if scene.blocked { "✗".to_string() } else { score.to_string() });
    div().relative().size(px(34.)).flex_none().flex().items_center().justify_center().child(marks).child(figure)
}

fn scene(id: &'static str, scene: &Scene) -> Div {
    let tone = match scene.score {
        _ if scene.blocked => Tone::Bad,
        8.. => Tone::Ok,
        _ => Tone::Warn,
    };
    div().flex().flex_none().items_center().gap(px(7.)).child(ring(scene)).child(
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(ts(11.))
                    .line_height(ts(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(t(scene.name)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .text_size(ts(10.))
                    .line_height(ts(13.))
                    .text_color(ink(tone))
                    .child(t(scene.verdict))
                    .children(scene.tip.as_ref().and_then(|text| info(id, text))),
            ),
    )
}

/// The human/bot bar.
fn traffic_bar(human: Human) -> Stateful<Div> {
    let share = (human.percent / 100.) as f32;
    let (green, red) = if theme::is_light() { (0x1f8f4a, 0xd63d5c) } else { (0x4fc07d, 0xf0596d) };
    let note = t(if human.estimated { "ipCheck.estimateNote" } else { "ipCheck.measuredNote" });
    let label = |key, percent: String, tone| {
        div().whitespace_nowrap().text_color(ink(tone)).child(t_with(key, &[("percent", &percent)]))
    };
    with_tooltip(
        div()
            .id("ip-traffic")
            .w(px(172.))
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(
                div()
                    .h(px(6.))
                    .flex()
                    .gap(px(2.))
                    .child(div().h_full().w(relative(share)).flex_shrink_1().rounded_l(px(3.)).bg(rgb(green)))
                    .child(div().h_full().flex_1().rounded_r(px(3.)).bg(rgb(red))),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap(px(6.))
                    .text_size(ts(9.5))
                    .line_height(ts(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .font_features(tabular_nums())
                    .child(label("ipCheck.traffic.human", human.human_label(), Tone::Ok))
                    .child(label("ipCheck.traffic.bot", human.bot_label(), Tone::Bad)),
            ),
        tip(note.to_string()),
        None,
        false,
    )
}

fn traffic_chip(traffic: Traffic) -> Div {
    let (key, icon, tone) = match traffic {
        Traffic::Service => ("ipCheck.traffic.service", "icons/ui/devices/server.svg", Tone::Info),
        Traffic::Crawler => ("ipCheck.traffic.mostlyCrawler", "icons/bug.svg", Tone::Info),
        Traffic::Human => ("ipCheck.traffic.mostlyHuman", "icons/user.svg", Tone::Ok),
        Traffic::Mixed => ("ipCheck.traffic.mixed", "icons/user.svg", Tone::Warn),
        Traffic::Bot => ("ipCheck.traffic.mostlyBot", "icons/bot.svg", Tone::Alert),
    };
    chip(&Chip::new(key, tone)).flex().items_center().gap(px(4.)).map(|el| {
        // The icon goes before the words `chip` already holds.
        el.flex_row_reverse().child(svg().path(icon).size(px(12.)).flex_none().text_color(ink(tone)))
    })
}

/// The proxy rows of 技术指标, which need no details.
fn proxy_rows(state: &ip_check::IpCheck) -> Vec<Div> {
    let Some(proxy) = &state.proxy else {
        return vec![ghost_row("ipCheck.row.proxyState"), ghost_row("ipCheck.row.proxyAddress")];
    };
    let (chip, address) = ip_check::proxy_rows(proxy);
    let address = address.show();
    vec![
        chip_row("ipCheck.row.proxyState", None, &chip),
        text_row("ipCheck.row.proxyAddress", address.clone(), address.to_string()),
    ]
}

fn ghost_row(label: &'static str) -> Div {
    row_base().child(name(t(label), label, None)).child(ui::ghost_bar(64., 8.))
}

// ------------------------------------------------------------------- cards

fn usage_card(d: &Details, traffic_known: bool) -> Div {
    let (l, locale) = (&d.lookup, resolved_language());
    let mut rows = Vec::new();
    if let Some(native) = l.nativity(locale) {
        let country = div()
            .flex()
            .items_center()
            .gap(px(5.))
            .children(flag(&l.country_code, 13.))
            .child(
                div()
                    .text_size(ts(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(l.country_name(locale)),
            )
            .child(chip_with_info("value-native", &native));
        rows.push(row("ipCheck.row.native", None, country));
    }
    let marks = div().flex().flex_wrap().justify_end().gap(px(5.)).children(l.marks().iter().map(chip));
    rows.push(row("ipCheck.row.marks", None, marks));
    rows.push(plain_row("ipCheck.row.companyType", Some(l.company_type_label())));
    rows.push(if traffic_known {
        let human = l.human_share(d.radar.flatten());
        let both = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(px(8.))
            .child(traffic_bar(human))
            .child(traffic_chip(l.traffic(human)));
        row("ipCheck.row.traffic", None, both)
    } else {
        ghost_row("ipCheck.row.traffic")
    });
    let help = Some("ipCheck.row.scenes.tip");
    match l.scenes(d.ip, locale) {
        Some(Scenes::Rated(scenes)) => {
            let [tiktok, social, ai] = *scenes;
            let rings = div()
                .flex()
                .flex_wrap()
                .justify_end()
                .gap_x(px(16.))
                .gap_y(px(8.))
                .child(scene("scene-tiktok", &tiktok))
                .child(scene("scene-social", &social))
                .child(scene("scene-ai", &ai));
            rows.push(row("ipCheck.row.scenes", help, rings).py(px(9.)));
        }
        Some(Scenes::Ipv6) => {
            let note = ui::surface_sub(t("ipCheck.scenes.ipv6")).whitespace_normal().text_right();
            rows.push(row("ipCheck.row.scenes", help, note));
        }
        None => {}
    }
    let provider = l.provider().show();
    rows.push(text_row("ipCheck.row.provider", provider.clone(), provider.to_string()));
    card("ipCheck.card.usage", rows)
}

fn intel_card(d: &Details) -> Div {
    let l = &d.lookup;
    let threats = div().flex().flex_wrap().justify_end().gap(px(5.)).children(l.threat_chips().iter().map(chip));
    let mut rows = vec![
        row("ipCheck.row.threats", None, threats),
        chip_row("ipCheck.row.abuse", None, &l.abuse_chip()),
        chip_row("ipCheck.row.honeypot", Some("ipCheck.row.honeypot.tip"), &l.honeypot_chip()),
    ];
    rows.extend(l.rpki_chip().map(|chip| chip_row("ipCheck.row.rpki", Some("ipCheck.row.rpki.tip"), &chip)));
    card("ipCheck.card.intel", rows)
}

fn deep_card(d: &Details) -> Div {
    let l = &d.lookup;
    let detected = |value, tone| match model::detection(value, tone) {
        Some(value) => chip(&value).into_any_element(),
        None => ui::surface_sub(t("ipCheck.noData")).into_any_element(),
    };
    card(
        "ipCheck.card.deep",
        vec![
            row("ipCheck.mark.vpn", None, detected(l.is_vpn, Tone::Warn)),
            row("ipCheck.row.proxy", Some("ipCheck.row.proxy.tip"), detected(l.is_proxy, Tone::Bad)),
            row("ipCheck.mark.tor", Some("ipCheck.row.tor.tip"), detected(l.is_tor, Tone::Bad)),
            row("ipCheck.row.crawler", None, detected(l.is_crawler, Tone::Info)),
        ],
    )
}

/// The cards before their first answer.
fn ghost_card(title: &'static str, rows: &[&'static str]) -> Div {
    card(title, rows.iter().map(|label| ghost_row(label)).collect())
}

// ------------------------------------------------------------- the overview

/// Between a mark and its value, and an unknown value's width.
const MARK_GAP: f32 = 5.;
const GHOST: f32 = 110.;

/// What stands before a value.
enum Mark {
    None,
    Dot(Rgba),
    Stale,
    Flag(&'static str),
}

/// One of the overview's network facts. The tooltip and the accessible name
/// say what it is, with or without a label beside it.
struct Fact {
    label: SharedString,
    /// `None` until it is known.
    text: Option<SharedString>,
    color: Rgba,
    mark: Mark,
    spoken: String,
    /// More for the tooltip.
    help: Option<String>,
}

impl Fact {
    fn waiting(label: &str) -> Self {
        Fact {
            label: t(label),
            text: None,
            color: theme::text(),
            mark: Mark::None,
            spoken: t("ipCheck.checking").to_string(),
            help: None,
        }
    }

    fn new(label: &str, text: impl Into<SharedString>, color: Rgba) -> Self {
        let text = text.into();
        Fact { spoken: text.to_string(), text: Some(text), color, ..Fact::waiting(label) }
    }

    fn aria(&self) -> String {
        format!("{}: {}", self.label, self.spoken)
    }

    /// The name and the whole value, then the rest.
    fn tooltip(&self) -> String {
        let shown = self.text.as_ref().map_or(self.spoken.as_str(), |text| text.as_ref());
        let help = self.help.iter().map(|help| format!("\n{help}"));
        std::iter::once(format!("{}: {shown}", self.label)).chain(help).collect()
    }

    /// The value's own width in the table.
    fn width(&self, window: &Window) -> f32 {
        let mark = match self.mark {
            Mark::None => 0.,
            Mark::Dot(_) => 6. + MARK_GAP,
            Mark::Stale => 11. + MARK_GAP,
            Mark::Flag(code) => {
                regions::flag(code).map_or(0., |flag| table_text(window, &flag, FontWeight::NORMAL) + MARK_GAP)
            }
        };
        mark + self.text.as_ref().map_or(GHOST, |text| table_text(window, text, FontWeight::SEMIBOLD))
    }

    /// The value, cut to the room left.
    fn value(&self) -> Div {
        let mark = match self.mark {
            Mark::None => None,
            Mark::Dot(color) => Some(div().size(px(6.)).flex_none().rounded_full().bg(color)),
            Mark::Stale => Some(div().flex_none().child(icon("actions", "attention", ink(Tone::Alert)))),
            Mark::Flag(code) => flag(code, 11.),
        };
        let el = div().min_w_0().flex().items_center().gap(px(MARK_GAP)).children(mark);
        match &self.text {
            Some(text) => el.child(div().min_w_0().truncate().text_color(self.color).child(text.clone())),
            None => el.child(ui::ghost_bar(GHOST, 7.)),
        }
    }
}

fn icon(group: &str, name: &str, color: Rgba) -> Svg {
    svg().path(ui_icon(group, name)).size(px(11.)).flex_none().text_color(color)
}

const PROXY_ADDRESS: &str = "ipCheck.row.proxyAddress";

/// The address and where it is; `labelled` if their names stand beside them.
fn address_facts(state: &ip_check::IpCheck, labelled: bool) -> (Fact, Fact) {
    let ip_label = if labelled { "ipCheck.row.ip" } else { "ipCheck.ip" };
    let place_color = if labelled { theme::text() } else { theme::readable_muted() };
    const PLACE: &str = "ipCheck.location";
    let place = || {
        let address = state.geo.as_ref().map(|(geo, _)| geo.address.clone()).filter(|address| !address.is_empty());
        let Some(address) = address else { return Fact::new(PLACE, "-", theme::readable_muted()) };
        let mark = regions::code_of_address(&address).map_or(Mark::None, Mark::Flag);
        Fact { mark, ..Fact::new(PLACE, address, place_color) }
    };
    match state.address_line() {
        AddressLine::Waiting => (Fact::waiting(ip_label), Fact::waiting(PLACE)),
        AddressLine::Known(ip) => (Fact::new(ip_label, ip.to_string(), theme::text()), place()),
        AddressLine::Stale(ip, at, error) => {
            let since = t_with("ipCheck.error.stale", &[("time", &clock_label(at))]);
            let help = format!("{}\n{}\n{since}", t("ipCheck.error.geo"), error.text().show());
            let fact = Fact::new(ip_label, ip.to_string(), theme::readable_muted());
            (Fact { mark: Mark::Stale, spoken: format!("{ip}, {since}"), help: Some(help), ..fact }, place())
        }
        AddressLine::Failed(error) => {
            let (short, why) = (t("ipCheck.failed"), error.text().show().to_string());
            let spoken = format!("{short}, {why}");
            let mut place = place();
            if !labelled {
                // The reason stands where the place would be.
                place.text = Some(why.clone().into());
            }
            (Fact { spoken, help: Some(why), ..Fact::new(ip_label, short, ink(Tone::Bad)) }, place)
        }
    }
}

/// The proxy's address, if there is one, and its state; unless it is
/// `labelled`, in words that stand alone.
fn proxy_facts(state: &ip_check::IpCheck, labelled: bool) -> (Option<Fact>, Fact) {
    const STATE: &str = "ipCheck.row.proxyState";
    let Some(proxy) = &state.proxy else { return (None, Fact::waiting(STATE)) };
    let (chip, address) = ip_check::proxy_rows(proxy);
    let address = Some(address.show()).filter(|address| address.as_ref() != "-");
    let words = match chip.text {
        Text::Key("ipCheck.proxy.on") => "ipCheck.proxyLine.on",
        Text::Key("ipCheck.proxy.unused") => "ipCheck.proxyLine.unused",
        Text::Key("ipCheck.proxy.unusable") => "ipCheck.proxyLine.unusable",
        _ => "ipCheck.proxyLine.off",
    };
    let status = Fact {
        mark: Mark::Dot(ink(chip.tone)),
        help: chip.tip.map(|text| text.show().to_string()),
        ..Fact::new(STATE, if labelled { chip.text.show() } else { t(words) }, ink(chip.tone))
    };
    let color = if labelled { theme::text() } else { theme::readable_muted() };
    (address.map(|at| Fact::new(PROXY_ADDRESS, at, color)), status)
}

fn network_line(id: &'static str, aria: String, tooltip: String, height: f32, content: Div) -> Stateful<Div> {
    let row = content
        .id(id)
        .role(Role::Status)
        .aria_label(aria)
        .w_full()
        .h(ts(height))
        .line_height(ts(height))
        .flex()
        .items_center()
        .whitespace_nowrap()
        .font_features(tabular_nums());
    with_tooltip(row, tip(tooltip), None, false)
}

/// The compact block, without labels: the address, its place, then the proxy;
/// `end` aligns them right.
pub(super) fn network_lines(state: &ip_check::IpCheck, end: bool) -> Div {
    let (ip, place) = address_facts(state, false);
    let (address, status) = proxy_facts(state, false);
    let line = |id, aria, tooltip, height, content: Div| {
        network_line(id, aria, tooltip, height, content.when(end, |el| el.justify_end()))
    };
    let first = ip.value().font_family(theme::display_font()).text_size(ts(14.)).font_weight(FontWeight::SEMIBOLD);
    let globe = matches!(ip.mark, Mark::None).then(|| icon("sources", "globe", theme::readable_muted()));
    let mut proxy_aria = status.aria();
    let mut proxy_tip = status.tooltip();
    if let Some(address) = &address {
        proxy_aria = format!("{proxy_aria}; {}", address.aria());
        proxy_tip = format!("{}\n{proxy_tip}", address.tooltip());
    }
    let proxy = div()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(status.value().flex_none().font_weight(FontWeight::MEDIUM))
        .children(address.map(|address| address.value()));
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(1.))
        .text_size(ts(11.))
        .text_color(theme::readable_muted())
        .child(line("dash-hero-ip", ip.aria(), ip.tooltip(), 18., div().gap(px(5.)).children(globe).child(first)))
        .child(line("dash-hero-place", place.aria(), place.tooltip(), 15., div().child(place.value())))
        .child(line("dash-hero-proxy", proxy_aria, proxy_tip, 15., div().child(proxy)))
}

/// The rows of the table: id, icon and fact.
pub(super) struct NetworkTable {
    rows: [(&'static str, (&'static str, &'static str), Fact); 4],
    /// Narrower than this it would cut usual values. It does not depend on
    /// the values shown, so that a check never changes the layout.
    pub least: f32,
    /// What the table wants: room for all its values, and some air.
    pub wanted: f32,
}

/// A usual address, for the room kept for it.
const USUAL_PLACE: &str = "美国 加利福尼亚州 洛杉矶 — DMIT";
/// The table's width while its values are short.
const TABLE_WIDTH: f32 = 290.;
/// Between a label's icon and its text, and the least between label and value.
const LABEL_GAP: f32 = 4.;
const COLUMN_GAP: f32 = 10.;

fn table_text(window: &Window, text: &str, weight: FontWeight) -> f32 {
    let font = Font { family: theme::ui_font(), weight, features: tabular_nums(), ..Font::default() };
    f32::from(crate::app::text_width(window, text, font, ts(11.)))
}

impl NetworkTable {
    pub fn new(state: &ip_check::IpCheck, window: &Window) -> Self {
        let (ip, place) = address_facts(state, true);
        let (address, status) = proxy_facts(state, true);
        let address = address.unwrap_or_else(|| match state.proxy {
            Some(_) => Fact::new(PROXY_ADDRESS, "-", theme::readable_muted()),
            None => Fact::waiting(PROXY_ADDRESS),
        });
        let row = |label: &str, value: f32| {
            11. + LABEL_GAP + table_text(window, label, FontWeight::NORMAL) + COLUMN_GAP + value
        };
        let usual = |fact: &Fact, text: &str, mark| {
            row(&fact.label, Fact { mark, ..Fact::new(PROXY_ADDRESS, text.to_string(), fact.color) }.width(window))
        };
        let states = ["ipCheck.proxy.on", "ipCheck.proxy.off", "ipCheck.proxy.unused", "ipCheck.proxy.unusable"];
        let least = states
            .map(|key| usual(&status, &t(key), Mark::Dot(status.color)))
            .into_iter()
            .chain([
                usual(&ip, "255.255.255.255", Mark::Stale),
                usual(&place, USUAL_PLACE, Mark::Flag("US")),
                usual(&address, "127.0.0.1:10808", Mark::None),
            ])
            .fold(0., f32::max)
            .ceil();
        let rows = [
            ("dash-hero-ip", ("sources", "globe"), ip),
            ("dash-hero-place", ("actions", "map-pin"), place),
            ("dash-hero-proxy-address", ("actions", "arrow-left-right"), address),
            ("dash-hero-proxy-state", ("actions", "shield-check"), status),
        ];
        let wanted = rows.iter().map(|(.., fact)| row(&fact.label, fact.width(window))).fold(0., f32::max).ceil();
        NetworkTable { rows, least, wanted: wanted.max(least).max(f32::from(ts(TABLE_WIDTH))) }
    }

    /// Four rows: the names in one column, the values at the right edge.
    pub fn render(self) -> Div {
        div()
            .flex()
            .flex_col()
            .justify_between()
            // The rows are lower than the card's title: this levels the first
            // with it, and the last with the cost.
            .pt(px(1.5))
            .min_w_0()
            .text_size(ts(11.))
            .text_color(theme::readable_muted())
            .children(self.rows.into_iter().enumerate().map(|(i, (id, (group, name), fact))| {
                let label = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(LABEL_GAP))
                    .child(icon(group, name, theme::readable_muted()))
                    .child(fact.label.clone());
                let weight = if i == 0 { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM };
                let content =
                    div().justify_between().gap(px(COLUMN_GAP)).child(label).child(fact.value().font_weight(weight));
                network_line(id, fact.aria(), fact.tooltip(), 15., content)
            }))
    }
}

// -------------------------------------------------------------------- page

type Transport = std::sync::Arc<dyn tm_limits::http::Transport>;

fn ip_page(tab: Tab) -> Option<Page> {
    match tab {
        Tab::Activity => Some(Page::Overview),
        Tab::IpCheck => Some(Page::Tab),
        Tab::Trends | Tab::Subscriptions => None,
    }
}

fn connect() -> (Transport, tm_limits::http::ProxyInUse) {
    let (transport, proxy) = ip_check::connect(demo_mode_requested());
    (transport.into(), proxy)
}

/// The rest of run `id`: the lookup of `ip`, if wanted, and the human share,
/// if it is due.
async fn load_ip_details(
    this: WeakEntity<TokenMonitor>,
    transport: Transport,
    id: u64,
    ip: Option<std::net::IpAddr>,
    cx: &mut AsyncApp,
) {
    if let Some(ip) = ip {
        let transport = transport.clone();
        let answer = cx.background_spawn(async move { ip_check::fetch_lookup(transport.as_ref(), ip) }).await;
        let _ = this.update(cx, |this, cx| {
            this.dashboard.ip_check.lookup_done(id, answer, now_ms());
            cx.notify();
        });
    }
    let radar = this.update(cx, |this, cx| {
        cx.notify();
        this.dashboard.ip_check.radar_wanted(id)
    });
    if let Ok(Some(asn)) = radar {
        let answer = cx.background_spawn(async move { ip_check::fetch_radar(transport.as_ref(), asn) }).await;
        let _ = this.update(cx, |this, cx| {
            this.dashboard.ip_check.radar_done(id, answer);
            cx.notify();
        });
    }
}

impl TokenMonitor {
    /// Whether the page the check is for really shows.
    fn ip_check_visible(&self, window: &Window) -> bool {
        use crate::native::window_behavior::{is_minimized, is_shown};
        self.dashboard.open
            && self.dashboard.ip_check.page() == ip_page(self.dashboard.tab)
            && !self.settings_open
            && !self.screen_ui_suspended
            && !crate::floating_bubble::is_collapsed()
            && is_shown(window)
            && !is_minimized(window)
    }

    /// Runs the timer of the page drawn. It ends itself when no further check
    /// is due (the tab's interval is off).
    pub(super) fn poll_ip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = &mut self.dashboard.ip_check;
        if state.show(ip_page(self.dashboard.tab)) {
            state.poller = None;
        } else if state.poller.is_some() || state.checking() {
            return;
        }
        // Without this, every frame of an idle page would start a timer.
        if state.page().is_none() || !state.needs_timer(self.settings.dashboard.ip_check_interval_ms) {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Ok(Some(wait)) = this.update_in(cx, |this, window, cx| this.ip_check_tick(window, cx)) {
                cx.background_executor().timer(wait).await;
            }
        });
        self.dashboard.ip_check.poller = Some(task);
    }

    /// Checks when due and shown. Returns how long to sleep, or `None` at
    /// the timer's end.
    fn ip_check_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Duration> {
        if self.dashboard.ip_check.page().is_some() && !self.ip_check_visible(window) {
            return Some(HIDDEN_POLL);
        }
        match self.dashboard.ip_check.step(self.settings.dashboard.ip_check_interval_ms, now_ms()) {
            Step::Check => self.check_ip(Trigger::Timer, cx),
            Step::FetchDetails => self.fetch_ip_details(cx),
            Step::Sleep(wait) => return Some(wait),
            Step::End => {
                // This is that task: let it return instead of dropping it.
                if let Some(task) = self.dashboard.ip_check.poller.take() {
                    task.detach();
                }
                return None;
            }
        }
        Some(Duration::from_millis(500))
    }

    /// One check: the proxy, the address, then on the tab its details when
    /// they are due, each shown as it comes.
    pub(crate) fn check_ip(&mut self, trigger: Trigger, cx: &mut Context<Self>) {
        let Some(id) = self.dashboard.ip_check.begin(trigger, now_ms()) else { return };
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let (transport, proxy) = cx.background_spawn(async { connect() }).await;
            let _ = this.update(cx, |this, cx| {
                this.dashboard.ip_check.proxy_read(id, proxy);
                cx.notify();
            });
            let asked = transport.clone();
            let geo = cx.background_spawn(async move { ip_check::fetch_geo(asked.as_ref()) }).await;
            let lookup = this.update(cx, |this, cx| {
                cx.notify();
                this.dashboard.ip_check.geo_done(id, geo, now_ms())
            });
            if let Ok(lookup) = lookup {
                load_ip_details(this, transport, id, lookup, cx).await;
            }
        });
        self.dashboard.ip_check.task = Some(task);
    }

    /// The details alone: the overview has just checked the address.
    fn fetch_ip_details(&mut self, cx: &mut Context<Self>) {
        let Some((id, lookup)) = self.dashboard.ip_check.begin_details(now_ms()) else { return };
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let (transport, _) = cx.background_spawn(async { connect() }).await;
            load_ip_details(this, transport, id, lookup, cx).await;
        });
        self.dashboard.ip_check.task = Some(task);
    }

    fn pick_ip_check_interval(&mut self, value: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.settings.dashboard.ip_check_interval_ms = ip_check::normalize_interval(value.parse().ok());
        self.save_settings();
        // The next frame starts a timer with the new interval.
        self.dashboard.ip_check.poller = None;
        cx.notify();
    }

    /// `📋`: copies `text`, and says so for a moment.
    fn ip_copy_button(
        &self,
        id: &'static str,
        label: &'static str,
        text: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let copied = self.dashboard.ip_check.copied.as_ref().is_some_and(|(at, _)| *at == id);
        let icon = if copied { ui_icon("actions", "check") } else { ui_icon("sync", "copy") };
        let button = div()
            .id(id)
            .role(Role::Button)
            .aria_label(t(label))
            .size(px(20.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.1)))
            .child(svg().path(icon).size(px(12.)).text_color(if copied {
                ink(Tone::Ok)
            } else {
                theme::readable_muted()
            }));
        with_tooltip(button, tip(t(label).to_string()), None, false).test_support().on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                let reset = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(1200)).await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some((_, task)) = this.dashboard.ip_check.copied.take() {
                            task.detach();
                        }
                        cx.notify();
                    });
                });
                this.dashboard.ip_check.copied = Some((id, reset));
                cx.notify();
            },
        ))
    }

    /// The time of the last check (or that one is running) and the interval.
    fn render_ip_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.dashboard.ip_check;
        let status = match state.checked_at {
            _ if state.checking() => t("ipCheck.checking"),
            Some(at) => t_with("ipCheck.lastCheck", &[("time", &clock_label(at))]),
            None => t("ipCheck.notChecked"),
        };
        let options = ip_check::INTERVALS_MS
            .iter()
            .map(|ms| {
                let label = match ms / 1000 {
                    0 => t("ipCheck.interval.off"),
                    s if s < 60 => t_with("ipCheck.interval.seconds", &[("count", &s.to_string())]),
                    s => t_with("ipCheck.interval.minutes", &[("count", &(s / 60).to_string())]),
                };
                SelectOption::new(ms.to_string(), label)
            })
            .collect();
        let value = self.settings.dashboard.ip_check_interval_ms.to_string();
        let muted = || div().text_size(ts(11.)).text_color(theme::readable_muted());
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x(px(10.))
            .gap_y(px(6.))
            .px(px(2.))
            .child(
                div()
                    .id("ip-check-status")
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().size(px(6.)).flex_none().rounded_full().bg(match () {
                        _ if state.checking() => theme::yellow(),
                        _ if state.geo_error.is_some() || state.details_error.is_some() => ink(Tone::Bad),
                        _ if state.geo.is_some() => ink(Tone::Ok),
                        _ => alpha(theme::line_rgb(), 0.3),
                    }))
                    .child(muted().font_features(tabular_nums()).child(status)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(150.))
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(muted().flex_none().child(t("ipCheck.interval")))
                    .child(self.render_select("ip-check-interval", &value, options, Self::pick_ip_check_interval, cx)),
            )
    }

    /// What went wrong, and a button to try again.
    fn render_ip_error(&self, title: &'static str, error: &CheckError, cx: &mut Context<Self>) -> Div {
        let stale = match &self.dashboard.ip_check.geo {
            Some((_, at)) if title == "ipCheck.error.geo" => {
                Some(t_with("ipCheck.error.stale", &[("time", &clock_label(*at))]))
            }
            _ => None,
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .px(px(14.))
            .py(px(10.))
            .rounded(px(12.))
            .border_1()
            .border_color(alpha(tone_colors(Tone::Bad, theme::is_light()).1, 0.35))
            .bg(tint(Tone::Bad))
            .child(
                div()
                    .flex_1()
                    .min_w(px(140.))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .text_size(ts(11.))
                    .line_height(relative(1.4))
                    .text_color(theme::text())
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(ts(12.))
                            .text_color(ink(Tone::Bad))
                            .child(t(title)),
                    )
                    .child(error.text().show())
                    .children(stale),
            )
            .child(
                div()
                    .id(SharedString::from(format!("{title}-retry")))
                    .test_support()
                    .role(Role::Button)
                    .aria_label(t("ipCheck.retry"))
                    .flex_none()
                    .px(px(12.))
                    .py(px(5.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme::line_strong())
                    .bg(alpha(theme::overlay_rgb(), 0.06))
                    .text_size(ts(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.12)))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.check_ip(Trigger::Manual(Page::Tab), cx)))
                    .child(t("ipCheck.retry")),
            )
    }

    /// The address, where it is, and its score.
    fn render_ip_head(&self, inner: f32, cx: &mut Context<Self>) -> Div {
        let state = &self.dashboard.ip_check;
        let head = ui::glass_card().flex().flex_wrap().items_center().gap_x(px(16.)).gap_y(px(12.));
        let Some((geo, _)) = &state.geo else {
            return head.child(ui::ghost_bar(170f32.min(inner), 20.)).child(ui::ghost_bar(150f32.min(inner), 10.));
        };
        let details = state.current_details().map(|d| &d.lookup);
        let address = geo.ip.to_string();
        let size = if geo.ip.is_ipv6() { 15. } else { 22. };
        let code = details.map(|l| l.country_code.clone()).filter(|c| !c.is_empty());
        let code = code.or_else(|| regions::code_of_address(&geo.address).map(str::to_string));
        let head = head
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .max_w_full()
                    .child(
                        div()
                            .min_w_0()
                            .font_family(theme::display_font())
                            .font_features(tabular_nums())
                            .text_size(ts(size))
                            .line_height(relative(1.2))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::text())
                            .child(address.clone()),
                    )
                    .child(self.ip_copy_button("ip-copy-address", "ipCheck.copyIp", address, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(150f32.min(inner)))
                    .items_center()
                    .gap(px(7.))
                    .children(code.as_deref().and_then(|code| flag(code, 15.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ts(12.5))
                            .line_height(relative(1.4))
                            .text_color(theme::text())
                            .child(if geo.address.is_empty() { "-".to_string() } else { geo.address.clone() }),
                    ),
            );
        // A bogon has no score; without details there is none to show yet.
        let Some(lookup) = details.filter(|l| !l.is_bogon) else { return head };
        let tier = model::tier_of(lookup.trust_score);
        let badge = 110.;
        let bar = if inner >= 320. + 16. + badge { 320. } else { inner.min(320.) };
        head.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .max_w_full()
                .gap_x(px(16.))
                .gap_y(px(10.))
                .child(score_bar(lookup.trust_score, bar))
                .child(
                    with_tooltip(div().id("ip-score"), tip(t("ipCheck.score").to_string()), None, false)
                        .test_support()
                        .flex()
                        .flex_none()
                        .items_baseline()
                        .gap(px(6.))
                        .px(px(12.))
                        .py(px(5.))
                        .rounded(px(9.))
                        .bg(tint(tier.tone))
                        .text_color(ink(tier.tone))
                        .font_family(theme::display_font())
                        .font_weight(FontWeight::BOLD)
                        .child(
                            div()
                                .text_size(ts(22.))
                                .line_height(relative(1.2))
                                .font_features(tabular_nums())
                                .child(model::score_label(lookup.trust_score)),
                        )
                        .when(lookup.trust_score.is_some(), |el| {
                            el.child(div().text_size(ts(12.)).whitespace_nowrap().child(tier.text.show()))
                        }),
                ),
        )
    }

    fn ip_asn_card(&self, d: &Details, cx: &mut Context<Self>) -> Div {
        let l = &d.lookup;
        let asn = match l.asn {
            Some(asn) => {
                let text = format!("AS{asn}");
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(ts(12.))
                    .text_color(theme::text())
                    .child(text.clone())
                    .child(self.ip_copy_button("ip-copy-asn", "ipCheck.copyAsn", text, cx))
            }
            None => div().text_size(ts(12.)).text_color(theme::text()).child("-"),
        };
        let kind = match l.asn_kind() {
            Some(kind) => {
                let color = match () {
                    _ if kind.conflict.is_some() => ink(Tone::Bad),
                    _ if kind.residential => ink(Tone::Ok),
                    _ => theme::text(),
                };
                let raw = div().text_color(color).font_weight(FontWeight::SEMIBOLD).child(kind.raw.clone());
                // An English name that repeats the raw word says nothing.
                let named = kind.name.map(t).filter(|name| !name.eq_ignore_ascii_case(&kind.raw));
                let muted = |name| div().text_color(theme::readable_muted()).child(format!("({name})"));
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .items_center()
                    .gap(px(5.))
                    .text_size(ts(12.))
                    .child(raw)
                    .children(named.map(muted))
                    .children(kind.conflict.as_ref().and_then(|text| info("asn-kind", text)))
            }
            None => div().text_size(ts(12.)).text_color(theme::text()).child("-"),
        };
        let (owner, organisation) = l.asn_owner();
        let company = l.company().show();
        card(
            "ipCheck.card.asn",
            vec![
                row_base().child(name("ASN".into(), "ipCheck.row.asn", None)).child(asn),
                text_row("ipCheck.row.asnOwner", owner.show(), organisation.show().to_string()),
                row("ipCheck.row.asnKind", None, kind),
                plain_row("ipCheck.row.ipv4Count", l.asn_ipv4_count.map(tm_core::format::number)),
                plain_row("ipCheck.row.bandwidth", l.asn_tbps.clone()),
                plain_row("ipCheck.row.allocated", l.asn_allocated.clone()),
                text_row("ipCheck.row.company", company.clone(), company.to_string()),
            ],
        )
    }

    /// The cards below the head. `inner` is the page's width.
    fn render_ip_cards(&self, width: f32, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let state = &self.dashboard.ip_check;
        // Cards of one line share its width; where they do not fit they wrap.
        let line =
            |basis: f32, cards: Vec<Div>| {
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(px(10.))
                    .children(cards.into_iter().map(move |card| {
                        card.flex_grow(1.).flex_shrink_1().flex_basis(px(basis.min(width))).max_w_full()
                    }))
                    .into_any_element()
            };
        const BOGON: (&str, Option<&str>) = ("ipCheck.row.bogon", Some("ipCheck.row.bogon.tip"));
        let Some(d) = state.current_details() else {
            if state.details_error.is_some() || state.geo_error.is_some() {
                // Nothing is known: only the proxy, which is.
                return vec![line(270., vec![card("ipCheck.card.tech", proxy_rows(state))])];
            }
            let mut tech = vec![ghost_row(BOGON.0), ghost_row("ipCheck.row.rdns")];
            tech.extend(proxy_rows(state));
            let usage = [
                "ipCheck.row.native",
                "ipCheck.row.marks",
                "ipCheck.row.companyType",
                "ipCheck.row.traffic",
                "ipCheck.row.scenes",
                "ipCheck.row.provider",
            ];
            let asn = [
                "ipCheck.row.asnOwner",
                "ipCheck.row.asnKind",
                "ipCheck.row.ipv4Count",
                "ipCheck.row.bandwidth",
                "ipCheck.row.allocated",
                "ipCheck.row.company",
            ];
            let intel = ["ipCheck.row.threats", "ipCheck.row.abuse", "ipCheck.row.honeypot", "ipCheck.row.rpki"];
            let deep = ["ipCheck.mark.vpn", "ipCheck.row.proxy", "ipCheck.mark.tor", "ipCheck.row.crawler"];
            return vec![
                line(400., vec![ghost_card("ipCheck.card.usage", &usage), ghost_card("ipCheck.card.asn", &asn)]),
                line(
                    270.,
                    vec![
                        card("ipCheck.card.tech", tech),
                        ghost_card("ipCheck.card.intel", &intel),
                        ghost_card("ipCheck.card.deep", &deep),
                    ],
                ),
            ];
        };
        let l = &d.lookup;
        if l.is_bogon {
            let mut reason = l.bogon_reason.clone().unwrap_or_else(|| "Bogon".into());
            if let Some(rfc) = &l.bogon_rfc {
                reason = format!("{reason} ({rfc})");
            }
            let text = |size, text: SharedString| div().text_size(ts(size)).line_height(relative(1.5)).child(text);
            let note = ui::glass_card()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(ui::section_title(t("ipCheck.bogon.title")))
                .child(text(13., reason.into()).font_weight(FontWeight::SEMIBOLD).text_color(ink(Tone::Bad)))
                .child(text(11., t("ipCheck.bogon.body")).text_color(theme::readable_muted()));
            return vec![line(270., vec![note]), line(270., vec![card("ipCheck.card.tech", proxy_rows(state))])];
        }
        let mut tech = vec![
            // A bogon has its own page, above.
            chip_row(BOGON.0, BOGON.1, &Chip::new("ipCheck.bogon.no", Tone::Ok)),
            plain_row("ipCheck.row.rdns", l.rdns.clone()),
        ];
        tech.extend(proxy_rows(state));
        vec![
            line(400., vec![usage_card(d, d.radar.is_some()), self.ip_asn_card(d, cx)]),
            line(270., vec![card("ipCheck.card.tech", tech), intel_card(d), deep_card(d)]),
        ]
    }

    pub(crate) fn render_dashboard_ip_check(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let width = (self.viewport_width - 28.).max(100.);
        let state = &self.dashboard.ip_check;
        let geo_error = state.geo_error.as_ref().map(|e| self.render_ip_error("ipCheck.error.geo", e, cx));
        let details_error = state.details_error.as_ref().map(|e| self.render_ip_error("ipCheck.error.details", e, cx));
        // With nothing to show, the error stands in for the head.
        let head = (state.geo.is_some() || state.geo_error.is_none()).then(|| self.render_ip_head(width - 38., cx));
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(self.render_ip_toolbar(cx))
            .children(geo_error)
            .children(head)
            .children(details_error)
            .children(self.render_ip_cards(width, cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text on its chip is readable (WCAG AA) over a light and a dark page.
    #[::core::prelude::v1::test]
    fn chips_are_readable() {
        let channels = |c: u32| [16, 8, 0].map(|shift| f64::from(c >> shift & 0xff) / 255.);
        let luminance = |c: [f64; 3]| {
            let l = c.map(|v| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) });
            0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
        };
        for (light, pages) in [(true, [0xffffff, 0xe6e6e6]), (false, [0x10151e, 0x3a3f45])] {
            for tone in [Tone::Ok, Tone::Info, Tone::Warn, Tone::Alert, Tone::Bad] {
                let (ink, tint, a) = tone_colors(tone, light);
                for page in pages {
                    let (over, under) = (channels(tint), channels(page));
                    let back = [0, 1, 2].map(|i| over[i] * f64::from(a) + under[i] * (1. - f64::from(a)));
                    let (x, y) = (luminance(channels(ink)), luminance(back));
                    let contrast = (x.max(y) + 0.05) / (x.min(y) + 0.05);
                    assert!(contrast >= 4.5, "{tone:?} light={light} on {page:06x}: {contrast:.2}");
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn names_and_times() {
        assert_eq!(clock_label(0).len(), 8);
        for ms in ip_check::INTERVALS_MS {
            assert_eq!(ip_check::normalize_interval(Some(ms)), ms);
        }
    }

    #[::core::prelude::v1::test]
    fn the_overview_names_what_it_shows() {
        let mut state = ip_check::IpCheck::default();
        let tips = |state: &ip_check::IpCheck| {
            let (ip, place) = address_facts(state, false);
            let (address, status) = proxy_facts(state, false);
            [Some(ip), Some(place), address, Some(status)].map(|fact| fact.map(|fact| fact.tooltip()))
        };
        let wait = |label| Some(format!("{}: {}", t(label), t("ipCheck.checking")));
        let labels = ["ipCheck.ip", "ipCheck.location", "ipCheck.row.proxyState"];
        assert_eq!(tips(&state), [wait(labels[0]), wait(labels[1]), None, wait(labels[2])]);

        let (transport, proxy) = ip_check::connect(true);
        state.proxy = Some(proxy);
        state.geo = Some((ip_check::fetch_geo(transport.as_ref()).unwrap(), 0));
        let [ip, place, address, status] = tips(&state).map(Option::unwrap);
        assert_eq!(ip, format!("{}: 203.0.113.56", t(labels[0])));
        assert_eq!(place, format!("{}: 美国 加利福尼亚州 洛杉矶 — EXAMPLE", t(labels[1])));
        assert!(matches!(address_facts(&state, false).1.mark, Mark::Flag("US")));
        assert_eq!(address, format!("{}: 127.0.0.1:7890", t("ipCheck.row.proxyAddress")));
        assert!(status.starts_with(&format!("{}: {}\n", t(labels[2]), t("ipCheck.proxyLine.on"))));

        // Beside its labels the table needs no words that stand alone.
        let ((ip, _), (_, status)) = (address_facts(&state, true), proxy_facts(&state, true));
        assert_eq!(ip.aria(), format!("{}: 203.0.113.56", t("ipCheck.row.ip")));
        assert_eq!(status.aria(), format!("{}: {}", t(labels[2]), t("ipCheck.proxy.on")));

        // Later the address could not be checked, and the proxy is off.
        state.geo_error = Some(CheckError::new("ping0.cc", ip_check::Problem::Http(503)));
        state.proxy.as_mut().unwrap().address = None;
        let [ip, _, address, status] = tips(&state);
        assert!(ip.unwrap().contains("HTTP 503") && address.is_none());
        assert_eq!(status, Some(format!("{}: {}", t(labels[2]), t("ipCheck.proxyLine.off"))));
        state.geo = None;
        let [ip, place, ..] = tips(&state).map(Option::unwrap_or_default);
        assert!(ip.starts_with(&format!("{}: {}\n", t(labels[0]), t("ipCheck.failed"))) && place.contains("HTTP 503"));
        let (ip, place) = address_facts(&state, true);
        assert_eq!((ip.text, place.text), (Some(t("ipCheck.failed")), Some("-".into())));
    }
}
