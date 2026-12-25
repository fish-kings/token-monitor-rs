//! The add / edit sheet — port of upstream `renderer/subscriptionEditor.js`
//! (`accountChoices`, `buildRecord`, `topUpEntry`, `mount`) and the custom
//! icon import of `subscriptionAppearance.js`.
//!
//! Steps: the service picker (adding with no service yet), the form, and a
//! saved record's summary (plan, next charge, account, plan history) with
//! the form one press away. Writes go through `save_subscriptions` on the
//! version the sheet opened on; a refused write keeps the sheet open with
//! the reason.
//!
//! A date's input only holds the value (`YYYY-MM-DD`): what shows is a button
//! in the app's own wording. It opens our calendar, GPUI having no native date
//! picker (upstream anchors `input[type=date].showPicker()`).

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;

#[cfg(feature = "driver")]
type Tappable = gpui_kit::base::test_support::Observed<Stateful<Div>>;
#[cfg(not(feature = "driver"))]
type Tappable = Stateful<Div>;
use serde_json::{Value, json};
use tm_core::subscription::{self as model, Fx, Period, Subscription, TopUp};

use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::settings_panel::controls::SelectOption;
use crate::subscriptions::text as st;
use crate::subscriptions::ui::{self as sui, TileSize};
use crate::theme::{self, alpha, ts};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Picker,
    Form,
    Summary,
}

/// One bindable account (`accountChoices`).
#[derive(Debug, Clone)]
pub struct Choice {
    pub provider: Value,
    pub value: String,
    pub label: String,
}

pub struct Inputs {
    pub search: Entity<InputState>,
    pub custom_name: Entity<InputState>,
    pub account_name: Entity<InputState>,
    pub plan: Entity<InputState>,
    pub amount: Entity<InputState>,
    pub every: Entity<InputState>,
    pub start: Entity<InputState>,
    pub date: Entity<InputState>,
    pub note: Entity<InputState>,
    pub top_date: Entity<InputState>,
    pub top_paid: Entity<InputState>,
    pub top_credit: Entity<InputState>,
}

/// The open sheet.
pub struct EditorState {
    pub editing: Option<String>,
    pub step: Step,
    pub picked_here: bool,
    pub provider: String,
    pub kind: &'static str,
    pub periods: Vec<Period>,
    pub open_id: String,
    pub top_ups: Vec<TopUp>,
    /// `None` keeps the saved binding; `Some("")` unbinds.
    pub account: Option<String>,
    pub account_list_open: bool,
    pub custom_color: String,
    pub custom_icon: String,
    pub custom_icon_monochrome: bool,
    pub currency: String,
    pub credit_currency: String,
    pub interval: &'static str,
    pub custom_cycle: bool,
    pub renewing: bool,
    pub inputs: Inputs,
    pub error: Option<String>,
    pub confirm_delete: bool,
    pub confirm_top_up: Option<String>,
    pub base_hub: String,
    pub base_version: String,
    /// The date field whose calendar is open (`input.showPicker()`).
    pub date_open: Option<DateField>,
    /// The calendar's shown month (`YYYY-MM`) and keyboard day.
    pub date_month: String,
    pub date_focus: String,
    pub date_focus_handle: Option<FocusHandle>,
}

/// The editor's date fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateField {
    Start,
    Date,
    TopUp,
}

/// The days a date field accepts (`min` / `max`, both included).
struct DateBounds {
    min: Option<String>,
    max: Option<String>,
}

impl DateBounds {
    fn allows(&self, day: &str) -> bool {
        self.min.as_deref().is_none_or(|m| day >= m) && self.max.as_deref().is_none_or(|m| day <= m)
    }

    /// The nearest accepted day.
    fn clamp(&self, day: String) -> String {
        match (&self.min, &self.max) {
            (Some(min), _) if day < *min => min.clone(),
            (_, Some(max)) if day > *max => max.clone(),
            _ => day,
        }
    }
}

/// The plans after the open one's start date moved, when that changes which
/// plan is the latest. The new latest renews unless it was ended on a date of
/// its own; an end it had only because the next plan began goes with that plan.
fn periods_after_move(before: &[Period], after: &[Period]) -> Option<Vec<Period>> {
    let sorted = |periods: &[Period]| {
        let mut periods = periods.to_vec();
        periods.sort_by(|a, b| a.start_date.cmp(&b.start_date));
        periods
    };
    let (before, mut after) = (sorted(before), sorted(after));
    let latest = after.last_mut()?;
    if before.last()?.id == latest.id {
        return None;
    }
    let at = before.iter().position(|p| p.id == latest.id)?;
    let boundary = before.get(at + 1).map(|p| p.start_date.clone());
    if latest.end_date.is_none() || latest.end_date == boundary {
        latest.auto_renew = true;
        latest.end_date = None;
    }
    Some(after)
}

/// `matchedChoice`: the choice a record's binding resolves to among all
/// of them.
fn matched_choice<'a>(record: &Subscription, choices: &'a [Choice]) -> Option<&'a Choice> {
    let providers: Vec<Value> = choices.iter().map(|c| c.provider.clone()).collect();
    let matched = model::match_provider_account(record, &providers)?;
    choices.iter().find(|c| &c.provider == matched)
}

/// `accountValue`
fn account_value(a: &Value) -> String {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let id = s("provider").to_lowercase();
    let key = s("accountKey");
    if !key.is_empty() {
        return format!("{id}\0{key}");
    }
    let email = if s("accountEmail").is_empty() { s("email") } else { s("accountEmail") };
    format!("{id}\0{key}\0{email}\0{}", s("accountName"))
}

