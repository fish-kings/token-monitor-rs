//! The session drawer's context window section (rewrite only): what fills the
//! window now, by kind, and the room left. The split comes from the
//! transcript (`tm_collector::session_context`); a tool that records no split
//! shows the total alone, and without a reading the row's own total stands in.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_collector::session_context::{ContextPart, SessionContext};
use tm_core::session_live::{ContextReading, LiveFacts, context_row};

use super::compact;
use super::drawer::{CompositionItem, composition_section, section_title};
use super::ui;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;
use crate::views::limits::nodes::Entry;
use crate::views::limits::render::{info_node, with_tooltip};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fill {
    Part(ContextPart),
    /// Everything in the window, where it cannot be split.
    Used,
    Free,
}

impl Fill {
    fn label(self) -> SharedString {
        t(match self {
            Fill::Part(ContextPart::SystemPrompt) => "dashboard.rsContext.systemPrompt",
            Fill::Part(ContextPart::Tools) => "dashboard.rsContext.tools",
            Fill::Part(ContextPart::Skills) => "dashboard.rsContext.skills",
            Fill::Part(ContextPart::Files) => "dashboard.rsContext.files",
            Fill::Part(ContextPart::ToolResults) => "dashboard.rsContext.toolResults",
            Fill::Part(ContextPart::Conversation) => "dashboard.rsContext.conversation",
            Fill::Used => "settings.session.contextMetric.used",
            Fill::Free => "dashboard.rsContext.free",
        })
    }

    fn color(self) -> Rgba {
        match self {
            Fill::Part(ContextPart::SystemPrompt) => theme::context_system_prompt(),
            Fill::Part(ContextPart::Tools) => theme::context_tools(),
            Fill::Part(ContextPart::Skills) => theme::context_skills(),
            Fill::Part(ContextPart::Files) => theme::context_files(),
            Fill::Part(ContextPart::ToolResults) => theme::context_tool_results(),
            Fill::Part(ContextPart::Conversation) | Fill::Used => theme::context_conversation(),
            Fill::Free => theme::context_free(),
        }
    }

    fn item(self, tokens: Option<u64>, share: String) -> CompositionItem {
        CompositionItem {
            label: self.label(),
            color: self.color(),
            outline: (self == Fill::Free).then(theme::context_free_line),
            tokens,
            share,
        }
    }
}

/// Every part of a split window, also those it has nothing of: the section
/// keeps its height from one session, and one read, to the next.
const PARTS: [ContextPart; 6] = [
    ContextPart::SystemPrompt,
    ContextPart::Tools,
    ContextPart::Skills,
    ContextPart::Files,
    ContextPart::ToolResults,
    ContextPart::Conversation,
];

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ContextWindow {
    /// 0: unknown.
    window: u64,
    /// The model's own window, where `window` is a smaller one.
    model_window: Option<u64>,
    used: u64,
    estimated: bool,
    fills: Vec<(Fill, u64)>,
}

impl ContextWindow {
    /// The transcript's reading, else the row's.
    pub(super) fn of(read: Option<&SessionContext>, row: Option<ContextReading>) -> Option<Self> {
        let total =
            row.map(|r| SessionContext { window: r.context_window, used: r.context_tokens, ..Default::default() });
        let mut context = read.or(total.as_ref()).filter(|c| c.used > 0)?.clone();
        // The row follows the tool's settings on every refresh, the transcript
        // is read again only when it grew.
        if let Some(row) = row.filter(|r| context.model_window > 0 && r.context_tokens == context.used) {
            context.window = row.context_window;
        }
        let tokens = |part| context.parts.iter().filter(|(p, _)| *p == part).map(|(_, n)| n).sum();
        let mut fills: Vec<(Fill, u64)> = match context.parts.is_empty() {
            true => vec![(Fill::Used, context.used)],
            false => PARTS.map(|part| (Fill::Part(part), tokens(part))).to_vec(),
        };
        fills.extend(context.free().map(|free| (Fill::Free, free)));
        Some(Self {
            window: context.window,
            model_window: Some(context.model_window).filter(|model| *model > context.window),
            used: context.used,
            estimated: context.estimated && !context.parts.is_empty(),
            fills,
        })
    }

