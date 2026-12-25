//! Models & pricing card (`.settings-model-controls`, H:828–960): the model
//! alias group (`modelAliasForm.js`, `setupModelAliasesUI`) and the custom
//! pricing group (`customPricingForm.js`, `setupCustomPricingUI`). Edits of a
//! shared group go to the Hub first when Additional sync has it enabled
//! (`saveSettings(patch, base)` → `publishPatch`), then apply locally.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{Map, Value, json};
use tm_collector::pricing::{self, CustomPricingEntry};
use tm_core::model_alias;

use super::super::controls::{group_header, note, page_card};
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};

/// `customPricingForm` rate fields, in form order.
const RATE_KEYS: [&str; 5] = ["input", "output", "cacheRead", "cacheWrite", "cacheWrite1h"];

#[derive(Debug, Clone, PartialEq)]
enum Choice {
    Empty,
    Model(String),
    Manual,
}

/// A model `<select>` with its manual-entry input.
struct Picker {
    key: String,
    choice: Choice,
    input: Entity<InputState>,
}

impl Picker {
    fn value(&self, cx: &App) -> String {
        match &self.choice {
            Choice::Empty => String::new(),
            Choice::Model(m) => m.clone(),
            Choice::Manual => self.input.read(cx).value().to_string(),
        }
    }
}

struct AliasForm {
    editing: Option<String>,
    sources: Vec<Picker>,
    canonical: Picker,
    base: Value,
    snapshot: Value,
}

struct PricingForm {
    editing: Option<String>,
    model: Picker,
    rates: Vec<Entity<InputState>>,
    edited: [bool; 5],
    advanced_open: bool,
    hint: SharedString,
    error: Option<SharedString>,
    lookup: u64,
    base: Value,
    entries: Vec<CustomPricingEntry>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Default)]
pub struct ModelsState {
    aliases_open: bool,
    pricing_open: bool,
    grouping_help: bool,
    pricing_help: bool,
    alias_form: Option<AliasForm>,
    alias_busy: bool,
    alias_error: Option<&'static str>,
    pricing_form: Option<PricingForm>,
    pricing_busy: bool,
    pricing_sync_error: Option<SharedString>,
    /// The model picker whose popup is open.
    open_picker: Option<String>,
    /// The row whose ⋯ menu is open.
    open_menu: Option<String>,
    seq: u64,
}

impl TokenMonitor {
    /// The panel opened: forms start closed (`setAccountGroupExpanded(false)`).
    pub(super) fn open_models_settings(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        let m = &mut self.settings_panel.collection.models;
        m.aliases_open = false;
        m.pricing_open = false;
        m.alias_form = None;
        m.pricing_form = None;
        m.open_picker = None;
        m.open_menu = None;
        m.alias_error = None;
        m.pricing_sync_error = None;
    }

    /// `inUseModelIds(state.stats)`
    fn in_use_model_ids(&self) -> Vec<String> {
        model_alias::summary_model_ids(&self.summary)
    }

    /// `syncContentForm.base()`: the shared document revisions the edit
    /// started from.
    fn sync_content_base(&self) -> Value {
        let status = self.sync.content_status.clone().unwrap_or(Value::Null);
        json!({ "identity": status["identity"].as_str().unwrap_or(""), "revisions": status["revisions"].clone() })
    }