fn base64_encode(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `subscriptionAppearance.fromFile`: a PNG (≤ 4096 px) or SVG, at most
/// 1 MB, fitted into a 64 × 64 PNG data URL.
pub fn icon_from_file(path: &std::path::Path) -> Result<String, String> {
    const MAX_SOURCE_BYTES: u64 = 1024 * 1024;
    let size = model::CUSTOM_ICON_SIZE;
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() == 0 || meta.len() > MAX_SOURCE_BYTES {
        return Err("Invalid icon size".into());
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let rgba: image::RgbaImage = match ext.as_str() {
        "png" => {
            let img =
                image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).map_err(|e| e.to_string())?;
            if img.width() == 0 || img.height() == 0 || img.width() > 4096 || img.height() > 4096 {
                return Err("Invalid PNG icon".into());
            }
            img.to_rgba8()
        }
        "svg" => {
            let tree =
                resvg::usvg::Tree::from_data(&bytes, &resvg::usvg::Options::default()).map_err(|e| e.to_string())?;
            let s = tree.size();
            let scale = 512. / s.width().max(s.height());
            let (w, h) = ((s.width() * scale).ceil() as u32, (s.height() * scale).ceil() as u32);
            let mut pixmap = tiny_skia::Pixmap::new(w.max(1), h.max(1)).ok_or("Icon canvas unavailable")?;
            resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
            let mut data = pixmap.take();
            // tiny-skia is premultiplied.
            for px in data.chunks_mut(4) {
                let a = f32::from(px[3]) / 255.;
                if a > 0. {
                    for c in &mut px[..3] {
                        *c = (f32::from(*c) / a).round().min(255.) as u8;
                    }
                }
            }
            image::RgbaImage::from_raw(w.max(1), h.max(1), data).ok_or("Icon canvas unavailable")?
        }
        _ => return Err("Unsupported icon format".into()),
    };
    let scale = size as f32 / rgba.width().max(rgba.height()) as f32;
    let (w, h) =
        (((rgba.width() as f32 * scale).round() as u32).max(1), ((rgba.height() as f32 * scale).round() as u32).max(1));
    let resized = image::imageops::resize(&rgba, w, h, image::imageops::FilterType::Lanczos3);
    let mut canvas = image::RgbaImage::new(size, size);
    image::imageops::overlay(&mut canvas, &resized, i64::from((size - w) / 2), i64::from((size - h) / 2));
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(canvas)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    let url = format!("{}{}", model::PNG_DATA_PREFIX, base64_encode(&png));
    let icon = model::normalize_custom_icon(Some(&Value::String(url)));
    if icon.is_empty() { Err("Invalid icon thumbnail".into()) } else { Ok(icon) }
}

fn input_text(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_string()
}

fn set_input(input: &Entity<InputState>, value: &str, window: &mut Window, cx: &mut App) {
    input.update(cx, |s, cx| s.set_value(value.to_string(), window, cx));
}

/// Amount field text for a stored minor amount.
fn amount_field(minor: Option<i64>, currency: &str) -> String {
    match minor {
        None => String::new(),
        Some(m) => {
            let digits = tm_core::currency::currency(currency).fraction_digits as usize;
            let units = m as f64 / 100.;
            if m % 100 == 0 { format!("{}", m / 100) } else { format!("{units:.digits$}") }
        }
    }
}

impl TokenMonitor {
    /// `accountChoices`: every account a record can be bound to.
    pub(crate) fn subscription_account_choices(&self) -> Vec<Choice> {
        let mask = self.subscription_mask_emails();
        let mut known = self.subscription_accounts();
        for s in &self.subscriptions.list {
            if !s.is_bound() || s.binding.is_empty() {
                continue;
            }
            if model::match_provider_account(s, &known).is_some() {
                continue;
            }
            known.push(json!({"provider": s.provider, "status": "notConfigured", "windows": [],
                "accountKey": s.binding.account_key, "accountEmail": s.binding.account_email,
                "accountName": s.binding.profile_name}));
        }
        let visible: Vec<Value> = known
            .into_iter()
            .filter(|p| {
                let has = |k: &str| p.get(k).and_then(Value::as_str).is_some_and(|v| !v.is_empty());
                let provider = p.get("provider").and_then(Value::as_str).unwrap_or("");
                !provider.is_empty()
                    && (has("accountKey")
                        || has("accountEmail")
                        || has("email")
                        || has("accountName")
                        || (provider != "antigravity" && p.get("status").and_then(Value::as_str) == Some("ok")))
            })
            .collect();
        let mut choices: Vec<Choice> = visible
            .iter()
            .map(|p| {
                let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
                let email = if s("accountEmail").is_empty() { s("email") } else { s("accountEmail") };
                let name = s("accountName");
                let mut label = if !email.is_empty() {
                    let e = if mask { crate::views::limits::present::mask_email_address(&email) } else { email };
                    if !name.is_empty() && name != e && s("provider") != "antigravity" {
                        format!("{e} · {name}")
                    } else {
                        e
                    }
                } else {
                    name
                };
                if label.is_empty() && s("provider") == "minimax" {
                    label = s("accountLabel");
                }
                if label.is_empty() {
                    label = st::provider_label(&s("provider"));
                }
                Choice { provider: p.clone(), value: account_value(p), label }
            })
            .collect();
        choices.sort_by_key(|c| c.provider.get("paused") == Some(&Value::Bool(true)));
        choices
    }

    /// `openSubscriptionSheet(action, id)`: `id` edits that record,
    /// `provider` starts an add for that service.
    pub(crate) fn open_subscription_sheet(
        &mut self,
        id: Option<String>,
        provider: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_subscription_list();
        let today = model::today_string();
        let editing = id.as_ref().and_then(|id| self.subscriptions.list.iter().find(|s| &s.id == id)).cloned();
        let new_input = |placeholder: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let inputs = Inputs {
            search: new_input(t("subscriptions.settings.searchServices").to_string(), window, cx),
            custom_name: new_input(t("settings.subscriptions.customNamePlaceholder").to_string(), window, cx),
            account_name: new_input(t("settings.subscriptions.customAccountNamePlaceholder").to_string(), window, cx),
            plan: new_input(t("settings.subscriptions.planNamePlaceholder").to_string(), window, cx),
            amount: new_input("0.00".into(), window, cx),
            every: new_input("1".into(), window, cx),
            start: new_input("YYYY-MM-DD".into(), window, cx),
            date: new_input("YYYY-MM-DD".into(), window, cx),
            note: new_input(t("settings.subscriptions.notePlaceholder").to_string(), window, cx),
            top_date: new_input("YYYY-MM-DD".into(), window, cx),
            top_paid: new_input("0.00".into(), window, cx),
            top_credit: new_input(t("subscriptions.editor.optional").to_string(), window, cx),
        };
        let provider = editing.as_ref().map(|e| e.provider.clone()).or(provider).unwrap_or_default();
        let lead = if model::is_custom_provider(&provider) { editing.clone() } else { None };
        let periods = editing.as_ref().filter(|e| !e.is_top_up()).map(model::period_drafts).unwrap_or_default();
        let open = periods.last().cloned();
        let snapshot = self.subscriptions.snapshot.clone();
        let mut state = EditorState {
            step: if editing.is_some() {
                Step::Summary
            } else if provider.is_empty() {
                Step::Picker
            } else {
                Step::Form
            },
            picked_here: editing.is_none() && provider.is_empty(),
            kind: editing.as_ref().map_or("subscription", |e| e.kind),
            open_id: open.as_ref().map(|p| p.id.clone()).unwrap_or_default(),
            top_ups: editing.as_ref().map(|e| e.top_ups.clone()).unwrap_or_default(),
            // `boundChoice`: the account the binding resolves to now (`None`
            // keeps the saved binding, e.g. an unspecified Antigravity one).
            account: match editing.as_ref() {
                Some(e) if e.is_bound() => {
                    let unspecified = e.provider == "antigravity" && e.binding.is_empty();
                    if unspecified {
                        None
                    } else {
                        let choices = self.subscription_account_choices();
                        Some(matched_choice(e, &choices).map(|c| c.value.clone()).unwrap_or_default())
                    }
                }
                _ => Some(String::new()),
            },
            account_list_open: false,
            custom_color: lead
                .as_ref()
                .map(|l| {
                    if l.custom_color.is_empty() {
                        st::service_color_hex(l).unwrap_or_default()
                    } else {
                        l.custom_color.clone()
                    }
                })
                .unwrap_or_else(|| model::CUSTOM_SERVICE_COLORS[0].to_string()),
            custom_icon: lead.as_ref().map(|l| l.custom_icon.clone()).unwrap_or_default(),
            custom_icon_monochrome: lead.as_ref().is_some_and(|l| l.custom_icon_monochrome),
            currency: open
                .as_ref()
                .map(|p| p.currency.clone())
                .or_else(|| editing.as_ref().map(|e| e.currency.clone()))
                .unwrap_or_else(|| tm_core::currency::active().0.to_string()),
            credit_currency: String::new(),
            interval: open.as_ref().map_or("month", |p| p.interval),
            custom_cycle: open.as_ref().is_some_and(|p| p.interval_count != 1),
            renewing: open.as_ref().is_none_or(|p| p.auto_renew),
            provider,
            periods,
            editing: editing.as_ref().map(|e| e.id.clone()),
            inputs,
            error: None,
            confirm_delete: false,
            confirm_top_up: None,
            date_open: None,
            date_month: String::new(),
            date_focus: String::new(),
            date_focus_handle: None,
            base_hub: snapshot.hub,
            base_version: snapshot.updated_at,
        };
        if let Some(e) = &editing {
            set_input(&state.inputs.custom_name, &e.custom_name, window, cx);
            set_input(&state.inputs.account_name, &e.custom_account_name, window, cx);
            set_input(&state.inputs.note, &e.note, window, cx);
        }
        Self::load_period_fields(&mut state, window, cx, &today);
        set_input(&state.inputs.top_date, &today, window, cx);
        self.subscriptions.editor = Some(state);
        cx.notify();
    }

    /// Fill the plan fields from the open draft (a new record: blanks
    /// starting today).
    fn load_period_fields(state: &mut EditorState, window: &mut Window, cx: &mut App, today: &str) {
        let open = state.periods.iter().find(|p| p.id == state.open_id).cloned();
        match open {
            Some(p) => {
                set_input(&state.inputs.plan, &p.plan_name, window, cx);
                set_input(&state.inputs.amount, &amount_field(p.amount_minor, &p.currency), window, cx);
                set_input(&state.inputs.every, &p.interval_count.to_string(), window, cx);
                set_input(&state.inputs.start, &p.start_date, window, cx);
                let date = if p.auto_renew { p.next_renewal_override.clone() } else { p.end_date.clone() };
                set_input(&state.inputs.date, &date.unwrap_or_default(), window, cx);
                state.currency = p.currency.clone();
                state.interval = p.interval;
                state.custom_cycle = p.interval_count != 1;
                state.renewing = p.auto_renew;
            }
            None => {
                set_input(&state.inputs.start, today, window, cx);
                set_input(&state.inputs.every, "1", window, cx);
            }
        }
    }

    pub(crate) fn close_subscription_sheet(&mut self, cx: &mut Context<Self>) {
        if crate::settings_panel::appearance::subscription_picker_open() {
            self.appearance_close_color_picker(cx);
        }
        self.subscriptions.editor = None;
        cx.notify();
    }

    /// The open plan's fields folded into its draft.
    fn fold_open_period(&mut self, cx: &App) {
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        let Some(index) = state.periods.iter().position(|p| p.id == state.open_id) else { return };
        let every = input_text(&state.inputs.every, cx).parse::<i64>().unwrap_or(1).clamp(1, 24);
        let date = input_text(&state.inputs.date, cx);
        let date = (!date.is_empty()).then_some(date);
        let p = &mut state.periods[index];
        p.plan_name = input_text(&state.inputs.plan, cx);
        p.amount_minor = model::amount_minor_from_field(&input_text(&state.inputs.amount, cx));
        p.currency = state.currency.clone();
        p.interval = state.interval;
        p.interval_count = if state.custom_cycle { every } else { 1 };
        p.start_date = input_text(&state.inputs.start, cx);
        p.auto_renew = state.renewing;
        if state.renewing {
            p.next_renewal_override = date;
            p.end_date = None;
        } else {
            p.end_date = date;
        }
    }

    /// `addPeriod('later' | 'earlier')`
    fn add_subscription_period(&mut self, earlier: bool, window: &mut Window, cx: &mut Context<Self>) {
        let today = model::today_string();
        self.fold_open_period(cx);
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        if state.periods.is_empty() {
            // A new record's only plan becomes a draft first.
            let mut first = model::new_period_draft(None, false, &today);
            first.id = "per_1".into();
            state.periods.push(first);
            state.open_id = "per_1".into();
            let _ = state;
            self.fold_open_period(cx);
        }
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        let neighbour = if earlier { state.periods.first().cloned() } else { state.periods.last().cloned() };
        let draft = model::new_period_draft(neighbour.as_ref(), earlier, &today);
        state.open_id = draft.id.clone();
        if earlier {
            state.periods.insert(0, draft);
        } else {
            state.periods.push(draft);
        }
        Self::load_period_fields(state, window, cx, &today);
        state.step = Step::Form;
        cx.notify();
    }

    /// `buildRecord`: the record the form describes, or why not.
    fn build_subscription_record(&mut self, cx: &App) -> Result<Subscription, String> {
        self.fold_open_period(cx);
        let today = model::today_string();
        let choices = self.subscription_account_choices();
        let list = self.subscriptions.list.clone();
        let fx = self.subscriptions.fx();
        let Some(state) = self.subscriptions.editor.as_ref() else { return Err(String::new()) };
        let provider = state.provider.trim().to_string();
        let custom = model::is_custom_provider(&provider);
        let custom_name = input_text(&state.inputs.custom_name, cx);
        let currency = state.currency.clone();
        let whole = tm_core::currency::currency(&currency).fraction_digits == 0;
        let editing = state.editing.as_ref().and_then(|id| list.iter().find(|s| &s.id == id));
        if provider.is_empty() {
            return Err(t("settings.subscriptions.errorAccount").to_string());
        }
        if custom && custom_name.is_empty() {
            return Err(t("settings.subscriptions.errorCustomName").to_string());
        }
        let kind = state.kind;
        let account_choice = if custom { Some(String::new()) } else { state.account.clone() };
        let account = account_choice
            .as_deref()
            .filter(|v| !v.is_empty())
            .and_then(|v| choices.iter().find(|c| c.value == v))
            .map(|c| c.provider.clone());
        // `recordForAccount`: one record per account and kind.
        if let Some(a) = &account {
            let chosen = account_value(a);
            let taken = list.iter().any(|e| {
                Some(&e.id) != state.editing.as_ref()
                    && e.provider == provider
                    && e.kind == kind
                    && e.is_bound()
                    && matched_choice(e, &choices).is_some_and(|m| m.value == chosen)
            });
            if taken {
                return Err(t("settings.subscriptions.errorDuplicate").to_string());
            }
        }
        let keep = account_choice.is_none() && editing.is_some_and(|e| e.provider == provider && e.is_bound());
        let binding_mode = if account.is_some() || keep { "account" } else { "none" };
        let binding = match (&account, keep) {
            (Some(a), _) => model::binding_from_account(a).to_value(),
            (None, true) => editing.map(|e| e.binding.to_value()).unwrap_or(Value::Null),
            _ => json!({"profileName": "", "accountKey": "", "accountEmail": ""}),
        };
        let mut base = json!({
            "id": state.editing.clone().unwrap_or_default(), "provider": provider, "customName": custom_name,
            "customAccountName": input_text(&state.inputs.account_name, cx), "customColor": state.custom_color,
            "customIcon": state.custom_icon, "customIconMonochrome": state.custom_icon_monochrome,
            "bindingMode": binding_mode, "binding": binding, "note": input_text(&state.inputs.note, cx),
            "updatedAt": model::now_iso(), "kind": kind,
        });
        if kind == "topup" {
            let entries = state.top_ups.clone();
            if entries.is_empty() {
                return Err(t("settings.subscriptions.errorTopUpEntries").to_string());
            }
            if whole && entries.iter().any(|e| e.amount_minor % 100 != 0) {
                return Err(t_with("settings.subscriptions.errorWholeAmount", &[("currency", &currency)]).to_string());
            }
            if let Some(e) = entries.iter().find(|e| {
                e.credit_amount_minor.is_some_and(|c| {
                    let cur = if e.credit_currency.is_empty() { &currency } else { &e.credit_currency };
                    tm_core::currency::currency(cur).fraction_digits == 0 && c % 100 != 0
                })
            }) {
                let cur = if e.credit_currency.is_empty() { currency.clone() } else { e.credit_currency.clone() };
                return Err(t_with("settings.subscriptions.errorWholeAmount", &[("currency", &cur)]).to_string());
            }
            base["currency"] = json!(currency);
            base["planName"] = json!(input_text(&state.inputs.plan, cx));
            base["topUps"] = Value::Array(entries.iter().map(TopUp::to_value).collect());
        } else {
            let mut drafts = state.periods.clone();
            if drafts.is_empty() {
                let every = input_text(&state.inputs.every, cx).parse::<i64>().unwrap_or(1).clamp(1, 24);
                let date = input_text(&state.inputs.date, cx);
                let amount = model::amount_minor_from_field(&input_text(&state.inputs.amount, cx));
                let start = input_text(&state.inputs.start, cx);
                if amount.is_none() {
                    return Err(t("settings.subscriptions.errorAmount").to_string());
                }
                if whole && amount.is_some_and(|a| a % 100 != 0) {
                    return Err(
                        t_with("settings.subscriptions.errorWholeAmount", &[("currency", &currency)]).to_string()
                    );
                }
                if start.is_empty() {
                    return Err(t("settings.subscriptions.errorStartDate").to_string());
                }
                if start > today {
                    return Err(t("settings.subscriptions.errorFutureDate").to_string());
                }
                if !date.is_empty() && date <= start {
                    return Err(t("settings.subscriptions.errorRenewalDate").to_string());
                }
                drafts.push(Period {
                    id: "per_1".into(),
                    plan_name: input_text(&state.inputs.plan, cx),
                    amount_minor: amount,
                    currency: currency.clone(),
                    interval: state.interval,
                    interval_count: if state.custom_cycle { every } else { 1 },
                    start_date: start,
                    end_date: (!state.renewing && !date.is_empty()).then(|| date.clone()),
                    auto_renew: state.renewing,
                    next_renewal_override: (state.renewing && !date.is_empty()).then_some(date),
                });
            }
            if let Some((_, code)) = model::period_draft_error(&drafts, &today, fx) {
                let cur = drafts.iter().map(|p| p.currency.clone()).next().unwrap_or_default();
                return Err(st::period_error_text(code, &cur));
            }
            base["periods"] = Value::Array(model::settle_period_drafts(&drafts).iter().map(Period::to_value).collect());
        }
        model::parse_subscription(&base, Fx::Codes).ok_or_else(|| {
            t(if kind == "topup" {
                "settings.subscriptions.errorTopUpEntries"
            } else {
                "settings.subscriptions.errorStartDate"
            })
            .to_string()
        })
    }

    /// `replaceRecord` + `subscriptions:save`.
    fn save_subscription_sheet(&mut self, cx: &mut Context<Self>) {
        let record = match self.build_subscription_record(cx) {
            Ok(r) => r,
            Err(message) => {
                if let Some(state) = self.subscriptions.editor.as_mut() {
                    state.error = Some(message);
                }
                cx.notify();
                return;
            }
        };
        let Some(state) = self.subscriptions.editor.as_ref() else { return };
        let mut list: Vec<Value> = Vec::new();
        let mut replaced = false;
        for s in &self.subscriptions.list {
            if Some(&s.id) == state.editing.as_ref() {
                list.push(record.to_value());
                replaced = true;
                continue;
            }
            // A custom service's appearance is the service's, not one record's.
            if record.is_custom() && s.is_custom() && model::service_group_key(s) == model::service_group_key(&record) {
                let mut v = s.to_value();
                v["customColor"] = json!(record.custom_color);
                v["customIcon"] = json!(record.custom_icon);
                v["customIconMonochrome"] = json!(record.custom_icon_monochrome);
                list.push(model::normalize_subscription(&v, Fx::Codes).unwrap_or(v));
                continue;
            }
            list.push(s.to_value());
        }
        if !replaced {
            list.push(record.to_value());
        }
        let (hub, version) = (state.base_hub.clone(), state.base_version.clone());
        self.write_subscription_sheet(list, hub, version, cx);
    }

    fn write_subscription_sheet(&mut self, list: Vec<Value>, hub: String, version: String, cx: &mut Context<Self>) {
        self.save_subscriptions(list, hub, version, cx, |this, result, cx| match result {
            Ok(()) => this.close_subscription_sheet(cx),
            Err(code) => {
                if let Some(state) = this.subscriptions.editor.as_mut() {
                    state.error = Some(t(st::write_error_key(&code)).to_string());
                    // A refused write re-reads the version it is based on.
                    state.base_version = this.subscriptions.snapshot.updated_at.clone();
                }
            }
        });
    }

    fn delete_subscription_record(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_ref() else { return };
        let Some(id) = state.editing.clone() else { return };
        let list: Vec<Value> =
            self.subscriptions.list.iter().filter(|s| s.id != id).map(Subscription::to_value).collect();
        let (hub, version) = (state.base_hub.clone(), state.base_version.clone());
        self.write_subscription_sheet(list, hub, version, cx);
    }

    /// `topUpEntry`: the add row as a ledger entry.
    fn add_top_up_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let today = model::today_string();
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        let day = input_text(&state.inputs.top_date, cx);
        let paid = input_text(&state.inputs.top_paid, cx);
        let credit = input_text(&state.inputs.top_credit, cx);
        let paid_n = paid.parse::<f64>().ok().filter(|v| v.is_finite());
        let credit_n = if credit.is_empty() {
            None
        } else {
            Some(credit.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.))
        };
        let whole = |c: &str| tm_core::currency::currency(c).fraction_digits == 0;
        let credit_in =
            if state.credit_currency.is_empty() { state.currency.clone() } else { state.credit_currency.clone() };
        let error = if day.is_empty() || model::parse_date(&day).is_none() {
            Some(t("settings.subscriptions.errorTopUpDate").to_string())
        } else if day > today {
            Some(t("settings.subscriptions.errorFutureDate").to_string())
        } else if paid_n.is_none_or(|p| p <= 0.) || credit_n == Some(None) {
            Some(t("settings.subscriptions.errorAmount").to_string())
        } else if whole(&state.currency) && paid_n.is_some_and(|p| p.fract() != 0.) {
            Some(t_with("settings.subscriptions.errorWholeAmount", &[("currency", &state.currency)]).to_string())
        } else if whole(&credit_in) && credit_n.flatten().is_some_and(|c| c.fract() != 0.) {
            Some(t_with("settings.subscriptions.errorWholeAmount", &[("currency", &credit_in)]).to_string())
        } else {
            None
        };
        if let Some(e) = error {
            state.error = Some(e);
            cx.notify();
            return;
        }
        let credit = credit_n.flatten();
        state.top_ups.push(TopUp {
            id: model::generated_id("top"),
            date: day,
            amount_minor: (paid_n.unwrap_or(0.) * 100.).round() as i64,
            credit_amount_minor: credit.map(|c| (c * 100.).round() as i64),
            credit_currency: if credit.is_some() { state.credit_currency.clone() } else { String::new() },
        });
        state.top_ups.sort_by(|a, b| b.date.cmp(&a.date));
        state.error = None;
        set_input(&state.inputs.top_paid, "", window, cx);
        set_input(&state.inputs.top_credit, "", window, cx);
        cx.notify();
    }

    fn pick_subscription_icon(&mut self, cx: &mut Context<Self>) {
        let paths =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let result = icon_from_file(&path);
            let _ = this.update(cx, |this, cx| {
                if let Some(state) = this.subscriptions.editor.as_mut() {
                    match result {
                        Ok(icon) => {
                            state.custom_icon = icon;
                            state.error = None;
                        }
                        Err(_) => state.error = Some(t("subscriptions.appearance.invalidIcon").to_string()),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `#subscriptionSheet`: the sheet over the window.
    pub(crate) fn render_subscription_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let step = self.subscriptions.editor.as_ref()?.step;
        let body = match step {
            Step::Picker => self.render_subscription_picker(cx),
            Step::Summary => self.render_subscription_summary(cx),
            Step::Form => self.render_subscription_form(window, cx),
        };
        let error = self.subscriptions.editor.as_ref().and_then(|s| s.error.clone());
        // In the Dashboard the editor is its drawer (`subscriptionsDrawer.js`).
        let drawer = self.dashboard.open;
        Some(
            div()
                .id("subscription-sheet-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .when(!drawer, |el| el.justify_end())
                .when(drawer, |el| el.items_end())
                .bg(rgba(0x0000_0040))
                .occlude()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_subscription_sheet(cx)))
                .child(
                    div()
                        .id("subscription-sheet")
                        .test_support()
                        .m(px(8.))
                        .when(!drawer, |el| el.max_h(relative(0.92)))
                        .when(drawer, |el| el.w(px(420.)).max_w(relative(0.9)).flex_1().min_h_0())
                        .flex()
                        .flex_col()
                        .rounded(px(14.))
                        .border_1()
                        .border_color(alpha(theme::line_rgb(), 0.16))
                        .bg(alpha(theme::glass_rgb(), 0.97))
                        .shadow_lg()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .id("subscription-sheet-body")
                                .test_support()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .p(px(12.))
                                .overflow_y_scroll()
                                .children(error.map(|e| {
                                    div().text_size(ts(10.)).text_color(theme::red()).child(e).into_any_element()
                                }))
                                .child(body),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_subscription_picker(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let query = input_text(&state.inputs.search, cx).to_lowercase();
        let icons = self.settings.show_tool_icons;
        let accounts = self.subscription_accounts();
        let detected: Vec<&str> = tm_core::limits::catalog::provider_ids()
            .filter(|id| accounts.iter().any(|a| a.get("provider").and_then(Value::as_str) == Some(id)))
            .collect();
        let row = |id: &'static str, label: String, cx: &mut Context<Self>| {
            let probe = model::parse_subscription(
                &json!({"id": "probe", "provider": id, "customName": label, "startDate": "2026-01-01"}),
                Fx::Codes,
            );
            div()
                .id(SharedString::from(format!("subs-picker-{id}")))
                .test_support()
                .flex()
                .items_center()
                .gap(px(9.))
                .px(px(6.))
                .py(px(6.))
                .rounded(px(7.))
                .cursor_pointer()
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(state) = this.subscriptions.editor.as_mut() {
                        state.provider = id.to_string();
                        state.step = Step::Form;
                        state.account = Some(String::new());
                    }
                    let first = this
                        .subscription_account_choices()
                        .into_iter()
                        .find(|c| c.provider.get("provider").and_then(Value::as_str) == Some(id));
                    if let (Some(state), Some(first)) = (this.subscriptions.editor.as_mut(), first) {
                        state.account = Some(first.value);
                    }
                    cx.notify();
                }))
                .children(probe.map(|p| sui::brand_tile(&p, TileSize::Sm, icons)))
                .child(div().text_size(ts(11.)).child(label))
        };
        let matches = |label: &str| query.is_empty() || label.to_lowercase().contains(&query);
        let detected_rows: Vec<AnyElement> = detected
            .iter()
            .filter(|id| matches(&st::provider_label(id)))
            .map(|id| row(id, st::provider_label(id), cx).into_any_element())
            .collect();
        let all_rows: Vec<AnyElement> = tm_core::limits::catalog::provider_ids()
            .filter(|id| !detected.contains(id) && matches(&st::provider_label(id)))
            .map(|id| row(id, st::provider_label(id), cx).into_any_element())
            .collect();
        let custom_label = t("subscriptions.settings.customService").to_string();
        let group = |key: &str| div().pt(px(6.)).text_size(ts(9.)).text_color(theme::muted()).child(t(key));
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(div().text_size(ts(12.)).font_weight(FontWeight::SEMIBOLD).child(t("settings.subscriptions.add")))
            .child(field_box(crate::ui::field_input(&state.inputs.search, ts(14.)).into_any_element()))
            .when(!detected_rows.is_empty(), |el| {
                el.child(group("subscriptions.settings.detected")).children(detected_rows)
            })
            .child(group("subscriptions.settings.allServices"))
            .children(all_rows)
            .when(matches(&custom_label), |el| el.child(row("custom", custom_label.clone(), cx)))
            .into_any_element()
    }

    fn render_subscription_summary(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let today = model::today_string();
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let Some(record) =
            state.editing.as_ref().and_then(|id| self.subscriptions.list.iter().find(|s| &s.id == id)).cloned()
        else {
            return div().text_size(ts(10.)).child(t("subscriptions.editor.recordGone")).into_any_element();
        };
        let accounts = self.subscription_accounts();
        let account = model::match_provider_account(&record, &accounts);
        let label = self.subscription_account_label(&record, account);
        let (rows, plans) = st::record_summary(&record, &today, &label);
        let icons = self.settings.show_tool_icons;
        // The bound account's choice, for "add the other kind" on it.
        let choices = self.subscription_account_choices();
        let selected = if record.is_bound() { matched_choice(&record, &choices).cloned() } else { None };
        let other_kind = if record.is_top_up() { "subscription" } else { "topup" };
        let other_taken = selected.as_ref().is_some_and(|c| {
            self.subscriptions.list.iter().any(|e| {
                e.id != record.id
                    && e.provider == record.provider
                    && e.kind == other_kind
                    && e.is_bound()
                    && matched_choice(e, &choices).is_some_and(|m| m.value == c.value)
            })
        });
        let has_last = rows.iter().any(|r| r.key == "lastTopUp");
        // `actions`: what each row offers (`renderSummary`).
        let action_for = |key: &str, state: &str| -> Option<(&'static str, &'static str, u8)> {
            if record.is_top_up() {
                let target = if has_last { "lastTopUp" } else { "entries" };
                return (key == target).then_some(("subscriptions.summary.addTopUp", "plus", 0));
            }
            match (key, state) {
                ("plan", _) => Some(("subscriptions.plans.switch", "arrow-left-right", 1)),
                ("next", "renewing") => Some(("subscriptions.summary.stopRenewing", "circle-pause", 2)),
                ("next", "ending") => Some(("subscriptions.summary.resume", "rotate-cw", 3)),
                ("next", "ended") => Some(("subscriptions.summary.resubscribe", "rotate-cw", 1)),
                _ => None,
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().flex().items_center().gap(px(10.)).child(sui::brand_tile(&record, TileSize::Md, icons)).child(
                div().flex_1().text_size(ts(12.)).font_weight(FontWeight::SEMIBOLD).child(st::service_label(&record)),
            ))
            .child(sheet_group(rows.into_iter().map(|r| {
                let action = action_for(r.key, r.state);
                let account_action = (r.key == "account" && selected.is_some() && !label.is_empty() && !other_taken)
                    .then(|| {
                        let provider = record.provider.clone();
                        let value = selected.as_ref().map(|c| c.value.clone()).unwrap_or_default();
                        sheet_link(
                            "subs-summary-add-other",
                            t(if other_kind == "topup" {
                                "subscriptions.summary.addTopUp"
                            } else {
                                "subscriptions.summary.addSubscription"
                            }),
                            "plus",
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_subscription_sheet(None, Some(provider.clone()), window, cx);
                            if let Some(s) = this.subscriptions.editor.as_mut() {
                                s.kind = other_kind;
                                s.account = Some(value.clone());
                            }
                        }))
                        .into_any_element()
                    });
                sheet_row(
                    r.label,
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(ts(11.))
                                .text_color(if r.urgent {
                                    theme::yellow()
                                } else if r.muted {
                                    theme::muted()
                                } else {
                                    theme::text()
                                })
                                .child(r.value),
                        )
                        .children(action.map(|(key, icon, what)| {
                            sheet_link(
                                match what {
                                    0 => "subs-summary-topup",
                                    1 => "subs-summary-switch",
                                    2 => "subs-summary-stop",
                                    _ => "subs-summary-resume",
                                },
                                t(key),
                                icon,
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                match what {
                                    1 => this.add_subscription_period(false, window, cx),
                                    2 | 3 => {
                                        if let Some(s) = this.subscriptions.editor.as_mut() {
                                            s.renewing = what == 3;
                                            s.step = Step::Form;
                                        }
                                    }
                                    _ => {
                                        if let Some(s) = this.subscriptions.editor.as_mut() {
                                            s.step = Step::Form;
                                        }
                                    }
                                }
                                cx.notify();
                            }))
                            .into_any_element()
                        }))
                        .children(account_action)
                        .into_any_element(),
                )
            })))
            .when(!plans.is_empty(), |el| {
                el.child(div().text_size(ts(9.)).text_color(theme::muted()).child(t("subscriptions.summary.history")))
                    .child(sheet_group(plans.into_iter().map(|p| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .py(px(6.))
                            .px(px(10.))
                            .when(p.ended, |el| el.opacity(0.6))
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .text_size(ts(11.))
                                    .child(div().font_weight(FontWeight::SEMIBOLD).child(p.title))
                                    .child(p.price),
                            )
                            .child(div().text_size(ts(9.)).text_color(theme::muted()).child(p.dates))
                            .into_any_element()
                    })))
            })
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .justify_end()
                    .child(
                        sheet_button("subs-summary-close", t("subscriptions.summary.close"), false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_subscription_sheet(cx))),
                    )
                    .child(sheet_button("subs-summary-edit", t("subscriptions.summary.edit"), true).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(s) = this.subscriptions.editor.as_mut() {
                                s.step = Step::Form;
                            }
                            cx.notify();
                        }),
                    )),
            )
            .into_any_element()
    }

    fn render_subscription_form(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let today = model::today_string();
        let icons = self.settings.show_tool_icons;
        let choices = self.subscription_account_choices();
        let busy = self.subscriptions.busy;
        let picker_open = crate::settings_panel::appearance::subscription_picker_open();
        let picker = picker_open.then(|| self.render_appearance_color_picker(cx));
        let mut calendar = self.render_date_popover(cx);
        let mut calendar_for = |field: DateField| match &calendar {
            Some((f, _)) if *f == field => calendar.take().map(|(_, el)| el),
            _ => None,
        };
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let custom = model::is_custom_provider(&state.provider);
        let probe = model::parse_subscription(
            &json!({"id": "probe", "provider": state.provider, "customName": input_text(&state.inputs.custom_name, cx),
                "customColor": state.custom_color, "customIcon": state.custom_icon,
                "customIconMonochrome": state.custom_icon_monochrome, "startDate": "2026-01-01"}),
            Fx::Codes,
        );
        let input = |e: &Entity<InputState>| {
            // `.subs-editor-input`
            crate::ui::field_input(e, px(28.)).px(px(6.)).text_align(TextAlign::Right).into_any_element()
        };
        let mut form = div().flex().flex_col().gap(px(8.));
        // Head: tile, service, back to the picker.
        form = form.child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .children(probe.as_ref().map(|p| sui::brand_tile(p, TileSize::Md, icons)))
                .child(
                    div()
                        .flex_1()
                        .text_size(ts(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(probe.as_ref().map(st::service_label).unwrap_or_default()),
                )
                .when(state.picked_here, |el| {
                    el.child(sheet_link("subs-editor-back", t("subscriptions.editor.services"), "arrow-left").on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(s) = this.subscriptions.editor.as_mut() {
                                s.step = Step::Picker;
                            }
                            cx.notify();
                        }),
                    ))
                }),
        );
        if custom {
            let swatches = div().flex().gap(px(5.)).children(model::CUSTOM_SERVICE_COLORS.iter().map(|c| {
                let color = c.to_string();
                let on = state.custom_color == color;
                div()
                    .id(SharedString::from(format!("subs-color-{c}")))
                    .test_support()
                    .size(px(16.))
                    .rounded_full()
                    .bg(st::hex_color(c))
                    .border_2()
                    .border_color(if on { theme::text() } else { transparent_black().into() })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        // A preset closes the custom picker (`colorPicker.close`).
                        this.appearance_close_color_picker(cx);
                        if let Some(s) = this.subscriptions.editor.as_mut() {
                            s.custom_color = color.clone();
                        }
                        cx.notify();
                    }))
            }));
            // `.subs-editor-custom-color`: the free colour, through the
            // Appearance colour picker (`appearanceColorPicker.js`).
            let custom_selected = !model::CUSTOM_SERVICE_COLORS.contains(&state.custom_color.as_str());
            let current = u32::from_str_radix(state.custom_color.trim_start_matches('#'), 16).unwrap_or(0x6366f1);
            let swatches = swatches.child(
                div()
                    .relative()
                    .flex_none()
                    .child(
                        div()
                            .id("subs-color-custom")
                            .test_support()
                            .map(|el| {
                                use crate::settings_panel::appearance::{SUBSCRIPTION_PICKER, picker_popover};
                                crate::ui::popover_trigger(el, picker_popover(SUBSCRIPTION_PICKER))
                            })
                            .size(px(16.))
                            .rounded_full()
                            .border_2()
                            .border_color(if custom_selected || picker_open { theme::text() } else { theme::line() })
                            .bg(if custom_selected {
                                st::hex_color(&state.custom_color)
                            } else {
                                alpha(theme::overlay_rgb(), 0.08)
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(!custom_selected, |el| {
                                el.child(
                                    svg()
                                        .path(crate::assets::ui_icon("actions", "plus"))
                                        .size(px(8.))
                                        .text_color(theme::muted()),
                                )
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.appearance_toggle_color_picker(
                                    tm_core::theme_presets::PaletteSlot::Manual,
                                    crate::settings_panel::appearance::SUBSCRIPTION_PICKER,
                                    current,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .children(picker),
            );
            let has_icon = !state.custom_icon.is_empty();
            let mono = state.custom_icon_monochrome;
            form = form.child(sheet_group(
                [
                    sheet_row(t("settings.subscriptions.customName").to_string(), input(&state.inputs.custom_name)),
                    sheet_row(
                        t("settings.subscriptions.customAccountName").to_string(),
                        input(&state.inputs.account_name),
                    ),
                    sheet_row(t("settings.subscriptions.customColor").to_string(), swatches.into_any_element()),
                    sheet_row(
                        t("subscriptions.appearance.iconStyle").to_string(),
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                sheet_link(
                                    "subs-icon-upload",
                                    t(if has_icon {
                                        "subscriptions.appearance.changeIcon"
                                    } else {
                                        "subscriptions.appearance.uploadIcon"
                                    }),
                                    "download",
                                )
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_subscription_icon(cx))),
                            )
                            .when(has_icon, |el| {
                                el.child(
                                    sheet_link(
                                        "subs-icon-style",
                                        t(if mono {
                                            "subscriptions.appearance.original"
                                        } else {
                                            "subscriptions.appearance.monochrome"
                                        }),
                                        "",
                                    )
                                    .on_click(cx.listener(
                                        |this, _: &ClickEvent, _, cx| {
                                            if let Some(s) = this.subscriptions.editor.as_mut() {
                                                s.custom_icon_monochrome = !s.custom_icon_monochrome;
                                            }
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    sheet_link("subs-icon-reset", t("subscriptions.appearance.resetIcon"), "")
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            if let Some(s) = this.subscriptions.editor.as_mut() {
                                                s.custom_icon.clear();
                                                s.custom_icon_monochrome = false;
                                            }
                                            cx.notify();
                                        })),
                                )
                            })
                            .into_any_element(),
                    ),
                ]
                .into_iter(),
            ));
        } else {
            // Account: the bound one, or "Not bound", with the list below.
            let current = match &state.account {
                None => t("subscriptions.summary.accountUnspecified").to_string(),
                Some(v) if v.is_empty() => t("subscriptions.summary.unbound").to_string(),
                Some(v) => choices.iter().find(|c| &c.value == v).map(|c| c.label.clone()).unwrap_or_default(),
            };
            let own: Vec<Choice> = choices
                .iter()
                .filter(|c| c.provider.get("provider").and_then(Value::as_str) == Some(state.provider.as_str()))
                .cloned()
                .collect();
            let open = state.account_list_open;
            form = form.child(sheet_group(
                std::iter::once(sheet_row(
                    t("settings.subscriptions.account").to_string(),
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().text_size(ts(11.)).child(current))
                        .child(
                            sheet_link("subs-account-change", t("subscriptions.editor.changeAccount"), "arrow-up-down")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    if let Some(s) = this.subscriptions.editor.as_mut() {
                                        s.account_list_open = !s.account_list_open;
                                    }
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                ))
                .chain(open.then(|| {
                    div()
                        .flex()
                        .flex_col()
                        .px(px(6.))
                        .pb(px(6.))
                        .children(
                            std::iter::once((String::new(), t("subscriptions.summary.unbound").to_string()))
                                .chain(own.iter().map(|c| (c.value.clone(), c.label.clone())))
                                .enumerate()
                                .map(|(i, (value, label))| {
                                    let on = state.account.as_deref() == Some(value.as_str());
                                    div()
                                        .id(("subs-account", i))
                                        .test_support()
                                        .px(px(6.))
                                        .py(px(5.))
                                        .rounded(px(6.))
                                        .text_size(ts(11.))
                                        .when(on, |el| el.bg(alpha(theme::overlay_rgb(), 0.08)))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            if let Some(s) = this.subscriptions.editor.as_mut() {
                                                s.account = Some(value.clone());
                                                s.account_list_open = false;
                                            }
                                            cx.notify();
                                        }))
                                        .child(label)
                                }),
                        )
                        .into_any_element()
                })),
            ));
            if state.account.as_deref() == Some("") {
                form = form.child(sheet_group(std::iter::once(sheet_row(
                    t("settings.subscriptions.customAccountName").to_string(),
                    input(&state.inputs.account_name),
                ))));
            }
        }
        // Kind.
        let kind = state.kind;
        form = form.child(sheet_group(std::iter::once(sheet_row(
            t("settings.subscriptions.kind").to_string(),
            self.segmented(
                "subs-kind",
                &[
                    ("subscription", t("settings.subscriptions.kindSubscription")),
                    ("topup", t("settings.subscriptions.kindTopUp")),
                ],
                kind,
                |this, v| {
                    if let Some(s) = this.subscriptions.editor.as_mut() {
                        s.kind = if v == "topup" { "topup" } else { "subscription" };
                    }
                },
                cx,
            ),
        ))));
        let currency_select = self
            .render_select(
                "subs-currency",
                &state.currency,
                tm_core::currency::CURRENCIES.iter().map(|c| SelectOption::new(c.code, c.code)).collect(),
                |this, v, _, cx| {
                    if let Some(s) = this.subscriptions.editor.as_mut() {
                        s.currency = v.to_string();
                    }
                    this.settings_panel.open_select = None;
                    cx.notify();
                },
                cx,
            )
            .flex_none()
            .w(px(84.))
            .min_w(px(84.))
            .into_any_element();
        if kind == "topup" {
            let ledger_currency = state.currency.clone();
            let credit_select = self
                .render_select(
                    "subs-credit-currency",
                    if state.credit_currency.is_empty() { &state.currency } else { &state.credit_currency },
                    tm_core::currency::CURRENCIES.iter().map(|c| SelectOption::new(c.code, c.code)).collect(),
                    |this, v, _, cx| {
                        if let Some(s) = this.subscriptions.editor.as_mut() {
                            s.credit_currency = v.to_string();
                        }
                        this.settings_panel.open_select = None;
                        cx.notify();
                    },
                    cx,
                )
                .flex_none()
                .w(px(84.))
                .min_w(px(84.))
                .into_any_element();
            let probe_record = model::parse_subscription(
                &json!({"id": "p", "provider": "x", "kind": "topup", "currency": ledger_currency,
                    "topUps": state.top_ups.iter().map(TopUp::to_value).collect::<Vec<_>>()}),
                Fx::Codes,
            );
            let confirm = state.confirm_top_up.clone();
            form = form
                .child(sheet_group(std::iter::once(sheet_row(
                    t("settings.subscriptions.currency").to_string(),
                    currency_select,
                ))))
                .child(
                    div().text_size(ts(9.)).text_color(theme::muted()).child(t("settings.subscriptions.topUpEntries")),
                )
                .child(sheet_group(
                    if state.top_ups.is_empty() {
                        vec![
                            div()
                                .px(px(10.))
                                .py(px(7.))
                                .text_size(ts(10.))
                                .text_color(theme::muted())
                                .child(t("settings.subscriptions.topUpEmpty"))
                                .into_any_element(),
                        ]
                    } else {
                        state
                            .top_ups
                            .iter()
                            .map(|e| {
                                let id = e.id.clone();
                                let confirming = confirm.as_deref() == Some(e.id.as_str());
                                let detail = probe_record
                                    .as_ref()
                                    .map(|r| st::top_up_entry_detail_text(r, e))
                                    .unwrap_or_default();
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .px(px(10.))
                                    .py(px(6.))
                                    .text_size(ts(11.))
                                    .child(st::date_text(&e.date))
                                    .child(
                                        div().flex().items_center().gap(px(8.)).child(detail).child(
                                            div()
                                                .id(SharedString::from(format!("subs-topup-remove-{}", e.id)))
                                                .test_support()
                                                .cursor_pointer()
                                                .child(
                                                    svg()
                                                        .path(crate::assets::ui_icon("actions", "trash"))
                                                        .size(px(11.))
                                                        .text_color(if confirming {
                                                            theme::red()
                                                        } else {
                                                            theme::muted()
                                                        }),
                                                )
                                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                    if let Some(s) = this.subscriptions.editor.as_mut() {
                                                        if s.confirm_top_up.as_deref() == Some(id.as_str()) {
                                                            s.top_ups.retain(|e| e.id != id);
                                                            s.confirm_top_up = None;
                                                        } else {
                                                            s.confirm_top_up = Some(id.clone());
                                                        }
                                                    }
                                                    cx.notify();
                                                })),
                                        ),
                                    )
                                    .into_any_element()
                            })
                            .collect()
                    }
                    .into_iter(),
                ))
                .child(sheet_group(
                    [
                        sheet_row(
                            t("settings.subscriptions.topUpDate").to_string(),
                            self.date_input(DateField::TopUp, &state.inputs.top_date, cx),
                        ),
                        sheet_row(t("subscriptions.editor.paidLabel").to_string(), input(&state.inputs.top_paid)),
                        sheet_row(
                            t("subscriptions.editor.credited").to_string(),
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div().flex_1().flex_basis(px(0.)).min_w_0().child(input(&state.inputs.top_credit)),
                                )
                                .child(div().flex_none().w(px(84.)).min_w(px(84.)).child(credit_select))
                                .into_any_element(),
                        ),
                        div()
                            .px(px(10.))
                            .py(px(6.))
                            .child(sheet_link("subs-topup-add", t("subscriptions.editor.addEntry"), "plus").on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| this.add_top_up_entry(window, cx)),
                            ))
                            .into_any_element(),
                    ]
                    .into_iter(),
                ))
                .children(calendar_for(DateField::TopUp));
        } else {
            let interval_value = if state.custom_cycle { "custom" } else { state.interval };
            // Only the latest plan renews; an earlier one just has an end.
            let earlier = state.periods.last().is_some_and(|p| p.id != state.open_id);
            let date_set = !input_text(&state.inputs.date, cx).is_empty();
            // Worked out until the user sets one (`dateAutoText`).
            let automatic = (earlier || state.renewing) && !date_set;
            let auto_text = automatic.then(|| {
                if earlier {
                    return t("subscriptions.plans.runsToNext").to_string();
                }
                let next = self.scheduled_charge(state, &today, cx);
                if next.is_empty() {
                    return "—".to_string();
                }
                t_with("subscriptions.editor.autoDate", &[("date", &st::date_text(&next))]).to_string()
            });
            let date_label = if earlier {
                t("subscriptions.plans.endDate")
            } else if state.renewing {
                t("settings.subscriptions.nextRenewal")
            } else {
                t("settings.subscriptions.coverageEnd")
            };
            let mut rows = vec![
                sheet_row(t("settings.subscriptions.planName").to_string(), input(&state.inputs.plan)),
                sheet_row(
                    t("settings.subscriptions.amount").to_string(),
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().flex_1().flex_basis(px(0.)).min_w_0().child(input(&state.inputs.amount)))
                        .child(div().flex_none().w(px(84.)).min_w(px(84.)).child(currency_select))
                        .into_any_element(),
                ),
                sheet_row(
                    t("settings.subscriptions.interval").to_string(),
                    self.segmented(
                        "subs-interval",
                        &[
                            ("month", t("subscriptions.editor.monthly")),
                            ("year", t("subscriptions.editor.yearly")),
                            ("custom", t("subscriptions.editor.customCycle")),
                        ],
                        interval_value,
                        |this, v| {
                            if let Some(s) = this.subscriptions.editor.as_mut() {
                                s.custom_cycle = v == "custom";
                                if v != "custom" {
                                    s.interval = if v == "year" { "year" } else { "month" };
                                }
                            }
                        },
                        cx,
                    ),
                ),
            ];
            if state.custom_cycle {
                rows.push(sheet_row(
                    t("settings.subscriptions.every").to_string(),
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().w(px(40.)).child(input(&state.inputs.every)))
                        .child(self.segmented(
                            "subs-every-unit",
                            &[
                                ("month", t("settings.subscriptions.unitMonth")),
                                ("year", t("settings.subscriptions.unitYear")),
                            ],
                            state.interval,
                            |this, v| {
                                if let Some(s) = this.subscriptions.editor.as_mut() {
                                    s.interval = if v == "year" { "year" } else { "month" };
                                }
                            },
                            cx,
                        ))
                        .into_any_element(),
                ));
            }
            rows.push(sheet_row(
                t("settings.subscriptions.startDate").to_string(),
                self.date_input(DateField::Start, &state.inputs.start, cx),
            ));
            if !earlier {
                rows.push(sheet_row(
                    t("subscriptions.editor.status").to_string(),
                    self.segmented(
                        "subs-status",
                        &[
                            ("renewing", t("subscriptions.editor.renewing")),
                            ("cancelled", t("subscriptions.editor.cancelled")),
                        ],
                        if state.renewing { "renewing" } else { "cancelled" },
                        |this, v| {
                            if let Some(s) = this.subscriptions.editor.as_mut() {
                                s.renewing = v == "renewing";
                            }
                        },
                        cx,
                    ),
                ));
            }
            rows.push(sheet_row(
                date_label.to_string(),
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_end()
                    .gap_x(px(8.))
                    .gap_y(px(2.))
                    .children(
                        auto_text.map(|text| div().text_size(ts(11.)).text_color(theme::readable_muted()).child(text)),
                    )
                    .child(self.date_input(DateField::Date, &state.inputs.date, cx))
                    .when((earlier || state.renewing) && date_set, |el| {
                        el.child(sheet_link("subs-date-reset", t("subscriptions.editor.autoReset"), "undo-2").on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                if let Some(s) = this.subscriptions.editor.as_ref() {
                                    set_input(&s.inputs.date, "", window, cx);
                                }
                                cx.notify();
                            }),
                        ))
                    })
                    .into_any_element(),
            ));
            form = form.child(sheet_group(rows.into_iter()));
            form = form.children(calendar_for(DateField::Start)).children(calendar_for(DateField::Date));
            // Plan history.
            if state.periods.len() > 1 {
                let summaries = st::period_summaries(&state.periods, &today);
                let open = state.open_id.clone();
                form = form
                    .child(div().text_size(ts(9.)).text_color(theme::muted()).child(t("subscriptions.summary.history")))
                    .child(sheet_group(summaries.into_iter().map(|p| {
                        let id = p.id.clone();
                        let is_open = p.id == open;
                        div()
                            .id(SharedString::from(format!("subs-plan-{}", p.id)))
                            .test_support()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(10.))
                            .py(px(6.))
                            .when(is_open, |el| el.bg(alpha(theme::overlay_rgb(), 0.035)))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.fold_open_period(cx);
                                let today = model::today_string();
                                if let Some(s) = this.subscriptions.editor.as_mut() {
                                    s.open_id = id.clone();
                                    Self::load_period_fields(s, window, cx, &today);
                                }
                                cx.notify();
                            }))
                            .child(div().size(px(7.)).rounded_full().map(|el| {
                                if p.live { el.bg(theme::text()) } else { el.border_1().border_color(theme::muted()) }
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(ts(11.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(p.title),
                                    )
                                    .child(div().text_size(ts(9.)).text_color(theme::muted()).child(p.dates)),
                            )
                            .child(div().text_size(ts(10.)).child(p.price))
                            .into_any_element()
                    })));
            }
            form = form.child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(
                        sheet_link("subs-plan-switch", t("subscriptions.plans.switch"), "arrow-left-right").on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.add_subscription_period(false, window, cx)
                            }),
                        ),
                    )
                    .child(sheet_link("subs-plan-earlier", t("subscriptions.plans.addEarlier"), "history").on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.add_subscription_period(true, window, cx)),
                    ))
                    .when(state.periods.len() > 1, |el| {
                        el.child(sheet_link("subs-plan-remove", t("subscriptions.plans.remove"), "trash").on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                let today = model::today_string();
                                if let Some(s) = this.subscriptions.editor.as_mut() {
                                    let open = s.open_id.clone();
                                    s.periods.retain(|p| p.id != open);
                                    s.open_id = s.periods.last().map(|p| p.id.clone()).unwrap_or_default();
                                    Self::load_period_fields(s, window, cx, &today);
                                }
                                cx.notify();
                            }),
                        ))
                    }),
            );
        }
        form = form.child(sheet_group(std::iter::once(sheet_row(
            t("settings.subscriptions.noteField").to_string(),
            input(&state.inputs.note),
        ))));
        let editing = state.editing.is_some();
        let confirm_delete = state.confirm_delete;
        form.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .when(editing, |el| {
                    el.child(
                        sheet_button(
                            "subs-editor-delete",
                            t(if confirm_delete {
                                "settings.subscriptions.deleteConfirm"
                            } else {
                                "settings.subscriptions.delete"
                            }),
                            false,
                        )
                        .text_color(theme::red())
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            let confirmed = this.subscriptions.editor.as_ref().is_some_and(|s| s.confirm_delete);
                            if confirmed {
                                this.delete_subscription_record(cx);
                            } else if let Some(s) = this.subscriptions.editor.as_mut() {
                                s.confirm_delete = true;
                            }
                            cx.notify();
                        })),
                    )
                })
                .child(div().flex_1())
                .child(
                    sheet_button("subs-editor-cancel", t("settings.subscriptions.cancelEdit"), false)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_subscription_sheet(cx))),
                )
                .child(
                    sheet_button("subs-editor-save", t("settings.subscriptions.save"), true)
                        .when(busy, |el| el.opacity(0.5))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if !this.subscriptions.busy {
                                this.save_subscription_sheet(cx);
                            }
                        })),
                ),
        )
        .into_any_element()
    }

    /// A date field (`dateControl`): the date in the app's wording on a
    /// button that opens the calendar.
    fn date_input(&self, field: DateField, input: &Entity<InputState>, cx: &mut Context<Self>) -> AnyElement {
        let value = input.read(cx).value().trim().to_string();
        let text = if value.is_empty() {
            t("subscriptions.editor.setDate").to_string()
        } else if model::parse_date(&value).is_some() {
            st::date_text(&value)
        } else {
            value.clone()
        };
        let open = self.subscriptions.editor.as_ref().is_some_and(|s| s.date_open == Some(field));
        let id = match field {
            DateField::Start => "subs-date-start",
            DateField::Date => "subs-date-next",
            DateField::TopUp => "subs-date-topup",
        };
        sheet_link(id, text.into(), "calendar")
            .when(open, |el| el.opacity(0.7))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.toggle_date_popover(field, window, cx)))
            .into_any_element()
    }

    /// `scheduledCharge`: the open plan's next charge. One due today, or on a
    /// start still ahead, is a payment already made.
    fn scheduled_charge(&self, state: &EditorState, today: &str, cx: &App) -> String {
        let start = input_text(&state.inputs.start, cx);
        let every = input_text(&state.inputs.every, cx).parse::<i64>().unwrap_or(1).clamp(1, 24);
        let after = model::shift_days_str(if start.as_str() > today { &start } else { today }, 1);
        let period = Period {
            start_date: start,
            interval: state.interval,
            interval_count: if state.custom_cycle { every } else { 1 },
            auto_renew: true,
            ..model::new_period_draft(None, false, today)
        };
        model::period_scheduled_renewal_date(&period, &after)
    }

    fn date_field_input(state: &EditorState, field: DateField) -> Entity<InputState> {
        match field {
            DateField::Start => state.inputs.start.clone(),
            DateField::Date => state.inputs.date.clone(),
            DateField::TopUp => state.inputs.top_date.clone(),
        }
    }

    /// `syncDateBounds` and the top-up date's `max`: the days a field accepts.
    /// A date already set stays when its bound moves past it, and saving then
    /// says why it cannot be.
    fn date_bounds(state: &EditorState, field: DateField, cx: &App) -> DateBounds {
        let today = model::today_string();
        match field {
            DateField::Start | DateField::TopUp => DateBounds { min: None, max: Some(today) },
            DateField::Date => {
                let start = input_text(&state.inputs.start, cx);
                DateBounds { min: Some(if model::parse_date(&start).is_some() { start } else { today }), max: None }
            }
        }
    }

    /// `input.showPicker()`: open (or close) the field's calendar on its
    /// month, focused on its day (or today).
    fn toggle_date_popover(&mut self, field: DateField, window: &mut Window, cx: &mut Context<Self>) {
        let handle = cx.focus_handle();
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        if state.date_open == Some(field) {
            state.date_open = None;
            cx.notify();
            return;
        }
        let value = Self::date_field_input(state, field).read(cx).value().trim().to_string();
        let day = if model::parse_date(&value).is_some() { value } else { model::today_string() };
        let day = Self::date_bounds(state, field, cx).clamp(day);
        state.date_month = day[..7].to_string();
        state.date_focus = day;
        state.date_open = Some(field);
        window.focus(&handle, cx);
        state.date_focus_handle = Some(handle);
        cx.notify();
    }

    /// A picked day the field accepts is written and closes the calendar.
    fn pick_date(&mut self, date: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        let Some(field) = state.date_open else { return };
        if !Self::date_bounds(state, field, cx).allows(&date) {
            return;
        }
        state.date_open = None;
        let input = Self::date_field_input(state, field);
        set_input(&input, &date, window, cx);
        if field == DateField::Start {
            self.start_date_moved(window, cx);
        }
        cx.notify();
    }

    /// A start date moved past another plan's changes which plan is the
    /// latest, and with it which fields the open plan shows.
    fn start_date_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_ref() else { return };
        let before = state.periods.clone();
        self.fold_open_period(cx);
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        if let Some(periods) = periods_after_move(&before, &state.periods) {
            state.periods = periods;
            Self::load_period_fields(state, window, cx, &model::today_string());
        }
    }

    /// Move the calendar's day: by days it stops at the field's bounds, by
    /// months it goes to the nearest day they allow.
    fn move_date_focus(&mut self, days: i64, months: i64, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        let Some(field) = state.date_open else { return };
        let bounds = Self::date_bounds(state, field, cx);
        let mut next = state.date_focus.clone();
        if months != 0 {
            next = bounds.clamp(model::add_months_str(&next, months));
        }
        if days != 0 {
            next = model::shift_days_str(&next, days);
        }
        if model::parse_date(&next).is_some() && bounds.allows(&next) {
            state.date_month = next[..7].to_string();
            state.date_focus = next;
        }
        cx.notify();
    }

    /// The calendar popover: month title with prev / next, a Monday-first
    /// grid (selected day, today ring), Today, and the keyboard (arrows,
    /// Page Up / Down, Home / End, Enter, Escape).
    fn render_date_popover(&mut self, cx: &mut Context<Self>) -> Option<(DateField, AnyElement)> {
        let state = self.subscriptions.editor.as_ref()?;
        let field = state.date_open?;
        let handle = state.date_focus_handle.clone()?;
        let today = model::today_string();
        let selected = Self::date_field_input(state, field).read(cx).value().trim().to_string();
        let bounds = Self::date_bounds(state, field, cx);
        let focus = state.date_focus.clone();
        let month = state.date_month.clone();
        let year: i32 = month[..4].parse().unwrap_or(2026);
        let mon: u32 = month[5..7].parse().unwrap_or(1);
        let last = model::days_in_month(year, mon);
        let first = chrono::NaiveDate::from_ymd_opt(year, mon, 1).unwrap_or_default();
        let lead = chrono::Datelike::weekday(&first).num_days_from_monday() as usize;
        let cells = (lead + last as usize).div_ceil(7) * 7;
        let lang = crate::i18n::resolved_language();
        let dows: [&str; 7] = if lang.starts_with("zh") {
            ["一", "二", "三", "四", "五", "六", "日"]
        } else if lang.starts_with("ja") {
            ["月", "火", "水", "木", "金", "土", "日"]
        } else if lang.starts_with("ko") {
            ["월", "화", "수", "목", "금", "토", "일"]
        } else {
            ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
        };
        let nav = |id: &'static str, months: i64, rot: f32| {
            // Whether the field accepts any day of that month.
            let edge = if months < 0 { bounds.min.as_deref() } else { bounds.max.as_deref() };
            let ends = edge.is_some_and(|d| if months < 0 { d[..7] >= month[..] } else { d[..7] <= month[..] });
            div()
                .id(id)
                .test_support()
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .map(|el| {
                    if ends {
                        return el.opacity(0.35);
                    }
                    el.cursor_pointer()
                        .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.move_date_focus(0, months, cx)))
                })
                .child(
                    svg()
                        .path(crate::assets::ui_icon("actions", "chevron-down"))
                        .size(px(10.))
                        .text_color(theme::muted())
                        .with_transformation(Transformation::rotate(gpui_kit::radians(rot))),
                )
        };
        let mut grid = div().flex().flex_col().gap(px(2.)).child(
            div().flex().children(
                dows.into_iter()
                    .map(|d| div().flex_1().text_center().text_size(ts(9.)).text_color(theme::muted()).child(d)),
            ),
        );
        for week in 0..cells / 7 {
            let mut row = div().flex().gap(px(2.));
            for col in 0..7 {
                let day = (week * 7 + col) as i64 - lead as i64 + 1;
                if day < 1 || day > i64::from(last) {
                    row = row.child(div().flex_1().h(px(24.)));
                    continue;
                }
                let date = format!("{month}-{day:02}");
                let is_selected = date == selected;
                let is_focus = date == focus;
                let is_today = date == today;
                let allowed = bounds.allows(&date);
                let d = date.clone();
                row = row.child(
                    div()
                        .id(SharedString::from(format!("subs-cal-day-{date}")))
                        .test_support()
                        .flex_1()
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .text_size(ts(10.))
                        .map(|el| if allowed { el.cursor_pointer() } else { el.opacity(0.35) })
                        .map(|el| {
                            if is_selected {
                                el.bg(theme::text())
                                    .text_color(rgb(theme::glass_rgb()))
                                    .font_weight(FontWeight::SEMIBOLD)
                            } else {
                                el.text_color(theme::text())
                                    .when(allowed, |el| el.hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.08))))
                            }
                        })
                        .when(is_focus && !is_selected, |el| el.bg(alpha(theme::overlay_rgb(), 0.08)))
                        .when(is_today && !is_selected, |el| el.border_1().border_color(alpha(theme::line_rgb(), 0.5)))
                        .on_click(
                            cx.listener(move |this, _: &ClickEvent, window, cx| this.pick_date(d.clone(), window, cx)),
                        )
                        .child(day.to_string()),
                );
            }
            grid = grid.child(row);
        }
        let element = div()
            .id("subs-date-popover")
            .track_focus(&handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| match ev.keystroke.key.as_str() {
                "left" => this.move_date_focus(-1, 0, cx),
                "right" => this.move_date_focus(1, 0, cx),
                "up" => this.move_date_focus(-7, 0, cx),
                "down" => this.move_date_focus(7, 0, cx),
                "pageup" => this.move_date_focus(0, -1, cx),
                "pagedown" => this.move_date_focus(0, 1, cx),
                "home" | "end" => {
                    if let Some(s) = this.subscriptions.editor.as_mut() {
                        let m = s.date_month.clone();
                        let (y, mo) = (m[..4].parse().unwrap_or(2026), m[5..7].parse().unwrap_or(1));
                        let day = if ev.keystroke.key == "home" {
                            format!("{m}-01")
                        } else {
                            format!("{m}-{:02}", model::days_in_month(y, mo))
                        };
                        if let Some(field) = s.date_open {
                            s.date_focus = Self::date_bounds(s, field, cx).clamp(day);
                        }
                    }
                    cx.notify();
                }
                "enter" | "space" => {
                    let day = this.subscriptions.editor.as_ref().map(|s| s.date_focus.clone()).unwrap_or_default();
                    this.pick_date(day, window, cx);
                }
                "escape" => {
                    if let Some(s) = this.subscriptions.editor.as_mut() {
                        s.date_open = None;
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
                _ => {}
            }))
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(10.))
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.16))
            .bg(alpha(theme::overlay_rgb(), 0.05))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(ts(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(crate::subscriptions::ui::month_title(year, mon)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(2.))
                            .child(nav("subs-cal-prev", -1, std::f32::consts::FRAC_PI_2))
                            .child(nav("subs-cal-next", 1, -std::f32::consts::FRAC_PI_2)),
                    ),
            )
            .child(grid)
            .child(
                div().flex().justify_end().child(
                    sheet_link("subs-cal-today", t("subscriptions.editor.today"), "")
                        .when(!bounds.allows(&today), |el| el.opacity(0.35))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.pick_date(model::today_string(), window, cx)
                        })),
                ),
            )
            .into_any_element();
        Some((field, element))
    }

    /// A segmented choice (`subscriptionUi.segmented`).
    fn segmented(
        &self,
        id: &'static str,
        options: &[(&'static str, SharedString)],
        value: &str,
        pick: fn(&mut TokenMonitor, &str),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(alpha(theme::overlay_rgb(), 0.05))
            .children(options.iter().map(|(v, label)| {
                let v = *v;
                let on = v == value;
                div()
                    .id(SharedString::from(format!("{id}-{v}")))
                    .test_support()
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .text_size(ts(10.))
                    .text_color(if on { theme::text() } else { theme::muted() })
                    .when(on, |el| el.bg(alpha(theme::overlay_rgb(), 0.12)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        pick(this, v);
                        cx.notify();
                    }))
                    .child(label.clone())
            }))
            .into_any_element()
    }
}

