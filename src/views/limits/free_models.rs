//! OpenCode Free on the limits surfaces (this app's own provider, not
//! upstream's): the count that stands in the plan cell, one line per model,
//! and the tooltips. It has no quota, so nothing here draws a meter.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::limits::catalog::is_model_list;
use tm_core::limits::free_models::{FreeModel, token_size};
use tm_core::limits::{LimitProvider, LimitStatus, LimitsSummary};

use super::nodes::{Body, Entry, Item, Windows};
use super::render::with_tooltip;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};
use crate::ui::tabular_nums;

/// Models a one-line surface names in its tooltip.
const TOOLTIP_MODELS: usize = 15;

fn key(leaf: &str) -> String {
    format!("settings.limits.rsFreeModels.{leaf}")
}

/// Enabled, but the first list has not arrived: the row the views make up
/// for it says `notConfigured`, which this provider never reports.
pub(crate) fn is_waiting(provider: &LimitProvider) -> bool {
    is_model_list(&provider.provider) && provider.status == LimitStatus::NotConfigured
}

/// Give the synced limits this device's own lists, which it never uploads.
pub(crate) fn keep_local_lists(synced: &mut LimitsSummary, local: &LimitsSummary) {
    synced.providers.retain(|p| !is_model_list(&p.provider));
    synced.providers.extend(local.providers.iter().filter(|p| is_model_list(&p.provider)).cloned());
}

/// "10 free models"; `None` for a provider without a list.
pub(crate) fn count_text(provider: &LimitProvider) -> Option<SharedString> {
    let models = provider.free_models.as_ref()?;
    Some(match models.len() {
        0 => t(&key("none")),
        1 => t(&key("one")),
        n => t_with(&key("count"), &[("count", &n.to_string())]),
    })
}

/// "10 free": the count beside the provider's own name in Settings, where a
/// narrow window has no room for more.
pub(crate) fn short_count_text(provider: &LimitProvider) -> Option<SharedString> {
    let count = provider.free_models.as_ref()?.len();
    Some(t_with(&key("countShort"), &[("count", &count.to_string())]))
}

/// "Free".
pub(crate) fn tag_text() -> SharedString {
    t(&key("tag"))
}

/// What a model is for, unless it chats.
fn kind_text(model: &FreeModel) -> Option<SharedString> {
    if model.is_chat() {
        return None;
    }
    Some(match model.kind.as_str() {
        "decision" => t(&key("typeDecision")),
        "embedding" => t(&key("typeEmbedding")),
        "image" => t(&key("typeImage")),
        "realtime" => t(&key("typeRealtime")),
        "speech" => t(&key("typeSpeech")),
        "transcription" => t(&key("typeTranscription")),
        "video" => t(&key("typeVideo")),
        other => other.to_string().into(),
    })
}

/// The Limits view's list: a line per model.
pub(crate) fn model_rows(provider: &LimitProvider, out: &mut Windows) {
    let models = provider.free_models.iter().flatten().cloned();
    out.items.extend(models.map(|m| Item::new(Body::FreeModel(m)).wide()));
}

/// A line's tooltip: id, description, limits and release date.
fn model_entries(model: &FreeModel) -> Vec<Entry> {
    let mut entries = vec![
        Entry::Full { text: model.name.clone(), caption: false, heading: true, separated: false },
        Entry::full(model.id.clone()),
    ];
    if !model.description.is_empty() {
        entries.push(Entry::full(model.description.clone()));
    }
    let mut row = |leaf: &str, value: Option<String>| {
        if let Some(value) = value {
            entries.push(Entry::row(&[&t(&key(leaf)), &value]));
        }
    };
    row("context", model.context.map(token_size));
    row("output", model.output.map(token_size));
    row("released", Some(model.released.clone()).filter(|d| !d.is_empty()));
    entries
}

/// The whole list as a tooltip, for surfaces with room for one line.
pub(crate) fn list_entries(provider: &LimitProvider) -> Vec<Entry> {
    let models = provider.free_models.as_deref().unwrap_or_default();
    let mut entries: Vec<Entry> = models
        .iter()
        .take(TOOLTIP_MODELS)
        .map(|m| {
            let name = match kind_text(m) {
                Some(kind) => format!("{} · {kind}", m.name),
                None => m.name.clone(),
            };
            Entry::row(&[&name, &m.context.map(token_size).unwrap_or_default()])
        })
        .collect();
    if models.len() > TOOLTIP_MODELS {
        entries.push(Entry::full(t_with(&key("more"), &[("count", &(models.len() - TOOLTIP_MODELS).to_string())])));
    }
    entries
}

