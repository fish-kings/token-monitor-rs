//! What a session's row links to, in the Sessions list and on the dashboard:
//! its models, listed on hover, its folder and its id. Clicking the folder
//! copies its path, clicking the id the command that opens the session again.
//! Upstream shows neither of the two.
//!
//! Folder and id give way to what the row already says: they take the room
//! that is left on their line and are not shown without enough of it.
//!
//! Paths stay on this device: they are shown and put on the clipboard, never
//! synced or logged.

use std::path::Path;
use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_collector::session_metadata::common::{env_nonempty, home_dir};
use tm_core::session_resume::{absolute_path, short_session_id, tool_session_id};
use tm_core::sessions::{SessionRow, TooltipEntry};

use super::limits::nodes::Entry;
use super::limits::render::with_tooltip;
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::t;
use crate::theme;

/// How long a link says that it was copied.
const COPIED_FOR: Duration = Duration::from_millis(1500);
/// The least room a folder's name is cut down to, in characters.
const FOLDER_MIN_CHARS: usize = 8;
/// The height of a line of text over its size, as everywhere in the window.
pub(crate) const LINE: f32 = 1.2;
/// Between two parts of a line.
const SEPARATOR: &str = " · ";

/// The link last copied, until it shows its own text again.
#[derive(Default)]
pub(crate) struct CopiedLink(Option<(SharedString, Task<()>)>);

/// What a click copies, and the locale key of the line that says so.
#[derive(Debug, Clone, PartialEq)]
struct Copies {
    text: String,
    hint: &'static str,
}

/// What the id of `row` copies: the command, or the id itself when no command
/// opens the session.
fn id_copies(row: &SessionRow, path: &str) -> Option<Copies> {
    let id = tool_session_id(&row.session_id);
    if id.is_empty() {
        return None;
    }
    let command = row.resume_command(path).filter(|_| row.client != "antigravity" || in_antigravity_cli(&id));
    Some(match command {
        Some(text) => Copies { text, hint: "session.rsCopyCommand" },
        None => Copies { text: id, hint: "session.copyId" },
    })
}

/// Whether the Antigravity CLI keeps the conversation `id`. The desktop app's
/// are listed as the same tool, but the CLI does not find them.
fn in_antigravity_cli(id: &str) -> bool {
    let gemini = env_nonempty("GEMINI_CLI_HOME").map(Into::into).or_else(|| Some(home_dir()?.join(".gemini")));
    gemini.is_some_and(|dir| has_conversation(&dir.join("antigravity-cli/conversations"), id))
}

fn has_conversation(dir: &Path, id: &str) -> bool {
    ["db", "pb"].iter().any(|kind| dir.join(format!("{id}.{kind}")).is_file())
}