/// `.subs-sheet`: a grouped list of label | value rows.
fn sheet_group(rows: impl Iterator<Item = AnyElement>) -> Div {
    let mut el = div()
        .flex()
        .flex_col()
        .rounded(px(10.))
        .bg(alpha(theme::overlay_rgb(), 0.04))
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.08));
    for (i, row) in rows.enumerate() {
        el = el.child(div().when(i > 0, |d| d.border_t_1().border_color(alpha(theme::line_rgb(), 0.07))).child(row));
    }
    el
}

/// `.subs-sheet-row`
fn sheet_row(label: String, control: AnyElement) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(10.))
        .py(px(3.))
        .min_h(px(36.))
        // `.subs-sheet-label`
        .child(
            div()
                .min_w(ts(57.2))
                .flex_none()
                .whitespace_nowrap()
                .text_size(ts(11.))
                .text_color(theme::readable_muted())
                .child(label),
        )
        .child(div().flex_1().min_w_0().flex().justify_end().child(control))
        .into_any_element()
}

fn field_box(input: AnyElement) -> AnyElement {
    div()
        .px(px(8.))
        .py(px(7.))
        .border_1()
        .border_color(theme::line())
        .rounded(px(6.))
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .child(input)
        .into_any_element()
}

/// `.subs-sheet-link`
fn sheet_link(id: &'static str, label: SharedString, icon: &str) -> Tappable {
    div()
        .id(id)
        .test_support()
        .flex()
        .items_center()
        .gap(px(4.))
        .text_size(ts(10.))
        .text_color(theme::accent())
        .cursor_pointer()
        .hover(|s| s.opacity(0.8))
        .when(!icon.is_empty(), |el| {
            el.child(svg().path(crate::assets::ui_icon("actions", icon)).size(px(10.)).text_color(theme::accent()))
        })
        .child(label)
}