/// A chip in the plan tag's shape.
fn chip(text: SharedString, color: Rgba, border: Rgba) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(4.))
        .border_1()
        .border_color(border)
        .text_size(theme::ts(9.))
        .line_height(theme::ts(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(text)
}

/// One model: name, "Free", its type when it is not a chat model, context.
pub(super) fn model_cell(model: &FreeModel, id: &str, stale: bool) -> AnyElement {
    let ink = if stale { theme::muted() } else { theme::text() };
    let free = if stale { theme::muted() } else { theme::success() };
    let row = div()
        .id(SharedString::from(id.to_string()))
        .flex()
        .items_center()
        .gap(px(6.))
        .min_w_0()
        .text_size(theme::ts(11.))
        .line_height(theme::ts(14.))
        .child(div().min_w_0().truncate().text_color(ink).child(model.name.clone()))
        .child(chip(tag_text(), free, Rgba { a: 0.32, ..free }))
        .children(kind_text(model).map(|k| chip(k, theme::readable_muted(), alpha(theme::line_rgb(), 0.16))))
        .child(div().flex_1())
        .children(model.context.map(|tokens| {
            div()
                .flex_none()
                .text_size(theme::ts(10.))
                .text_color(theme::readable_muted())
                .font_features(tabular_nums())
                .child(token_size(tokens))
        }));
    with_tooltip(row, model_entries(model), None, false).test_support().into_any_element()
}

#[cfg(test)]
mod tests {
    use tm_core::limits::catalog::OPENCODE_FREE;
    use tm_core::limits::demo::demo_limits_summary;

    use super::*;

    fn demo() -> LimitsSummary {
        demo_limits_summary(1_700_000_000_000)
    }

    fn row() -> LimitProvider {
        demo().providers.into_iter().find(|p| p.provider == OPENCODE_FREE).unwrap()
    }

    #[::core::prelude::v1::test]
    fn counts_kinds_and_tooltips() {
        let mut p = row();
        assert_eq!(count_text(&p), Some(t_with(&key("count"), &[("count", "6")])));
        assert_eq!(super::super::provider_plan(&p), count_text(&p).unwrap().to_string());
        let models = p.free_models.clone().unwrap();
        assert_eq!((kind_text(&models[0]), kind_text(&models[5])), (None, Some(t(&key("typeDecision")))));
        let odd = FreeModel { kind: "robotics".into(), ..models[0].clone() };
        assert_eq!(kind_text(&odd), Some("robotics".into()), "an unknown type shows as it came");
        let entries = model_entries(&models[0]);
        assert_eq!(entries[1], Entry::full("sparrow-3-free"), "the full id stays available");
        assert!(entries.contains(&Entry::row(&[&t(&key("released")), "2026-12-14"])));
        assert_eq!(list_entries(&p).len(), 6);
        p.free_models = Some(models.iter().cycle().take(20).cloned().collect());
        assert_eq!(list_entries(&p).len(), TOOLTIP_MODELS + 1);

        p.free_models = Some(Vec::new());
        assert_eq!(count_text(&p), Some(t(&key("none"))));
        // A failure names itself, whether or not a list is kept.
        p.status = LimitStatus::Unavailable;
        assert_eq!(super::super::provider_plan(&p), super::super::present::failure_label(&p));
        p.free_models = None;
        assert_eq!(count_text(&p), None);
        assert!(!is_waiting(&p));
        assert!(is_waiting(&LimitProvider::status_row(OPENCODE_FREE, LimitStatus::NotConfigured, None)));
        assert!(!is_waiting(&LimitProvider::status_row("claude", LimitStatus::NotConfigured, None)));
    }

    #[::core::prelude::v1::test]
    fn synced_limits_show_the_local_list() {
        let local = demo();
        let mut synced = tm_core::limits::model::shared_limits(&local);
        assert!(synced.providers.iter().all(|p| p.provider != OPENCODE_FREE));
        let accounts = synced.providers.len();
        for _ in 0..2 {
            keep_local_lists(&mut synced, &local);
            assert_eq!(synced.providers.len(), accounts + 1, "once, however often it recomposes");
        }
        assert_eq!(synced.providers.last(), Some(&row()));
    }

    /// The demo readings with the model list and without it look the same to
    /// everything that shows or picks a quota.
    #[::core::prelude::v1::test]
    fn no_quota_surface_sees_a_model_list() {
        use crate::native::{tray_layout, tray_text};
        let with = demo();
        let mut without = with.clone();
        without.providers.retain(|p| p.provider != OPENCODE_FREE);
        let ids: Vec<String> = with.providers.iter().map(|p| p.provider.clone()).collect();

        let connected = |l: &LimitsSummary| crate::edge_dock::cells::connected_providers(l, Some(&ids));
        assert_eq!(connected(&with), connected(&without), "dock and notch");

        let usage = tm_core::UsageSummary::default();
        let tray = |l: &LimitsSummary| {
            let stats = tray_layout::LayoutStats {
                today: &usage.today,
                month: &usage.month,
                all_time: &usage.all_time,
                providers: &l.providers,
            };
            (
                tray_layout::provider_options(&stats),
                tray_layout::account_options(&stats, OPENCODE_FREE).len(),
                tray_text::pick_worst_limit_provider(&l.providers, None).map(|(s, _)| s.provider.clone()),
            )
        };
        assert_eq!(tray(&with), tray(&without), "tray and floating bubble");
        assert_eq!(tray(&with).1, 0);

        let tools = |l: &LimitsSummary| crate::onboarding::state::discover(&usage, &l.providers, true).limits_count;
        assert_eq!(tools(&with), tools(&without), "onboarding");
    }
}