    /// `saveSettings(patch, base)`: publish to the Hub when a sync-content
    /// runtime exists, then `apply` on the UI thread; `on_error(code)` else.
    fn save_shared(
        &mut self,
        patch: Value,
        base: Value,
        apply: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        on_error: impl FnOnce(&mut Self, String, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let content = self.sync_content().clone();
        let task = cx.background_executor().spawn(async move { content.publish_patch(&patch, &base) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => apply(this, cx),
                Err(code) => on_error(this, code, cx),
            });
        })
        .detach();
    }

    fn new_picker(&mut self, value: &str, choices: &[String], window: &mut Window, cx: &mut Context<Self>) -> Picker {
        let m = &mut self.settings_panel.collection.models;
        m.seq += 1;
        let key = format!("model-picker-{}", m.seq);
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |state, cx| state.set_value(value, window, cx));
        let choice = if value.is_empty() {
            Choice::Empty
        } else if choices.iter().any(|c| c == value) {
            Choice::Model(value.to_string())
        } else {
            Choice::Manual
        };
        Picker { key, choice, input }
    }

    // -------------------------------------------------------------- aliases

    fn alias_choices(&self) -> Vec<String> {
        let mut ids = self.in_use_model_ids();
        ids.extend(self.settings.collection.custom_model_pricing.iter().map(|e| e.model_id.clone()));
        model_alias::alias_choices(&ids, &self.settings.model_aliases)
    }

    /// `open(alias, canonical, snapshot)`
    fn open_alias_form(&mut self, alias: &str, canonical: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_panel.collection.models.alias_busy {
            return;
        }
        let choices = self.alias_choices();
        let source = self.new_picker(alias, &choices, window, cx);
        let canonical = self.new_picker(canonical, &choices, window, cx);
        let base = self.sync_content_base();
        let snapshot = self.settings.model_aliases.clone();
        let m = &mut self.settings_panel.collection.models;
        m.alias_form = Some(AliasForm {
            editing: (!alias.is_empty()).then(|| alias.to_string()),
            sources: vec![source],
            canonical,
            base,
            snapshot,
        });
        m.alias_error = None;
        cx.notify();
    }

    /// `persist(next, base)`
    fn persist_aliases(&mut self, next: Vec<(String, String)>, base: Value, cx: &mut Context<Self>) {
        if self.settings_panel.collection.models.alias_busy {
            return;
        }
        self.settings_panel.collection.models.alias_busy = true;
        self.settings_panel.collection.models.alias_error = None;
        let value: Map<String, Value> = next.into_iter().map(|(a, c)| (a, Value::String(c))).collect();
        let value = Value::Object(value);
        let patch = json!({ "modelAliases": value.clone() });
        self.save_shared(
            patch,
            base,
            move |this, cx| {
                this.settings.model_aliases = value;
                this.save_settings();
                let m = &mut this.settings_panel.collection.models;
                m.alias_busy = false;
                m.alias_form = None;
                cx.notify();
            },
            |this, code, cx| {
                let m = &mut this.settings_panel.collection.models;
                m.alias_busy = false;
                m.alias_error = Some(if code == "conflict" {
                    "settings.sync.content.conflict"
                } else {
                    "settings.modelAliases.saveError"
                });
                cx.notify();
            },
            cx,
        );
    }

    fn save_alias_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.settings_panel.collection.models.alias_form else { return };
        let sources: Vec<String> = form.sources.iter().map(|p| p.value(cx)).collect();
        let target = form.canonical.value(cx);
        let next = model_alias::upsert_alias_batch(&form.snapshot, &sources, &target, form.editing.as_deref());
        let base = form.base.clone();
        match next {
            None => {
                self.settings_panel.collection.models.alias_error = Some("settings.modelAliases.invalid");
                cx.notify();
            }
            Some(next) => self.persist_aliases(next, base, cx),
        }
    }

    fn set_grouping(&mut self, value: &str, cx: &mut Context<Self>) {
        let grouping = model_alias::normalize_grouping(value).to_string();
        let patch = json!({ "modelAliasGrouping": grouping });
        let base = self.sync_content_base();
        self.save_shared(
            patch,
            base,
            move |this, cx| {
                this.settings.model_alias_grouping = grouping;
                this.save_settings();
                cx.notify();
            },
            |this, code, cx| {
                this.settings_panel.collection.models.alias_error = Some(if code == "conflict" {
                    "settings.sync.content.conflict"
                } else {
                    "settings.modelAliases.saveError"
                });
                cx.notify();
            },
            cx,
        );
    }

    // -------------------------------------------------------------- pricing

    /// `openCustomPricingForm(prefill)`
    fn open_pricing_form(&mut self, prefill: Option<CustomPricingEntry>, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.in_use_model_ids();
        let model_id = prefill.as_ref().map(|p| p.model_id.clone()).unwrap_or_default();
        let model = self.new_picker(&model_id, &ids, window, cx);
        model.input.update(cx, |s, cx| s.set_placeholder(t("settings.customPricing.modelPlaceholder"), window, cx));
        let values = prefill
            .as_ref()
            .map(|p| [p.input_per_m, p.output_per_m, p.cache_read_per_m, p.cache_write_per_m, p.cache_write_1h_per_m])
            .unwrap_or([None; 5]);
        let mut rates = Vec::new();
        let mut subscriptions = Vec::new();
        for (index, value) in values.iter().enumerate() {
            let input = cx.new(|cx| InputState::new(window, cx));
            if let Some(v) = value {
                let text = v.to_string();
                input.update(cx, |s, cx| s.set_value(text, window, cx));
            }
            subscriptions.push(cx.subscribe(&input, move |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(form) = this.settings_panel.collection.models.pricing_form.as_mut()
                {
                    form.edited[index] = true;
                    cx.notify();
                }
            }));
            rates.push(input);
        }
        let advanced_open = values[3].is_some() || values[4].is_some();
        let base = self.sync_content_base();
        let entries = self.settings.collection.custom_model_pricing.clone();
        let m = &mut self.settings_panel.collection.models;
        m.pricing_form = Some(PricingForm {
            editing: prefill.map(|p| p.model_id),
            model,
            rates,
            edited: [false; 5],
            advanced_open,
            hint: SharedString::default(),
            error: None,
            lookup: 0,
            base,
            entries,
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    /// The model select changed: clear the rates and look up the current
    /// price (`lookupModelPricing`), filling the fields not yet edited.
    fn pricing_model_picked(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let tokscale = self.tokscale.clone();
        let Some(form) = self.settings_panel.collection.models.pricing_form.as_mut() else { return };
        form.lookup += 1;
        let revision = form.lookup;
        form.edited = [false; 5];
        form.advanced_open = false;
        form.error = None;
        form.model.choice = choice.clone();
        for input in &form.rates {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        form.edited = [false; 5];
        let Choice::Model(id) = choice else {
            form.hint = SharedString::default();
            cx.notify();
            return;
        };
        form.hint = t("settings.customPricing.lookingUp");
        cx.notify();
        let Some(tokscale) = tokscale else {
            form.hint = t("settings.customPricing.noCurrentPrice");
            return;
        };
        let lookup_id = id.clone();
        let task = cx.background_executor().spawn(async move {
            let cancel = tm_collector::subprocess::CancelToken::new();
            pricing::lookup_model_pricing(&tokscale, &lookup_id, &cancel).ok().flatten()
        });
        cx.spawn_in(window, async move |this, cx| {
            let found = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(form) = this.settings_panel.collection.models.pricing_form.as_mut() else { return };
                if form.lookup != revision {
                    return;
                }
                match found {
                    Some(p) => {
                        let values = [
                            pricing::to_per_million(p.input_cost_per_token),
                            pricing::to_per_million(p.output_cost_per_token),
                            pricing::to_per_million(p.cache_read_input_token_cost),
                            pricing::to_per_million(p.cache_creation_input_token_cost),
                            // The CLI exposes only the regular write rate.
                            None,
                        ];
                        let edited = form.edited;
                        for (i, value) in values.iter().enumerate() {
                            if !edited[i] {
                                let text = value.map(|v| v.to_string()).unwrap_or_default();
                                form.rates[i].update(cx, |s, cx| s.set_value(text, window, cx));
                            }
                        }
                        form.edited = edited;
                        let key = if p.matched_key.is_empty() { id.clone() } else { p.matched_key.clone() };
                        form.hint =
                            t_with("settings.customPricing.currentPrice", &[("key", &key), ("source", &p.source)]);
                    }
                    None => form.hint = t("settings.customPricing.noCurrentPrice"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_pricing_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.settings_panel.collection.models.pricing_form.as_mut() else { return };
        form.error = None;
        let model_id = form.model.value(cx).trim().to_string();
        if model_id.is_empty() {
            form.error = Some(t("settings.customPricing.errorNoModel"));
            cx.notify();
            return;
        }
        let parse = |input: &Entity<InputState>| {
            let text = input.read(cx).value().trim().to_string();
            if text.is_empty() { None } else { Some(text.parse::<f64>().unwrap_or(f64::NAN)) }
        };
        let r: Vec<Option<f64>> = form.rates.iter().map(parse).collect();
        let entry = CustomPricingEntry {
            model_id,
            input_per_m: r[0],
            output_per_m: r[1],
            cache_read_per_m: r[2],
            cache_write_per_m: r[3],
            cache_write_1h_per_m: r[4],
        };
        if !pricing::has_usable_base_price(&entry) {
            if [entry.cache_write_per_m, entry.cache_write_1h_per_m]
                .iter()
                .flatten()
                .any(|v| !v.is_finite() || *v < 0.0)
            {
                form.advanced_open = true;
            }
            form.error = Some(t("settings.customPricing.errorNoPrice"));
            cx.notify();
            return;
        }
        let next = pricing::upsert_override(&form.entries, entry);
        let base = form.base.clone();
        self.persist_pricing(next, base, true, cx);
    }

    /// `saveSettings({ customModelPricing }, base)`
    fn persist_pricing(&mut self, next: Vec<CustomPricingEntry>, base: Value, from_form: bool, cx: &mut Context<Self>) {
        if self.settings_panel.collection.models.pricing_busy {
            return;
        }
        self.settings_panel.collection.models.pricing_busy = true;
        self.settings_panel.collection.models.pricing_sync_error = None;
        let patch = json!({ "customModelPricing": pricing::custom_pricing_setting_value(&next) });
        self.save_shared(
            patch,
            base,
            move |this, cx| {
                this.apply_custom_pricing(next, cx);
                let m = &mut this.settings_panel.collection.models;
                m.pricing_busy = false;
                if from_form {
                    m.pricing_form = None;
                }
                cx.notify();
            },
            move |this, code, cx| {
                let m = &mut this.settings_panel.collection.models;
                m.pricing_busy = false;
                let message = t(if code == "conflict" {
                    "settings.sync.content.conflict"
                } else {
                    "settings.customPricing.saveFailed"
                });
                match m.pricing_form.as_mut().filter(|_| from_form) {
                    Some(form) => form.error = Some(message),
                    None => m.pricing_sync_error = Some(message),
                }
                cx.notify();
            },
            cx,
        );
    }

    /// Save the overrides and restart the collector, which rewrites the
    /// rewrite's `custom-pricing.json` and re-prices (`regenerateTokscalePricing`
    /// + `refreshAfterPricingChange`).
    fn apply_custom_pricing(&mut self, next: Vec<CustomPricingEntry>, cx: &mut Context<Self>) {
        if self.settings.collection.custom_model_pricing == next {
            return;
        }
        self.settings.collection.custom_model_pricing = next;
        self.save_settings();
        self.restart_collector(cx);
    }

    /// `applyLocalValue('customPricing')`: a Hub document became this
    /// device's overrides.
    pub(crate) fn apply_shared_custom_pricing(&mut self, value: &Value, cx: &mut Context<Self>) {
        let next = pricing::normalize_custom_pricing_setting(value);
        self.apply_custom_pricing(next, cx);
        cx.notify();
    }

    // -------------------------------------------------------------- render

    /// `.settings-model-controls`
    pub(super) fn render_models_card(&mut self, cx: &mut Context<Self>) -> Div {
        page_card()
            .child(group_header(t("settings.collection.modelsAndPricing")))
            .child(self.render_aliases_group(cx).mt(px(4.)))
            .child(self.render_pricing_group(cx).border_t_1().border_color(theme::row_divider()))
    }

    fn render_aliases_group(&mut self, cx: &mut Context<Self>) -> Div {
        let m = &self.settings_panel.collection.models;
        let open = m.aliases_open;
        let aliases = model_alias::normalize_aliases(&self.settings.model_aliases);
        let grouping = self.settings.model_alias_grouping.clone();
        let pill = if aliases.is_empty() {
            t(match grouping.as_str() {
                "prefix" => "settings.modelAliases.groupingPrefix",
                "duplicates" => "settings.modelAliases.groupingDuplicates",
                _ => "settings.modelAliases.groupingOff",
            })
        } else {
            t_with("settings.modelAliases.count", &[("count", &aliases.len().to_string())])
        };
        let toggle = group_toggle("model-aliases-toggle", t("settings.modelAliases.title"), pill, open).on_click(
            cx.listener(|this, _: &ClickEvent, _, cx| {
                let m = &mut this.settings_panel.collection.models;
                m.aliases_open = !m.aliases_open;
                cx.notify();
            }),
        );
        let mut group = div().flex().flex_col().min_w_0().child(toggle);
        if !open {
            return group;
        }
        let busy = m.alias_busy;
        let help = m.grouping_help;
        let error = m.alias_error;
        let editing = m.alias_form.as_ref().map(|f| f.editing.clone());
        let options = ["off", "duplicates", "prefix"].map(|value| {
            let key = match value {
                "off" => "settings.modelAliases.groupingOff",
                "duplicates" => "settings.modelAliases.groupingDuplicates",
                _ => "settings.modelAliases.groupingPrefix",
            };
            let checked = grouping == value;
            div()
                .id(SharedString::from(format!("model-alias-grouping-{value}")))
                .test_support()
                .px(px(10.))
                .py(px(4.))
                .rounded_full()
                .text_size(theme::ts(11.))
                .cursor_pointer()
                .map(|el| {
                    if checked {
                        el.bg(alpha(theme::overlay_rgb(), 0.12)).text_color(theme::text())
                    } else {
                        el.text_color(theme::muted()).hover(|s| s.text_color(theme::text()))
                    }
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_grouping(value, cx)))
                .child(t(key))
        });
        group = group
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(12.))
                    .min_h(px(32.))
                    .py(px(5.))
                    .text_size(theme::ts(11.))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(t("settings.modelAliases.grouping"))
                            .child(help_trigger("model-alias-grouping-help").on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    let m = &mut this.settings_panel.collection.models;
                                    m.grouping_help = !m.grouping_help;
                                    cx.notify();
                                },
                            ))),
                    )
                    .child(div().flex().flex_none().children(options)),
            )
            .when(help, |el| el.child(help_box(vec![t("settings.modelAliases.groupingDesc")])))
            .child(note(t("settings.modelAliases.note")).mb(px(6.)));
        let mut list = div().flex().flex_col().gap(px(4.));
        let snapshot_base = self.sync_content_base();
        for (alias, canonical) in aliases.clone() {
            let row_key = format!("alias:{alias}");
            let (a, c) = (alias.clone(), canonical.clone());
            let remaining: Vec<(String, String)> = aliases.iter().filter(|(k, _)| *k != alias).cloned().collect();
            let base = snapshot_base.clone();
            let expanded = editing.as_ref().is_some_and(|e| e.as_deref() == Some(alias.as_str()));
            list = list.child(self.render_model_setting_row(
                row_key,
                alias.clone(),
                format!("→ {canonical}"),
                expanded,
                busy,
                t("settings.modelAliases.remove"),
                Box::new(move |this, window, cx| this.open_alias_form(&a, &c, window, cx)),
                Box::new(move |this, _, cx| this.persist_aliases(remaining.clone(), base.clone(), cx)),
                cx,
            ));
        }
        let adding = editing.as_ref().is_some_and(|e| e.is_none());
        group = group.child(list_panel(list, aliases.is_empty().then(SharedString::default)).child(
            add_button("model-aliases-add", t("settings.modelAliases.add"), adding).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    let m = &this.settings_panel.collection.models;
                    if m.alias_busy {
                        return;
                    }
                    if m.alias_form.as_ref().is_some_and(|f| f.editing.is_none()) {
                        this.settings_panel.collection.models.alias_form = None;
                        cx.notify();
                    } else {
                        this.open_alias_form("", "", window, cx);
                    }
                },
            )),
        ));
        if self.settings_panel.collection.models.alias_form.is_some() {
            group = group.child(self.render_alias_form(cx));
        }
        group.children(error.map(|key| note(t(key)).text_color(theme::red()).mt(px(4.))))
    }

    fn render_alias_form(&mut self, cx: &mut Context<Self>) -> Div {
        let choices = self.alias_choices();
        let m = &self.settings_panel.collection.models;
        let Some(form) = &m.alias_form else { return div() };
        let busy = m.alias_busy;
        let title = t(if form.editing.is_some() { "settings.modelAliases.edit" } else { "settings.modelAliases.add" });
        let mut body = editor_box().child(editor_title(title));
        for (index, picker) in form.sources.iter().enumerate() {
            let field = self.render_picker(
                picker,
                t("settings.modelAliases.alias"),
                &choices,
                PickerOwner::AliasSource(index),
                cx,
            );
            if index == 0 {
                body = body.child(field);
            } else {
                body = body.child(
                    div().flex().flex_col().gap(px(4.)).child(field).child(
                        div().flex().child(
                            small_button(
                                format!("model-alias-remove-source-{index}"),
                                t("settings.modelAliases.remove"),
                                false,
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if let Some(form) = this.settings_panel.collection.models.alias_form.as_mut()
                                    && index < form.sources.len()
                                    && !this.settings_panel.collection.models.alias_busy
                                {
                                    form.sources.remove(index);
                                    cx.notify();
                                }
                            })),
                        ),
                    ),
                );
            }
        }
        body = body
            .child(div().flex().child(
                small_button("model-alias-add-source", t("settings.modelAliases.addSource"), false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        if this.settings_panel.collection.models.alias_busy {
                            return;
                        }
                        let choices = this.alias_choices();
                        let picker = this.new_picker("", &choices, window, cx);
                        if let Some(form) = this.settings_panel.collection.models.alias_form.as_mut() {
                            form.sources.push(picker);
                            cx.notify();
                        }
                    }),
                ),
            ))
            .child(self.render_picker(
                &form.canonical,
                t("settings.modelAliases.canonical"),
                &choices,
                PickerOwner::AliasCanonical,
                cx,
            ))
            .child(note(t("settings.modelAliases.multipleNote")))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .child(small_button("model-alias-save", t("settings.modelAliases.save"), true).when(!busy, |el| {
                        el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save_alias_form(cx)))
                    }))
                    .child(small_button("model-alias-cancel", t("settings.modelAliases.cancel"), false).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            let m = &mut this.settings_panel.collection.models;
                            if !m.alias_busy {
                                m.alias_form = None;
                                m.alias_error = None;
                                cx.notify();
                            }
                        }),
                    )),
            );
        body.when(busy, |el| el.opacity(0.7))
    }

    fn render_pricing_group(&mut self, cx: &mut Context<Self>) -> Div {
        let m = &self.settings_panel.collection.models;
        let open = m.pricing_open;
        let overrides = self.settings.collection.custom_model_pricing.clone();
        let pill = if overrides.is_empty() {
            t("settings.customPricing.none")
        } else {
            t_with("settings.customPricing.count", &[("count", &overrides.len().to_string())])
        };
        let toggle = group_toggle("custom-pricing-toggle", t("settings.customPricing.title"), pill, open).on_click(
            cx.listener(|this, _: &ClickEvent, _, cx| {
                let m = &mut this.settings_panel.collection.models;
                m.pricing_open = !m.pricing_open;
                cx.notify();
            }),
        );
        let mut group = div().flex().flex_col().min_w_0().child(toggle);
        if !open {
            return group;
        }
        let help = m.pricing_help;
        let busy = m.pricing_busy;
        let sync_error = m.pricing_sync_error.clone();
        let editing = m.pricing_form.as_ref().map(|f| f.editing.clone());
        group = group
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .pb(px(4.))
                    .child(note(t("settings.customPricing.rateUnits")))
                    .child(help_trigger("custom-pricing-help").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let m = &mut this.settings_panel.collection.models;
                        m.pricing_help = !m.pricing_help;
                        cx.notify();
                    }))),
            )
            .when(help, |el| {
                el.child(help_box(vec![
                    t("settings.customPricing.help"),
                    t("settings.customPricing.note"),
                    t("settings.customPricing.partialNote"),
                    t("settings.customPricing.freeNote"),
                    t("settings.customPricing.cacheNote"),
                ]))
            });
        let mut list = div().flex().flex_col().gap(px(4.));
        let base = self.sync_content_base();
        for entry in &overrides {
            let edit_entry = entry.clone();
            let remaining = pricing::remove_override(&overrides, &entry.model_id);
            let base = base.clone();
            let expanded = editing.as_ref().is_some_and(|e| e.as_deref() == Some(entry.model_id.as_str()));
            list = list.child(self.render_model_setting_row(
                format!("pricing:{}", entry.model_id),
                entry.model_id.clone(),
                pricing_meta(entry),
                expanded,
                busy,
                t("settings.customPricing.remove"),
                Box::new(move |this, window, cx| this.open_pricing_form(Some(edit_entry.clone()), window, cx)),
                Box::new(move |this, _, cx| this.persist_pricing(remaining.clone(), base.clone(), false, cx)),
                cx,
            ));
        }
        let adding = editing.as_ref().is_some_and(|e| e.is_none());
        group = group.child(list_panel(list, overrides.is_empty().then(|| t("settings.customPricing.empty"))).child(
            add_button("custom-pricing-add", t("settings.customPricing.add"), adding).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    let m = &this.settings_panel.collection.models;
                    if m.pricing_busy {
                        return;
                    }
                    if m.pricing_form.as_ref().is_some_and(|f| f.editing.is_none()) {
                        this.settings_panel.collection.models.pricing_form = None;
                        cx.notify();
                    } else {
                        this.open_pricing_form(None, window, cx);
                    }
                },
            )),
        ));
        group = group.children(sync_error.map(|e| note(e).text_color(theme::red()).mt(px(4.))));
        if self.settings_panel.collection.models.pricing_form.is_some() {
            group = group.child(self.render_pricing_form(cx));
        }
        group
    }

    fn render_pricing_form(&mut self, cx: &mut Context<Self>) -> Div {
        let ids = self.in_use_model_ids();
        let m = &self.settings_panel.collection.models;
        let Some(form) = &m.pricing_form else { return div() };
        let busy = m.pricing_busy;
        let title =
            t(if form.editing.is_some() { "settings.customPricing.edit" } else { "settings.customPricing.add" });
        let rate = |i: usize, cx: &App| {
            let text = form.rates[i].read(cx).value().to_string();
            let approx = text
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && !text.trim().is_empty())
                .map(|v| format!("≈ {} / 1M", tm_core::format::usd(v)));
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .flex_1()
                .min_w(px(110.))
                .child(
                    div()
                        .text_size(theme::ts(10.))
                        .text_color(theme::muted())
                        .child(t(&format!("settings.customPricing.{}", RATE_KEYS[i]))),
                )
                .child(input_box(&form.rates[i]))
                .children(approx.map(|a| div().text_size(theme::ts(9.)).text_color(theme::muted()).child(a)))
        };
        let advanced_count = form.rates[3..].iter().filter(|r| !r.read(cx).value().trim().is_empty()).count();
        let advanced_open = form.advanced_open;
        let mut body = editor_box()
            .child(editor_title(title))
            .child(self.render_picker(
                &form.model,
                t("settings.customPricing.model"),
                &ids,
                PickerOwner::PricingModel,
                cx,
            ))
            .child(
                div().text_size(theme::ts(10.)).text_color(theme::muted()).child(t("settings.customPricing.rateUnits")),
            )
            .child(div().flex().flex_wrap().gap(px(8.)).child(rate(0, cx)).child(rate(1, cx)).child(rate(2, cx)))
            .child(
                div()
                    .id("custom-pricing-advanced")
                    .test_support()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .cursor_pointer()
                    .text_size(theme::ts(11.))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let Some(form) = this.settings_panel.collection.models.pricing_form.as_mut() {
                            form.advanced_open = !form.advanced_open;
                            cx.notify();
                        }
                    }))
                    .child(t("settings.customPricing.advanced"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .when(advanced_count > 0, |el| {
                                el.child(note(t_with(
                                    "settings.customPricing.advancedConfigured",
                                    &[("count", &advanced_count.to_string())],
                                )))
                            })
                            .child(chevron(advanced_open)),
                    ),
            );
        if advanced_open {
            body = body.child(
                div().flex().flex_wrap().gap(px(8.)).child(rate(3, cx)).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .flex_1()
                        .child(rate(4, cx))
                        .child(note(t("settings.customPricing.writeNote"))),
                ),
            );
        }
        let hint = form.hint.clone();
        let error = form.error.clone();
        body.child(note(t("settings.customPricing.coverageNote")))
            .when(!hint.is_empty(), |el| el.child(note(hint)))
            .children(error.map(|e| note(e).text_color(theme::red())))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .child(
                        small_button("custom-pricing-save", t("settings.customPricing.save"), true).when(!busy, |el| {
                            el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save_pricing_form(cx)))
                        }),
                    )
                    .child(small_button("custom-pricing-cancel", t("settings.customPricing.cancel"), false).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.settings_panel.collection.models.pricing_form = None;
                            cx.notify();
                        }),
                    )),
            )
            .when(busy, |el| el.opacity(0.7))
    }

    /// `.managed-account-row`: name and meta (click edits) with the ⋯ menu.
    #[allow(clippy::too_many_arguments)]
    fn render_model_setting_row(
        &self,
        key: String,
        name: String,
        meta: String,
        expanded: bool,
        busy: bool,
        remove_label: SharedString,
        edit: RowAction,
        remove: RowAction,
        cx: &mut Context<Self>,
    ) -> Div {
        let edit = std::rc::Rc::new(edit);
        let remove = std::rc::Rc::new(remove);
        let menu_open = self.settings_panel.collection.models.open_menu.as_deref() == Some(key.as_str());
        let edit_main = edit.clone();
        let menu_key = key.clone();
        let main = div()
            .id(SharedString::from(format!("model-row-{key}")))
            .test_support()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(1.))
            .cursor_pointer()
            .when(!busy, |el| {
                el.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| edit_main(this, window, cx)))
            })
            .child(div().truncate().text_size(theme::ts(11.)).text_color(theme::text()).child(name.clone()))
            .child(div().truncate().text_size(theme::ts(9.5)).text_color(theme::muted()).child(meta));
        let menu = menu_open.then(|| {
            let item = |id: String, label: SharedString, destructive: bool| {
                div()
                    .id(SharedString::from(id))
                    .test_support()
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_color(if destructive { theme::red() } else { theme::text() })
                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07)))
                    .child(label)
            };
            let (e, r) = (edit.clone(), remove.clone());
            deferred(
                anchored().snap_to_window_with_margin(px(8.)).child(
                    div()
                        .occlude()
                        .mt(px(24.))
                        .p(px(4.))
                        .min_w(px(110.))
                        .flex()
                        .flex_col()
                        .border_1()
                        .border_color(alpha(theme::line_rgb(), 0.22))
                        .rounded(px(7.))
                        .bg(alpha(theme::glass_rgb(), 0.96))
                        .shadow_lg()
                        .text_size(theme::ts(11.))
                        .map(|el| {
                            crate::ui::popover_outside(
                                el,
                                format!("model-row-menu-{key}"),
                                cx.listener(|this, _, _, cx| {
                                    this.settings_panel.collection.models.open_menu = None;
                                    cx.notify();
                                }),
                            )
                        })
                        .child(item(format!("model-row-edit-{key}"), t("settings.common.edit"), false).on_click(
                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.settings_panel.collection.models.open_menu = None;
                                e(this, window, cx);
                            }),
                        ))
                        .child(item(format!("model-row-remove-{key}"), remove_label, true).on_click(cx.listener(
                            move |this, _: &ClickEvent, window, cx| {
                                this.settings_panel.collection.models.open_menu = None;
                                r(this, window, cx);
                            },
                        ))),
                ),
            )
            .with_priority(2)
        });
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(5.))
            .rounded(px(6.))
            .border_1()
            .border_color(if expanded { alpha(theme::accent_rgb(), 0.35) } else { alpha(theme::line_rgb(), 0.1) })
            .child(main)
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(
                        div()
                            .id(SharedString::from(format!("model-row-menu-{menu_key}")))
                            .test_support()
                            .map(|el| crate::ui::popover_trigger(el, format!("model-row-menu-{menu_key}")))
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .text_color(theme::muted())
                            .when(!busy, |el| {
                                el.cursor_pointer().hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07))).on_click(
                                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        let m = &mut this.settings_panel.collection.models;
                                        m.open_menu = if m.open_menu.as_deref() == Some(menu_key.as_str()) {
                                            None
                                        } else {
                                            Some(menu_key.clone())
                                        };
                                        cx.notify();
                                    }),
                                )
                            })
                            .child("⋯"),
                    )
                    .children(menu),
            )
    }

    /// A model select (`Select a model…`, in-use ids, `Other…`) with the
    /// manual input shown for `Other`.
    fn render_picker(
        &self,
        picker: &Picker,
        label: SharedString,
        choices: &[String],
        owner: PickerOwner,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.settings_panel.collection.models.open_picker.as_deref() == Some(picker.key.as_str());
        let current: SharedString = match &picker.choice {
            Choice::Empty => t("settings.customPricing.selectModel"),
            Choice::Model(m) => m.clone().into(),
            Choice::Manual => t("settings.customPricing.manualEntry"),
        };
        let key = picker.key.clone();
        let trigger = div()
            .id(SharedString::from(picker.key.clone()))
            .test_support()
            .map(|el| crate::ui::popover_trigger(el, picker.key.clone()))
            .flex()
            .items_center()
            .gap(px(7.))
            .min_w_0()
            .px(px(9.))
            .py(px(5.))
            .border_1()
            .rounded(px(8.))
            .text_size(theme::ts(11.))
            .cursor_pointer()
            .border_color(if open { theme::line_strong() } else { theme::line() })
            .bg(alpha(theme::overlay_rgb(), 0.05))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let m = &mut this.settings_panel.collection.models;
                m.open_picker = if m.open_picker.as_deref() == Some(key.as_str()) { None } else { Some(key.clone()) };
                cx.notify();
            }))
            .child(div().flex_1().min_w_0().truncate().child(current))
            .child(chevron(false));
        let menu = open.then(|| {
            let mut options: Vec<(Choice, SharedString)> =
                vec![(Choice::Empty, t("settings.customPricing.selectModel"))];
            options.extend(choices.iter().map(|c| (Choice::Model(c.clone()), SharedString::from(c.clone()))));
            options.push((Choice::Manual, t("settings.customPricing.manualEntry")));
            let selected = picker.choice.clone();
            deferred(
                anchored().snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id(SharedString::from(format!("{}-menu", picker.key)))
                        .occlude()
                        .mt(px(32.))
                        .p(px(4.))
                        .min_w(px(220.))
                        .max_h(px(280.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .border_1()
                        .border_color(alpha(theme::line_rgb(), 0.22))
                        .rounded(px(7.))
                        .bg(alpha(theme::glass_rgb(), 0.96))
                        .shadow_lg()
                        .text_size(theme::ts(11.))
                        .map(|el| {
                            crate::ui::popover_outside(
                                el,
                                picker.key.clone(),
                                cx.listener(|this, _, _, cx| {
                                    this.settings_panel.collection.models.open_picker = None;
                                    cx.notify();
                                }),
                            )
                        })
                        .children(options.into_iter().enumerate().map(|(i, (choice, label))| {
                            let is_selected = choice == selected;
                            div()
                                .id(SharedString::from(format!("{}-option-{i}", picker.key)))
                                .test_support()
                                .px(px(8.))
                                .py(px(4.))
                                .rounded(px(5.))
                                .cursor_pointer()
                                .map(|el| {
                                    if is_selected {
                                        el.bg(alpha(theme::accent_rgb(), 0.12)).text_color(theme::accent())
                                    } else {
                                        el.hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07)))
                                    }
                                })
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.settings_panel.collection.models.open_picker = None;
                                    this.pick_model(owner, choice.clone(), window, cx);
                                }))
                                .child(label)
                        })),
                ),
            )
            .with_priority(2)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .min_w_0()
            .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(label))
            .child(div().relative().child(trigger).children(menu))
            .when(picker.choice == Choice::Manual, |el| el.child(input_box(&picker.input)))
    }

    fn pick_model(&mut self, owner: PickerOwner, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let m = &mut self.settings_panel.collection.models;
        match owner {
            PickerOwner::AliasSource(i) => {
                if let Some(p) = m.alias_form.as_mut().and_then(|f| f.sources.get_mut(i)) {
                    p.choice = choice;
                }
                m.alias_error = None;
            }
            PickerOwner::AliasCanonical => {
                if let Some(f) = m.alias_form.as_mut() {
                    f.canonical.choice = choice;
                }
                m.alias_error = None;
            }
            PickerOwner::PricingModel => {
                self.pricing_model_picked(choice, window, cx);
                return;
            }
        }
        cx.notify();
    }
}

