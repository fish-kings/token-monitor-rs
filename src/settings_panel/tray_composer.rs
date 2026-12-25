//! The tray / floating-bubble / notch layout composer (upstream
//! `renderer/trayComposer.js` `createTrayComposer`, with `app.js`'s
//! `createTrayComposer(surface)` glue: previews, provider / account / window
//! choices, `trayComposerPreview`, `activateTrayComposer`).
//!
//! A heading and a strip of the layout's items (drag or ←/→ to reorder, click
//! to configure, + to add); while the surface's content is not `custom` the
//! strip shows the live preview and a Customize… button. The add gallery and
//! the item editor are popovers; the editor's fields are built as data
//! ([`editor_fields`]) mirroring `renderItemPopover` / `sourceEditor`.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{Value, json};
use tm_core::limits::model::LimitProvider;

use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::native::tray_compose::{self, ComposeOptions};
use crate::native::tray_image::{self, MarkStyle};
use crate::native::tray_layout::{self as layout_api, LayoutStats, ResolveOptions};
use crate::native::tray_text;
use crate::theme::{self, alpha};

/// `STYLE_GROUPS`
const STYLE_GROUPS: [(&str, &[&str]); 4] = [
    ("icons", &["appIcon", "providerIcon"]),
    ("bars", &["singleBar", "doubleBar", "doublePercent", "doubleReset"]),
    (
        "text",
        &[
            "percent",
            "percentReset",
            "reset",
            "tokens",
            "cost",
            "liveTokenRate",
            "doubleInfo",
            "customText",
            "doubleCustomText",
        ],
    ),
    ("spacing", &["spacer", "separatorDot"]),
];

/// `TRAY_ICON_VARIANTS`
const TRAY_ICON_VARIANTS: [(&str, &str, &str); 2] =
    [("claude-brand", "Claude", "claude"), ("chatgpt", "ChatGPT", "codex")];

/// A text commit lands 300ms after the last keystroke (`textCommitTimer`).
const TEXT_COMMIT_MS: u64 = 300;
/// `Math.abs(dx) < 4`: a press becomes a drag after 4px.
const DRAG_THRESHOLD: f32 = 4.0;

/// Which setting a composer edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Surface {
    Tray,
    FloatingBubble,
    Notch,
}

impl Surface {
    fn id(self) -> &'static str {
        match self {
            Surface::Tray => "tray",
            Surface::FloatingBubble => "floatingBubble",
            Surface::Notch => "notch",
        }
    }

    /// `state.settings[layoutKey]`
    fn layout(self, m: &TokenMonitor) -> Value {
        match self {
            Surface::Tray => m.settings.window.tray_custom_layout.clone(),
            Surface::FloatingBubble => m.settings.floating_bubble.custom_layout.clone(),
            Surface::Notch => m.settings.notch.custom_layout.clone(),
        }
    }

    fn set_layout(self, m: &mut TokenMonitor, layout: Value) {
        let layout = layout_api::normalize_layout(Some(&layout));
        match self {
            Surface::Tray => m.settings.window.tray_custom_layout = layout,
            Surface::FloatingBubble => m.settings.floating_bubble.custom_layout = layout,
            Surface::Notch => m.settings.notch.custom_layout = layout,
        }
    }

    /// `isEditable`: the notch always; the others while their content is `custom`.
    fn editable(self, m: &TokenMonitor) -> bool {
        match self {
            Surface::Tray => m.settings.window.tray_content == "custom",
            Surface::FloatingBubble => m.settings.floating_bubble.content == "custom",
            Surface::Notch => true,
        }
    }

    /// `showProviderBadge` for the previews: the tray's badge setting.
    fn badge(self, m: &TokenMonitor) -> bool {
        self == Surface::Tray && m.settings.window.show_tray_provider_badge
    }
}

/// The per-surface composers.
#[derive(Default)]
struct Composers(HashMap<Surface, Entity<TrayComposer>>);
impl Global for Composers {}

impl TokenMonitor {
    /// The composer element for `surface` (`#trayComposer`,
    /// `#floatingBubbleComposer`, `#notchComposer`).
    pub(crate) fn render_tray_composer(&mut self, surface: Surface, cx: &mut Context<Self>) -> AnyElement {
        let monitor = cx.entity().downgrade();
        let composers = cx.default_global::<Composers>();
        let existing = composers.0.get(&surface).cloned();
        let entity = match existing {
            Some(e) => e,
            None => {
                let e = cx.new(|_| TrayComposer::new(monitor, surface));
                cx.default_global::<Composers>().0.insert(surface, e.clone());
                e
            }
        };
        entity.into_any_element()
    }
}

// ---------------------------------------------------------------------------
// The data the composer reads (`statsForTrayComposer`)
// ---------------------------------------------------------------------------

/// `trayComposerSampleStats().limits.providers`
fn sample_providers(now_ms: i64) -> Vec<LimitProvider> {
    let iso = |ms: i64| {
        chrono::DateTime::from_timestamp_millis(ms).map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    };
    let soon = iso(now_ms + (3 * 60 + 7) * 60 * 1000);
    let later = iso(now_ms + (6 * 24 * 60 + 2 * 60) * 60 * 1000);
    let provider = |id: &str, key: &str, email: &str, detail: &str, s: f64, w: f64| {
        json!({
            "provider": id, "status": "ok", "accountKey": key, "accountEmail": email, "sourceDetail": detail,
            "windows": [
                { "kind": "session", "label": "", "remainingPercent": s, "resetsAt": soon },
                { "kind": "weekly", "label": "", "remainingPercent": w, "resetsAt": later },
            ],
        })
    };
    [
        provider("codex", "preview-codex", "you@example.com", "app", 64.0, 42.0),
        provider("claude", "preview-claude", "work@example.com", "oauth", 78.0, 57.0),
    ]
    .iter()
    .filter_map(tm_core::limits::model::normalize_limit_provider)
    .collect()
}

/// `desktopSurfaceStats().limits.providers` (the displayed limits).
fn live_providers(m: &TokenMonitor) -> &[LimitProvider] {
    let limits = Some(m.displayed_limits()).filter(|l| !l.providers.is_empty()).unwrap_or(&m.limits.summary);
    &limits.providers
}

/// `statsForTrayComposer().limits`: live limits once one is usable.
fn composer_providers(m: &TokenMonitor, now_ms: i64) -> Vec<LimitProvider> {
    let live = live_providers(m);
    if live.iter().any(|p| p.status == tm_core::limits::model::LimitStatus::Ok && !p.stale) {
        live.to_vec()
    } else {
        sample_providers(now_ms)
    }
}

/// An image the strip shows, with its intrinsic size.
#[derive(Clone)]
struct Picture {
    image: Arc<Image>,
    width: f32,
    height: f32,
}

impl Picture {
    fn of(pixmap: &tiny_skia::Pixmap) -> Option<Picture> {
        let png = tray_image::png(pixmap)?;
        Some(Picture {
            image: Arc::new(Image::from_bytes(ImageFormat::Png, png)),
            width: pixmap.width() as f32,
            height: pixmap.height().max(1) as f32,
        })
    }

    /// The image at `height` px, at most `max_width` wide.
    fn element(&self, height: f32, max_width: f32) -> AnyElement {
        let mut w = self.width * height / self.height;
        let mut h = height;
        if w > max_width {
            h *= max_width / w;
            w = max_width;
        }
        img(self.image.clone()).w(px(w)).h(px(h)).flex_none().into_any_element()
    }
}

/// The resolve context every preview shares.
struct PreviewContext {
    providers: Vec<LimitProvider>,
    local: Vec<LimitProvider>,
    today: tm_core::usage::Period,
    month: tm_core::usage::Period,
    all_time: tm_core::usage::Period,
    live: layout_api::LiveRates,
    now_ms: i64,
    badge: bool,
}

impl PreviewContext {
    fn new(m: &TokenMonitor, surface: Surface, now_ms: i64) -> Self {
        PreviewContext {
            providers: composer_providers(m, now_ms),
            local: m.limits.summary.providers.clone(),
            today: m.summary.today.clone(),
            month: m.summary.month.clone(),
            all_time: m.summary.all_time.clone(),
            live: m.display_live_rates(now_ms),
            now_ms,
            badge: surface.badge(m),
        }
    }

