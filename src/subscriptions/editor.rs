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

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;

use serde_json::{Value, json};
use tm_core::subscription::{self as model, Fx, Period, Subscription, TopUp};

use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::settings_panel::controls::SelectOption;
use crate::subscriptions::accounts;
use crate::subscriptions::sheet::{
    self, ButtonLook, NumberSpec, Reveals, SheetParts, control_focus, divided, either, field_text, section_label,
    sheet_box, sheet_button, sheet_control, sheet_group, sheet_link, sheet_row,
};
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
    /// Reported by a reading, not only configured or saved.
    pub observed: bool,
}

/// What the sheet opens on (`start`): `id` a saved record's summary, else a
/// new record on `provider` (and account), or from the service picker.
#[derive(Default)]
pub(crate) struct SheetStart {
    pub id: Option<String>,
    pub provider: String,
    pub kind: Option<&'static str>,
    pub account: String,
    /// The custom service a new record joins.
    pub custom_name: String,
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
    /// The record as it was when the sheet opened on it.
    pub record: Option<Subscription>,
    pub step: Step,
    /// The steps gone through and the side the last one came from.
    pub enter: Option<(usize, f32)>,
    pub picked_here: bool,
    pub provider: String,
    pub kind: &'static str,
    /// A kind the caller named or the user picked stands.
    pub kind_chosen: bool,
    pub periods: Vec<Period>,
    pub open_id: String,
    pub top_ups: Vec<TopUp>,
    /// `None` keeps the saved binding; `Some("")` unbinds.
    pub account: Option<String>,
    pub account_list_open: bool,
    /// The bindable accounts, as they were when the sheet opened.
    pub choices: Vec<Choice>,
    /// The account names typed for each service while picking one.
    pub account_names: HashMap<String, String>,
    /// The custom service this record belongs to, and the look the sheet
    /// opened with (colour, icon, monochrome).
    pub service: Option<Subscription>,
    pub look: (String, String, bool),
    pub custom_color: String,
    pub custom_icon: String,
    pub custom_icon_monochrome: bool,
    /// The icon file being read (`importRevision`), and whether the last one
    /// was no icon.
    importing: Option<usize>,
    imports: usize,
    icon_invalid: bool,
    pub currency: String,
    pub credit_currency: String,
    pub interval: &'static str,
    pub custom_cycle: bool,
    pub renewing: bool,
    /// A renewal date in the past the schedule still runs from
    /// (`carriedOverride`).
    pub carried: String,
    /// A plan added by "Switch plan" → the plan before it as it was, so
    /// removing the new one gives that schedule back (`scheduleBefore`).
    pub schedule_before: HashMap<String, Period>,
    pub inputs: Inputs,
    pub error: Option<String>,
    /// The error last shown: it goes with its text.
    error_text: String,
    /// The blocks easing open or shut in this step.
    reveals: Reveals,
    /// What a second press would delete: a ledger entry, or `delete`.
    pub armed: HashMap<String, Task<()>>,
    /// The sheet itself; Tab stays within it.
    pub sheet_focus: FocusHandle,
    pub scroll: ScrollHandle,
    /// Bring the plan's fields into view once they are laid out.
    pub reveal_plan: Rc<Cell<bool>>,
    pub base_hub: String,
    pub base_version: String,
    /// The date field whose calendar is open (`input.showPicker()`).
    pub date_open: Option<DateField>,
    /// The calendar's shown month (`YYYY-MM`) and keyboard day.
    pub date_month: String,
    pub date_focus: String,
    pub date_focus_handle: Option<FocusHandle>,
    pub _subscriptions: Vec<gpui_kit::Subscription>,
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

/// A renewal override in the past has become the plan's billing anchor: the
/// field shows the next charge instead, and the date stays behind it
/// (`carriedOverride`). The field's date, then the carried one.
fn split_override(stored: Option<&str>, today: &str) -> (String, String) {
    match stored {
        Some(date) if date <= today => (String::new(), date.to_string()),
        Some(date) => (date.to_string(), String::new()),
        None => Default::default(),
    }
}

/// `effectiveRenewalOverride`: the date set, else the carried one.
fn effective_override(date: &str, carried: &str, start: &str) -> Option<String> {
    if !date.is_empty() {
        return Some(date.to_string());
    }
    (!start.is_empty() && carried > start).then(|| carried.to_string())
}

/// "Switch plan": the plan that a new one from `start` follows. One that had
/// already stopped keeps where it stopped.
fn end_for_switch(plan: &Period, start: &str) -> Period {
    let stop = model::period_coverage_stop_date(plan);
    let kept = (!stop.is_empty() && stop.as_str() < start).then_some(stop);
    Period {
        auto_renew: false,
        next_renewal_override: model::paid_override(plan, kept.as_deref().unwrap_or(start)),
        end_date: kept,
        ..plan.clone()
    }
}

/// The plans without the one at `index`. The plan left at the end is the
/// latest again: with `before`, the schedule it had until this form switched
/// away from it; else renewing, when it simply ran into the removed one.
fn without_plan(periods: &[Period], index: usize, before: Option<&Period>) -> Vec<Period> {
    let mut rest = periods.to_vec();
    rest.remove(index);
    if index == rest.len()
        && let Some(last) = rest.last_mut()
    {
        if let Some(before) = before.filter(|b| b.id == last.id) {
            last.auto_renew = before.auto_renew;
            last.end_date = before.end_date.clone();
            last.next_renewal_override = before.next_renewal_override.clone();
        } else if last.end_date.is_none() {
            last.auto_renew = true;
        }
    }
    rest
}

/// `serviceLead`: the record a custom service takes its look from.
fn service_lead(list: &[Subscription], key: &str, fx: Fx) -> Option<Subscription> {
    let groups = model::group_subscriptions_by_service(list, fx, &model::today_string());
    let group = groups.iter().find(|g| g.key == key)?;
    group.records.first().map(|r| r.subscription.clone())
}

/// `replaceRecord`: the list with `record` in it. A plan added to a custom
/// service takes the service's look; a look changed here goes to all of it.
fn replace_record(list: &[Subscription], record: &Subscription, look_changed: bool, fx: Fx) -> Vec<Subscription> {
    let mut next = list.to_vec();
    match next.iter_mut().find(|s| s.id == record.id) {
        Some(stored) => *stored = record.clone(),
        None => next.push(record.clone()),
    }
    if !record.is_custom() {
        return next;
    }
    let key = model::service_group_key(record);
    let Some(lead) = service_lead(list, &key, fx) else { return next };
    let look = if look_changed { record } else { &lead };
    for s in &mut next {
        if s.id == record.id || (look_changed && model::service_group_key(s) == key) {
            s.custom_color = look.custom_color.clone();
            s.custom_icon = look.custom_icon.clone();
            s.custom_icon_monochrome = look.custom_icon_monochrome;
        }
    }
    next
}

/// A record that only says how the service looks and is called.
fn look_record(provider: &str, name: &str, color: &str, icon: &str, monochrome: bool) -> Option<Subscription> {
    model::parse_subscription(
        &json!({"id": "probe", "provider": provider, "customName": name, "customColor": color, "customIcon": icon,
            "customIconMonochrome": monochrome, "startDate": "2026-01-01"}),
        Fx::Codes,
    )
}

/// `hasUnspecifiedAccount`
fn has_unspecified_account(record: &Subscription) -> bool {
    record.provider == "antigravity" && record.binding.is_empty()
}

/// `matchedChoice`: the choice a record's binding resolves to among all of
/// them. An empty Antigravity binding follows the quota view's readings only.
fn matched_choice<'a>(record: &Subscription, choices: &'a [Choice]) -> Option<&'a Choice> {
    let observed_only = has_unspecified_account(record);
    let candidates: Vec<&Choice> = choices.iter().filter(|c| c.observed || !observed_only).collect();
    let providers: Vec<Value> = candidates.iter().map(|c| c.provider.clone()).collect();
    let matched = model::match_provider_account(record, &providers)?;
    candidates.into_iter().find(|c| &c.provider == matched)
}

/// `recordForAccount`: the record that already holds the account `value` for
/// `kind`. One account can have a plan and a top-up ledger.
fn record_for_account(
    list: &[Subscription],
    provider: &str,
    value: &str,
    exclude: Option<&str>,
    kind: &str,
    choices: &[Choice],
) -> Option<String> {
    let held = list.iter().find(|e| {
        Some(e.id.as_str()) != exclude
            && e.provider == provider
            && e.kind == kind
            && e.is_bound()
            && matched_choice(e, choices).is_some_and(|m| m.value == value)
    })?;
    Some(held.id.clone())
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
fn amount_field(minor: Option<i64>) -> String {
    minor.map_or(String::new(), |m| (m as f64 / 100.).to_string())
}

/// `topUpEntry`: the add row as a ledger entry, or why it cannot be one.
fn top_up_entry(state: &EditorState, cx: &App) -> Result<TopUp, String> {
    let day = input_text(&state.inputs.top_date, cx);
    let paid = input_text(&state.inputs.top_paid, cx).parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.);
    let credit = input_text(&state.inputs.top_credit, cx);
    let credit = (!credit.is_empty()).then(|| credit.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.));
    let fail = |key: &str| Err(t(&format!("settings.subscriptions.{key}")).to_string());
    if model::parse_date(&day).is_none() {
        return fail("errorTopUpDate");
    }
    if day > model::today_string() {
        return fail("errorFutureDate");
    }
    let (Some(paid), true) = (paid, credit != Some(None)) else { return fail("errorAmount") };
    let credit = credit.flatten();
    for (currency, amount) in [(&state.currency, Some(paid)), (&state.credit_currency, credit)] {
        let whole = tm_core::currency::currency(currency).fraction_digits == 0;
        if whole && amount.is_some_and(|a| a.fract() != 0.) {
            return Err(t_with("settings.subscriptions.errorWholeAmount", &[("currency", currency)]).to_string());
        }
    }
    Ok(TopUp {
        id: model::generated_id("top"),
        date: day,
        amount_minor: (paid * 100.).round() as i64,
        credit_amount_minor: credit.map(|c| (c * 100.).round() as i64),
        credit_currency: if credit.is_some() { state.credit_currency.clone() } else { String::new() },
    })
}

/// The ledger with `entry` in it, normalized.
fn with_top_up(ledger: &[TopUp], entry: TopUp) -> Vec<TopUp> {
    let entries = ledger.iter().chain([&entry]).map(TopUp::to_value).collect();
    model::normalize_top_ups(Some(&Value::Array(entries)), Fx::Codes)
}

impl EditorState {
    /// Whether the open plan is an earlier one, which only has an end.
    fn earlier_open(&self) -> bool {
        self.periods.last().is_some_and(|p| p.id != self.open_id)
    }

    /// Which sheet this is: a write or an import of another one's is not ours.
    fn sheet(&self) -> EntityId {
        self.inputs.search.entity_id()
    }

    /// Go to a step, from the right (1) or the left (−1).
    fn go(&mut self, step: Step, direction: f32) {
        self.step = step;
        self.error = None;
        self.reveals.settle();
        self.enter = Some((self.enter.map_or(0, |(n, _)| n) + 1, direction));
    }

    /// `serviceChoices`: the accounts of the sheet's service.
    fn service_choices(&self) -> impl Iterator<Item = &Choice> {
        self.choices.iter().filter(|c| c.provider["provider"] == self.provider.as_str())
    }

    fn chosen_account(&self) -> Option<&Value> {
        let value = self.account.as_ref().filter(|v| !v.is_empty())?;
        self.choices.iter().find(|c| &c.value == value).map(|c| &c.provider)
    }

    /// The other record that holds the account `value` for `kind`.
    fn record_on(&self, value: &str, kind: &str, list: &[Subscription]) -> Option<String> {
        record_for_account(list, &self.provider, value, self.editing.as_deref(), kind, &self.choices)
    }

    /// An automatic colour stays automatic while a rename does not move it.
    fn color_to_save(&self, custom_name: &str) -> String {
        let automatic = self.service.as_ref().is_some_and(|s| {
            let renamed = Subscription { custom_name: custom_name.to_string(), ..s.clone() };
            s.custom_color.is_empty()
                && self.custom_color == self.look.0
                && st::service_color_hex(&renamed).as_ref() == Some(&self.look.0)
        });
        if automatic { String::new() } else { self.custom_color.clone() }
    }
}