/// A model row's Edit / Remove handler.
type RowAction = Box<dyn Fn(&mut TokenMonitor, &mut Window, &mut Context<TokenMonitor>)>;

#[derive(Clone, Copy)]
enum PickerOwner {
    AliasSource(usize),
    AliasCanonical,
    PricingModel,
}

/// `customPricingMeta`
fn pricing_meta(e: &CustomPricingEntry) -> String {
    let mut parts = Vec::new();
    for (value, key) in [
        (e.input_per_m, "settings.customPricing.summaryInput"),
        (e.output_per_m, "settings.customPricing.output"),
        (e.cache_read_per_m, "settings.customPricing.summaryCacheRead"),
        (e.cache_write_per_m, "settings.customPricing.cacheWrite"),
        (e.cache_write_1h_per_m, "settings.customPricing.cacheWrite1h"),
    ] {
        if let Some(v) = value {
            parts.push(format!("{} ${v}", t(key)));
        }
    }
    parts.join(" · ")
}

/// `.cursor-settings-toggle`: title, status pill, disclosure.
fn group_toggle(
    id: &'static str,
    title: SharedString,
    pill: SharedString,
    open: bool,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .min_h(px(34.))
        .py(px(4.))
        .cursor_pointer()
        .text_size(theme::ts(11.))
        .text_color(theme::text())
        .child(div().min_w_0().truncate().child(title))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(alpha(theme::overlay_rgb(), 0.08))
                        .text_size(theme::ts(9.))
                        .text_color(theme::muted())
                        .child(pill),
                )
                .child(chevron(open)),
        )
}