    fn stats(&self) -> LayoutStats<'_> {
        LayoutStats { today: &self.today, month: &self.month, all_time: &self.all_time, providers: &self.providers }
    }

    fn with_options<R>(&self, f: impl FnOnce(&LayoutStats, &ResolveOptions) -> R) -> R {
        let has_mark = |id: &str| tray_image::has_mark(id);
        let mut keys = std::collections::BTreeMap::new();
        if let Some(key) = layout_api::active_codex_key(&self.local, &self.providers) {
            keys.insert("codex".to_string(), key);
        }
        let options = ResolveOptions {
            now_ms: self.now_ms,
            active_account_keys: keys,
            has_mark: &has_mark,
            live_rates: self.live,
            recent_provider: layout_api::pick_recent_usage_provider(
                &[&self.today, &self.month, &self.all_time],
                &crate::native::native_sessions::latest(),
            ),
        };
        f(&self.stats(), &options)
    }

    /// `renderTrayComposerItem(item, options)`: one item at 36px in the
    /// generated colours, marks inked with the text colour.
    fn item(&self, item: &Value, height: u32, spacer_guide: bool) -> Option<Picture> {
        let layout = json!({ "version": layout_api::VERSION, "items": [item] });
        let items = self.with_options(|stats, options| layout_api::resolve_layout(Some(&layout), stats, options));
        let colors = crate::floating_bubble::content::generated_colors();
        let compose = ComposeOptions {
            mark: MarkStyle { ink: Some(colors.text), halo: None },
            show_provider_badge: self.badge,
            spacer_guide,
        };
        Picture::of(&tray_compose::render_custom_layout(&items, height, &colors, &compose)?)
    }

    /// `trayComposerSourcePreview(source)`: a single bar at 32px.
    fn source(&self, source: &Value) -> Option<Picture> {
        let mut item = layout_api::create_item("singleBar", "preview");
        let mut row = item["rows"][0].clone();
        if let (Some(r), Some(s)) = (row.as_object_mut(), source.as_object()) {
            for (k, v) in s {
                r.insert(k.clone(), v.clone());
            }
        }
        item["rows"] = json!([row]);
        self.item(&item, 32, false)
    }
}

/// `trayComposerProviderIcon(provider)`: the mark inked in the text colour.
fn provider_icon(provider: &str) -> Option<Picture> {
    let id = if provider == "auto" { "app" } else { provider };
    let colors = crate::floating_bubble::content::generated_colors();
    let mut pixmap = tiny_skia::Pixmap::new(44, 44)?;
    if !tray_image::paint_mark(&mut pixmap, id, 0.0, 0.0, 44.0, MarkStyle { ink: Some(colors.text), halo: None }) {
        return None;
    }
    Picture::of(&pixmap)
}

/// `trayComposerProviderChoices(currentProviders, { includeAll })`
fn provider_choices(ctx: &PreviewContext, current: &[&str], include_all: bool) -> Vec<Choice> {
    let current: Vec<String> =
        current.iter().map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty() && p != "auto").collect();
    let available = layout_api::provider_options(&ctx.stats());
    let catalogue: Vec<(String, String)> = if include_all {
        // `TRAY_ICON_PROVIDERS`: known clients (+ their variants), then the
        // limit providers, the ids with tray artwork, once each.
        let mut list: Vec<(String, String)> = Vec::new();
        for c in tm_core::catalog::CLIENTS {
            list.push((c.id.to_string(), c.label.to_string()));
            for (id, label, after) in TRAY_ICON_VARIANTS {
                if after == c.id {
                    list.push((id.to_string(), label.to_string()));
                }
            }
        }
        for id in tm_core::limits::catalog::quota_provider_ids() {
            list.push((id.to_string(), tm_core::limits::catalog::provider_label(id).to_string()));
        }
        let mut seen = std::collections::HashSet::new();
        list.into_iter().filter(|(id, _)| tray_image::has_mark(id) && seen.insert(id.clone())).collect()
    } else {
        tm_core::limits::catalog::quota_provider_ids()
            .map(|id| (id.to_string(), tm_core::limits::catalog::provider_label(id).to_string()))
            .collect()
    };
    let mut out = vec![Choice {
        value: "auto".into(),
        label: t("trayComposer.provider.auto"),
        detail: Some(t("trayComposer.provider.autoDetail")),
        icon: provider_icon("auto"),
        ..Choice::default()
    }];
    for (id, label) in catalogue {
        let has = available.contains(&id);
        if !include_all && !has && !current.contains(&id) {
            continue;
        }
        out.push(Choice {
            icon: provider_icon(&id),
            detail: (!include_all && !has).then(|| t("trayComposer.provider.unavailable")),
            value: id,
            label: label.into(),
            ..Choice::default()
        });
    }
    out
}

/// `trayComposerAccountChoices(provider)`
fn account_choices(ctx: &PreviewContext, provider: &str) -> Vec<Choice> {
    let stats = ctx.stats();
    let raw: Vec<layout_api::AccountOption> = if provider == "auto" {
        tm_core::limits::catalog::quota_provider_ids().flat_map(|id| layout_api::account_options(&stats, id)).collect()
    } else {
        layout_api::account_options(&stats, provider)
    };
    raw.into_iter()
        .map(|a| {
            let label = tm_core::limits::catalog::provider_label(&a.provider);
            Choice {
                icon: provider_icon(&a.provider),
                detail: Some(if label.is_empty() { a.provider.clone() } else { label.to_string() }.into()),
                value: a.value,
                label: a.label.into(),
                ..Choice::default()
            }
        })
        .collect()
}

/// `trayComposerWindowLabel(entry)`
fn window_label(kind: &str, label: &str) -> SharedString {
    let kind = if kind.is_empty() { "other".to_string() } else { kind.to_lowercase() };
    let key = format!("trayComposer.window.{kind}");
    let translated = t(&key);
    let kind_label = if translated.as_ref() == key { t("trayComposer.window.primary") } else { translated };
    let raw = label.trim();
    let redundant = [kind.as_str(), "session", "daily", "weekly", "billing", "total"];
    if raw.is_empty() || redundant.contains(&raw.to_lowercase().as_str()) {
        kind_label
    } else {
        format!("{kind_label} · {raw}").into()
    }
}