impl TokenMonitor {
    /// `accountChoices`: every account a record can be bound to.
    pub(crate) fn subscription_account_choices(&self) -> Vec<Choice> {
        use crate::views::limits::{order, present};
        let prefs = &self.limits.prefs;
        let slots = order::slot_lists(prefs);
        let row_of = |p: &Value| tm_core::limits::model::normalize_limit_provider(p);
        // An account by the name the user gave it in Limits, or cleared there.
        let named = |p: &Value| {
            let rows = vec![row_of(p)?];
            order::apply_account_order(rows, &slots, "", &prefs.account_presentation, prefs.mask_emails)
                .into_iter()
                .next()
        };
        let observed: Vec<Value> = self
            .subscription_accounts()
            .into_iter()
            .filter(|p| !row_of(p).is_some_and(|r| present::is_workbuddy_placeholder(&r)))
            .collect();
        let live = observed.len();
        let mut saved_only = std::collections::HashSet::new();
        let mut known = accounts::with_configured_accounts(observed, accounts::configured_accounts(&prefs.raw));
        for s in &self.subscriptions.list {
            if !s.is_bound() || has_unspecified_account(s) {
                continue;
            }
            // A rotated key heals against the readings before a saved-only row
            // can claim the obsolete one.
            let pool = if s.provider == "antigravity" { &known[..] } else { &known[..live] };
            let healed = (s.provider != "workbuddy").then(|| model::match_provider_account(s, pool)).flatten();
            let healed = healed.and_then(|m| known.iter().position(|k| std::ptr::eq(k, m)));
            let row = json!({"provider": s.provider, "status": "notConfigured", "windows": [],
                "accountKey": s.binding.account_key, "accountEmail": s.binding.account_email,
                "accountName": s.binding.profile_name});
            let existing = healed.or_else(|| known.iter().position(|k| accounts::names_binding(k, &row)));
            match existing {
                Some(i) => {
                    // A name the user cleared does not come back from the
                    // binding, under the key it has now or the one it had.
                    let cleared = named(&known[i]).is_some_and(|account| {
                        let rotated = !s.binding.account_key.is_empty()
                            && s.binding.account_key != account.account_key
                            && account.display_name.is_empty();
                        account.name_cleared || (rotated && named(&row).is_some_and(|old| old.name_cleared))
                    });
                    let name = if cleared { "" } else { s.binding.profile_name.as_str() };
                    accounts::borrow_identity(&mut known[i], name, &s.binding.account_email);
                }
                None => {
                    saved_only.insert(known.len());
                    known.push(row);
                }
            }
        }
        // A saved binding that names nothing still means the service's account.
        let anonymous = |provider: &str| {
            self.subscriptions.list.iter().any(|s| s.provider == provider && s.is_bound() && s.binding.is_empty())
        };
        let rows: Vec<(Value, bool, present::Account)> = known
            .into_iter()
            .enumerate()
            .filter(|(_, p)| {
                let has = |k: &str| p.get(k).and_then(Value::as_str).is_some_and(|v| !v.is_empty());
                let provider = p.get("provider").and_then(Value::as_str).unwrap_or("");
                has("accountKey")
                    || has("accountEmail")
                    || has("email")
                    || has("accountName")
                    || (provider != "antigravity"
                        && (p.get("status").and_then(Value::as_str) == Some("ok") || anonymous(provider)))
            })
            .filter_map(|(i, p)| {
                let mut account = named(&p)?;
                if account.name_cleared && saved_only.contains(&i) {
                    // Only shown so: the binding keeps the name.
                    account.row.account_name.clear();
                }
                Some((p, i < live, account))
            })
            .collect();
        let mut choices: Vec<Choice> = rows
            .iter()
            .map(|(p, observed, account)| {
                let peers: Vec<&present::Account> =
                    rows.iter().map(|(_, _, a)| a).filter(|a| a.provider == account.provider).collect();
                let index = peers.iter().position(|a| std::ptr::eq(*a, account)).unwrap_or(0);
                let mut label = present::account_title_label(account, &peers, prefs.mask_emails, index);
                // MiniMax lanes tell Code from API when no email or name does.
                if label.is_empty() && account.provider == "minimax" {
                    label = account.account_label.trim().to_string();
                }
                if label.is_empty() {
                    label = st::provider_label(&account.provider);
                }
                Choice { provider: p.clone(), value: account_value(p), label, observed: *observed }
            })
            .collect();
        // Accounts in use lead; paused ones follow, still bindable.
        choices.sort_by_key(|c| c.provider.get("paused") == Some(&Value::Bool(true)));
        let mut seen: HashMap<String, usize> = HashMap::new();
        for choice in choices.iter_mut().filter(|c| c.provider["provider"] == "minimax") {
            let count = seen.entry(choice.label.clone()).or_default();
            *count += 1;
            if *count > 1 {
                choice.label = format!("{} ({count})", choice.label);
            }
        }
        choices
    }

    /// `subscriptionSuggestedPlanName`: the plan a live account reports
    /// ("Pro", "Plus"). The Dashboard's drawer takes the account's own label.
    fn suggested_plan(&self, account: &Value) -> String {
        let Some(row) = tm_core::limits::model::normalize_limit_provider(account) else { return String::new() };
        let stale = account.get("stale") == Some(&Value::Bool(true));
        if row.status != tm_core::limits::model::LimitStatus::Ok && !stale {
            return String::new();
        }
        if !self.dashboard.open {
            return crate::views::limits::provider_plan(&row);
        }
        let plan = row.plan_label.trim();
        let label = if plan.is_empty() { row.account_label.trim() } else { plan };
        if label.contains('@') { String::new() } else { label.to_string() }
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
        let start = SheetStart { id, provider: provider.unwrap_or_default(), ..Default::default() };
        self.start_subscription_sheet(start, window, cx);
    }