fn chevron(open: bool) -> Svg {
    svg()
        .path(ui_icon("actions", "chevron-down"))
        .size(px(12.))
        .flex_none()
        .text_color(theme::muted())
        .when(open, |s| s.with_transformation(Transformation::rotate(percentage(0.5))))
}

/// `.settings-help-trigger` (an "i" in a circle).
fn help_trigger(id: &'static str) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .size(px(14.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(theme::line())
        .text_size(px(8.))
        .text_color(theme::muted())
        .cursor_pointer()
        .hover(|s| s.text_color(theme::text()).border_color(theme::line_strong()))
        .child("i")
}

/// `.settings-help-popover`, shown inline.
fn help_box(lines: Vec<SharedString>) -> Div {
    div()
        .mb(px(6.))
        .p(px(8.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.22))
        .rounded(px(7.))
        .bg(alpha(theme::overlay_rgb(), 0.04))
        .children(lines.into_iter().map(note))
}

/// `.slot-panel.model-settings-list-panel`
fn list_panel(list: Div, empty: Option<SharedString>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(6.))
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.1))
        .rounded(px(8.))
        .child(list)
        .children(empty.filter(|e| !e.is_empty()).map(|e| note(e).px(px(2.))))
}

/// `.slot-add`
fn add_button(id: &'static str, label: SharedString, active: bool) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .flex()
        .items_center()
        .justify_center()
        .py(px(5.))
        .border_1()
        .rounded(px(6.))
        .text_size(theme::ts(10.5))
        .cursor_pointer()
        .border_color(if active { alpha(theme::accent_rgb(), 0.4) } else { alpha(theme::line_rgb(), 0.18) })
        .text_color(if active { theme::accent() } else { theme::muted() })
        .hover(|s| s.border_color(theme::line_strong()).text_color(theme::text()))
        .child(format!("+ {label}"))
}