/// `trayComposerWindowChoices(source)`
fn window_choices(ctx: &PreviewContext, source: &Value) -> Vec<Choice> {
    let entries = ctx.with_options(|stats, options| layout_api::source_window_options(stats, source, options));
    let with = |w: &str| {
        let mut s = source.clone();
        s["window"] = json!(w);
        s
    };
    if entries.is_empty() {
        return vec![Choice {
            value: "primary".into(),
            label: t("trayComposer.window.primary"),
            preview: ctx.source(&with("primary")),
            ..Choice::default()
        }];
    }
    entries
        .into_iter()
        .map(|e| Choice {
            label: window_label(&e.kind, &e.label),
            preview: ctx.source(&with(&e.value)),
            credits: e.credits,
            value: e.value,
            ..Choice::default()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The editor's fields (`renderItemPopover`)
// ---------------------------------------------------------------------------

/// `(item, value) → patched item`
type Apply = Rc<dyn Fn(&Value, &str) -> Value>;

#[derive(Clone, Default)]
struct Choice {
    value: String,
    label: SharedString,
    detail: Option<SharedString>,
    icon: Option<Picture>,
    preview: Option<Picture>,
    disabled: bool,
    credits: bool,
}

#[derive(Clone)]
enum Field {
    Picker { key: String, label: SharedString, choices: Vec<Choice>, current: String, apply: Apply },
    Text { key: String, label: SharedString, value: String, apply: Apply },
    Section { title: Option<SharedString>, fields: Vec<Field> },
}

fn s(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// `styleTitle(style)`
fn style_title(style: &str) -> SharedString {
    t(&format!("trayComposer.style.{style}"))
}

fn has_rows(item: &Value) -> bool {
    item.get("rows").is_some_and(Value::is_array)
}

/// `sourceForItem(item, rowIndex)`
fn source_for(item: &Value, row: usize) -> Value {
    if has_rows(item) {
        item["rows"].get(row).cloned().unwrap_or(json!({}))
    } else {
        item.get("source").cloned().unwrap_or(json!({}))
    }
}

fn merge(base: &Value, patch: &Value) -> Value {
    let mut out = base.as_object().cloned().unwrap_or_default();
    if let Some(p) = patch.as_object() {
        for (k, v) in p {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// `sourcePatch(item, rowIndex, patch)`
fn source_patch(item: &Value, row: usize, patch: &Value) -> Value {
    if has_rows(item) {
        let rows: Vec<Value> = item["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(i, r)| if i == row { merge(r, patch) } else { r.clone() })
            .collect();
        merge(item, &json!({ "rows": rows }))
    } else {
        merge(item, &json!({ "source": merge(item.get("source").unwrap_or(&json!({})), patch) }))
    }
}

/// `periodItemPatch` / `usageScopePatch` / `costDisplayPatch`
fn row_or_item_patch(item: &Value, row: usize, patch: &Value) -> Value {
    if has_rows(item) { source_patch(item, row, patch) } else { merge(item, patch) }
}

fn choice(value: &str, label: SharedString) -> Choice {
    Choice { value: value.into(), label, ..Choice::default() }
}

fn picker(key: &str, label: SharedString, choices: Vec<Choice>, current: &str, apply: Apply) -> Field {
    Field::Picker { key: key.into(), label, choices, current: current.into(), apply }
}

/// `textMetricChoices()`
fn text_metric_choices() -> Vec<Choice> {
    ["percent", "percentReset", "reset", "tokens", "cost", "liveTokenRate"]
        .iter()
        .map(|m| choice(m, style_title(m)))
        .collect()
}

fn period_choices() -> Vec<Choice> {
    vec![
        choice("today", t("trayComposer.period.today")),
        choice("month", t("trayComposer.period.month")),
        choice("allTime", t("trayComposer.period.allTime")),
    ]
}

/// `liveTokenRateEditor(item, rowIndex)`
fn live_rate_fields(item: &Value, row: usize, key: &str) -> Vec<Field> {
    let source = if has_rows(item) { source_for(item, row) } else { item.clone() };
    let patch = move |item: &Value, changes: Value| {
        if has_rows(item) { source_patch(item, row, &changes) } else { merge(item, &changes) }
    };
    vec![
        picker(
            &format!("{key}-rate-mode"),
            t("trayComposer.rateMode"),
            vec![choice("speed", t("trayComposer.rateMode.speed")), choice("burn", t("trayComposer.rateMode.burn"))],
            &s(&source, "rateMode"),
            Rc::new(move |item, v| patch(item, json!({ "rateMode": v }))),
        ),
        picker(
            &format!("{key}-rate-scope"),
            t("trayComposer.rateScope"),
            vec![choice("all", t("trayComposer.rateScope.all")), choice("device", t("trayComposer.rateScope.device"))],
            &s(&source, "rateScope"),
            Rc::new(move |item, v| patch(item, json!({ "rateScope": v }))),
        ),
    ]
}

/// `costDisplayEditors(item, rowIndex)`
fn cost_fields(item: &Value, row: usize, key: &str) -> Vec<Field> {
    let source = if has_rows(item) { source_for(item, row) } else { item.clone() };
    let mut decimals = vec![choice("auto", t("trayComposer.costDecimals.auto"))];
    decimals.extend((0..=4).map(|d| choice(&d.to_string(), d.to_string().into())));
    vec![
        picker(
            &format!("{key}-cost-format"),
            t("trayComposer.costFormat"),
            vec![
                choice("compact", t("trayComposer.costFormat.compact")),
                choice("full", t("trayComposer.costFormat.full")),
            ],
            &s(&source, "costFormat"),
            Rc::new(move |item, v| row_or_item_patch(item, row, &json!({ "costFormat": v }))),
        ),
        picker(
            &format!("{key}-cost-decimals"),
            t("trayComposer.costDecimals"),
            decimals,
            &s(&source, "costDecimals"),
            Rc::new(move |item, v| {
                let value = if v == "auto" { json!("auto") } else { json!(v.parse::<i64>().unwrap_or(2)) };
                row_or_item_patch(item, row, &json!({ "costDecimals": value }))
            }),
        ),
    ]
}

/// `usageScopeEditor(item, rowIndex)`
fn usage_scope_field(item: &Value, row: usize, key: &str) -> Field {
    let source = if has_rows(item) { source_for(item, row) } else { item.clone() };
    picker(
        &format!("{key}-usage-scope"),
        t("trayComposer.usageScope"),
        vec![choice("all", t("trayComposer.usageScope.all")), choice("recent", t("trayComposer.usageScope.recent"))],
        &s(&source, "usageScope"),
        Rc::new(move |item, v| row_or_item_patch(item, row, &json!({ "usageScope": v }))),
    )
}

#[derive(Default, Clone, Copy)]
struct SourceOptions {
    include_metric: bool,
    include_all_providers: bool,
    include_auto_condition: bool,
    exclude_account: bool,
    exclude_window: bool,
    include_credits_display: bool,
    exclude_value: bool,
}

/// `sourceEditor(item, rowIndex, title, options)`
fn source_fields(
    ctx: &PreviewContext,
    item: &Value,
    row: usize,
    title: Option<SharedString>,
    o: SourceOptions,
) -> Field {
    let source = source_for(item, row);
    let key = format!("row{row}");
    let mut fields = Vec::new();
    let metric = if o.include_metric { s(&source, "metric") } else { s(item, "metric") };
    if o.include_metric {
        let previous = metric.clone();
        let decimals_unset = source.get("costDecimals").is_none_or(Value::is_null);
        fields.push(picker(
            &format!("{key}-metric"),
            t("trayComposer.textMetric"),
            text_metric_choices(),
            &metric,
            Rc::new(move |item, v| {
                let mut patch = json!({ "metric": v });
                if v == "cost" && previous != "cost" && decimals_unset {
                    patch["costDecimals"] = json!("auto");
                }
                source_patch(item, row, &patch)
            }),
        ));
    }
    if metric == "liveTokenRate" {
        fields.extend(live_rate_fields(item, row, &key));
        return Field::Section { title, fields };
    }
    if metric == "tokens" || metric == "cost" {
        let current_period = if has_rows(item) { s(&source, "period") } else { s(item, "period") };
        fields.push(usage_scope_field(item, row, &key));
        fields.push(picker(
            &format!("{key}-period"),
            t("trayComposer.period"),
            period_choices(),
            &current_period,
            Rc::new(move |item, v| row_or_item_patch(item, row, &json!({ "period": v }))),
        ));
        if metric == "cost" {
            fields.extend(cost_fields(item, row, &key));
        }
        return Field::Section { title, fields };
    }
    let provider = s(&source, "provider");
    let mut providers = provider_choices(ctx, &[provider.as_str()], o.include_all_providers);
    if o.include_auto_condition {
        for c in providers.iter_mut().filter(|c| c.value == "auto") {
            c.detail = Some(t("trayComposer.provider.autoConfigDetail"));
        }
    }
    fields.push(picker(
        &format!("{key}-provider"),
        t("trayComposer.provider"),
        providers,
        &provider,
        Rc::new(move |item, v| {
            source_patch(
                item,
                row,
                &json!({ "provider": v, "accountMode": "lowest", "accountKey": "", "window": "primary" }),
            )
        }),
    ));
    if o.include_auto_condition && provider == "auto" {
        let modes = ["lowestLimit", "recent", "tokens", "cost"]
            .iter()
            .map(|m| choice(m, t(&format!("trayComposer.icon.auto.{m}"))))
            .collect();
        fields.push(picker(
            "auto-mode",
            t("trayComposer.icon.auto"),
            modes,
            &s(item, "autoMode"),
            Rc::new(|item, v| merge(item, &json!({ "autoMode": v }))),
        ));
        let auto_mode = s(item, "autoMode");
        if auto_mode == "tokens" || auto_mode == "cost" {
            fields.push(picker(
                "auto-period",
                t("trayComposer.period"),
                period_choices(),
                &s(item, "period"),
                Rc::new(|item, v| merge(item, &json!({ "period": v }))),
            ));
        }
    }
    let include_account = !o.exclude_account;
    let accounts = if include_account && provider != "auto" { account_choices(ctx, &provider) } else { Vec::new() };
    let account_mode = s(&source, "accountMode");
    if include_account && provider != "auto" && (accounts.len() > 1 || account_mode != "lowest") {
        let accounts_for_mode = accounts.clone();
        let current_key = s(&source, "accountKey");
        let current_window = s(&source, "window");
        fields.push(picker(
            &format!("{key}-account-mode"),
            t("trayComposer.account"),
            vec![
                choice("lowest", t("trayComposer.account.lowest")),
                choice("active", t("trayComposer.account.active")),
                choice("specific", t("trayComposer.account.specific")),
            ],
            &account_mode,
            Rc::new(move |item, mode| {
                // `accountModeSourcePatch(source, accounts, accountMode)`
                let patch = if mode != "specific" {
                    json!({ "accountMode": mode, "accountKey": "", "window": current_window })
                } else {
                    let key = accounts_for_mode
                        .iter()
                        .find(|a| a.value == current_key)
                        .or_else(|| accounts_for_mode.iter().find(|a| !a.disabled))
                        .map(|a| a.value.clone())
                        .unwrap_or_default();
                    json!({ "accountMode": mode, "accountKey": key, "window": "primary" })
                };
                source_patch(item, row, &patch)
            }),
        ));
    }
    if include_account && account_mode == "specific" {
        let account_key = s(&source, "accountKey");
        let mut options = accounts.clone();
        if !accounts.iter().any(|a| a.value == account_key) {
            options.insert(
                0,
                Choice {
                    value: account_key.clone(),
                    label: t("trayComposer.account.none"),
                    disabled: true,
                    ..Choice::default()
                },
            );
        }
        fields.push(picker(
            &format!("{key}-account"),
            t("trayComposer.account.specificLabel"),
            options,
            &account_key,
            Rc::new(move |item, v| source_patch(item, row, &json!({ "accountKey": v, "window": "primary" }))),
        ));
    }
    let mut selected_credits = false;
    if !o.exclude_window {
        let windows = window_choices(ctx, &source);
        let current = s(&source, "window");
        selected_credits = windows.iter().find(|w| w.value == current).or(windows.first()).is_some_and(|w| w.credits);
        fields.push(picker(
            &format!("{key}-window"),
            t("trayComposer.window"),
            windows,
            &current,
            Rc::new(move |item, v| source_patch(item, row, &json!({ "window": v }))),
        ));
        if o.include_credits_display && selected_credits {
            let current = if s(&source, "creditsDisplay") == "percent" { "percent" } else { "balance" };
            fields.push(picker(
                &format!("{key}-credits"),
                t("trayComposer.creditsDisplay"),
                vec![
                    choice("balance", t("trayComposer.creditsDisplay.balance")),
                    Choice {
                        detail: Some(t("trayComposer.creditsDisplay.percentDetail")),
                        ..choice("percent", t("trayComposer.creditsDisplay.percent"))
                    },
                ],
                current,
                Rc::new(move |item, v| source_patch(item, row, &json!({ "creditsDisplay": v }))),
            ));
        }
    }
    let balance_amount = o.include_credits_display && selected_credits && s(&source, "creditsDisplay") != "percent";
    if !o.exclude_value && !balance_amount {
        fields.push(picker(
            &format!("{key}-value"),
            t("trayComposer.value"),
            vec![choice("remaining", t("trayComposer.value.remaining")), choice("used", t("trayComposer.value.used"))],
            &s(&source, "valueMode"),
            Rc::new(move |item, v| source_patch(item, row, &json!({ "valueMode": v }))),
        ));
    }
    Field::Section { title, fields }
}

/// `barIconEditor(item)`
fn bar_icon_field(item: &Value) -> Field {
    let rows: Vec<Value> = item["rows"].as_array().cloned().unwrap_or_default();
    let row_choice = |index: usize| {
        let provider = s(rows.get(index).unwrap_or(&json!({})), "provider");
        Choice {
            value: if index == 0 { "first" } else { "second" }.into(),
            label: if rows.len() == 1 {
                t("trayComposer.icon.provider")
            } else {
                t_with("trayComposer.icon.row", &[("number", &(index + 1).to_string())])
            },
            icon: if provider == "auto" { None } else { provider_icon(&provider) },
            ..Choice::default()
        }
    };
    let mut choices =
        vec![Choice { icon: provider_icon("auto"), ..choice("app", t("trayComposer.icon.app")) }, row_choice(0)];
    if rows.len() > 1 {
        choices.push(row_choice(1));
    }
    choices.push(choice("none", t("trayComposer.icon.none")));
    picker(
        "icon",
        t("trayComposer.icon"),
        choices,
        &s(item, "icon"),
        Rc::new(|item, v| merge(item, &json!({ "icon": v }))),
    )
}

/// `fontStyleEditor(item)`: each typeface previewed on the item itself.
fn font_style_field(ctx: &PreviewContext, item: &Value) -> Field {
    let choices = ["normal", "condensed", "menubar", "compactMono"]
        .iter()
        .map(|f| Choice {
            preview: ctx.item(&merge(item, &json!({ "fontStyle": f })), 36, false),
            ..choice(f, t(&format!("trayComposer.fontStyle.{f}")))
        })
        .collect();
    picker(
        "font-style",
        t("trayComposer.fontStyle"),
        choices,
        &s(item, "fontStyle"),
        Rc::new(|item, v| merge(item, &json!({ "fontStyle": v }))),
    )
}

fn alignment_field(item: &Value) -> Field {
    picker(
        "alignment",
        t("trayComposer.alignment"),
        vec![choice("left", t("trayComposer.alignment.left")), choice("right", t("trayComposer.alignment.right"))],
        &s(item, "alignment"),
        Rc::new(|item, v| merge(item, &json!({ "alignment": v, "alignmentCustomized": true }))),
    )
}

/// `customTextEditor(item)`
fn custom_text_fields(item: &Value) -> Vec<Field> {
    if s(item, "type") == "stack" {
        let lines: Vec<String> =
            item["lines"].as_array().into_iter().flatten().map(|l| l.as_str().unwrap_or("").to_string()).collect();
        return (0..2)
            .map(|index| Field::Text {
                key: format!("line{index}"),
                label: t(if index == 0 { "trayComposer.customText.top" } else { "trayComposer.customText.bottom" }),
                value: lines.get(index).cloned().unwrap_or_default(),
                apply: Rc::new(move |item, v| {
                    let mut lines: Vec<Value> =
                        item["lines"].as_array().cloned().unwrap_or_else(|| vec![json!(""), json!("")]);
                    while lines.len() < 2 {
                        lines.push(json!(""));
                    }
                    lines[index] = json!(v);
                    merge(item, &json!({ "lines": lines }))
                }),
            })
            .collect();
    }
    vec![Field::Text {
        key: "text".into(),
        label: t("trayComposer.customText.single"),
        value: s(item, "text"),
        apply: Rc::new(|item, v| merge(item, &json!({ "text": v }))),
    }]
}

/// `renderItemPopover(id)`'s fields.
fn editor_fields(ctx: &PreviewContext, item: &Value) -> Vec<Field> {
    let kind = s(item, "type");
    let metric = s(item, "metric");
    let mut fields = Vec::new();
    if kind == "icon" {
        fields.push(picker(
            "icon-type",
            t("trayComposer.icon"),
            vec![
                Choice { icon: provider_icon("auto"), ..choice("app", t("trayComposer.icon.app")) },
                choice("provider", t("trayComposer.icon.provider")),
            ],
            &s(item, "icon"),
            Rc::new(|item, v| {
                let provider = if v == "app" { "auto".to_string() } else { s(&item["source"], "provider") };
                merge(
                    item,
                    &json!({
                        "icon": v,
                        "style": if v == "app" { "appIcon" } else { "providerIcon" },
                        "source": merge(&item["source"], &json!({ "provider": provider })),
                    }),
                )
            }),
        ));
        if s(item, "icon") == "provider" {
            fields.push(source_fields(
                ctx,
                item,
                0,
                None,
                SourceOptions {
                    exclude_account: true,
                    include_all_providers: true,
                    include_auto_condition: true,
                    exclude_value: true,
                    exclude_window: true,
                    ..SourceOptions::default()
                },
            ));
        }
    } else if metric == "custom" {
        fields.extend(custom_text_fields(item));
        fields.push(font_style_field(ctx, item));
        if kind == "stack" {
            fields.push(alignment_field(item));
        }
    } else if kind == "bars" || kind == "stack" {
        fields.push(bar_icon_field(item));
        if kind == "stack" {
            if metric != "mixed" {
                fields.push(picker(
                    "stack-metric",
                    t("trayComposer.stackMetric"),
                    vec![choice("percent", style_title("doublePercent")), choice("reset", style_title("doubleReset"))],
                    &metric,
                    Rc::new(|item, v| {
                        merge(
                            item,
                            &json!({
                                "metric": v,
                                "style": if v == "reset" { "doubleReset" } else { "doublePercent" },
                                "alignment": if v == "reset" { "left" } else { "right" },
                                "alignmentCustomized": false,
                            }),
                        )
                    }),
                ));
            }
            fields.push(font_style_field(ctx, item));
            fields.push(alignment_field(item));
        }
        let rows = item["rows"].as_array().map_or(0, Vec::len);
        for index in 0..rows {
            let row_metric = s(&source_for(item, index), "metric");
            let percentish = metric == "percent" || row_metric == "percent" || row_metric == "percentReset";
            let title = if kind == "bars" && rows == 1 {
                t("trayComposer.bar")
            } else if kind == "bars" {
                t_with("trayComposer.barNumber", &[("number", &(index + 1).to_string())])
            } else {
                t_with("trayComposer.valueNumber", &[("number", &(index + 1).to_string())])
            };
            fields.push(source_fields(
                ctx,
                item,
                index,
                Some(title),
                SourceOptions {
                    include_metric: metric == "mixed",
                    include_credits_display: percentish,
                    exclude_value: !(kind == "bars" || percentish),
                    ..SourceOptions::default()
                },
            ));
        }
    } else if kind == "spacer" {
        fields.push(picker(
            "spacer-variant",
            t("trayComposer.spacer.variant"),
            vec![choice("space", style_title("spacer")), choice("dot", style_title("separatorDot"))],
            &s(item, "variant"),
            Rc::new(|item, v| {
                merge(item, &json!({ "variant": v, "style": if v == "dot" { "separatorDot" } else { "spacer" } }))
            }),
        ));
        fields.push(picker(
            "spacer-size",
            t("trayComposer.spacer.size"),
            ["narrow", "regular", "wide"].iter().map(|v| choice(v, t(&format!("trayComposer.spacer.{v}")))).collect(),
            &s(item, "size"),
            Rc::new(|item, v| merge(item, &json!({ "size": v }))),
        ));
    } else {
        let mut metrics = text_metric_choices();
        if metric == "account" {
            metrics.push(choice("account", style_title("account")));
        }
        fields.push(picker(
            "text-metric",
            t("trayComposer.textMetric"),
            metrics,
            &metric,
            Rc::new(|item, v| merge(item, &json!({ "metric": v, "style": v }))),
        ));
        fields.push(font_style_field(ctx, item));
        if metric == "liveTokenRate" {
            fields.extend(live_rate_fields(item, 0, "text"));
        } else if metric == "tokens" || metric == "cost" {
            fields.push(usage_scope_field(item, 0, "text"));
            fields.push(picker(
                "text-period",
                t("trayComposer.period"),
                period_choices(),
                &s(item, "period"),
                Rc::new(|item, v| merge(item, &json!({ "period": v }))),
            ));
            if metric == "cost" {
                fields.extend(cost_fields(item, 0, "text"));
            }
        } else {
            let percentish = metric == "percent" || metric == "percentReset";
            fields.push(source_fields(
                ctx,
                item,
                0,
                None,
                SourceOptions {
                    include_credits_display: percentish,
                    exclude_value: !percentish,
                    ..SourceOptions::default()
                },
            ));
        }
    }
    fields
}

// ---------------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
enum Popover {
    Add,
    Item(String),
}

struct Drag {
    id: String,
    start_x: f32,
    dx: f32,
    started: bool,
    /// Each item's width, in order, when the press began.
    widths: Vec<f32>,
    source: usize,
    target: usize,
}

pub struct TrayComposer {
    monitor: WeakEntity<TokenMonitor>,
    surface: Surface,
    selected: String,
    popover: Option<Popover>,
    /// The open picker's field key.
    picker: Option<String>,
    picker_search: Option<Entity<InputState>>,
    drag: Option<Drag>,
    /// `suppressClick`: the press that ended a drag is not a click.
    suppress_click: bool,
    /// The last press outside the item editor while its picker was open.
    editor_left_at: Option<Point<Pixels>>,
    inputs: HashMap<String, Entity<InputState>>,
    focus: HashMap<String, FocusHandle>,
    text_commit: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

const GAP: f32 = 0.5;

impl TrayComposer {
    fn new(monitor: WeakEntity<TokenMonitor>, surface: Surface) -> Self {
        TrayComposer {
            monitor,
            surface,
            selected: String::new(),
            popover: None,
            picker: None,
            picker_search: None,
            drag: None,
            suppress_click: false,
            editor_left_at: None,
            inputs: HashMap::new(),
            focus: HashMap::new(),
            text_commit: None,
            _subscriptions: Vec::new(),
        }
    }

    fn layout(&self, cx: &App) -> Value {
        self.monitor
            .upgrade()
            .map(|m| layout_api::normalize_layout(Some(&self.surface.layout(m.read(cx)))))
            .unwrap_or_else(|| json!({ "version": layout_api::VERSION, "items": [] }))
    }

    /// `emit(nextLayout, commit)` → `onLayoutChange`.
    fn emit(&mut self, next: Value, commit: bool, cx: &mut Context<Self>) {
        let surface = self.surface;
        if let Some(m) = self.monitor.upgrade() {
            m.update(cx, |m, cx| {
                surface.set_layout(m, next);
                if commit {
                    m.save_settings();
                }
                cx.notify();
            });
        }
        cx.notify();
    }

    fn update_item(&mut self, id: &str, patched: Value, cx: &mut Context<Self>) {
        let next = layout_api::replace_item(&self.layout(cx), id, &patched);
        self.emit(next, true, cx);
    }

    fn close_popover(&mut self, cx: &mut Context<Self>) {
        if matches!(self.popover, Some(Popover::Item(_))) {
            self.selected.clear();
        }
        self.popover = None;
        self.picker = None;
        self.picker_search = None;
        self.inputs.clear();
        self._subscriptions.clear();
        if self.text_commit.take().is_some() {
            let layout = self.layout(cx);
            self.emit(layout, true, cx);
        }
        cx.notify();
    }

    /// `activateTrayComposer(surface)`
    fn customize(&mut self, cx: &mut Context<Self>) {
        let surface = self.surface;
        if let Some(m) = self.monitor.upgrade() {
            m.update(cx, |m, cx| {
                match surface {
                    Surface::Tray => m.settings.window.tray_content = "custom".into(),
                    Surface::FloatingBubble => m.settings.floating_bubble.content = "custom".into(),
                    Surface::Notch => {}
                }
                m.save_settings();
                cx.notify();
            });
        }
        cx.notify();
    }

    /// `queueTextItemUpdate` / `commitTextItemUpdate`
    fn text_changed(&mut self, id: String, apply: Apply, value: String, commit: bool, cx: &mut Context<Self>) {
        let layout = self.layout(cx);
        let Some(item) = layout["items"].as_array().and_then(|i| i.iter().find(|i| s(i, "id") == id)).cloned() else {
            return;
        };
        let next = layout_api::replace_item(&layout, &id, &apply(&item, &value));
        self.emit(next, commit, cx);
        if commit {
            self.text_commit = None;
            return;
        }
        self.text_commit = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(TEXT_COMMIT_MS)).await;
            this.update(cx, |this, cx| {
                this.text_commit = None;
                let layout = this.layout(cx);
                this.emit(layout, true, cx);
            })
            .ok();
        }));
    }

    fn input_for(
        &mut self,
        id: &str,
        key: &str,
        value: &str,
        apply: Apply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let slot = format!("{id}:{key}");
        if let Some(input) = self.inputs.get(&slot) {
            return input.clone();
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("trayComposer.customText.placeholder"))
                .default_value(value.to_string())
        });
        let item_id = id.to_string();
        let sub = cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, window, cx| {
            let commit = match event {
                InputEvent::Change => false,
                InputEvent::PressEnter { .. } => {
                    window.blur(cx);
                    true
                }
                InputEvent::Blur => true,
                InputEvent::Focus => return,
            };
            // `maxLength = 40`
            let value: String = input.read(cx).value().chars().take(40).collect();
            this.text_changed(item_id.clone(), apply.clone(), value, commit, cx);
        });
        self._subscriptions.push(sub);
        self.inputs.insert(slot, input.clone());
        input
    }

    fn focus_handle(&mut self, id: &str, cx: &mut Context<Self>) -> FocusHandle {
        self.focus.entry(id.to_string()).or_insert_with(|| cx.focus_handle()).clone()
    }

    /// `moveDrag`: the target slot from the dragged item's centre.
    fn drag_target(drag: &Drag) -> usize {
        let lefts: Vec<f32> = drag
            .widths
            .iter()
            .scan(0.0, |x, w| {
                let left = *x;
                *x += w + GAP;
                Some(left)
            })
            .collect();
        let center = lefts[drag.source] + drag.widths[drag.source] / 2.0 + drag.dx;
        let mut target = 0;
        for (i, (left, width)) in lefts.iter().zip(&drag.widths).enumerate() {
            if i != drag.source && center > left + width / 2.0 {
                target += 1;
            }
        }
        target.min(drag.widths.len().saturating_sub(1))
    }

    /// `updateDragSpacing`: how far item `index` shifts while dragging.
    fn drag_shift(&self, index: usize) -> f32 {
        let Some(d) = self.drag.as_ref().filter(|d| d.started) else { return 0.0 };
        if index == d.source {
            return d.dx;
        }
        let shift = d.widths[d.source] + GAP;
        if d.source < d.target && index > d.source && index <= d.target {
            -shift
        } else if d.target < d.source && index >= d.target && index < d.source {
            shift
        } else {
            0.0
        }
    }

    fn end_drag(&mut self, commit: bool, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        if drag.started && commit {
            let next = layout_api::move_item(&self.layout(cx), &drag.id, drag.target);
            self.emit(next, true, cx);
            self.suppress_click = true;
        }
        cx.notify();
    }
}

/// Item display widths at the strip's 18px preview height.
const ITEM_HEIGHT: f32 = 18.0;

fn popover_frame(id: &'static str, width: f32) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .w(px(width))
        .max_h(px(520.))
        .overflow_y_scroll()
        .p(px(9.))
        .flex()
        .flex_col()
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.22))
        .rounded(px(12.))
        // No backdrop blur behind a GPUI overlay: keep the panel readable.
        .bg(alpha(theme::panel_rgb(), 0.99))
        .shadow_lg()
        .text_color(theme::text())
        .text_size(theme::ts(10.5))
}