/// Roughly how wide `text` is, in Latin characters.
fn columns(text: &str) -> usize {
    text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

/// The text of a link: what it shows and how wide that is ([`columns`]).
struct Shown {
    content: AnyElement,
    columns: usize,
}

impl TokenMonitor {
    /// The folder of `row`. The scan of a short period can miss it, and synced
    /// sessions carry none: this device's All Time has it for its own.
    pub(crate) fn session_path<'a>(&'a self, row: &'a SessionRow) -> &'a str {
        if !row.project_path.is_empty() {
            return &row.project_path;
        }
        // A subagent group is keyed by its own id; its main session leads.
        let key = row.group_rows.first().map_or(&row.key, |main| &main.key);
        self.summary.all_time.sessions.get(key).map_or("", |s| &s.project_path)
    }

    /// The name of the folder `row` ran in; without a known path it copies
    /// nothing. `at` is the id of the row's element.
    pub(crate) fn session_folder(&self, at: &str, row: &SessionRow, cx: &mut Context<Self>) -> Option<AnyElement> {
        if row.project_label.is_empty() {
            return None;
        }
        let name = div().truncate().child(row.project_label.clone());
        let Some(path) = absolute_path(self.session_path(row)) else {
            return Some(name.min_w_0().into_any_element());
        };
        let copies = Copies { text: path.to_string(), hint: "session.rsCopyPath" };
        let shown = Shown { content: name.into_any_element(), columns: columns(&row.project_label) };
        Some(self.copy_link(div().min_w_0(), format!("{at}-folder"), &row.key, shown, copies, cx))
    }

    /// The short id of `row`; nothing for a group without a main session.
    pub(crate) fn session_id(&self, at: &str, row: &SessionRow, cx: &mut Context<Self>) -> Option<AnyElement> {
        let copies = id_copies(row, self.session_path(row))?;
        let id = short_session_id(&row.session_id);
        let shown = Shown { columns: columns(&id), content: id.into_any_element() };
        Some(self.copy_link(div().flex_none(), format!("{at}-id"), &row.key, shown, copies, cx))
    }

    /// `line`, which already spells out the id of `row`, as the link
    /// [`Self::session_id`] would be.
    pub(crate) fn session_id_line(
        &self,
        at: &str,
        row: &SessionRow,
        line: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let content = line.into_any_element();
        match id_copies(row, self.session_path(row)) {
            Some(copies) => {
                // As wide as the id: the rest of the line opens the session.
                let base = div().self_start().max_w_full();
                let shown = Shown { content, columns: usize::MAX };
                self.copy_link(base, format!("{at}-id"), &row.key, shown, copies, cx)
            }
            None => content,
        }
    }

    /// `shown` in `base` as a link that copies. For a moment after that its
    /// place says so; the text keeps its room, so nothing moves.
    fn copy_link(
        &self,
        base: Div,
        id: String,
        key: &str,
        shown: Shown,
        copies: Copies,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Rows move while the list refreshes; the session stays the same.
        let link: SharedString = format!("{id}/{key}").into();
        let copied = self.sessions.copied_link.0.as_ref().is_some_and(|(at, _)| *at == link);
        let done = t("session.rsCopied");
        let done: SharedString = if columns(&done) <= shown.columns { done } else { "✓".into() };
        let hint = t(copies.hint);
        let tooltip = vec![
            Entry::full(copies.text.clone()),
            Entry::Full { text: hint.to_string(), caption: true, heading: false, separated: false },
        ];
        let el = base
            .id(SharedString::from(id))
            .role(Role::Button)
            .aria_label(hint)
            .relative()
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(|s| s.text_color(theme::text()))
            .child(div().min_w_0().when(copied, |el| el.opacity(0.)).child(shown.content))
            .when(copied, |el| {
                el.child(div().absolute().inset_0().overflow_hidden().text_color(theme::success()).child(done))
            });
        with_tooltip(el, tooltip, None, false)
            .test_support()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                // The row opens the session.
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(copies.text.clone()));
                let reset = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(COPIED_FOR).await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some((_, task)) = this.sessions.copied_link.0.take() {
                            task.detach();
                        }
                        cx.notify();
                    });
                });
                this.sessions.copied_link = CopiedLink(Some((link.clone(), reset)));
                cx.notify();
            }))
            .into_any_element()
    }
}

/// `label`, the models of a session, with every one of them on hover
/// (`sessionModelMetadataNode`). A single model says it all.
pub(crate) fn models(id: String, label: &str, tooltip: &[TooltipEntry]) -> impl IntoElement + Styled + use<> {
    let entries = if tooltip.len() > 1 { models_tooltip(tooltip) } else { Vec::new() };
    with_tooltip(div().id(SharedString::from(id)).child(label.to_string()), entries, None, false).test_support()
}

/// `sessionModelTooltipEntries` → the detail tooltip's rows.
fn models_tooltip(entries: &[TooltipEntry]) -> Vec<Entry> {
    entries
        .iter()
        .map(|e| match e {
            TooltipEntry::Full(text) => Entry::full(text.clone()),
            TooltipEntry::Row(a, b, c) => Entry::row(&[a, b, c]),
        })
        .collect()
}

/// What is before and after the models of `row` at the end of `text`, where
/// only the reasoning effort can follow them. `None` without several models.
fn around_models<'a>(text: &'a str, row: &SessionRow) -> Option<(&'a str, String)> {
    if row.model_label.is_empty() || row.model_tooltip.len() < 2 {
        return None;
    }
    let effort = row.shown_effort().map(|effort| format!("{SEPARATOR}{effort}"));
    [effort.unwrap_or_default(), String::new()].into_iter().find_map(|after| {
        let before = text.strip_suffix(after.as_str())?.strip_suffix(row.model_label.as_str())?;
        Some((before, after))
    })
}