fn small_button(
    id: impl Into<SharedString>,
    label: SharedString,
    primary: bool,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(ElementId::Name(id.into()))
        .test_support()
        .flex_none()
        .px(px(10.))
        .py(px(4.))
        .border_1()
        .rounded(px(6.))
        .text_size(theme::ts(10.5))
        .cursor_pointer()
        .map(|el| {
            if primary {
                el.border_color(alpha(theme::accent_rgb(), 0.4))
                    .bg(alpha(theme::accent_rgb(), 0.14))
                    .text_color(theme::accent())
            } else {
                el.border_color(theme::line()).text_color(theme::muted())
            }
        })
        .hover(|s| s.border_color(theme::line_strong()).text_color(theme::text()))
        .child(label)
}

fn editor_box() -> Div {
    div()
        .mt(px(6.))
        .p(px(10.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.14))
        .rounded(px(8.))
        .bg(alpha(theme::overlay_rgb(), 0.03))
}

fn editor_title(title: SharedString) -> Div {
    div().text_size(theme::ts(11.)).font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(title)
}

fn input_box(input: &Entity<InputState>) -> Div {
    div()
        .min_w_0()
        .px(px(8.))
        .py(px(5.))
        .border_1()
        .border_color(theme::line())
        .rounded(px(6.))
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .child(Styled::h(
            Input::new(input).appearance(false).bordered(false).text_size(theme::ts(11.)).px_0().py_0(),
            px(16.),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn pricing_meta_lists_set_rates() {
        let e = CustomPricingEntry {
            model_id: "m".into(),
            input_per_m: Some(1.5),
            cache_write_1h_per_m: Some(2.0),
            ..Default::default()
        };
        let meta = pricing_meta(&e);
        assert!(meta.contains("$1.5") && meta.contains("$2"), "{meta}");
        assert_eq!(meta.matches(" · ").count(), 1);
    }
}