fn popover_head(title: SharedString, cx: &mut Context<TrayComposer>) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .pb(px(6.))
        .child(div().font_weight(FontWeight::SEMIBOLD).text_size(theme::ts(11.)).truncate().child(title))
        .child(
            div()
                .id("tray-composer-close")
                .test_support()
                .px(px(6.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_color(theme::muted())
                .hover(|s| s.text_color(theme::text()).bg(alpha(theme::overlay_rgb(), 0.07)))
                .child("×")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_popover(cx))),
        )
}

fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    danger: bool,
) -> impl StatefulInteractiveElement + IntoElement {
    div()
        .id(id)
        .test_support()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .min_h(px(29.))
        .px(px(7.))
        .border_1()
        .border_color(theme::line())
        .rounded(px(7.))
        .bg(alpha(theme::overlay_rgb(), 0.04))
        .text_size(theme::ts(9.))
        .cursor_pointer()
        .when(danger, |el| el.text_color(theme::red()))
        .hover(|s| s.border_color(alpha(theme::accent_rgb(), 0.45)).bg(alpha(theme::accent_rgb(), 0.07)))
        .child(label.into())
}

impl Render for TrayComposer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(monitor) = self.monitor.upgrade() else { return div().into_any_element() };
        let now = chrono::Utc::now().timestamp_millis();
        let surface = self.surface;
        // Everything that reads the monitor, before building elements.
        let (editable, layout, ctx, live_preview) = {
            let m = monitor.read(cx);
            let editable = surface.editable(m);
            let layout = layout_api::normalize_layout(Some(&surface.layout(m)));
            let ctx = PreviewContext::new(m, surface, now);
            let live_preview = (!editable).then(|| live_preview(m, surface, now));
            (editable, layout, ctx, live_preview)
        };
        let items: Vec<Value> = layout["items"].as_array().cloned().unwrap_or_default();
        if self
            .popover
            .as_ref()
            .is_some_and(|p| matches!(p, Popover::Item(id) if !items.iter().any(|i| s(i, "id") == *id)))
        {
            self.popover = None;
        }

        // `.tray-composer-heading`
        let heading = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .min_h(px(22.))
            .text_size(theme::ts(11.))
            .child(div().child(t("trayComposer.preview")))
            .child(if editable {
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::ts(9.))
                    .text_color(theme::muted())
                    .child(t("trayComposer.dragHint"))
                    .into_any_element()
            } else {
                div()
                    .id(SharedString::from(format!("tray-composer-customize-{}", surface.id())))
                    .test_support()
                    .flex_none()
                    .min_h(px(22.))
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .border_1()
                    .border_color(theme::line())
                    .rounded(px(6.))
                    .bg(alpha(theme::overlay_rgb(), 0.045))
                    .text_size(theme::ts(10.))
                    .cursor_pointer()
                    .hover(|s| s.border_color(alpha(theme::accent_rgb(), 0.5)).text_color(theme::accent()))
                    .child(t("settings.tray.custom"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.customize(cx)))
                    .into_any_element()
            });

        // The strip.
        let bubble_preview = surface == Surface::FloatingBubble && !editable;
        let mut strip = div()
            .id(SharedString::from(format!("tray-composer-strip-{}", surface.id())))
            .flex()
            .items_center()
            .gap(px(5.))
            .min_w_0()
            .min_h(px(36.))
            .px(px(5.))
            .py(px(3.))
            .overflow_hidden();
        strip = if bubble_preview {
            strip.justify_center().min_h(px(42.))
        } else {
            strip.border_1().border_color(theme::line()).rounded(px(9.)).bg(alpha(theme::sunken_rgb(), 0.72))
        };
        let mut row = div().flex().flex_1().items_center().gap(px(GAP)).min_w_0().overflow_hidden();
        if let Some(preview) = live_preview {
            row = row.child(preview.element(surface));
        } else if items.is_empty() {
            row = row.child(
                div()
                    .px(px(4.))
                    .truncate()
                    .text_size(theme::ts(10.))
                    .text_color(theme::muted())
                    .child(t("trayComposer.empty")),
            );
        } else {
            let pictures: Vec<Option<Picture>> = items.iter().map(|i| ctx.item(i, 36, false)).collect();
            let widths: Vec<f32> = pictures
                .iter()
                .zip(&items)
                .map(|(p, i)| {
                    let w = p.as_ref().map_or(ITEM_HEIGHT, |p| (p.width * ITEM_HEIGHT / p.height).min(108.0));
                    if s(i, "type") == "spacer" { w.max(6.0) } else { w }
                })
                .collect();
            for (index, (item, picture)) in items.iter().zip(pictures).enumerate() {
                let id = s(item, "id");
                let selected = self.selected == id;
                let dragging = self.drag.as_ref().is_some_and(|d| d.started && d.source == index);
                let drag_active = self.drag.as_ref().is_some_and(|d| d.started);
                let focus = self.focus_handle(&id, cx);
                let shift = self.drag_shift(index);
                let widths_for_drag = widths.clone();
                let press_id = id.clone();
                let click_id = id.clone();
                let key_id = id.clone();
                let el = div()
                    .id(SharedString::from(format!("tray-composer-item-{}-{id}", surface.id())))
                    .test_support()
                    .track_focus(&focus)
                    .relative()
                    .left(px(shift))
                    .flex_none()
                    .h(px(22.))
                    .py(px(2.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .cursor(if dragging { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
                    .when(s(item, "type") == "spacer", |el| el.min_w(px(6.)))
                    .when(drag_active && !dragging, |el| el.opacity(0.78))
                    .map(|el| {
                        if dragging {
                            el.bg(alpha(theme::panel_rgb(), 0.96))
                                .border_1()
                                .border_color(alpha(theme::accent_rgb(), 0.62))
                        } else if selected {
                            el.bg(alpha(theme::accent_rgb(), 0.1))
                                .border_1()
                                .border_color(alpha(theme::accent_rgb(), 0.5))
                        } else {
                            el.hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.055)))
                        }
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            this.drag = Some(Drag {
                                id: press_id.clone(),
                                start_x: f32::from(e.position.x),
                                dx: 0.0,
                                started: false,
                                widths: widths_for_drag.clone(),
                                source: index,
                                target: index,
                            });
                            cx.notify();
                        }),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if std::mem::take(&mut this.suppress_click) {
                            return;
                        }
                        // `openItemPopover(id)`
                        this.selected = click_id.clone();
                        this.inputs.clear();
                        this._subscriptions.clear();
                        this.picker = None;
                        this.popover = Some(Popover::Item(click_id.clone()));
                        if let Some(f) = this.focus.get(&click_id) {
                            window.focus(f, cx);
                        }
                        cx.notify();
                    }))
                    .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                        // `moveTrayLayoutItemByKey`
                        let left = match e.keystroke.key.as_str() {
                            "left" => true,
                            "right" => false,
                            _ => return,
                        };
                        if let Some(next) = layout_api::move_item_by_key(&this.layout(cx), &key_id, left) {
                            this.emit(next, true, cx);
                            if let Some(f) = this.focus.get(&key_id) {
                                window.focus(f, cx);
                            }
                            cx.stop_propagation();
                        }
                    }))
                    .children(picture.map(|p| p.element(ITEM_HEIGHT, 108.0)));
                row = row.child(el);
            }
        }
        let strip = strip
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                let Some(drag) = this.drag.as_mut() else { return };
                if e.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let dx = f32::from(e.position.x) - drag.start_x;
                if !drag.started && dx.abs() < DRAG_THRESHOLD {
                    return;
                }
                drag.started = true;
                drag.dx = dx;
                drag.target = TrayComposer::drag_target(drag);
                cx.notify();
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_drag(true, cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_drag(true, cx)))
            .child(row);
        let add = editable.then(|| {
            div()
                .id(SharedString::from(format!("tray-composer-add-{}", surface.id())))
                .test_support()
                .flex_none()
                .size(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(theme::line())
                .rounded(px(7.))
                .bg(alpha(theme::overlay_rgb(), 0.045))
                .text_size(px(17.))
                .cursor_pointer()
                .hover(|s| s.border_color(alpha(theme::accent_rgb(), 0.5)).text_color(theme::accent()))
                .child("+")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.selected.clear();
                    this.picker = None;
                    this.popover = Some(Popover::Add);
                    cx.notify();
                }))
        });
        let strip = strip.children(add);

        let popover = match self.popover.clone() {
            Some(Popover::Add) if editable => Some(self.render_gallery(&ctx, cx)),
            Some(Popover::Item(id)) if editable => {
                items.iter().find(|i| s(i, "id") == id).cloned().map(|item| self.render_editor(&ctx, &item, window, cx))
            }
            _ => None,
        };

        div()
            .id(SharedString::from(format!("tray-composer-{}", surface.id())))
            .relative()
            .flex()
            .flex_col()
            .gap(px(6.))
            .min_w_0()
            .pt(px(8.))
            .pb(px(4.))
            .child(heading)
            .child(strip)
            .children(popover.map(|p| {
                deferred(anchored().snap_to_window_with_margin(px(10.)).child(div().mt(px(68.)).child(p)))
                    .with_priority(2)
            }))
            .into_any_element()
    }
}