/// `text` about `row`: when it ends with the session's models they are
/// [`models`]. One line, cut off from the end; the plain text takes that from
/// the element it is in.
pub(crate) fn text_with_models(id: String, text: &str, row: &SessionRow) -> AnyElement {
    let Some((before, after)) = around_models(text, row) else { return text.to_string().into_any_element() };
    div()
        .flex()
        .min_w_0()
        .when(!before.is_empty(), |el| el.child(div().min_w_0().truncate().child(before.to_string())))
        .child(models(id, &row.model_label, &row.model_tooltip).min_w_0().truncate().flex_shrink(1e3))
        .when(!after.is_empty(), |el| el.child(div().min_w_0().truncate().flex_shrink(1e6).child(after)))
        .into_any_element()
}

/// [`text_with_models`] where long text goes on in the next line.
pub(crate) fn wrapped_with_models(id: String, text: &str, row: &SessionRow) -> AnyElement {
    let Some((before, after)) = around_models(text, row) else { return text.to_string().into_any_element() };
    div()
        .flex()
        .flex_wrap()
        .min_w_0()
        .when(!before.is_empty(), |el| el.child(div().child(before.to_string())))
        .child(models(id, &row.model_label, &row.model_tooltip))
        .when(!after.is_empty(), |el| el.child(div().child(after)))
        .into_any_element()
}

/// A line of `height` that ends with `extra` when `main` leaves room for it.
/// `main` keeps the whole line otherwise: `extra` wraps below it, where the
/// line is cut off.
pub(crate) fn line_with(height: Pixels, main: impl IntoElement, extra: Option<AnyElement>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .min_w_0()
        .h(height)
        .line_height(height)
        .overflow_hidden()
        .child(div().flex().min_w_0().max_w_full().child(main))
        .children(extra)
}

/// `folder` at the end of a line: cut off when it is long, but never down to
/// nothing. `lead` is whether something is before it.
pub(crate) fn trailing_folder(row: &SessionRow, folder: AnyElement, size: Pixels, lead: bool) -> AnyElement {
    div()
        .flex()
        .flex_grow_1()
        .flex_basis(folder_room(row, size, lead))
        .min_w_0()
        .when(lead, |el| el.child(div().flex_none().whitespace_nowrap().child(SEPARATOR)))
        .child(folder)
        .into_any_element()
}

/// The room the folder at the end of a line needs, without which
/// [`trailing_folder`] is not shown.
pub(crate) fn folder_room(row: &SessionRow, size: Pixels, lead: bool) -> Pixels {
    let chars = columns(&row.project_label).min(FOLDER_MIN_CHARS) + if lead { SEPARATOR.chars().count() } else { 0 };
    size * (chars as f32 * 0.6)
}

/// How a line says how many subagents a session has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CountForm {
    /// "3 subagents"
    Words,
    /// An icon and the number.
    Short,
}

/// The number of subagents of `row` in one form, for text of `size` in
/// `color`.
pub(crate) fn subagent_count(row: &SessionRow, form: CountForm, size: Pixels, color: Rgba) -> Div {
    let el = div().flex().flex_none().items_center().whitespace_nowrap();
    match form {
        CountForm::Words => el.child(row.subagent_count_label.clone()),
        // Not the folder the subagents are listed in: beside the name of a
        // folder it would count folders.
        CountForm::Short => el
            .gap(size * 0.1)
            .child(svg().path(ui_icon("views", "tool")).size(size * 1.05).flex_none().text_color(color))
            .child(row.subagent_count.to_string()),
    }
}

/// [`subagent_count`] in its short form, with the words on hover.
pub(crate) fn short_subagent_count(id: String, row: &SessionRow, size: Pixels, color: Rgba) -> AnyElement {
    let label = row.subagent_count_label.clone();
    let el = subagent_count(row, CountForm::Short, size, color).id(SharedString::from(id)).aria_label(label.clone());
    with_tooltip(el, vec![Entry::full(label)], None, false).test_support().into_any_element()
}