    /// `mount(container, { start })`: also replaces a sheet that is open.
    pub(crate) fn start_subscription_sheet(&mut self, start: SheetStart, window: &mut Window, cx: &mut Context<Self>) {
        if crate::settings_panel::appearance::subscription_picker_open() {
            self.appearance_close_color_picker(cx);
        }
        self.sync_subscription_list();
        let today = model::today_string();
        let editing = start.id.as_ref().and_then(|id| self.subscriptions.list.iter().find(|s| &s.id == id)).cloned();
        let new_input = |placeholder: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let new_number = |placeholder: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx).placeholder(placeholder).validate(|text, _| sheet::numeric_text(text))
            })
        };
        let inputs = Inputs {
            search: new_input(t("subscriptions.settings.searchServices").to_string(), window, cx),
            custom_name: new_input(t("settings.subscriptions.customNamePlaceholder").to_string(), window, cx),
            account_name: new_input(t("settings.subscriptions.customAccountNamePlaceholder").to_string(), window, cx),
            plan: new_input(t("settings.subscriptions.planNamePlaceholder").to_string(), window, cx),
            amount: new_number("0.00".into(), window, cx),
            every: new_number("1".into(), window, cx),
            start: new_input("YYYY-MM-DD".into(), window, cx),
            date: new_input("YYYY-MM-DD".into(), window, cx),
            note: new_input(t("settings.subscriptions.notePlaceholder").to_string(), window, cx),
            top_date: new_input("YYYY-MM-DD".into(), window, cx),
            top_paid: new_number("0.00".into(), window, cx),
            top_credit: new_number(t("subscriptions.editor.optional").to_string(), window, cx),
        };
        // Enter in a field submits the form.
        let fields = [
            &inputs.custom_name,
            &inputs.account_name,
            &inputs.plan,
            &inputs.amount,
            &inputs.every,
            &inputs.note,
            &inputs.top_paid,
            &inputs.top_credit,
        ];
        let subscriptions = fields
            .map(|input| {
                cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.save_subscription_sheet(window, cx);
                    }
                })
            })
            .into();
        let provider = editing.as_ref().map_or(start.provider, |e| e.provider.clone());
        let name = editing.as_ref().map_or(start.custom_name, |e| e.custom_name.clone());
        // `existingService`: the custom service this record is one plan of.
        let service = (model::is_custom_provider(&provider) && (editing.is_some() || !name.is_empty()))
            .then(|| look_record(&provider, &name, "", "", false))
            .flatten()
            .and_then(|s| {
                service_lead(&self.subscriptions.list, &model::service_group_key(&s), self.subscriptions.fx())
            });
        let look = match &service {
            Some(s) => (st::service_color_hex(s).unwrap_or_default(), s.custom_icon.clone(), s.custom_icon_monochrome),
            None => (model::CUSTOM_SERVICE_COLORS[0].to_string(), String::new(), false),
        };
        let periods = editing.as_ref().filter(|e| !e.is_top_up()).map(model::period_drafts).unwrap_or_default();
        let choices = self.subscription_account_choices();
        let snapshot = self.subscriptions.snapshot.clone();
        let mut state = EditorState {
            step: if editing.is_some() {
                Step::Summary
            } else if provider.is_empty() {
                Step::Picker
            } else {
                Step::Form
            },
            enter: None,
            picked_here: editing.is_none() && provider.is_empty(),
            kind: editing.as_ref().map(|e| e.kind).or(start.kind).unwrap_or("subscription"),
            kind_chosen: start.kind.is_some(),
            open_id: periods.last().map(|p| p.id.clone()).unwrap_or_default(),
            top_ups: editing.as_ref().map(|e| e.top_ups.clone()).unwrap_or_default(),
            // `boundChoice`: the account the binding resolves to now (`None`
            // keeps the saved binding, e.g. an unspecified Antigravity one).
            account: match editing.as_ref() {
                Some(e) if e.is_bound() => (!has_unspecified_account(e))
                    .then(|| matched_choice(e, &choices).map(|c| c.value.clone()).unwrap_or_default()),
                Some(_) => Some(String::new()),
                None => Some(start.account.clone()),
            },
            account_names: HashMap::new(),
            account_list_open: false,
            choices,
            service,
            custom_color: look.0.clone(),
            custom_icon: look.1.clone(),
            custom_icon_monochrome: look.2,
            importing: None,
            imports: 0,
            icon_invalid: false,
            look,
            currency: editing
                .as_ref()
                .map(|e| e.currency.clone())
                .unwrap_or_else(|| tm_core::currency::active().0.to_string()),
            credit_currency: "USD".into(),
            interval: "month",
            custom_cycle: false,
            renewing: true,
            carried: String::new(),
            schedule_before: HashMap::new(),
            provider,
            periods,
            editing: editing.as_ref().map(|e| e.id.clone()),
            inputs,
            error: None,
            error_text: String::new(),
            reveals: Default::default(),
            armed: HashMap::new(),
            sheet_focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            reveal_plan: Default::default(),
            date_open: None,
            date_month: String::new(),
            date_focus: String::new(),
            date_focus_handle: None,
            base_hub: snapshot.hub,
            base_version: snapshot.updated_at,
            _subscriptions: subscriptions,
            record: editing,
        };
        // A sheet moved to another record writes on the list it was filled
        // from now, unless the hub changed underneath.
        if let Some(open) = self.subscriptions.editor.as_ref().filter(|open| open.base_hub != state.base_hub) {
            state.base_hub = open.base_hub.clone();
            state.base_version = open.base_version.clone();
        }
        set_input(&state.inputs.custom_name, &name, window, cx);
        if let Some(e) = &state.record {
            set_input(&state.inputs.account_name, &e.custom_account_name, window, cx);
            set_input(&state.inputs.note, &e.note, window, cx);
            set_input(&state.inputs.plan, &e.plan_name, window, cx);
        }
        set_input(&state.inputs.start, &today, window, cx);
        set_input(&state.inputs.every, "1", window, cx);
        set_input(&state.inputs.top_date, &today, window, cx);
        Self::load_period_fields(&mut state, window, cx, &today);
        let moved = self.subscriptions.editor.is_some();
        let surface = self.sheet_surface();
        let keep = state.editing.as_ref().filter(|_| !moved).map(|id| format!("{surface}:{id}"));
        self.subscriptions.frame.open(moved, keep, surface == "dash", window, cx);
        // Focus moves into the sheet.
        match &self.subscriptions.editor {
            Some(open) => state.sheet_focus = open.sheet_focus.clone(),
            None => window.focus(&state.sheet_focus, cx),
        }
        self.subscriptions.editor = Some(state);
        // A new record already on an account takes what that account suggests.
        if start.id.is_none() && !start.account.is_empty() {
            self.apply_account(window, cx);
        }
        self.settle_account_choice();
        cx.notify();
    }

    /// Fill the plan fields from the open draft (`loadPeriod`).
    fn load_period_fields(state: &mut EditorState, window: &mut Window, cx: &mut App, today: &str) {
        let earlier = state.earlier_open();
        if let Some(p) = state.periods.iter().find(|p| p.id == state.open_id).cloned() {
            set_input(&state.inputs.plan, &p.plan_name, window, cx);
            set_input(&state.inputs.amount, &amount_field(p.amount_minor), window, cx);
            set_input(&state.inputs.every, &p.interval_count.to_string(), window, cx);
            set_input(&state.inputs.start, &p.start_date, window, cx);
            state.renewing = !earlier && p.auto_renew;
            let (date, carried) = if state.renewing {
                split_override(p.next_renewal_override.as_deref(), today)
            } else {
                (p.end_date.unwrap_or_default(), String::new())
            };
            set_input(&state.inputs.date, &date, window, cx);
            state.carried = carried;
            state.currency = p.currency;
            state.interval = p.interval;
            state.custom_cycle = p.interval_count != 1;
        }
        Self::sync_precision(state, window, cx);
    }

    /// `syncPrecision`: money fields at the record currency's precision.
    fn sync_precision(state: &EditorState, window: &mut Window, cx: &mut App) {
        let digits = tm_core::currency::currency(&state.currency).fraction_digits as usize;
        for input in [&state.inputs.amount, &state.inputs.top_paid] {
            input.update(cx, |s, cx| s.set_placeholder(format!("{:.digits$}", 0.), window, cx));
        }
    }

    pub(crate) fn close_subscription_sheet(&mut self, cx: &mut Context<Self>) {
        if crate::settings_panel::appearance::subscription_picker_open() {
            self.appearance_close_color_picker(cx);
        }
        if let Some(editor) = self.subscriptions.editor.take() {
            let drawer = self.sheet_surface() == "dash";
            self.subscriptions.frame.close(editor, drawer);
        }
        cx.notify();
    }

    /// Cancel: an edit goes back to the record's summary without what was
    /// typed; adding closes the sheet.
    fn cancel_subscription_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.subscriptions.editor.as_ref().and_then(|s| s.editing.clone()) else {
            return self.close_subscription_sheet(cx);
        };
        self.open_subscription_sheet(Some(id), None, window, cx);
        if let Some(state) = self.subscriptions.editor.as_mut() {
            let focus = control_focus("subs-summary-edit", cx);
            state.enter = Some((0, -1.));
            window.focus(&focus, cx);
        }
    }

    /// The open plan's fields folded into its draft; the plans by start date
    /// (`livePeriods`). A new record's only plan has no draft until now.
    fn live_periods(state: &EditorState, cx: &App) -> Vec<Period> {
        let earlier = state.earlier_open();
        if state.periods.is_empty() {
            let base = Period { id: "per_1".into(), ..model::new_period_draft(None, false, "") };
            return vec![Self::plan_from_fields(state, base, false, cx)];
        }
        let mut periods = state.periods.clone();
        if let Some(open) = periods.iter_mut().find(|p| p.id == state.open_id) {
            *open = Self::plan_from_fields(state, open.clone(), earlier, cx);
        }
        periods.sort_by(|a, b| a.start_date.cmp(&b.start_date));
        periods
    }

    /// `periodFromFields`
    fn plan_from_fields(state: &EditorState, base: Period, earlier: bool, cx: &App) -> Period {
        let inputs = &state.inputs;
        let every = input_text(&inputs.every, cx).parse::<i64>().unwrap_or(1).clamp(1, 24);
        let date = input_text(&inputs.date, cx);
        let start_date = input_text(&inputs.start, cx);
        let auto_renew = !earlier && state.renewing;
        Period {
            id: base.id,
            plan_name: input_text(&inputs.plan, cx),
            amount_minor: model::amount_minor_from_field(&input_text(&inputs.amount, cx)),
            currency: state.currency.clone(),
            interval: state.interval,
            interval_count: if state.custom_cycle { every } else { 1 },
            auto_renew,
            // A stopping plan keeps the move it already has.
            next_renewal_override: if auto_renew {
                effective_override(&date, &state.carried, &start_date)
            } else {
                base.next_renewal_override
            },
            end_date: (!auto_renew && !date.is_empty()).then_some(date),
            start_date,
        }
    }

    /// `openPeriod`
    fn open_period(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        state.periods = Self::live_periods(state, cx);
        state.open_id = id;
        state.error = None;
        Self::load_period_fields(state, window, cx, &model::today_string());
        cx.notify();
    }

    /// `addPeriod('later' | 'earlier')`: "Switch plan" ends the latest plan
    /// where the new one starts; an earlier one goes before the first.
    fn add_subscription_period(&mut self, earlier: bool, window: &mut Window, cx: &mut Context<Self>) {
        let today = model::today_string();
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        let mut periods = Self::live_periods(state, cx);
        let neighbour = if earlier { periods.first() } else { periods.last() }.cloned();
        let created = model::new_period_draft(neighbour.as_ref(), earlier, &today);
        state.open_id = created.id.clone();
        if earlier {
            periods.insert(0, created);
        } else if let (Some(last), Some(before)) = (periods.last_mut(), neighbour) {
            *last = end_for_switch(&before, &created.start_date);
            state.schedule_before.insert(created.id.clone(), before);
            periods.push(created);
        }
        state.periods = periods;
        state.error = None;
        state.reveal_plan.set(true);
        Self::load_period_fields(state, window, cx, &today);
        self.show_form(1., window, cx);
    }

    /// "Remove this plan"
    fn remove_open_period(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        let periods = Self::live_periods(state, cx);
        let Some(index) = periods.iter().position(|p| p.id == state.open_id) else { return };
        if periods.len() < 2 {
            return;
        }
        state.periods = without_plan(&periods, index, state.schedule_before.get(&state.open_id));
        state.open_id = state.periods[index.min(state.periods.len() - 1)].id.clone();
        state.error = None;
        Self::load_period_fields(state, window, cx, &model::today_string());
        cx.notify();
    }

    /// `setRenewing`: cancelling keeps the plan until the charge that will no
    /// longer happen, so the end starts at the next scheduled one; renewing
    /// goes back to the renewal date the plan had.
    fn set_renewing(&mut self, renewing: bool, window: &mut Window, cx: &mut Context<Self>) {
        let today = model::today_string();
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        if renewing == state.renewing {
            return;
        }
        let date = if renewing {
            let stored = state.periods.iter().find(|p| p.id == state.open_id);
            let (date, carried) = split_override(stored.and_then(|p| p.next_renewal_override.as_deref()), &today);
            state.carried = carried;
            date
        } else {
            let typed = input_text(&state.inputs.date, cx);
            let next = Self::scheduled_charge(state, &today, cx);
            if let Some(p) = state.periods.iter_mut().find(|p| p.id == state.open_id && !typed.is_empty()) {
                p.next_renewal_override = Some(typed);
            }
            next
        };
        set_input(&state.inputs.date, &date, window, cx);
        state.renewing = renewing;
        cx.notify();
    }

    /// "Auto": the date is worked out again, from the plan's start.
    fn reset_plan_date(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        set_input(&state.inputs.date, "", window, cx);
        if !state.earlier_open() && state.renewing {
            state.carried.clear();
            if let Some(p) = state.periods.iter_mut().find(|p| p.id == state.open_id) {
                p.next_renewal_override = None;
            }
        }
        cx.notify();
    }

    /// The form step, brought in from the side it lies on. The plan's name
    /// takes the focus.
    fn show_form(&mut self, direction: f32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        if state.step != Step::Form {
            state.go(Step::Form, direction);
        }
        let plan = state.inputs.plan.clone();
        plan.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// `setProvider`: what the picker chose.
    fn set_subscription_provider(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        if id != state.provider {
            // Each service keeps the account name typed for it.
            let typed = input_text(&state.inputs.account_name, cx);
            state.account_names.insert(std::mem::replace(&mut state.provider, id.to_string()), typed);
            let kept = state.account_names.get(id).cloned().unwrap_or_default();
            set_input(&state.inputs.account_name, &kept, window, cx);
        }
        state.account = Some(String::new());
        state.account_list_open = false;
        state.go(Step::Form, 1.);
        set_input(&state.inputs.search, "", window, cx);
        let first = if model::is_custom_provider(id) { &state.inputs.custom_name } else { &state.inputs.amount };
        first.clone().update(cx, |s, cx| s.focus(window, cx));
        self.apply_account(window, cx);
    }

    /// `applyAccount`: the chosen account's plan and kind, as a start.
    fn apply_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_ref() else { return };
        let account = state.chosen_account().cloned();
        let plan = account.as_ref().map(|a| self.suggested_plan(a)).unwrap_or_default();
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        set_input(&state.inputs.plan, &plan, window, cx);
        if state.editing.is_none() && !state.kind_chosen {
            let balance = account.as_ref().is_some_and(model::is_balance_only_account);
            state.kind = if balance { "topup" } else { "subscription" };
        }
        self.settle_account_choice();
        cx.notify();
    }

    /// Switching the kind or the service can leave the selection on an
    /// account that is no longer a choice (`renderAccounts`).
    fn settle_account_choice(&mut self) {
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        let Some(value) = state.account.as_ref().filter(|v| !v.is_empty()) else { return };
        let offered = state.service_choices().any(|c| &c.value == value);
        if !offered || state.record_on(value, state.kind, &self.subscriptions.list).is_some() {
            state.account = Some(String::new());
        }
    }

    /// The first press on Delete or a ledger entry's × arms it for four
    /// seconds; answers whether this was the second.
    fn confirm_press(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.subscriptions.editor.as_mut() else { return false };
        if state.armed.remove(key).is_some() {
            return true;
        }
        let armed = key.to_string();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(state) = this.subscriptions.editor.as_mut() {
                    state.armed.remove(&armed);
                }
                cx.notify();
            });
        });
        state.armed.insert(key.to_string(), task);
        cx.notify();
        false
    }

    fn set_sheet_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        if let Some(state) = self.subscriptions.editor.as_mut() {
            state.error = Some(message.into());
        }
        cx.notify();
    }

    /// `buildRecord`: the record the form describes, or why not (and the plan
    /// that is wrong).
    fn build_subscription_record(&self, top_ups: &[TopUp], cx: &App) -> Result<Subscription, (String, String)> {
        let today = model::today_string();
        let list = &self.subscriptions.list;
        let fail = |key: &str| Err((t(&format!("settings.subscriptions.{key}")).to_string(), String::new()));
        let not_whole = |currency: &str| {
            let text = t_with("settings.subscriptions.errorWholeAmount", &[("currency", currency)]);
            Err((text.to_string(), String::new()))
        };
        let whole = |currency: &str| tm_core::currency::currency(currency).fraction_digits == 0;
        let Some(state) = self.subscriptions.editor.as_ref() else { return Err(Default::default()) };
        let provider = state.provider.trim().to_string();
        let custom = model::is_custom_provider(&provider);
        let custom_name = input_text(&state.inputs.custom_name, cx);
        let currency = &state.currency;
        let kind = state.kind;
        if provider.is_empty() {
            return fail("errorAccount");
        }
        if custom && custom_name.is_empty() {
            return fail("errorCustomName");
        }
        let periods = Self::live_periods(state, cx);
        if kind == "topup" {
            if top_ups.is_empty() {
                return fail("errorTopUpEntries");
            }
            if whole(currency) && top_ups.iter().any(|e| e.amount_minor % 100 != 0) {
                return not_whole(currency);
            }
            // A credit with no currency of its own is read in the ledger's.
            for e in top_ups {
                let credit = if e.credit_currency.is_empty() { currency } else { &e.credit_currency };
                if e.credit_amount_minor.is_some_and(|c| whole(credit) && c % 100 != 0) {
                    return not_whole(credit);
                }
            }
        } else {
            let earlier = state.earlier_open();
            let amount = input_text(&state.inputs.amount, cx);
            let start = input_text(&state.inputs.start, cx);
            let date = if !earlier && state.renewing {
                effective_override(&input_text(&state.inputs.date, cx), &state.carried, &start).unwrap_or_default()
            } else {
                input_text(&state.inputs.date, cx)
            };
            if model::amount_minor_from_field(&amount).is_none() {
                return fail("errorAmount");
            }
            if whole(currency) && amount.parse::<f64>().is_ok_and(|a| a.fract() != 0.) {
                return not_whole(currency);
            }
            if start.is_empty() {
                return fail("errorStartDate");
            }
            if start > today {
                return fail("errorFutureDate");
            }
            if !date.is_empty() && date <= start {
                return fail(if earlier { "errorEndDate" } else { "errorRenewalDate" });
            }
        }
        let choice = if custom { Some("") } else { state.account.as_deref() };
        let account = if custom { None } else { state.chosen_account() };
        if account.is_some() && choice.is_some_and(|v| state.record_on(v, kind, list).is_some()) {
            return fail("errorDuplicate");
        }
        let editing = state.record.as_ref();
        let saved = || editing.map_or(Value::Null, |e| e.binding.to_value());
        let keep = choice.is_none() && editing.is_some_and(|e| e.provider == provider && e.is_bound());
        let bound = keep || choice.is_some_and(|v| !v.is_empty());
        let binding = match account {
            _ if !bound => json!({"profileName": "", "accountKey": "", "accountEmail": ""}),
            Some(a) => model::binding_from_account(a).to_value(),
            None => saved(),
        };
        let mut base = json!({
            "id": state.editing.clone().unwrap_or_default(), "provider": provider, "customName": custom_name,
            "customAccountName": input_text(&state.inputs.account_name, cx),
            "customColor": state.color_to_save(&custom_name),
            "customIcon": state.custom_icon, "customIconMonochrome": state.custom_icon_monochrome,
            "bindingMode": if bound { "account" } else { "none" }, "binding": binding,
            "note": input_text(&state.inputs.note, cx), "updatedAt": model::now_iso(), "kind": kind,
        });
        if kind == "topup" {
            base["currency"] = json!(currency);
            base["planName"] = json!(input_text(&state.inputs.plan, cx));
            base["topUps"] = Value::Array(top_ups.iter().map(TopUp::to_value).collect());
        } else {
            if let Some((id, code)) = model::period_draft_error(&periods, &today, self.subscriptions.fx()) {
                let currency = periods.iter().find(|p| p.id == id).map_or("", |p| p.currency.as_str());
                return Err((st::period_error_text(code, currency), id));
            }
            base["periods"] =
                Value::Array(model::settle_period_drafts(&periods).iter().map(Period::to_value).collect());
        }
        match model::parse_subscription(&base, Fx::Codes) {
            Some(record) => Ok(record),
            None => fail(if kind == "topup" { "errorTopUpEntries" } else { "errorStartDate" }),
        }
    }

    /// The form's submit: `buildRecord`, `replaceRecord`, `subscriptions:save`.
    fn save_subscription_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if crate::settings_panel::appearance::subscription_picker_open() {
            self.appearance_close_color_picker(cx);
        }
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        if self.subscriptions.busy || state.step != Step::Form {
            return;
        }
        state.error = None;
        // A payment typed but not yet added is part of what Save means.
        let mut top_ups = state.top_ups.clone();
        let typed = |input: &Entity<InputState>| !input_text(input, cx).is_empty();
        if state.kind == "topup" && (typed(&state.inputs.top_paid) || typed(&state.inputs.top_credit)) {
            match top_up_entry(state, cx) {
                Ok(entry) => top_ups = with_top_up(&top_ups, entry),
                Err(message) => return self.set_sheet_error(message, cx),
            }
        }
        let record = match self.build_subscription_record(&top_ups, cx) {
            Ok(record) => record,
            Err((message, plan)) => {
                // The plan that is wrong opens with the reason.
                let many = self.subscriptions.editor.as_ref().is_some_and(|s| s.periods.len() > 1);
                if many && !plan.is_empty() {
                    self.open_period(plan, window, cx);
                }
                return self.set_sheet_error(message, cx);
            }
        };
        if let Some(message) = self.sheet_record_conflict() {
            return self.set_sheet_error(message, cx);
        }
        let Some(state) = self.subscriptions.editor.as_ref() else { return };
        // A colour pinned by a rename belongs to the rest of the service too.
        let pinned = !record.custom_color.is_empty()
            && state.service.as_ref().is_some_and(|s| {
                s.custom_color.is_empty() && model::service_group_key(s) == model::service_group_key(&record)
            });
        let look = (&state.custom_color, &state.custom_icon, state.custom_icon_monochrome);
        let changed = pinned || look != (&state.look.0, &state.look.1, state.look.2);
        let next = replace_record(&self.subscriptions.list, &record, changed, self.subscriptions.fx());
        let (hub, version) = (state.base_hub.clone(), state.base_version.clone());
        self.write_subscription_sheet(next.iter().map(Subscription::to_value).collect(), hub, version, cx);
    }

    /// Why the record this sheet opened on can no longer be written or
    /// deleted: another device deleted or changed it since.
    fn sheet_record_conflict(&self) -> Option<SharedString> {
        let record = self.subscriptions.editor.as_ref()?.record.as_ref()?;
        match self.subscriptions.list.iter().find(|s| s.id == record.id) {
            None => Some(t("subscriptions.editor.recordGone")),
            Some(stored) if stored.to_value() != record.to_value() => Some(t("subscriptions.editor.recordChanged")),
            Some(_) => None,
        }
    }

    /// `finishSave`: closes only the sheet that sent the write.
    fn write_subscription_sheet(&mut self, list: Vec<Value>, hub: String, version: String, cx: &mut Context<Self>) {
        let sheet = self.subscriptions.editor.as_ref().map(EditorState::sheet);
        self.save_subscriptions(list, hub, version, cx, move |this, result, cx| {
            if this.subscriptions.editor.as_ref().map(EditorState::sheet) != sheet {
                return;
            }
            let Err(code) = result else { return this.close_subscription_sheet(cx) };
            let Some(state) = this.subscriptions.editor.as_mut() else { return };
            state.error = Some(t(st::write_error_key(&code)).to_string());
            // A refused write has read the list again: the next try is based
            // on it. A sheet of another hub keeps being refused.
            if this.subscriptions.snapshot.hub == state.base_hub {
                state.base_version = this.subscriptions.snapshot.updated_at.clone();
            }
        });
    }

    /// Delete writes the list as it is now, on the version that goes with it:
    /// a change to another record since stays in it.
    fn delete_subscription_record(&mut self, cx: &mut Context<Self>) {
        if self.subscriptions.busy || !self.confirm_press("delete", cx) {
            return;
        }
        self.sync_subscription_list();
        if let Some(message) = self.sheet_record_conflict() {
            return self.set_sheet_error(message, cx);
        }
        let Some(state) = self.subscriptions.editor.as_ref() else { return };
        let snapshot = &self.subscriptions.snapshot;
        if snapshot.hub != state.base_hub {
            return self.set_sheet_error(t("settings.subscriptions.errorHubChanged"), cx);
        }
        let Some(id) = &state.editing else { return };
        let list: Vec<Value> =
            self.subscriptions.list.iter().filter(|s| &s.id != id).map(Subscription::to_value).collect();
        let (hub, version) = (snapshot.hub.clone(), snapshot.updated_at.clone());
        self.write_subscription_sheet(list, hub, version, cx);
    }

    /// "Add entry"
    fn add_top_up_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        match top_up_entry(state, cx) {
            Err(message) => state.error = Some(message),
            Ok(entry) => {
                state.top_ups = with_top_up(&state.top_ups, entry);
                state.error = None;
                set_input(&state.inputs.top_paid, "", window, cx);
                set_input(&state.inputs.top_credit, "", window, cx);
            }
        }
        cx.notify();
    }

    /// The head tile's file dialog (`subscriptionAppearance.js`): the last file
    /// chosen counts, and one that is no icon says so under the head.
    fn pick_subscription_icon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // `colorPicker.close(customSwatch)`
        self.appearance_close_color_picker(cx);
        let sheet = self.subscriptions.editor.as_ref().map(EditorState::sheet);
        let paths =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let started = this.update(cx, |this, cx| {
                let state = this.subscriptions.editor.as_mut().filter(|s| Some(s.sheet()) == sheet)?;
                state.imports += 1;
                state.importing = Some(state.imports);
                state.icon_invalid = false;
                cx.notify();
                Some(state.imports)
            });
            let Ok(Some(revision)) = started else { return };
            let result = cx.background_executor().spawn(async move { icon_from_file(&path) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(state) = this.subscriptions.editor.as_mut() else { return };
                if Some(state.sheet()) != sheet || state.importing != Some(revision) {
                    return;
                }
                state.importing = None;
                match result {
                    Ok(icon) => this.choose_subscription_icon(icon, window, cx),
                    Err(_) => state.icon_invalid = true,
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `chooseIcon`: an uploaded icon, or none; focus stays on the tile.
    fn choose_subscription_icon(&mut self, icon: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        state.importing = None;
        state.icon_invalid = false;
        if icon.is_empty() {
            state.custom_icon_monochrome = false;
        }
        state.custom_icon = icon;
        let tile = control_focus("subs-icon-upload", cx);
        if control_focus("subs-icon-reset", cx).is_focused(window) {
            window.focus(&tile, cx);
        }
        cx.notify();
    }

    /// The step on screen, for the frame around it (`subscriptions/sheet.rs`).
    pub(crate) fn sheet_parts(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<SheetParts> {
        let drawer = self.sheet_surface() == "dash";
        sheet::set_drawer(drawer);
        let step = self.subscriptions.editor.as_ref()?.step;
        let content = match step {
            Step::Picker => self.render_subscription_picker(window, cx),
            Step::Summary => self.render_subscription_summary(window, cx),
            Step::Form => self.render_subscription_form(window, cx),
        };
        let footer = (step != Step::Picker).then(|| self.render_subscription_footer(step, cx));
        let state = self.subscriptions.editor.as_mut()?;
        // `enterStep`: a step comes in from the side it lies on; the actions
        // at the foot stay put.
        let content = div().relative().child(content);
        let content = match state.enter {
            Some((n, direction)) if !theme::reduce_motion() => content
                .with_animation(
                    ("subs-step", n),
                    Animation::new(Duration::from_millis(220))
                        .with_easing(|t| crate::shell::cubic_bezier(0.22, 1., 0.36, 1., t)),
                    move |el, p| el.opacity(p.clamp(0., 1.)).left(px(14. * (1. - p) * direction)),
                )
                .into_any_element(),
            _ => content.into_any_element(),
        };
        // `errorBanner`: right above the actions.
        if let Some(error) = &state.error {
            state.error_text = error.clone();
        }
        let shown = state.error.is_some() && step != Step::Picker;
        let error = state.reveals.block("error", shown, 12., window).map(|block| {
            block.wrap(
                div()
                    .id("subs-editor-error")
                    .test_support()
                    .role(Role::Alert)
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .bg(Rgba { a: 0.14, ..theme::red() })
                    .text_size(ts(either(11., 12.)))
                    .text_color(theme::red())
                    .child(state.error_text.clone()),
            )
        });
        let title = match &state.record {
            Some(record) => {
                let plan = model::current_period(record, &model::today_string())
                    .map_or(record.plan_name.clone(), |p| p.plan_name.clone());
                let kind = if record.is_top_up() { "kindTopUp" } else { "kindSubscription" };
                let plan = if plan.is_empty() { t(&format!("settings.subscriptions.{kind}")) } else { plan.into() };
                (st::service_label(record).into(), plan)
            }
            None => (t("settings.subscriptions.add"), t("dashboard.tab.subscriptions")),
        };
        Some(SheetParts {
            content: div().flex().flex_col().gap(px(12.)).child(content).children(error).into_any_element(),
            footer,
            close_top: match step {
                Step::Picker => 20.,
                Step::Form if state.picked_here => 14.,
                _ => 26.,
            },
            picker: step == Step::Picker,
            scroll: state.scroll.clone(),
            focus: state.sheet_focus.clone(),
            reveals: state.reveals.clone(),
            title,
        })
    }

    /// `pickerGrid`: the search, then a grid of tiles for the services with
    /// accounts and one for all of them, the custom service last.
    fn render_subscription_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let typed = state.inputs.search.read(cx).value().to_string();
        let query = typed.trim().to_lowercase();
        let icons = self.settings.show_tool_icons;
        let count = |id: &str| state.choices.iter().filter(|c| c.provider["provider"] == id).count();
        let line = |a: f32| alpha(theme::line_rgb(), a);
        let item = |id: &'static str, label: String, cx: &mut Context<Self>| {
            let badge = count(id);
            let custom = model::is_custom_provider(id);
            let tile = if custom {
                Some(sui::ink_tile("+", TileSize::Md))
            } else {
                look_record(id, &label, "", "", false).map(|p| sui::brand_tile(&p, TileSize::Md, icons))
            };
            sheet_control(format!("subs-picker-{id}"), 9., cx)
                .role(Role::Button)
                .aria_label(label.clone())
                .min_w_0()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .pt(px(10.))
                .px(px(4.))
                .pb(px(8.))
                .when(!custom, |el| el.bg(alpha(theme::overlay_rgb(), 0.03)))
                .shadow(vec![sui::inset_ring(line(if custom { 0.12 } else { 0.08 }), 1.)])
                .text_color(theme::readable_muted())
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07)).text_color(theme::text()))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_subscription_provider(id, window, cx);
                }))
                .children(tile)
                .child(div().max_w_full().truncate().text_size(ts(9.)).child(label))
                .when(badge > 0, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .right(px(6.))
                            .text_size(ts(8.))
                            .text_color(theme::text())
                            .child(badge.to_string()),
                    )
                })
                .into_any_element()
        };
        let mut services: Vec<(&'static str, String)> =
            tm_core::limits::catalog::quota_provider_ids().map(|id| (id, st::provider_label(id))).collect();
        services.retain(|(_, label)| query.is_empty() || label.to_lowercase().contains(&query));
        services.sort_by_key(|(_, label)| label.to_lowercase());
        let none = services.is_empty();
        let (detected, rest): (Vec<_>, Vec<_>) = services.into_iter().partition(|(id, _)| count(id) > 0);
        let detected: Vec<AnyElement> = detected.into_iter().map(|(id, label)| item(id, label, cx)).collect();
        let rest_empty = rest.is_empty();
        let mut rest: Vec<AnyElement> = rest.into_iter().map(|(id, label)| item(id, label, cx)).collect();
        // The custom service stays on offer whatever the search says.
        rest.push(item("custom", t("subscriptions.settings.customService").to_string(), cx));
        let heading = |key: &str| {
            div()
                .text_size(ts(9.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::muted())
                .child(t(key).to_uppercase())
        };
        // Both frames have fixed gutters, so the columns follow from the width.
        let width = if sheet::in_drawer() { 376. } else { f32::from(window.viewport_size().width) - 30. };
        let columns = picker_columns(width);
        let grid = |tiles: Vec<AnyElement>| div().grid().grid_cols(columns).gap(px(6.)).children(tiles);
        let search = &state.inputs.search;
        let focused = search.read(cx).focus_handle(cx).is_focused(window);
        // `.settings-list-search`: beside the sheet's ×.
        let field = div()
            .id("subs-picker-search")
            .test_support()
            .when(!sheet::in_drawer(), |el| el.mr(px(44.)))
            .flex()
            .items_center()
            .gap(px(6.))
            .pl(px(8.))
            .pr(px(9.))
            .py(px(5.))
            .border_1()
            .border_color(if focused { alpha(theme::blue_rgb(), 0.72) } else { theme::line() })
            .rounded(px(6.))
            .bg(alpha(theme::sunken_rgb(), 0.48))
            .child(
                svg()
                    .path(crate::assets::ui_icon("actions", "search"))
                    .size(px(10.))
                    .flex_none()
                    .text_color(theme::muted()),
            )
            .child(div().flex_1().min_w_0().child(crate::ui::field_input(search, px(16.))))
            .when(!typed.is_empty(), |el| {
                el.child(
                    div()
                        .id("subs-picker-clear")
                        .test_support()
                        .flex_none()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            if let Some(state) = this.subscriptions.editor.as_ref() {
                                set_input(&state.inputs.search, "", window, cx);
                                state.inputs.search.update(cx, |s, cx| s.focus(window, cx));
                            }
                            cx.notify();
                        }))
                        .child(
                            svg().path(crate::assets::ui_icon("actions", "x")).size(px(9.)).text_color(theme::muted()),
                        ),
                )
            });
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(field)
            .when(!detected.is_empty(), |el| el.child(heading("subscriptions.settings.detected")).child(grid(detected)))
            .when(!rest_empty, |el| el.child(heading("subscriptions.settings.allServices")))
            .child(grid(rest))
            .when(none, |el| {
                el.child(
                    div()
                        .id("subs-picker-empty")
                        .test_support()
                        .text_size(ts(10.))
                        .text_color(theme::muted())
                        .child(t("settings.search.noMatches")),
                )
            })
            .into_any_element()
    }

    /// The custom service's tile on the form (`iconActions`): a press uploads
    /// an icon, and × on it takes the uploaded one away.
    fn render_icon_actions(&self, tile: AnyElement, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let has_icon = !state.custom_icon.is_empty();
        let label =
            t(if has_icon { "subscriptions.appearance.changeIcon" } else { "subscriptions.appearance.uploadIcon" });
        let within = ["subs-icon-upload", "subs-icon-reset"].iter().any(|id| control_focus(*id, cx).is_focused(window));
        let panel = rgb(theme::panel_rgb());
        div()
            .id("subs-icon-actions")
            .group("subs-icon-actions")
            .relative()
            .flex_none()
            .child(
                sheet::ringed_control("subs-icon-upload", 10., 2., cx)
                    .role(Role::Button)
                    .aria_label(label)
                    .group("subs-icon-upload")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.pick_subscription_icon(window, cx)))
                    .child(tile)
                    // `:hover { box-shadow: 0 0 0 1px var(--line-strong) }`
                    .child(
                        div()
                            .absolute()
                            .inset(px(-1.))
                            .rounded(px(11.))
                            .border_1()
                            .border_color(transparent_black())
                            .group_hover("subs-icon-upload", |s| s.border_color(theme::line_strong())),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(-2.))
                            .bottom(px(-2.))
                            .size(px(14.))
                            .rounded_full()
                            .bg(theme::text())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                svg()
                                    .path(crate::assets::ui_icon("actions", "pencil-line"))
                                    .size(px(8.))
                                    .text_color(panel),
                            ),
                    ),
            )
            .when(has_icon, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(-3.))
                        .right(px(-3.))
                        .when(!within, |el| el.opacity(0.).group_hover("subs-icon-actions", |s| s.opacity(1.)))
                        .child(
                            sheet::ringed_control("subs-icon-reset", 10., 2., cx)
                                .role(Role::Button)
                                .aria_label(t("subscriptions.appearance.resetIcon"))
                                .group("subs-icon-reset")
                                .size(px(20.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .border_1()
                                .border_color(theme::line_strong())
                                .bg(panel)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.choose_subscription_icon(String::new(), window, cx)
                                }))
                                .child(
                                    svg()
                                        .path(crate::assets::ui_icon("actions", "x"))
                                        .size(px(12.))
                                        .text_color(theme::text())
                                        .group_hover("subs-icon-reset", |s| s.text_color(theme::red())),
                                ),
                        ),
                )
            })
            .into_any_element()
    }

    /// `head`: the service and its plan, and for a saved record how long it
    /// has run and what it has cost so far.
    fn render_sheet_head(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let name = input_text(&state.inputs.custom_name, cx);
        let custom = model::is_custom_provider(&state.provider);
        let look =
            look_record(&state.provider, &name, &state.custom_color, &state.custom_icon, state.custom_icon_monochrome);
        let service = if custom && name.is_empty() {
            t("subscriptions.settings.customService").to_string()
        } else {
            look.as_ref().map(st::service_label).unwrap_or_default()
        };
        let plan = input_text(&state.inputs.plan, cx);
        let title = [service, plan].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        let fact = |key: &str, name: &str, value: &str| {
            t_with(&format!("subscriptions.editor.{key}"), &[(name, value)]).to_string()
        };
        let mut facts = Vec::new();
        match &state.record {
            None => facts.push(t("subscriptions.editor.new").to_string()),
            Some(record) => {
                let top_up = record.is_top_up();
                let first = if top_up { model::first_top_up_date(record) } else { model::first_start_date(record) };
                if !first.is_empty() {
                    facts.push(fact("since", "date", &st::date_text(&first)));
                }
                facts.push(if top_up {
                    let total = st::price_minor_text(&record.currency, model::top_up_total_minor(record));
                    fact("toppedUp", "total", &total)
                } else {
                    let today = model::today_string();
                    let total = st::paid_to_date_text(self.subscriptions.fx(), record, &today, "", true);
                    fact("paid", "total", &total)
                });
            }
        }
        let tile = look.map(|p| {
            let tile = sui::brand_tile(&p, TileSize::Lg, self.settings.show_tool_icons);
            if custom && state.step == Step::Form { self.render_icon_actions(tile, window, cx) } else { tile }
        });
        // The first line leaves room for the sheet's ×.
        div().flex().items_center().gap(px(10.)).when(!sheet::in_drawer(), |el| el.mr(px(44.))).children(tile).child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .id("subs-editor-title")
                        .test_support()
                        .truncate()
                        .text_size(ts(either(12., 14.)))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div().truncate().text_size(ts(either(9., 11.))).text_color(theme::muted()).child(facts.join(" · ")),
                ),
        )
    }

    fn render_subscription_summary(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let today = model::today_string();
        let head = self.render_sheet_head(window, cx);
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let Some(record) = state.record.clone() else { return head.into_any_element() };
        let selected = record.is_bound().then(|| matched_choice(&record, &state.choices).cloned()).flatten();
        let label = if !record.is_bound() {
            self.subscription_account_label(&record, None)
        } else if let Some(choice) = &selected {
            choice.label.clone()
        } else if has_unspecified_account(&record) {
            t("subscriptions.summary.accountUnspecified").to_string()
        } else {
            String::new()
        };
        let (rows, plans) = st::record_summary(&record, &today, &label);
        // One account can hold a plan and a top-up ledger, each its own
        // record; the other kind starts here until it has one.
        let other_kind = if record.is_top_up() { "subscription" } else { "topup" };
        let other = selected
            .filter(|_| !label.is_empty())
            .map(|c| c.value)
            .filter(|value| state.record_on(value, other_kind, &self.subscriptions.list).is_none());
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
                ("next", "ended") => Some(("subscriptions.summary.resubscribe", "rotate-cw", 4)),
                _ => None,
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(head)
            .child(sheet_group(rows.into_iter().map(|r| {
                let action = action_for(r.key, r.state);
                let account_action = other.clone().filter(|_| r.key == "account").map(|account| {
                    let provider = record.provider.clone();
                    let label = t(if other_kind == "topup" {
                        "subscriptions.summary.addTopUp"
                    } else {
                        "subscriptions.summary.addSubscription"
                    });
                    sheet_link("subs-summary-add-other", label, "plus", cx)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            let start = SheetStart {
                                provider: provider.clone(),
                                kind: Some(other_kind),
                                account: account.clone(),
                                ..Default::default()
                            };
                            this.start_subscription_sheet(start, window, cx);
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
                                .text_size(ts(either(11., 12.)))
                                .text_color(if r.urgent {
                                    theme::yellow()
                                } else if r.muted {
                                    theme::readable_muted()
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
                                    3 => "subs-summary-resume",
                                    _ => "subs-summary-resubscribe",
                                },
                                t(key),
                                icon,
                                cx,
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| match what {
                                1 | 4 => this.add_subscription_period(false, window, cx),
                                2 | 3 => {
                                    this.set_renewing(what == 3, window, cx);
                                    if let Some(s) = this.subscriptions.editor.as_mut() {
                                        s.go(Step::Form, 1.);
                                    }
                                }
                                _ => {
                                    this.show_form(1., window, cx);
                                    if let Some(s) = this.subscriptions.editor.as_ref() {
                                        let paid = s.inputs.top_paid.clone();
                                        paid.update(cx, |s, cx| s.focus(window, cx));
                                    }
                                }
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
            .into_any_element()
    }

    /// `footer`: Delete apart on the left, then Cancel, and one framed
    /// button: Edit on the summary, Save on the form.
    fn render_subscription_footer(&mut self, step: Step, cx: &mut Context<Self>) -> AnyElement {
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let armed = state.armed.contains_key("delete");
        let delete = state.editing.is_some().then(|| {
            // A bare trash icon until its first press spells it out.
            let look = if armed { ButtonLook::Armed } else { ButtonLook::DangerIcon };
            let label = t(if armed { "settings.subscriptions.deleteConfirm" } else { "settings.subscriptions.delete" });
            sheet_button("subs-editor-delete", label.clone(), "trash", look, cx)
                .aria_label(label)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.delete_subscription_record(cx)))
        });
        let row = div().flex().items_center().gap(px(6.)).children(delete).child(div().flex_1());
        if step == Step::Summary {
            // The summary closes from the sheet's ×.
            let edit = sheet_button(
                "subs-summary-edit",
                t("subscriptions.summary.edit"),
                "pencil-line",
                ButtonLook::Primary,
                cx,
            )
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.show_form(1., window, cx)));
            return row.child(edit).into_any_element();
        }
        let save =
            t(if state.editing.is_some() { "settings.subscriptions.update" } else { "settings.subscriptions.save" });
        let busy = self.subscriptions.busy;
        row.child(
            sheet_button("subs-editor-cancel", t("settings.subscriptions.cancelEdit"), "", ButtonLook::Quiet, cx)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.cancel_subscription_edit(window, cx))),
        )
        .child(
            sheet_button("subs-editor-save", save, "check", ButtonLook::Primary, cx)
                .when(busy, |el| el.opacity(0.5))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save_subscription_sheet(window, cx))),
        )
        .into_any_element()
    }

    /// The account: one row naming the bound account, and Change opens the
    /// list of this service's, each saying whether it already holds a record
    /// of this kind (which then leads to it) or which plan it reports.
    fn render_sheet_account(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let choices: Vec<&Choice> = state.service_choices().collect();
        let current = choices.iter().find(|c| Some(&c.value) == state.account.as_ref());
        let keep = state.account.is_none();
        let text = match current {
            Some(choice) => choice.label.clone().into(),
            None if keep => t("subscriptions.summary.accountUnspecified"),
            None => t("subscriptions.summary.unbound"),
        };
        let muted = current.is_none();
        let row = sheet_row(
            t("settings.subscriptions.account").to_string(),
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(ts(either(11., 12.)))
                        .when(muted, |el| el.text_color(theme::readable_muted()))
                        .child(text),
                )
                // With nothing to choose between there is nothing to change.
                .when(!choices.is_empty() || keep, |el| {
                    el.child(
                        sheet_link(
                            "subs-account-change",
                            t("subscriptions.editor.changeAccount"),
                            "arrow-left-right",
                            cx,
                        )
                        .aria_expanded(state.account_list_open)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(s) = this.subscriptions.editor.as_mut() {
                                s.account_list_open = !s.account_list_open;
                            }
                            cx.notify();
                        })),
                    )
                })
                .into_any_element(),
        );
        let name = (muted && !keep).then(|| {
            sheet_row(
                t("settings.subscriptions.customAccountName").to_string(),
                field_text(&state.inputs.account_name, window, cx),
            )
        });
        let sheet = sheet_group(std::iter::once(row).chain(name));
        let section = div().flex().flex_col().gap(px(6.)).child(sheet);
        let Some(list) = state.reveals.block("accounts", state.account_list_open, 6., window) else {
            return section.into_any_element();
        };
        // Free accounts first, then the ones that already hold a record, then
        // "don't bind".
        let mut options: Vec<(Option<&Choice>, Option<String>)> = choices
            .iter()
            .map(|c| (Some(*c), state.record_on(&c.value, state.kind, &self.subscriptions.list)))
            .collect();
        options.sort_by_key(|(_, record)| record.is_some());
        options.push((None, None));
        let value_of = |choice: Option<&Choice>| choice.map(|c| c.value.clone()).unwrap_or_default();
        // The radios are one Tab stop; the arrow keys move between them, and
        // Space or Enter picks the one focused.
        let radios: Vec<(FocusHandle, bool)> = options
            .iter()
            .enumerate()
            .filter(|(_, (_, record))| record.is_none())
            .map(|(i, (choice, _))| {
                (control_focus(format!("subs-account-{i}"), cx), state.account.as_ref() == Some(&value_of(*choice)))
            })
            .collect();
        let stop = radios
            .iter()
            .position(|(focus, _)| focus.is_focused(window))
            .or_else(|| radios.iter().position(|(_, checked)| *checked))
            .unwrap_or(0);
        let handles: Vec<FocusHandle> = radios.iter().map(|(focus, _)| focus.clone()).collect();
        let icons = self.settings.show_tool_icons;
        let mut radio = 0;
        let rows: Vec<AnyElement> = options
            .into_iter()
            .enumerate()
            .map(|(i, (choice, record))| {
                let value = value_of(choice);
                let checked = record.is_none() && state.account.as_ref() == Some(&value);
                let paused = choice.is_some_and(|c| c.provider.get("paused") == Some(&Value::Bool(true)));
                let hint = if record.is_some() {
                    t("subscriptions.editor.accountTaken").to_string()
                } else if paused {
                    t("settings.slots.paused").to_string()
                } else {
                    let plan = choice.map(|c| self.suggested_plan(&c.provider)).unwrap_or_default();
                    if plan.is_empty() {
                        plan
                    } else {
                        t_with("subscriptions.editor.accountPlan", &[("plan", &plan)]).to_string()
                    }
                };
                let label = choice.map_or(t("subscriptions.binding.noneOption"), |c| c.label.clone().into());
                let tile = choice.and_then(|_| look_record(&state.provider, "", "", "", false));
                let mark = if record.is_some() {
                    svg()
                        .path(crate::assets::ui_icon("actions", "chevron-down"))
                        .flex_none()
                        .size(px(12.))
                        .text_color(theme::muted())
                        .with_transformation(Transformation::rotate(gpui_kit::radians(-std::f32::consts::FRAC_PI_2)))
                        .into_any_element()
                } else {
                    let mark = div().flex_none().size(px(12.)).rounded_full();
                    if checked {
                        mark.border_4().border_color(theme::text())
                    } else {
                        mark.border_1().border_color(alpha(theme::line_rgb(), 0.35))
                    }
                    .into_any_element()
                };
                let option = div()
                    .id(("subs-account", i))
                    .test_support()
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), if checked { 0.45 } else { 0.08 }))
                    .when(choice.is_some() && record.is_none(), |el| {
                        el.bg(alpha(theme::overlay_rgb(), if checked { 0.06 } else { 0.025 }))
                    })
                    .text_size(ts(11.))
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                    .children(tile.map(|p| sui::brand_tile(&p, TileSize::Sm, icons)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .when(choice.is_none() || record.is_some(), |el| el.text_color(theme::readable_muted()))
                            .child(label.clone()),
                    )
                    .when(!hint.is_empty(), |el| {
                        el.child(div().flex_none().text_size(ts(9.)).text_color(theme::muted()).child(hint))
                    })
                    .child(div().flex_1())
                    .child(mark);
                if let Some(id) = record {
                    return option
                        .role(Role::Button)
                        .aria_label(t_with("subscriptions.settings.editRecord", &[("record", &label)]))
                        .track_focus(&control_focus(format!("subs-account-{i}"), cx).tab_stop(true))
                        .child(crate::ui::focus_ring(&control_focus(format!("subs-account-{i}"), cx), 8., 1., 2.))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_subscription_sheet(Some(id.clone()), None, window, cx);
                        }))
                        .into_any_element();
                }
                let at = radio;
                radio += 1;
                let handles = handles.clone();
                let focus = handles[at].clone().tab_stop(at == stop);
                option
                    .role(Role::RadioButton)
                    .aria_label(label)
                    .aria_selected(checked)
                    .track_focus(&focus)
                    .child(crate::ui::focus_ring(&focus, 8., 1., 2.))
                    .on_key_down(cx.listener(move |_, ev: &KeyDownEvent, window, cx| {
                        let count = handles.len();
                        let next = match ev.keystroke.key.as_str() {
                            "down" | "right" => (at + 1) % count,
                            "up" | "left" => (at + count - 1) % count,
                            "home" => 0,
                            "end" => count - 1,
                            _ => return,
                        };
                        window.focus(&handles[next], cx);
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let Some(s) = this.subscriptions.editor.as_mut() else { return };
                        s.account_list_open = false;
                        cx.notify();
                        if s.account.as_ref() != Some(&value) {
                            s.account = Some(value.clone());
                            this.apply_account(window, cx);
                        }
                    }))
                    .into_any_element()
            })
            .collect();
        section.child(list.wrap(div().flex().flex_col().gap(px(4.)).children(rows))).into_any_element()
    }

    /// The custom service's sheet: its name, colour and, with an uploaded
    /// icon, how that is drawn.
    fn render_custom_service(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::settings_panel::appearance::{SUBSCRIPTION_PICKER, picker_popover, swatch_focus};
        let picker_open = crate::settings_panel::appearance::subscription_picker_open();
        let picker = picker_open.then(|| self.render_appearance_color_picker(cx));
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let side = px(either(16., 18.));
        // `.subs-editor-swatch`, `.is-selected`
        let swatch = |el: sheet::Tappable, selected: bool| {
            let ring = |color: Rgba, spread: f32| sui::inset_ring(color, spread);
            el.size(side).when(!selected, |el| el.shadow(vec![ring(alpha(theme::line_rgb(), 0.2), 1.)])).when(
                selected,
                |el| {
                    let around = BoxShadow { inset: false, ..ring(theme::text(), 1.5) };
                    el.shadow(vec![around, ring(rgba(0x0000_0059), 2.)])
                },
            )
        };
        let presets = div()
            .id("subs-color")
            .role(Role::RadioGroup)
            .aria_label(t("settings.subscriptions.customColor"))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(px(6.))
            .children(model::CUSTOM_SERVICE_COLORS.iter().map(|c| {
                let color = c.to_string();
                let on = state.custom_color == color;
                swatch(sheet::ringed_control(format!("subs-color-{c}"), 9., 2., cx), on)
                    .role(Role::RadioButton)
                    .aria_label(color.clone())
                    .aria_selected(on)
                    .bg(st::hex_color(c))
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
        let focus = swatch_focus(SUBSCRIPTION_PICKER, cx);
        let free = div()
            .id("subs-color-custom")
            .test_support()
            .relative()
            .rounded(px(9.))
            .cursor_pointer()
            .map(|el| swatch(el, custom_selected))
            .map(|el| crate::ui::popover_trigger(el, picker_popover(SUBSCRIPTION_PICKER)))
            .role(Role::Button)
            .aria_label(t("subscriptions.appearance.customColor"))
            .aria_expanded(picker_open)
            .track_focus(&focus)
            .child(crate::ui::focus_ring(&focus, 9., 2., 2.))
            .map(|el| {
                if custom_selected || picker_open {
                    return el.bg(st::hex_color(&state.custom_color));
                }
                el.child(img(sui::rainbow()).absolute().inset_0().size(side).rounded_full())
            })
            .on_click(cx.listener(move |this, click: &ClickEvent, window, cx| {
                this.appearance_toggle_color_picker(
                    tm_core::theme_presets::PaletteSlot::Manual,
                    SUBSCRIPTION_PICKER,
                    current,
                    click,
                    window,
                    cx,
                );
            }));
        let swatches = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(px(6.))
            .child(presets)
            .child(div().relative().flex_none().child(free).children(picker));
        let mut rows = vec![
            sheet_row(t("settings.subscriptions.customName"), field_text(&state.inputs.custom_name, window, cx)),
            sheet_row(
                t("settings.subscriptions.customAccountName"),
                field_text(&state.inputs.account_name, window, cx),
            ),
            sheet_row(t("settings.subscriptions.customColor"), swatches),
        ];
        if state.custom_icon.starts_with(model::PNG_DATA_PREFIX) {
            rows.push(sheet_row(
                t("subscriptions.appearance.iconStyle"),
                self.segmented(
                    "subs-icon-style",
                    t("subscriptions.appearance.iconStyle"),
                    &[
                        ("original", t("subscriptions.appearance.original")),
                        ("monochrome", t("subscriptions.appearance.monochrome")),
                    ],
                    if state.custom_icon_monochrome { "monochrome" } else { "original" },
                    |this, v, _, cx| {
                        if let Some(s) = this.subscriptions.editor.as_mut() {
                            s.custom_icon_monochrome = v == "monochrome";
                        }
                        cx.notify();
                    },
                    cx,
                ),
            ));
        }
        sheet_group(rows.into_iter()).into_any_element()
    }

    /// `.subs-editor-links`: a section's own actions, under it.
    fn editor_links() -> Div {
        div().flex().flex_wrap().gap(px(2.)).mt(px(-4.)).ml(px(4.))
    }

    /// A money field's arrows go by the currency's smallest unit.
    fn money(currency: &str) -> NumberSpec {
        let decimals = if tm_core::currency::currency(currency).fraction_digits == 0 { 0 } else { 2 };
        NumberSpec { min: 0., max: f64::MAX, decimals }
    }

    fn currency_options() -> Vec<SelectOption> {
        tm_core::currency::CURRENCIES.iter().map(|c| SelectOption::new(c.code, c.code)).collect()
    }

    fn render_subscription_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let custom = self.subscriptions.editor.as_ref().is_some_and(|s| model::is_custom_provider(&s.provider));
        let service =
            if custom { self.render_custom_service(window, cx) } else { self.render_sheet_account(window, cx) };
        let mut calendar = self.render_date_popover(cx);
        let mut calendar_for = move |field: DateField| match &calendar {
            Some((f, _)) if *f == field => calendar.take().map(|(_, el)| el),
            _ => None,
        };
        let head = self.render_sheet_head(window, cx);
        let kind_choice = self.render_kind_choice(cx);
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let kind = state.kind;
        let mut form = div().flex().flex_col().gap(px(12.));
        if state.picked_here {
            // `.subs-editor-back`
            form = form.child(
                div().flex().my(px(-4.)).ml(px(-4.)).child(
                    sheet_control("subs-editor-back", 6., cx)
                        .role(Role::Button)
                        .group("subs-editor-back")
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .py(px(3.))
                        .pl(px(3.))
                        .pr(px(7.))
                        .text_size(ts(either(11., 12.)))
                        .text_color(theme::readable_muted())
                        .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)).text_color(theme::text()))
                        .child(
                            svg()
                                .path(crate::assets::ui_icon("actions", "chevron-down"))
                                .size(px(12.))
                                .text_color(theme::readable_muted())
                                .group_hover("subs-editor-back", |s| s.text_color(theme::text()))
                                .with_transformation(Transformation::rotate(gpui_kit::radians(
                                    std::f32::consts::FRAC_PI_2,
                                ))),
                        )
                        .child(t("subscriptions.editor.services"))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.appearance_close_color_picker(cx);
                            if let Some(s) = this.subscriptions.editor.as_mut() {
                                s.go(Step::Picker, -1.);
                                let search = s.inputs.search.clone();
                                search.update(cx, |s, cx| s.focus(window, cx));
                            }
                            cx.notify();
                        })),
                ),
            );
        }
        form = form.child(head).when(custom && state.icon_invalid, |el| {
            // `.subs-editor-icon-error`
            el.child(
                div()
                    .id("subs-icon-error")
                    .test_support()
                    .role(Role::Status)
                    .mt(px(4.))
                    .text_size(ts(10.))
                    .text_color(theme::red())
                    .child(t("subscriptions.appearance.invalidIcon")),
            )
        });
        form =
            if custom { form.child(service).children(kind_choice) } else { form.children(kind_choice).child(service) };
        // Another kind swaps whole groups of fields.
        if let Some(block) = state.reveals.block("plans", kind != "topup", 12., window) {
            form = form.child(block.wrap(self.render_plan_fields(&mut calendar_for, window, cx)));
        }
        if let Some(block) = state.reveals.block("topups", kind == "topup", 12., window) {
            form = form.child(block.wrap(self.render_top_up_fields(&mut calendar_for, window, cx)));
        }
        let note = field_text(&state.inputs.note, window, cx);
        form.child(sheet_box().child(sheet_row(t("settings.subscriptions.noteField"), note))).into_any_element()
    }

    /// What is being recorded, chosen when adding; an edit does not turn a
    /// plan into a ledger.
    fn render_kind_choice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.subscriptions.editor.as_ref().filter(|s| s.editing.is_none())?;
        Some(self.segmented(
            "subs-kind",
            t("settings.subscriptions.kind"),
            &[
                ("subscription", t("settings.subscriptions.kindSubscription")),
                ("topup", t("settings.subscriptions.kindTopUp")),
            ],
            state.kind,
            |this, v, _, cx| {
                if let Some(s) = this.subscriptions.editor.as_mut() {
                    s.kind = if v == "topup" { "topup" } else { "subscription" };
                    s.kind_chosen = true;
                }
                this.settle_account_choice();
                cx.notify();
            },
            cx,
        ))
    }

    fn currency_select(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.subscriptions.editor.as_ref().expect("editor");
        self.render_row_select(
            "subs-currency",
            &state.currency,
            Self::currency_options(),
            |this, v, window, cx| {
                if let Some(s) = this.subscriptions.editor.as_mut() {
                    s.currency = v.to_string();
                    Self::sync_precision(s, window, cx);
                }
                cx.notify();
            },
            cx,
        )
        .into_any_element()
    }

    /// The top-up ledger and the row that adds to it.
    fn render_top_up_fields(
        &self,
        calendar_for: &mut dyn FnMut(DateField) -> Option<AnyElement>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let probe_record = model::parse_subscription(
            &json!({"id": "p", "provider": "x", "kind": "topup", "currency": state.currency,
                "topUps": state.top_ups.iter().map(TopUp::to_value).collect::<Vec<_>>()}),
            Fx::Codes,
        );
        let entry = |e: &TopUp| {
            let id = e.id.clone();
            // Removing an entry takes a second press, like the record.
            let armed = state.armed.contains_key(&id);
            let detail = probe_record.as_ref().map(|r| st::top_up_entry_detail_text(r, e)).unwrap_or_default();
            let remove = SharedString::from(format!("subs-topup-remove-{id}"));
            // `.subs-editor-topup`
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(either(8., 9.)))
                .py(px(either(5., 6.)))
                .rounded(px(6.))
                .border_1()
                .border_color(theme::line())
                .bg(alpha(theme::sunken_rgb(), 0.36))
                .text_size(ts(either(11., 12.)))
                .child(div().flex_1().min_w_0().truncate().child(st::date_text(&e.date)))
                .child(div().flex_none().text_color(theme::muted()).child(detail))
                .child(
                    sheet_control(remove.clone(), 4., cx)
                        .role(Role::Button)
                        .aria_label(t(if armed {
                            "settings.subscriptions.topUpRemoveConfirm"
                        } else {
                            "settings.subscriptions.topUpRemove"
                        }))
                        .group(remove.clone())
                        .flex_none()
                        .size(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .map(|el| {
                            if armed {
                                el.bg(rgba(0xff5b_5b1f))
                            } else {
                                el.hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                            }
                        })
                        .child(
                            svg()
                                .path(crate::assets::ui_icon("actions", if armed { "check" } else { "x" }))
                                .size(px(12.))
                                .text_color(if armed { theme::red() } else { theme::muted() })
                                .when(!armed, |el| el.group_hover(remove, |s| s.text_color(theme::text()))),
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if this.confirm_press(&id, cx)
                                && let Some(s) = this.subscriptions.editor.as_mut()
                            {
                                s.top_ups.retain(|e| e.id != id);
                                s.error = None;
                                cx.notify();
                            }
                        })),
                )
                .into_any_element()
        };
        let entries: Vec<AnyElement> = if state.top_ups.is_empty() {
            vec![
                div()
                    .p(px(10.))
                    .text_center()
                    .text_size(ts(either(11., 12.)))
                    .text_color(theme::readable_muted())
                    .child(t("settings.subscriptions.topUpEmpty"))
                    .into_any_element(),
            ]
        } else {
            state.top_ups.iter().map(entry).collect()
        };
        let credit_select = self
            .render_row_select(
                "subs-credit-currency",
                &state.credit_currency,
                Self::currency_options(),
                |this, v, _, cx| {
                    if let Some(s) = this.subscriptions.editor.as_mut() {
                        s.credit_currency = v.to_string();
                    }
                    cx.notify();
                },
                cx,
            )
            .into_any_element();
        let credit_spec = NumberSpec { min: 0., max: f64::MAX, decimals: 2 };
        let paid =
            self.number_field("subs-topup-paid", &state.inputs.top_paid, Self::money(&state.currency), window, cx);
        let credit = self.number_field("subs-topup-credit", &state.inputs.top_credit, credit_spec, window, cx);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(sheet_group(
                [
                    sheet_row(t("settings.subscriptions.planName"), field_text(&state.inputs.plan, window, cx)),
                    sheet_row(t("settings.subscriptions.currency"), self.currency_select(cx)),
                ]
                .into_iter(),
            ))
            .child(section_label(t("settings.subscriptions.topUpEntries")))
            .child(div().flex().flex_col().gap(px(4.)).children(entries))
            .child(sheet_group(
                [
                    sheet_row(
                        t("settings.subscriptions.topUpDate"),
                        self.date_input(DateField::TopUp, &state.inputs.top_date, cx),
                    ),
                    sheet_row(t("subscriptions.editor.paidLabel"), paid),
                    sheet_row(t("subscriptions.editor.credited"), field_and_select(credit, credit_select)),
                ]
                .into_iter(),
            ))
            .children(calendar_for(DateField::TopUp))
            .child(
                Self::editor_links().child(
                    sheet_link("subs-topup-add", t("subscriptions.editor.addEntry"), "plus", cx)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_top_up_entry(window, cx))),
                ),
            )
            .into_any_element()
    }

    /// The plans: the open one's fields, in its card of the timeline when
    /// there are more.
    fn render_plan_fields(
        &self,
        calendar_for: &mut dyn FnMut(DateField) -> Option<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let today = model::today_string();
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let interval_value = if state.custom_cycle { "custom" } else { state.interval };
        // Only the latest plan renews; an earlier one just has an end.
        let earlier = state.earlier_open();
        let renews = !earlier && state.renewing;
        let date_set = !input_text(&state.inputs.date, cx).is_empty();
        // Worked out until the user sets one (`dateAutoText`).
        let automatic = (earlier || renews) && !date_set;
        let auto_text = automatic.then(|| {
            if earlier {
                return t("subscriptions.plans.runsToNext").to_string();
            }
            let next = Self::scheduled_charge(state, &today, cx);
            if next.is_empty() {
                return "—".to_string();
            }
            t_with("subscriptions.editor.autoDate", &[("date", &st::date_text(&next))]).to_string()
        });
        // A passed renewal date leaves the field empty while the schedule
        // still runs from it, so Auto stays to clear it.
        let start = input_text(&state.inputs.start, cx);
        let carried = renews && effective_override("", &state.carried, &start).is_some();
        let resets = (earlier || renews) && (date_set || carried);
        let date_label = if earlier {
            t("subscriptions.plans.endDate")
        } else if renews {
            t("settings.subscriptions.nextRenewal")
        } else {
            t("settings.subscriptions.coverageEnd")
        };
        let amount = self.number_field("subs-amount", &state.inputs.amount, Self::money(&state.currency), window, cx);
        let cadence = self.segmented(
            "subs-interval",
            t("settings.subscriptions.interval"),
            &[
                ("month", t("subscriptions.editor.monthly")),
                ("year", t("subscriptions.editor.yearly")),
                ("custom", t("subscriptions.editor.customCycle")),
            ],
            interval_value,
            |this, v, window, cx| {
                let Some(s) = this.subscriptions.editor.as_mut() else { return };
                s.custom_cycle = v == "custom";
                if s.custom_cycle {
                    let every = s.inputs.every.clone();
                    every.update(cx, |s, cx| s.focus(window, cx));
                } else {
                    set_input(&s.inputs.every, "1", window, cx);
                    s.interval = if v == "year" { "year" } else { "month" };
                }
                cx.notify();
            },
            cx,
        );
        let mut rows = sheet_box()
            .child(sheet_row(t("settings.subscriptions.planName"), field_text(&state.inputs.plan, window, cx)))
            .child(divided(sheet_row(
                t("settings.subscriptions.amount"),
                field_and_select(amount, self.currency_select(cx)),
            )))
            .child(divided(sheet_row(t("settings.subscriptions.interval"), cadence)));
        if let Some(block) = state.reveals.block("cycle", state.custom_cycle, 0., window) {
            let months = NumberSpec { min: 1., max: 24., decimals: 0 };
            let every = self.number_field("subs-every", &state.inputs.every, months, window, cx);
            let unit = self
                .render_row_select(
                    "subs-every-unit",
                    state.interval,
                    vec![
                        SelectOption::new("month", t("settings.subscriptions.intervalMonth")),
                        SelectOption::new("year", t("settings.subscriptions.intervalYear")),
                    ],
                    |this, v, _, cx| {
                        if let Some(s) = this.subscriptions.editor.as_mut() {
                            s.interval = if v == "year" { "year" } else { "month" };
                        }
                        cx.notify();
                    },
                    cx,
                )
                .into_any_element();
            rows = rows.child(
                block.wrap(divided(sheet_row(t("settings.subscriptions.every"), field_and_select(every, unit)))),
            );
        }
        rows = rows.child(divided(sheet_row(
            t("settings.subscriptions.startDate"),
            self.date_input(DateField::Start, &state.inputs.start, cx),
        )));
        if let Some(block) = state.reveals.block("status", !earlier, 0., window) {
            let status = self.segmented(
                "subs-status",
                t("subscriptions.editor.status"),
                &[("renewing", t("subscriptions.editor.renewing")), ("cancelled", t("subscriptions.editor.cancelled"))],
                if state.renewing { "renewing" } else { "cancelled" },
                |this, v, window, cx| this.set_renewing(v == "renewing", window, cx),
                cx,
            );
            rows = rows.child(block.wrap(divided(sheet_row(t("subscriptions.editor.status"), status))));
        }
        rows =
            rows.child(divided(sheet_row(
                date_label,
                // `.subs-editor-date-group`
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_end()
                    .gap_x(px(8.))
                    .gap_y(px(2.))
                    .children(auto_text.map(|text| {
                        div()
                            .id("subs-date-auto")
                            .test_support()
                            .text_size(ts(either(11., 12.)))
                            .text_color(theme::readable_muted())
                            .child(text)
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(8.))
                            .child(self.date_input(DateField::Date, &state.inputs.date, cx))
                            .when(resets, |el| {
                                el.child(
                                    sheet_link("subs-date-reset", t("subscriptions.editor.autoReset"), "undo-2", cx)
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                            this.reset_plan_date(window, cx)
                                        })),
                                )
                            }),
                    ),
            )));
        let many = state.periods.len() > 1;
        let (scroll, reveal) = (state.scroll.clone(), state.reveal_plan.clone());
        let plan_form =
            div()
                .relative()
                .flex()
                .flex_col()
                .gap(px(4.))
                // `planForm.scrollIntoView({ block: 'nearest' })`
                .child(
                    canvas(
                        move |plan, window, _| {
                            if !reveal.replace(false) {
                                return;
                            }
                            let view = scroll.bounds();
                            let above = view.top() - plan.top();
                            let below = plan.bottom() - view.bottom();
                            let by = if above > px(0.) || plan.size.height > view.size.height {
                                above
                            } else {
                                -below.max(px(0.))
                            };
                            let offset = scroll.offset();
                            scroll.set_offset(point(offset.x, offset.y + by));
                            window.request_animation_frame();
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(rows.when(many, |el| el.border_0().border_t_1().rounded(px(0.)).bg(transparent_black())))
                .children(calendar_for(DateField::Start))
                .children(calendar_for(DateField::Date))
                .when(many, |el| {
                    el.pb(px(6.)).child(div().flex().ml(px(6.)).child(
                        sheet_link("subs-plan-remove", t("subscriptions.plans.remove"), "trash", cx).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.remove_open_period(window, cx)),
                        ),
                    ))
                });
        let label = state.reveals.block("plans-head", many, 8., window);
        let section = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(label.map(|block| block.wrap(section_label(t("subscriptions.summary.history")))));
        // The plans over time; the open one's card holds the fields.
        let section = section.child(if many { self.render_plan_timeline(plan_form, &today, cx) } else { plan_form });
        section
            .child(
                Self::editor_links()
                    .child(
                        sheet_link("subs-plan-switch", t("subscriptions.plans.switch"), "arrow-left-right", cx)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.add_subscription_period(false, window, cx)
                            })),
                    )
                    .child(
                        sheet_link("subs-plan-earlier", t("subscriptions.plans.addEarlier"), "history", cx).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.add_subscription_period(true, window, cx)
                            }),
                        ),
                    ),
            )
            .into_any_element()
    }

    /// `periodTimeline`: a card per plan, newest first, `detail` in the open
    /// one's.
    fn render_plan_timeline(&self, detail: Div, today: &str, cx: &mut Context<Self>) -> Div {
        let state = self.subscriptions.editor.as_ref().expect("editor");
        let color = look_record(&state.provider, "", &state.custom_color, "", false).map(|s| st::service_color(&s));
        let mut detail = Some(detail);
        let plans = st::period_summaries(&Self::live_periods(state, cx), today);
        div().flex().flex_col().gap(px(6.)).children(plans.into_iter().enumerate().map(|(i, p)| {
            let open = p.id == state.open_id;
            let head = sheet_control(format!("subs-plan-{}", p.id), 10., cx)
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(11.))
                .py(px(9.))
                .child(div().flex_none().size(px(8.)).rounded_full().map(|el| match color {
                    Some(color) if p.live => el.bg(color),
                    _ => el.border(px(1.5)).border_color(theme::muted()),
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
                                .when(!open && !p.live, |el| {
                                    el.text_color(theme::readable_muted()).font_weight(FontWeight::MEDIUM)
                                })
                                .truncate()
                                .child(p.title),
                        )
                        .child(div().truncate().text_size(ts(9.)).text_color(theme::muted()).child(p.dates)),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(ts(11.))
                        .map(|el| {
                            if open {
                                el.font_weight(FontWeight::SEMIBOLD)
                            } else {
                                el.text_color(theme::readable_muted())
                            }
                        })
                        .child(p.price),
                );
            let id = p.id;
            let head = if open {
                head.track_focus(&control_focus(format!("subs-plan-{}", state.open_id), cx).tab_stop(false))
                    .cursor_default()
            } else {
                head.role(Role::Button).hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.04))).on_click(
                    cx.listener(move |this, _: &ClickEvent, window, cx| this.open_period(id.clone(), window, cx)),
                )
            };
            div()
                .relative()
                .rounded(px(10.))
                .border_1()
                // `.subs-plan + .subs-plan::before`: the rail between cards.
                .when(i > 0, |el| {
                    el.child(div().absolute().top(px(-7.)).left(px(15.)).w(px(1.)).h(px(6.)).bg(theme::line_strong()))
                })
                .border_color(if open { theme::line_strong() } else { theme::line() })
                .when(open, |el| el.bg(alpha(theme::overlay_rgb(), 0.035)))
                .child(head)
                .children(detail.take_if(|_| open))
        }))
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
        sheet_link(id, text, "calendar", cx)
            .when(open, |el| el.opacity(0.7))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.toggle_date_popover(field, window, cx)))
            .into_any_element()
    }

    /// `scheduledCharge`: the open plan's next charge. One due today, or on a
    /// start still ahead, is a payment already made.
    fn scheduled_charge(state: &EditorState, today: &str, cx: &App) -> String {
        let base = model::new_period_draft(None, false, today);
        let plan = Self::plan_from_fields(state, base, false, cx);
        let after = model::shift_days_str(if plan.start_date.as_str() > today { &plan.start_date } else { today }, 1);
        model::period_scheduled_renewal_date(&plan, &after)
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
        let Some(state) = self.subscriptions.editor.as_mut() else { return };
        if let Some(periods) = periods_after_move(&state.periods, &Self::live_periods(state, cx)) {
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
                    sheet_link("subs-cal-today", t("subscriptions.editor.today"), "", cx)
                        .when(!bounds.allows(&today), |el| el.opacity(0.35))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.pick_date(model::today_string(), window, cx)
                        })),
                ),
            )
            .into_any_element();
        Some((field, element))
    }

    /// A segmented choice (`subscriptionUi.segmented`): one Tab stop, the
    /// arrow keys pick the option beside it.
    fn segmented(
        &self,
        id: &'static str,
        label: SharedString,
        options: &[(&'static str, SharedString)],
        value: &str,
        pick: fn(&mut TokenMonitor, &str, &mut Window, &mut Context<TokenMonitor>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // It stays on the option chosen: that one is the Tab stop.
        let focus = control_focus(id, cx);
        let at = options.iter().position(|(v, _)| *v == value).unwrap_or(0);
        let count = options.len();
        let beside = [options[(at + count - 1) % count].0, options[(at + 1) % count].0];
        div()
            .id(id)
            .role(Role::RadioGroup)
            .aria_label(label)
            .flex()
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(alpha(theme::sunken_rgb(), 0.42))
            .shadow(vec![sui::inset_ring(alpha(theme::line_rgb(), 0.08), 1.)])
            .children(options.iter().map(|(v, label)| {
                let v = *v;
                let on = v == value;
                let chosen = focus.clone();
                div()
                    .id(SharedString::from(format!("{id}-{v}")))
                    .test_support()
                    .role(Role::RadioButton)
                    .aria_label(label.clone())
                    .aria_selected(on)
                    .relative()
                    // `.subs-editor-kind .subs-seg-btn`
                    .map(|el| {
                        if id == "subs-kind" {
                            el.flex_1().text_center().px(px(4.)).py(px(5.))
                        } else {
                            el.px(px(9.)).py(px(3.))
                        }
                    })
                    .whitespace_nowrap()
                    .rounded(px(6.))
                    .text_size(ts(either(10., 11.)))
                    .text_color(if on { theme::text() } else { theme::muted() })
                    .hover(|s| s.text_color(theme::text()))
                    .when(on, |el| {
                        el.bg(alpha(theme::overlay_rgb(), 0.1))
                            .track_focus(&focus)
                            .child(crate::ui::focus_ring(&focus, 6., 1., 2.))
                            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                                let next = match ev.keystroke.key.as_str() {
                                    "left" => beside[0],
                                    "right" => beside[1],
                                    _ => return,
                                };
                                cx.stop_propagation();
                                pick(this, next, window, cx);
                            }))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        window.focus(&chosen, cx);
                        pick(this, v, window, cx);
                    }))
                    .child(label.clone())
            }))
            .into_any_element()
    }
}