impl TrayComposer {
    /// `openAddPopover`: the style gallery.
    fn render_gallery(&mut self, ctx: &PreviewContext, cx: &mut Context<Self>) -> AnyElement {
        let mut frame = popover_frame("tray-composer-gallery", 300.)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_popover(cx)))
            .child(popover_head(t("trayComposer.addTitle"), cx))
            .child(
                div().pb(px(6.)).text_size(theme::ts(9.5)).text_color(theme::muted()).child(t("trayComposer.addHint")),
            );
        for (group, styles) in STYLE_GROUPS {
            let mut grid = div().flex().flex_wrap().gap(px(5.));
            for style in styles {
                let preview = ctx.item(&layout_api::create_item(style, "preview"), 36, *style == "spacer");
                grid = grid.child(
                    div()
                        .id(SharedString::from(format!("tray-composer-gallery-{style}")))
                        .test_support()
                        .w(px(88.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(4.))
                        .p(px(5.))
                        .border_1()
                        .border_color(theme::line())
                        .rounded(px(8.))
                        .cursor_pointer()
                        .hover(|s| {
                            s.border_color(alpha(theme::accent_rgb(), 0.45)).bg(alpha(theme::accent_rgb(), 0.07))
                        })
                        .child(
                            div()
                                .h(px(30.))
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.))
                                .bg(alpha(theme::sunken_rgb(), 0.72))
                                .children(preview.map(|p| p.element(22.0, 76.0))),
                        )
                        .child(
                            div().w_full().text_center().truncate().text_size(theme::ts(9.)).child(style_title(style)),
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let next = layout_api::append_item(&this.layout(cx), style);
                            this.selected =
                                next["items"].as_array().and_then(|i| i.last()).map(|i| s(i, "id")).unwrap_or_default();
                            this.emit(next, true, cx);
                            this.popover = None;
                            cx.notify();
                        })),
                );
            }
            frame = frame.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .pt(px(6.))
                    .child(
                        div()
                            .text_size(theme::ts(9.5))
                            .text_color(theme::muted())
                            .child(t(&format!("trayComposer.group.{group}"))),
                    )
                    .child(grid),
            );
        }
        frame.into_any_element()
    }

    /// `renderItemPopover(id)`
    fn render_editor(
        &mut self,
        ctx: &PreviewContext,
        item: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = s(item, "id");
        let title = style_title(&s(item, "style"));
        let hero = ctx.item(item, 36, false);
        let fields = editor_fields(ctx, item);
        let mut frame = popover_frame("tray-composer-editor", 276.)
            .on_mouse_down_out(cx.listener(|this, press: &MouseDownEvent, _, cx| {
                if this.picker.is_none() {
                    this.close_popover(cx);
                } else {
                    // Its menu may reach past the editor: it knows better.
                    this.editor_left_at = Some(press.position);
                }
            }))
            .child(popover_head(title, cx))
            .child(
                div()
                    .min_h(px(42.))
                    .mb(px(8.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .children(hero.map(|p| p.element(31.0, 210.0))),
            );
        for field in fields {
            frame = frame.child(self.render_field(&id, item, field, window, cx));
        }
        let dup_id = id.clone();
        let rm_id = id.clone();
        frame = frame.child(
            div()
                .flex()
                .gap(px(6.))
                .mt(px(10.))
                .child(button("tray-composer-duplicate", t("trayComposer.duplicate"), false).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        let next = layout_api::duplicate_item(&this.layout(cx), &dup_id);
                        this.emit(next, true, cx);
                        this.close_popover(cx);
                    },
                )))
                .child(button("tray-composer-remove", t("trayComposer.remove"), true).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        let next = layout_api::remove_item(&this.layout(cx), &rm_id);
                        this.emit(next, true, cx);
                        this.close_popover(cx);
                    },
                ))),
        );
        frame.into_any_element()
    }

    fn render_field(
        &mut self,
        id: &str,
        item: &Value,
        field: Field,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = |label: SharedString, control: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_h(px(36.))
                .border_b_1()
                .border_color(alpha(theme::line_rgb(), 0.1))
                .child(
                    div()
                        .w(px(96.))
                        .flex_none()
                        .truncate()
                        .text_size(theme::ts(10.))
                        .text_color(theme::muted())
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(control))
                .into_any_element()
        };
        match field {
            Field::Section { title, fields } => {
                let mut section =
                    div().flex().flex_col().mt(px(8.)).pt(px(7.)).border_t_1().border_color(theme::line());
                if let Some(title) = title {
                    section =
                        section.child(div().font_weight(FontWeight::SEMIBOLD).text_size(theme::ts(10.)).child(title));
                }
                for f in fields {
                    section = section.child(self.render_field(id, item, f, window, cx));
                }
                section.into_any_element()
            }
            Field::Text { key, label, value, apply } => {
                let input = self.input_for(id, &key, &value, apply, window, cx);
                let control = div()
                    .min_h(px(27.))
                    .px(px(7.))
                    .py(px(3.))
                    .border_1()
                    .border_color(theme::line())
                    .rounded(px(7.))
                    .bg(alpha(theme::overlay_rgb(), 0.045))
                    .child(Styled::h(
                        Input::new(&input).appearance(false).bordered(false).text_size(theme::ts(10.5)).px_0().py_0(),
                        px(18.),
                    ))
                    .into_any_element();
                row(label, control)
            }
            Field::Picker { key, label, choices, current, apply } => {
                let selected = choices.iter().find(|c| c.value == current).or(choices.first()).cloned();
                let open = self.picker.as_deref() == Some(key.as_str());
                let toggle_key = key.clone();
                let trigger =
                    div()
                        .id(SharedString::from(format!("tray-composer-picker-{key}")))
                        .test_support()
                        .map(|el| crate::ui::popover_trigger(el, format!("tray-composer-picker-{key}")))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .min_w_0()
                        .min_h(px(27.))
                        .px(px(7.))
                        .py(px(3.))
                        .border_1()
                        .rounded(px(7.))
                        .text_size(theme::ts(10.5))
                        .cursor_pointer()
                        .map(|el| {
                            if open {
                                el.border_color(alpha(theme::accent_rgb(), 0.45)).bg(alpha(theme::accent_rgb(), 0.07))
                            } else {
                                el.border_color(theme::line()).bg(alpha(theme::overlay_rgb(), 0.045))
                            }
                        })
                        .hover(|s| s.border_color(alpha(theme::accent_rgb(), 0.45)))
                        .children(selected.as_ref().and_then(|c| c.icon.as_ref()).map(|p| p.element(17.0, 17.0)))
                        .children(selected.as_ref().and_then(|c| c.preview.as_ref()).map(|p| p.element(18.0, 50.0)))
                        .child(div().flex_1().min_w_0().truncate().child(
                            selected.as_ref().map(|c| c.label.clone()).unwrap_or_else(|| current.clone().into()),
                        ))
                        .child(
                            svg()
                                .path(crate::assets::ui_icon("actions", "chevron-down"))
                                .size(px(12.))
                                .flex_none()
                                .text_color(theme::muted()),
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.picker = if this.picker.as_deref() == Some(toggle_key.as_str()) {
                                None
                            } else {
                                Some(toggle_key.clone())
                            };
                            this.picker_search = None;
                            cx.notify();
                        }));
                let menu = open.then(|| self.render_picker_menu(id, item, &key, choices, &current, apply, window, cx));
                let control = div().relative().child(trigger).children(menu).into_any_element();
                row(label, control)
            }
        }
    }

    /// `openPickerMenu`: the choices (searchable past 8).
    #[allow(clippy::too_many_arguments)]
    fn render_picker_menu(
        &mut self,
        id: &str,
        item: &Value,
        key: &str,
        choices: Vec<Choice>,
        current: &str,
        apply: Apply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let searchable = choices.len() > 8;
        if searchable && self.picker_search.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(t("trayComposer.search")));
            let sub = cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify());
            self._subscriptions.push(sub);
            let handle = input.read(cx).focus_handle(cx).clone();
            handle.focus(window, cx);
            self.picker_search = Some(input);
        }
        let query = self.picker_search.as_ref().map(|i| i.read(cx).value().trim().to_lowercase()).unwrap_or_default();
        let matches: Vec<Choice> = choices
            .into_iter()
            .filter(|c| {
                query.is_empty()
                    || format!("{} {}", c.label, c.detail.clone().unwrap_or_default()).to_lowercase().contains(&query)
            })
            .collect();
        let has_details = matches.iter().any(|c| c.detail.is_some());
        let mut list = div().flex().flex_col();
        if matches.is_empty() {
            list = list
                .child(div().p(px(14.)).text_center().text_color(theme::muted()).child(t("trayComposer.noMatches")));
        }
        for (index, c) in matches.into_iter().enumerate() {
            let selected = c.value == current;
            let value = c.value.clone();
            let apply = apply.clone();
            let item = item.clone();
            let item_id = id.to_string();
            list = list.child(
                div()
                    .id(SharedString::from(format!("tray-composer-option-{key}-{index}")))
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_h(px(29.))
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .text_size(theme::ts(10.))
                    .when(selected, |el| el.text_color(theme::accent()))
                    .when(c.disabled, |el| el.opacity(0.48))
                    .when(!c.disabled, |el| el.cursor_pointer().hover(|s| s.bg(alpha(theme::accent_rgb(), 0.1))))
                    .children(c.icon.as_ref().map(|p| p.element(17.0, 17.0)))
                    .children(c.preview.as_ref().map(|p| p.element(18.0, 50.0)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(c.label.clone()))
                            .children(c.detail.clone().map(|d| {
                                div().truncate().text_size(theme::ts(8.5)).text_color(theme::muted()).child(d)
                            })),
                    )
                    .when(selected, |el| el.child(div().flex_none().child("✓")))
                    .when(!c.disabled, |el| {
                        el.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.picker = None;
                            this.picker_search = None;
                            let patched = apply(&item, &value);
                            this.update_item(&item_id, patched, cx);
                        }))
                    }),
            );
        }
        let search = self.picker_search.clone().filter(|_| searchable).map(|input| {
            div()
                .mb(px(4.))
                .px(px(8.))
                .py(px(4.))
                .border_1()
                .border_color(theme::line())
                .rounded(px(7.))
                .bg(alpha(theme::sunken_rgb(), 0.72))
                .child(Styled::h(
                    Input::new(&input).appearance(false).bordered(false).text_size(theme::ts(10.)).px_0().py_0(),
                    px(18.),
                ))
        });
        deferred(
            anchored().snap_to_window_with_margin(px(8.)).child(
                div()
                    .id(SharedString::from(format!("tray-composer-menu-{key}")))
                    .occlude()
                    .mt(px(30.))
                    .w(px(if has_details { 224. } else { 184. }))
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.22))
                    .rounded(px(8.))
                    .bg(alpha(theme::panel_rgb(), 0.99))
                    .shadow_lg()
                    .text_color(theme::text())
                    .map(|el| {
                        crate::ui::popover_outside(
                            el,
                            format!("tray-composer-picker-{key}"),
                            cx.listener(|this, press: &MouseDownEvent, _, cx| {
                                this.picker = None;
                                this.picker_search = None;
                                // Outside the editor too: both close.
                                if this.editor_left_at.take() == Some(press.position) {
                                    this.close_popover(cx);
                                }
                                cx.notify();
                            }),
                        )
                    })
                    .children(search)
                    .child(list),
            ),
        )
        .with_priority(3)
        .into_any_element()
    }
}