/// One line in several forms, the longest first: the first that leaves `room`
/// for the folder in it. Only the one shown is part of the window.
pub(crate) struct FirstFit {
    height: Pixels,
    room: Pixels,
    forms: Vec<Form>,
    /// Whether the folder goes when it has no room, rather than shrink.
    hides: bool,
    shown: Option<AnyElement>,
}

/// `text`: as wide as the parts of `line` that keep their size.
pub(crate) struct Form {
    pub text: AnyElement,
    pub line: Div,
}

impl FirstFit {
    /// A line of `height` whose folder goes when no form leaves its room.
    pub(crate) fn new(height: Pixels, room: Pixels, forms: Vec<Form>) -> Self {
        // The boxes of a line are rounded one by one.
        FirstFit { height, room: room + px(1.), forms, hides: true, shown: None }
    }

    /// The folder shrinks instead.
    pub(crate) fn shrinking(self) -> Self {
        FirstFit { hides: false, ..self }
    }
}

/// The first of `widths` that leaves `room` in `available`. When none does and
/// what the room is for `hides`, the first that fits without it; else the last.
fn fitting(widths: &[Pixels], room: Pixels, available: Pixels, hides: bool) -> usize {
    let first = |room: Pixels| widths.iter().position(|width| *width + room <= available);
    first(room).or_else(|| first(px(0.)).filter(|_| hides)).unwrap_or(widths.len().saturating_sub(1))
}

impl Element for FirstFit {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = self.height.into();
        style.flex_shrink = 0.;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        rect: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let natural = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        let widths: Vec<Pixels> =
            self.forms.iter_mut().map(|form| form.text.layout_as_root(natural, window, cx).width).collect();
        let index = fitting(&widths, self.room, rect.size.width, self.hides);
        // On its own a line is only as wide as it needs to be.
        let mut line = self.forms.swap_remove(index).line.w(rect.size.width).into_any_element();
        line.prepaint_as_root(rect.origin, rect.size.map(AvailableSpace::Definite), window, cx);
        self.shown = Some(line);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(line) = &mut self.shown {
            line.paint(window, cx);
        }
    }
}

/// `id` at the end of a line, whole or not at all.
pub(crate) fn trailing_id(id: AnyElement, lead: bool) -> AnyElement {
    div().flex().flex_none().whitespace_nowrap().when(lead, |el| el.child(SEPARATOR)).child(id).into_any_element()
}

/// `before · folder · models · after`, as the dashboard describes a session:
/// cut off from the end like one text. `None` when there is nothing to say.
fn description(
    before: Vec<String>,
    folder: Option<AnyElement>,
    models: Option<impl IntoElement + Styled>,
    after: Vec<String>,
) -> Option<Div> {
    let (before, after) = (before.join(SEPARATOR), after.join(SEPARATOR));
    if before.is_empty() && folder.is_none() && models.is_none() && after.is_empty() {
        return None;
    }
    let first = if folder.is_none() || before.is_empty() { "" } else { SEPARATOR };
    let lead = folder.is_some() || !before.is_empty();
    let second = if after.is_empty() || !(lead || models.is_some()) { "" } else { SEPARATOR };
    Some(
        div()
            .flex()
            .min_w_0()
            .when(!before.is_empty(), |el| el.child(div().min_w_0().truncate().child(format!("{before}{first}"))))
            .children(folder.map(|folder| div().flex().min_w_0().flex_shrink(1e3).child(folder)))
            .children(models.map(|models| {
                let separator = div().flex_none().whitespace_nowrap().child(SEPARATOR);
                let models = models.min_w_0().truncate();
                div()
                    .flex()
                    .min_w_0()
                    .overflow_hidden()
                    .flex_shrink(1e6)
                    .when(lead, |el| el.child(separator))
                    .child(models)
            }))
            .when(!after.is_empty(), |el| {
                el.child(div().min_w_0().truncate().flex_shrink(1e9).child(format!("{second}{after}")))
            }),
    )
}

/// The [`description`] and the id of a row, on one line of `height`; the id
/// goes when it does not fit.
pub(crate) fn session_line(
    height: Pixels,
    before: Vec<String>,
    folder: Option<AnyElement>,
    models: Option<impl IntoElement + Styled>,
    after: Vec<String>,
    id: Option<AnyElement>,
) -> Div {
    let main = description(before, folder, models, after);
    let id = id.map(|id| trailing_id(id, main.is_some()));
    line_with(height, main.unwrap_or_else(div), id)
}