/// A field with the select that goes with it, in one row.
fn field_and_select(field: AnyElement, select: AnyElement) -> AnyElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(div().flex_1().flex_basis(px(0.)).min_w_0().child(field))
        .child(div().flex_none().child(select))
        .into_any_element()
}

/// `repeat(auto-fill, minmax(68px, 1fr))` with a 6 px gap.
fn picker_columns(width: f32) -> u16 {
    ((width + 6.) / 74.).floor().max(1.) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn the_picker_fills_the_row_with_tiles() {
        assert_eq!(picker_columns(410.), 5);
        assert_eq!(picker_columns(364.), 5);
        assert_eq!(picker_columns(363.), 4);
        assert_eq!(picker_columns(20.), 1);
    }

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

    fn paid_plan(id: &str, start: &str) -> Period {
        Period { id: id.into(), amount_minor: Some(2000), ..model::new_period_draft(None, false, start) }
    }

    #[::core::prelude::v1::test]
    fn a_passed_renewal_date_stays_behind_the_field() {
        let today = "2026-06-10";
        assert_eq!(split_override(Some("2026-06-20"), today), ("2026-06-20".into(), String::new()));
        assert_eq!(split_override(Some("2026-06-10"), today), (String::new(), "2026-06-10".into()));
        assert_eq!(split_override(None, today), Default::default());
        // What is saved: the date set, else the carried one while it is after
        // the start.
        assert_eq!(effective_override("2026-07-01", "2026-05-20", "2026-04-01").as_deref(), Some("2026-07-01"));
        assert_eq!(effective_override("", "2026-05-20", "2026-04-01").as_deref(), Some("2026-05-20"));
        assert_eq!(effective_override("", "2026-05-20", "2026-05-20"), None);
        assert_eq!(effective_override("", "", "2026-04-01"), None);
    }

    #[::core::prelude::v1::test]
    fn an_unsaved_switch_can_be_taken_back() {
        let mut old = paid_plan("a", "2026-01-05");
        old.next_renewal_override = Some("2026-03-01".into());
        let new = paid_plan("b", "2026-06-10");
        let ended = end_for_switch(&old, &new.start_date);
        assert!(!ended.auto_renew && ended.end_date.is_none());
        // A move paid before the switch stays in the plan's history.
        assert_eq!(ended.next_renewal_override.as_deref(), Some("2026-03-01"));
        // An end of its own before the switch stays too.
        let stopped = Period { auto_renew: false, end_date: Some("2026-04-05".into()), ..old.clone() };
        assert_eq!(end_for_switch(&stopped, "2026-06-10").end_date.as_deref(), Some("2026-04-05"));

        let plans = [ended.clone(), new.clone()];
        assert_eq!(without_plan(&plans, 1, Some(&old)), [old.clone()]);
        // Without that memory a plan that ran into the next renews again,
        assert!(without_plan(&plans, 1, None)[0].auto_renew);
        // and one with an end of its own does not.
        let own_end = Period { end_date: Some("2026-04-05".into()), ..ended };
        assert!(!without_plan(&[own_end, new.clone()], 1, None)[0].auto_renew);
        assert_eq!(without_plan(&plans, 0, None), [new]);
    }

    #[::core::prelude::v1::test]
    fn a_look_changed_through_one_plan_updates_its_service() {
        let custom = |id: &str, name: &str, amount: i64| {
            let v = json!({"id": id, "provider": "custom", "customName": name, "customColor": "#6366f1",
                "amountMinor": amount, "startDate": "2026-01-05"});
            model::parse_subscription(&v, Fx::Codes).unwrap()
        };
        let list = [custom("plus", "Mosaic", 2000), custom("lite", "Mosaic", 1000), custom("other", "Metric", 500)];
        let mut lite = list[1].clone();
        lite.custom_color = "#36c7ab".into();
        let colors = |list: &[Subscription]| list.iter().map(|s| s.custom_color.clone()).collect::<Vec<_>>();
        let saved = replace_record(&list, &lite, true, Fx::Codes);
        assert_eq!(colors(&saved), ["#36c7ab", "#36c7ab", "#6366f1"]);
        // A plan added to the service takes its look.
        let expanded = replace_record(&saved, &custom("pro", "Mosaic", 3000), false, Fx::Codes);
        assert_eq!(colors(&expanded), ["#36c7ab", "#36c7ab", "#6366f1", "#36c7ab"]);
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