/// `trayComposerPreview(surface)` while the content is not `custom`.
enum LivePreview {
    Image(Picture),
    Text(String),
}

impl LivePreview {
    fn element(self, surface: Surface) -> AnyElement {
        let content = match self {
            LivePreview::Image(p) => p.element(if surface == Surface::Tray { 20.0 } else { 24.0 }, 210.0),
            LivePreview::Text(text) => div()
                .truncate()
                .text_size(theme::ts(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text)
                .into_any_element(),
        };
        let el = div().flex().flex_1().items_center().min_w_0().min_h(px(28.)).px(px(5.)).child(content);
        if surface == Surface::FloatingBubble {
            // The bubble's own pill.
            div()
                .flex()
                .flex_1()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .min_w(px(34.))
                        .min_h(px(34.))
                        .px(px(9.))
                        .border_1()
                        .border_color(theme::line())
                        .rounded(px(crate::floating_bubble::BUBBLE_RADIUS as f32))
                        .bg(theme::glass())
                        .child(el.flex_none()),
                )
                .into_any_element()
        } else {
            el.justify_start().into_any_element()
        }
    }
}

fn live_preview(m: &TokenMonitor, surface: Surface, now_ms: i64) -> LivePreview {
    let providers = composer_providers(m, now_ms);
    let stats = tray_text::TrayStats {
        today: &m.summary.today,
        month: &m.summary.month,
        all_time: &m.summary.all_time,
        providers: &providers,
    };
    let options = tray_text::TrayTextOptions {
        limit_providers: m.settings.limit_providers.clone(),
        show_limit_used: m.settings.show_limit_used,
    };
    let colors = crate::floating_bubble::content::generated_colors();
    let live = m.display_live_rates(now_ms);
    let mode = match surface {
        Surface::Tray => m.settings.window.tray_content.clone(),
        _ => m.settings.floating_bubble.content.clone(),
    };
    let layout = match surface {
        Surface::Tray => &m.settings.window.tray_custom_layout,
        _ => &m.settings.floating_bubble.custom_layout,
    };
    if tray_text::is_generated_mode(&mode) {
        // The tray previews in the text ink; the bubble keeps its colour art.
        let (height, compose) = if surface == Surface::Tray {
            (
                44,
                ComposeOptions {
                    mark: MarkStyle { ink: Some(colors.text), halo: None },
                    show_provider_badge: false,
                    spacer_guide: false,
                },
            )
        } else {
            let halo = if theme::is_light() { (0, 0, 0, 0.58) } else { (255, 255, 255, 0.82) };
            (
                48,
                ComposeOptions {
                    mark: MarkStyle { ink: None, halo: Some(halo) },
                    show_provider_badge: false,
                    spacer_guide: false,
                },
            )
        };
        let pixmap = crate::floating_bubble::content::generated_pixmap(
            &mode,
            layout,
            &stats,
            &options,
            live,
            now_ms,
            height,
            &colors,
            compose,
            &m.limits.summary.providers,
        );
        return match pixmap.as_ref().and_then(Picture::of) {
            Some(p) => LivePreview::Image(p),
            None => LivePreview::Text("Σ".into()),
        };
    }
    if surface == Surface::Tray {
        // `renderStandardUsageTrayPreview`: the usage mark, then the title.
        let id = if mode == "icon" {
            "app".to_string()
        } else {
            tray_text::pick_usage_provider_id(&stats, &mode)
                .filter(|id| tray_image::has_mark(id))
                .unwrap_or_else(|| "app".into())
        };
        let badge = m.settings.window.show_tray_provider_badge;
        let mut items = vec![layout_api::Resolved::Icon { provider: id }];
        let text = tray_text::format_tray_text(&stats, &mode, &options);
        if mode != "icon" && !text.is_empty() {
            items.push(layout_api::Resolved::Text {
                font_style: "normal".into(),
                text,
                available: true,
                metric: "custom".into(),
            });
        }
        let compose = ComposeOptions {
            mark: MarkStyle { ink: (!badge).then_some(colors.text), halo: None },
            show_provider_badge: badge,
            spacer_guide: false,
        };
        return match tray_compose::render_custom_layout(&items, 44, &colors, &compose).as_ref().and_then(Picture::of) {
            Some(p) => LivePreview::Image(p),
            None => LivePreview::Text("Σ".into()),
        };
    }
    if mode == "icon" {
        return LivePreview::Text("Σ".into());
    }
    let text = tray_text::format_tray_text(&stats, &mode, &options);
    LivePreview::Text(if text.is_empty() { "—".into() } else { text })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn source_patches_follow_upstream() {
        let bars = layout_api::create_item("doubleBar", "b");
        let patched = source_patch(&bars, 1, &json!({ "provider": "codex" }));
        assert_eq!(patched["rows"][1]["provider"], "codex");
        assert_eq!(patched["rows"][0]["provider"], "auto");
        let text = layout_api::create_item("percent", "p");
        let patched = source_patch(&text, 0, &json!({ "window": "weekly" }));
        assert_eq!(patched["source"]["window"], "weekly");
        let cost = layout_api::create_item("cost", "c");
        assert_eq!(row_or_item_patch(&cost, 0, &json!({ "period": "month" }))["period"], "month");
        assert_eq!(window_label("weekly", "Weekly"), t("trayComposer.window.weekly"));
    }

    #[::core::prelude::v1::test]
    fn editor_fields_match_item_kinds() {
        let ctx = PreviewContext {
            providers: sample_providers(1_700_000_000_000),
            local: Vec::new(),
            today: Default::default(),
            month: Default::default(),
            all_time: Default::default(),
            live: Default::default(),
            now_ms: 1_700_000_000_000,
            badge: false,
        };
        let keys = |fields: &[Field]| -> Vec<String> {
            fn walk(f: &Field, out: &mut Vec<String>) {
                match f {
                    Field::Picker { key, .. } | Field::Text { key, .. } => out.push(key.clone()),
                    Field::Section { fields, .. } => fields.iter().for_each(|f| walk(f, out)),
                }
            }
            let mut out = Vec::new();
            fields.iter().for_each(|f| walk(f, &mut out));
            out
        };
        let bar = keys(&editor_fields(&ctx, &layout_api::create_item("singleBar", "b")));
        assert_eq!(bar, ["icon", "row0-provider", "row0-window", "row0-value"]);
        let cost = keys(&editor_fields(&ctx, &layout_api::create_item("cost", "c")));
        assert_eq!(
            cost,
            ["text-metric", "font-style", "text-usage-scope", "text-period", "text-cost-format", "text-cost-decimals"]
        );
        let custom = keys(&editor_fields(&ctx, &layout_api::create_item("doubleCustomText", "d")));
        assert_eq!(custom, ["line0", "line1", "font-style", "alignment"]);
        let info = keys(&editor_fields(&ctx, &layout_api::create_item("doubleInfo", "i")));
        assert_eq!(info[..3], ["icon", "font-style", "alignment"]);
        assert!(info.contains(&"row0-metric".to_string()));
        let icon = keys(&editor_fields(&ctx, &layout_api::create_item("providerIcon", "p")));
        assert_eq!(icon, ["icon-type", "row0-provider", "auto-mode"]);
    }
}