/// The [`description`] and the id in a heading with lines of `height`: there
/// the id goes on a line of its own when it does not fit.
pub(crate) fn session_heading(
    height: Pixels,
    before: Vec<String>,
    folder: Option<AnyElement>,
    after: Vec<String>,
    id: Option<AnyElement>,
) -> Div {
    let Some(main) = description(before, folder, None::<Div>, after) else {
        return div().line_height(height).children(id);
    };
    // The separator is part of the id's box. At the start of a line it falls
    // left of the heading, which cuts it off.
    let gap = height;
    let id = id.map(|id| {
        let separator = div().flex_none().w(gap).text_center().child("·");
        div().flex().flex_none().child(separator).child(id)
    });
    div().overflow_hidden().line_height(height).child(
        div().flex().flex_wrap().ml(-gap).child(div().flex().min_w_0().max_w_full().pl(gap).child(main)).children(id),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "0199b2c4-5e1f-7a20-9c3d-4b5a6f7e8d90";

    fn row(client: &str, id: &str) -> SessionRow {
        SessionRow { client: client.into(), session_id: id.into(), ..Default::default() }
    }

    fn copies(row: &SessionRow, path: &str) -> (String, &'static str) {
        let c = id_copies(row, path).unwrap();
        (c.text, c.hint)
    }

    #[::core::prelude::v1::test]
    fn an_id_copies_the_command_or_itself() {
        let claude = row("claude", UUID);
        let command = format!("cd /srv/app && claude --resume {UUID}");
        assert_eq!(copies(&claude, "/srv/app"), (command, "session.rsCopyCommand"));
        // No command opens a desktop app's session, a subagent or a session
        // whose files are gone.
        assert_eq!(copies(&row("workbuddy", UUID), "/srv/app"), (UUID.into(), "session.copyId"));
        assert_eq!(copies(&row("claude", "agent-7f3a9c21"), "/srv/app"), ("agent-7f3a9c21".into(), "session.copyId"));
        let archived = SessionRow { archived: true, ..claude };
        assert_eq!(copies(&archived, "/srv/app"), (UUID.into(), "session.copyId"));
    }

    fn several(label: &str, effort: Option<&str>) -> SessionRow {
        SessionRow {
            model_label: label.into(),
            model_tooltip: vec![
                TooltipEntry::Full("Last used: opus".into()),
                TooltipEntry::Row("opus".into(), "80".into(), "80%".into()),
                TooltipEntry::Row("haiku".into(), "20".into(), "20%".into()),
            ],
            reasoning_effort: effort.map(Into::into),
            ..row("claude", UUID)
        }
    }

    #[::core::prelude::v1::test]
    fn only_the_models_of_a_text_open_the_list() {
        let plain = several("opus +1", None);
        assert_eq!(around_models("Claude · opus +1", &plain), Some(("Claude · ", String::new())));
        assert_eq!(around_models("opus +1", &plain), Some(("", String::new())));
        assert_eq!(around_models("Fix tests", &plain), None);
        let effort = several("opus +1", Some("high"));
        assert_eq!(around_models("Claude · opus +1 · high", &effort), Some(("Claude · ", " · high".into())));
        // A member's line leaves the effort out.
        assert_eq!(around_models("31 Dec · opus +1", &effort), Some(("31 Dec · ", String::new())));
        // One model has no list.
        let single = SessionRow { model_label: "opus".into(), ..row("claude", UUID) };
        assert_eq!(around_models("Claude · opus", &single), None);
    }

    #[::core::prelude::v1::test]
    fn the_list_keeps_its_first_line_and_columns() {
        let entries = models_tooltip(&several("opus +1", None).model_tooltip);
        assert!(matches!(&entries[0], Entry::Full { text, caption: false, .. } if text == "Last used: opus"));
        assert!(matches!(&entries[1], Entry::Row(cells) if *cells == ["opus", "80", "80%"]));
        assert_eq!(entries.len(), 3);
    }

    #[::core::prelude::v1::test]
    fn every_language_tells_most_used_from_last_used() {
        for locale in ["en", "es", "ja", "ko", "pt-BR", "zh-CN", "zh-TW"] {
            let of = |key: &str| crate::i18n::translate(locale, key, &[], None).to_string();
            let (most, last) = (of("session.rsTopModel"), of("session.latestModel"));
            assert!(!most.is_empty() && most != "session.rsTopModel" && most != last, "{locale}: {most}");
            assert_eq!(most == "Most used", locale == "en", "{locale}");
        }
    }

    #[::core::prelude::v1::test]
    fn cursor_chats_open_with_their_own_command() {
        let chat = SessionRow { native_row: true, ..row("grok", UUID) };
        assert_eq!(copies(&chat, "/srv/app").0, format!("cd /srv/app && cursor-agent --resume {UUID}"));
        assert_eq!(copies(&row("grok", UUID), "/srv/app").0, format!("cd /srv/app && grok --resume {UUID}"));
    }

    #[::core::prelude::v1::test]
    fn the_antigravity_cli_opens_only_its_own_conversations() {
        let dir = std::env::temp_dir().join(format!("tm-rs-agy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{UUID}.db")), "").unwrap();
        let found = (has_conversation(&dir, UUID), has_conversation(&dir, "0199b2c4"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, (true, false));
    }

    #[::core::prelude::v1::test]
    fn a_group_without_a_main_session_has_no_id() {
        assert_eq!(id_copies(&SessionRow::default(), "/srv/app"), None);
    }

    #[::core::prelude::v1::test]
    fn synced_sessions_carry_no_path() {
        use tm_core::sessions::{Clock, ListOptions, SortOrder, list_rows};
        use tm_core::usage::{Period, Session, Totals};

        let session = Session {
            client: "claude".into(),
            session_id: UUID.into(),
            project_label: "app".into(),
            project_path: "/Users/demo/Projects/app".into(),
            last_active_ms: Some(1),
            totals: Totals { tokens: 10, ..Default::default() },
            ..Default::default()
        };
        let mut period = Period::default();
        period.sessions.insert(format!("claude:{UUID}"), session);
        let sent = tm_sync::record::period_json(&period, true);
        assert!(sent.to_string().contains(UUID));
        assert!(!sent.to_string().contains("/Users/demo"));
        // A path another version sent is not taken over either.
        let mut foreign = sent.clone();
        foreign["sessions"][format!("claude:{UUID}")]["projectPath"] = "/Users/demo/Projects/app".into();
        let clock = Clock { now_ms: 1, utc_offset_secs: 0 };
        for value in [sent, foreign] {
            let received = crate::sync::period::period_from_json(&value);
            let rows = list_rows(&received, &ListOptions::new(clock, SortOrder::Newest));
            assert_eq!((rows[0].session_id.as_str(), rows[0].project_path.as_str()), (UUID, ""));
        }
    }

    #[::core::prelude::v1::test]
    fn the_longest_form_that_fits_is_shown() {
        let widths = [px(180.), px(130.)];
        let hiding = |available: f32| fitting(&widths, px(60.), px(available), true);
        let shrinking = |available: f32| fitting(&widths, px(60.), px(available), false);
        assert_eq!((hiding(400.), hiding(240.)), (0, 0));
        assert_eq!((hiding(239.), hiding(190.)), (1, 1), "in short, so that the folder has its room");
        assert_eq!((hiding(189.), hiding(180.)), (0, 0), "no room for the folder, enough for the words");
        assert_eq!((hiding(179.), hiding(50.)), (1, 1));
        assert_eq!((shrinking(240.), shrinking(190.), shrinking(185.)), (0, 1, 1), "all it can get");
    }

    #[::core::prelude::v1::test]
    fn a_folder_needs_room_for_eight_characters() {
        let room = |label: &str, lead: bool| {
            f32::from(folder_room(&SessionRow { project_label: label.into(), ..Default::default() }, px(10.), lead))
                .round()
        };
        assert_eq!((room("app", false), room("app", true)), (18., 36.));
        assert_eq!(room("token-monitor-rs", false), 48.);
        assert_eq!(room("项目", false), 24., "wide characters count twice");
    }

    #[::core::prelude::v1::test]
    fn wide_characters_take_two_columns() {
        assert_eq!((columns("0199b2c4"), columns("已复制"), columns("")), (8, 6, 0));
    }
}