    /// The occupied share, rounded as in the session list.
    pub(super) fn percent_used(&self) -> Option<u32> {
        let facts = LiveFacts { context_tokens: self.used, context_window: self.window, ..Default::default() };
        context_row(&facts).map(|r| r.percent_used)
    }

    /// `tokens` as a share of the window; `None` when its size is unknown.
    fn share(&self, tokens: u64) -> Option<String> {
        if self.window == 0 {
            return None;
        }
        let percent = tokens as f64 / self.window.max(self.used) as f64 * 100.;
        Some(if percent > 0. && percent < 0.05 { "<0.1%".into() } else { format!("{percent:.1}%") })
    }

    pub(super) fn section(&self) -> AnyElement {
        let mut total = compact(self.used as f64);
        if let Some(percent) = self.percent_used() {
            total = format!("{total} / {} · {percent}%", compact(self.window as f64));
        }
        let note = self.model_window.and_then(|model| {
            let note = t_with("dashboard.rsContext.autoCompactNote", &[("limit", &compact(model as f64))]);
            info_node("dash-drawer-context-window-note", vec![Entry::full(note)])
        });
        let total = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .text_size(ts(11.5))
            .font_features(tabular_nums())
            .text_color(theme::readable_muted())
            .child(total)
            .children(note.map(|note| div().id("dash-drawer-context-window").test_support().child(note)))
            .into_any_element();
        let items = self
            .fills
            .iter()
            .map(|&(fill, tokens)| fill.item(Some(tokens), self.share(tokens).unwrap_or_default()))
            .collect();
        composition_section(head(self.estimated, total), items)
    }
}

/// The section while a transcript is read for the first time, laid out like
/// the result, so nothing below it moves. `None` for a tool that records
/// nothing to read.
pub(super) fn pending_section(client: &str) -> Option<AnyElement> {
    let fills = match client {
        "claude" | "codex" => PARTS.map(Fill::Part).to_vec(),
        "opencode" | "omp" | "workbuddy" => vec![Fill::Used],
        _ => return None,
    };
    let items = fills.into_iter().chain([Fill::Free]).map(|fill| fill.item(None, String::new())).collect();
    Some(composition_section(head(false, ui::ghost_bar(110., 8.).into_any_element()), items))
}