/// `.subs-editor-button`
fn sheet_button(id: &'static str, label: SharedString, primary: bool) -> Tappable {
    div()
        .id(id)
        .test_support()
        .px(px(12.))
        .py(px(6.))
        .rounded(px(8.))
        .text_size(ts(11.))
        .cursor_pointer()
        .map(|el| {
            if primary {
                el.bg(theme::text()).text_color(rgb(theme::glass_rgb())).font_weight(FontWeight::SEMIBOLD)
            } else {
                el.border_1().border_color(theme::line()).hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
            }
        })
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn date_bounds_refuse_and_clamp() {
        let b = DateBounds { min: Some("2026-03-05".into()), max: Some("2026-04-02".into()) };
        assert!(b.allows("2026-03-05") && b.allows("2026-04-02"));
        assert!(!b.allows("2026-03-04") && !b.allows("2026-04-03"));
        assert_eq!(b.clamp("2026-01-31".into()), "2026-03-05");
        assert_eq!(b.clamp("2026-05-01".into()), "2026-04-02");
        assert_eq!(b.clamp("2026-03-20".into()), "2026-03-20");
    }

    #[::core::prelude::v1::test]
    fn a_plan_moved_past_the_latest_becomes_it() {
        let plan = |id: &str, start: &str, end: Option<&str>| Period {
            id: id.into(),
            end_date: end.map(Into::into),
            auto_renew: false,
            ..model::new_period_draft(None, false, start)
        };
        let b = plan("b", "2026-03-01", None);
        let moved = |start: &str, end: Option<&str>| {
            periods_after_move(&[plan("a", "2026-01-01", end), b.clone()], &[plan("a", start, end), b.clone()])
        };
        // Still the earlier one.
        assert!(moved("2026-02-01", None).is_none());
        // Past it: it renews, and an end where the next plan began goes too.
        for end in [None, Some("2026-03-01")] {
            let after = moved("2026-04-01", end).unwrap();
            assert_eq!(after.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
            assert!(after[1].auto_renew && after[1].end_date.is_none());
        }
        // An end of its own stays.
        assert_eq!(moved("2026-04-01", Some("2026-06-01")).unwrap()[1].end_date.as_deref(), Some("2026-06-01"));
    }

    #[::core::prelude::v1::test]
    fn base64_round_trips() {
        for sample in [&b""[..], b"f", b"fo", b"foo", b"foob", b"\x89PNG\r\n"] {
            assert_eq!(model::decode_base64(&base64_encode(sample)).unwrap(), sample);
        }
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
    }

    #[::core::prelude::v1::test]
    fn icons_fit_into_a_64px_png() {
        let dir = std::env::temp_dir().join(format!("tm-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg = dir.join("i.svg");
        std::fs::write(&svg, r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="red"/></svg>"#).unwrap();
        let icon = icon_from_file(&svg).unwrap();
        assert!(icon.starts_with(&format!("{}{}", model::PNG_DATA_PREFIX, model::CUSTOM_ICON_PNG_HEADER)));
        assert!(icon_from_file(&dir.join("missing.png")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