/// The title, whether the parts are estimates, and the total.
fn head(estimated: bool, total: AnyElement) -> Div {
    let mark = estimated.then(|| {
        let mark = div()
            .id("dash-drawer-context-note")
            .px(px(5.))
            .py(px(1.))
            .rounded(px(5.))
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.18))
            .text_size(ts(9.5))
            .text_color(theme::readable_muted())
            .child(t("dashboard.rsContext.estimated"));
        let note = vec![Entry::full(t("dashboard.rsContext.estimatedNote"))];
        div().id("dash-drawer-context-estimated").test_support().child(with_tooltip(mark, note, None, false))
    });
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(px(10.))
        .gap_y(px(3.))
        .min_h(ts(21.))
        .mb(px(6.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .child(section_title(t("dashboard.rsContext.title").to_string()).mb(px(0.)))
                .children(mark),
        )
        .child(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(window: u64, parts: &[(ContextPart, u64)]) -> SessionContext {
        SessionContext { window, used: 50_000, parts: parts.to_vec(), estimated: true, ..Default::default() }
    }

    #[::core::prelude::v1::test]
    fn parts_and_free_space_share_the_window() {
        let parts =
            [(ContextPart::SystemPrompt, 7_600), (ContextPart::Skills, 80), (ContextPart::Conversation, 42_320)];
        let w = ContextWindow::of(Some(&read(200_000, &parts)), None).unwrap();
        assert_eq!(
            w.fills,
            [
                (Fill::Part(ContextPart::SystemPrompt), 7_600),
                (Fill::Part(ContextPart::Tools), 0),
                (Fill::Part(ContextPart::Skills), 80),
                (Fill::Part(ContextPart::Files), 0),
                (Fill::Part(ContextPart::ToolResults), 0),
                (Fill::Part(ContextPart::Conversation), 42_320),
                (Fill::Free, 150_000),
            ]
        );
        assert_eq!(w.fills.iter().map(|f| f.1).sum::<u64>(), 200_000);
        let shares: Vec<String> = w.fills.iter().filter_map(|f| w.share(f.1)).collect();
        assert_eq!(shares, ["3.8%", "0.0%", "<0.1%", "0.0%", "0.0%", "21.2%", "75.0%"]);
        assert_eq!(w.percent_used(), Some(25));
        assert!(w.estimated);
    }

    #[::core::prelude::v1::test]
    fn without_parts_only_the_total_and_the_room_left() {
        let w = ContextWindow::of(Some(&read(200_000, &[])), None).unwrap();
        assert_eq!(w.fills, [(Fill::Used, 50_000), (Fill::Free, 150_000)]);
        assert!(!w.estimated, "nothing shown is an estimate");
    }

    #[::core::prelude::v1::test]
    fn an_unknown_window_has_no_room_and_no_shares() {
        let w = ContextWindow::of(Some(&read(0, &[])), None).unwrap();
        assert_eq!(w.fills, [(Fill::Used, 50_000)]);
        assert_eq!((w.share(50_000), w.percent_used()), (None, None));
    }

    #[::core::prelude::v1::test]
    fn the_row_fills_in_for_a_transcript_without_a_reading() {
        let facts = LiveFacts { context_tokens: 30_000, context_window: 100_000, ..Default::default() };
        let row = context_row(&facts);
        let w = ContextWindow::of(None, row).unwrap();
        assert_eq!(w.fills, [(Fill::Used, 30_000), (Fill::Free, 70_000)]);
        assert_eq!(w.percent_used(), row.map(|r| r.percent_used));
        // The transcript is the newer reading.
        assert_eq!(ContextWindow::of(Some(&read(200_000, &[])), row).unwrap().used, 50_000);
        assert_eq!(ContextWindow::of(None, None), None);
    }

    #[::core::prelude::v1::test]
    fn a_window_below_the_models_names_both() {
        let read = SessionContext { model_window: 1_000_000, ..read(400_000, &[]) };
        let w = ContextWindow::of(Some(&read), None).unwrap();
        assert_eq!((w.window, w.model_window, w.percent_used()), (400_000, Some(1_000_000), Some(12)));
        assert_eq!(w.fills, [(Fill::Used, 50_000), (Fill::Free, 350_000)]);
        // A changed setting reaches the row first.
        let row = |used, window| {
            context_row(&LiveFacts { context_tokens: used, context_window: window, ..Default::default() })
        };
        let w = ContextWindow::of(Some(&read), row(50_000, 1_000_000)).unwrap();
        assert_eq!((w.window, w.model_window), (1_000_000, None), "nothing to explain");
        // A row that is ahead of the transcript has another request.
        assert_eq!(ContextWindow::of(Some(&read), row(60_000, 200_000)).unwrap().window, 400_000);
    }

    #[::core::prelude::v1::test]
    fn other_tools_keep_the_window_of_their_records() {
        let row = context_row(&LiveFacts { context_tokens: 50_000, context_window: 100_000, ..Default::default() });
        let w = ContextWindow::of(Some(&read(200_000, &[])), row).unwrap();
        assert_eq!((w.window, w.model_window), (200_000, None));
    }

    #[::core::prelude::v1::test]
    fn a_window_smaller_than_its_content_stays_within_100_percent() {
        let w = ContextWindow::of(Some(&read(40_000, &[])), None).unwrap();
        assert_eq!(w.fills, [(Fill::Used, 50_000), (Fill::Free, 0)]);
        assert_eq!((w.share(50_000).as_deref(), w.percent_used()), (Some("100.0%"), Some(100)));
    }
}
