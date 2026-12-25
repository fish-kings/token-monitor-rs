//! Pure onboarding logic (upstream `electron/onboardingState.mts`): the
//! upgrade-migration gate, initial selections, the discovery summary, the
//! Step 3 appearance patch and the completion patch — here applied to the
//! rewrite's [`Settings`] instead of a JSON patch.

use std::path::Path;

use tm_core::theme_presets::{self as presets, Overrides};

use crate::native::glass;
use crate::settings::Settings;

/// `ONBOARDING_VERSION`
pub const ONBOARDING_VERSION: u64 = 1;

/// `USER_DATA_ARTIFACT_FILES` + `SHARED_DATA_ARTIFACT_FILES`, as the rewrite
/// names them (its own `rs-*` files; upstream's files mean the user already
/// knows Token Monitor too, so they count as an existing install).
pub const ARTIFACT_FILES: [&str; 11] = [
    "rs-credentials.json",
    "rs-limits-history.sqlite",
    "rs-exchange-rates.json",
    "credentials.json",
    "last-stats.json",
    "limits-history.sqlite",
    "exchange-rates.json",
    "collector-anchor.json",
    "session-usage-archive.sqlite",
    "session-usage-archive.json",
    "daily-history-archive.json",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    FirstLaunch,
    Replay,
}

/// `OnboardingGateDecision`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gate {
    pub show: Option<Mode>,
    pub persist_migration: bool,
}

/// `isOnboardingForced`: `TOKEN_MONITOR_SHOW_ONBOARDING` or `--onboarding`.
pub fn forced(env: Option<&str>, args: &[String]) -> bool {
    let flag = env.map(|v| v.trim().to_lowercase()).is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes" | "on"));
    flag || args
        .iter()
        .any(|a| matches!(a.as_str(), "--onboarding" | "--show-onboarding" | "--onboarding=1" | "--onboarding=true"))
}

/// `detectExistingUserArtifacts`
pub fn existing_artifacts(dir: &Path) -> Vec<String> {
    ARTIFACT_FILES.iter().filter(|f| dir.join(f).exists()).map(|f| f.to_string()).collect()
}

/// `shouldShowFirstLaunchOnboarding`. `saved_keys` = the keys the settings
/// files held before this launch (`None` = no settings file).
pub fn gate(settings: &Settings, saved_keys: Option<usize>, artifacts: usize, forced: bool) -> Gate {
    let existing = saved_keys.is_some_and(|n| n > 0) || artifacts > 0;
    let completed =
        settings.appearance.onboarding_completed || settings.appearance.onboarding_version >= ONBOARDING_VERSION;
    if forced {
        let mode = if existing || completed { Mode::Replay } else { Mode::FirstLaunch };
        return Gate { show: Some(mode), persist_migration: false };
    }
    if completed {
        return Gate { show: None, persist_migration: false };
    }
    if existing {
        return Gate { show: None, persist_migration: true };
    }
    Gate { show: Some(Mode::FirstLaunch), persist_migration: false }
}

/// `ONBOARDING_ACCENT_SWATCHES`: (id, dark hex, light hex, default).
pub const ACCENT_SWATCHES: [(&str, u32, u32, bool); 6] = [
    ("monochrome", 0xecebe8, 0x1f1e1c, true),
    ("blue", 0x3b8eff, 0x2563eb, false),
    ("mint", 0xb7ead4, 0x18794e, false),
    ("iris", 0xa78bfa, 0x7c3aed, false),
    ("amber", 0xf4a073, 0xd97706, false),
    ("rose", 0xf47788, 0xe11d48, false),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Presence {
    pub main_widget: bool,
    pub notch: bool,
    pub edge_dock: bool,
    pub tray: bool,
}

/// `NormalizedOnboardingSelection` (+ the touched flags).
#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    pub language: String,
    pub currency: String,
    pub presence: Presence,
    pub material: &'static str,
    pub appearance: Appearance,
    pub accent_id: &'static str,
    /// `live` | `smart` | `interval`
    pub collection_mode: String,
    pub collection_interval_ms: u64,
    pub start_at_login: bool,
    pub appearance_touched: bool,
    pub material_touched: bool,
    pub collection_touched: bool,
}

/// `availableMaterialChoices`
pub fn material_choices(liquid_glass: bool) -> Vec<&'static str> {
    if cfg!(target_os = "macos") {
        if liquid_glass { vec!["liquid-glass", "liquid-glass-clear", "frosted"] } else { vec!["frosted", "solid"] }
    } else if cfg!(target_os = "windows") {
        vec!["accent", "acrylic", "mica"]
    } else {
        vec!["frosted", "solid"]
    }
}

/// The i18n key of a material card.
pub fn material_label_key(material: &str) -> &'static str {
    match material {
        "liquid-glass" => "onboarding.look.materialLiquidGlass",
        "liquid-glass-clear" => "onboarding.look.materialLiquidGlassClear",
        "accent" => "onboarding.look.materialAccent",
        "acrylic" => "onboarding.look.materialAcrylic",
        "mica" => "onboarding.look.materialMica",
        "solid" => "onboarding.look.materialSolid",
        _ => "onboarding.look.materialFrosted",
    }
}

fn default_material(liquid_glass: bool) -> &'static str {
    if cfg!(target_os = "macos") {
        if liquid_glass { "liquid-glass" } else { "frosted" }
    } else if cfg!(target_os = "windows") {
        "accent"
    } else {
        "frosted"
    }
}

/// `deriveInitialOnboardingSelection`
pub fn initial_selection(settings: &Settings, mode: Mode, liquid_glass: bool, system_dark: bool) -> Selection {
    let language = if settings.language.is_empty() { "auto".to_string() } else { settings.language.clone() };
    let currency = tm_core::currency::normalize(&settings.currency).to_string();
    if mode == Mode::FirstLaunch {
        return Selection {
            language,
            currency,
            presence: Presence { main_widget: true, notch: false, edge_dock: false, tray: true },
            material: default_material(liquid_glass),
            appearance: Appearance::System,
            accent_id: "monochrome",
            collection_mode: "live".into(),
            collection_interval_ms: crate::settings::COLLECTION_INTERVALS_MS[0],
            start_at_login: false,
            appearance_touched: false,
            material_touched: false,
            collection_touched: false,
        };
    }
    let a = &settings.appearance;
    let material = if !a.system_glass {
        "solid"
    } else if cfg!(target_os = "macos") {
        match a.mac_backdrop.as_str() {
            m if liquid_glass && m == glass::MAC_BACKDROP_LIQUID_GLASS_CLEAR => "liquid-glass-clear",
            m if liquid_glass && m == glass::MAC_BACKDROP_LIQUID_GLASS => "liquid-glass",
            _ => "frosted",
        }
    } else if cfg!(target_os = "windows") {
        match a.windows_backdrop.as_str() {
            "accent" => "accent",
            "mica" | "mica-alt" => "mica",
            _ => "acrylic",
        }
    } else {
        "frosted"
    };
    let scheme = if system_dark { presets::Scheme::Dark } else { presets::Scheme::Light };
    let palette = a.palette(a.slot(scheme));
    let bg = palette.get("bg").and_then(|h| presets::parse_hex(h));
    let appearance = if a.follow_system {
        Appearance::System
    } else if bg.is_some_and(presets::is_light) {
        Appearance::Light
    } else {
        Appearance::Dark
    };
    let accent = palette.get("accent").and_then(|h| presets::parse_hex(h));
    let accent_id = match accent {
        Some(hex) => ACCENT_SWATCHES.iter().find(|s| s.1 == hex || s.2 == hex).map(|s| s.0).unwrap_or("monochrome"),
        None => "monochrome",
    };
    let w = &settings.window;
    let tray = w.show_tray_icon;
    let tray_mode = tray && w.tray_mode;
    Selection {
        language,
        currency,
        presence: Presence {
            main_widget: !tray_mode,
            notch: cfg!(target_os = "macos") && settings.notch.enabled,
            edge_dock: cfg!(any(target_os = "macos", target_os = "windows")) && settings.edge_dock.enabled,
            tray,
        },
        material,
        appearance,
        accent_id,
        collection_mode: settings.collection_mode.clone(),
        collection_interval_ms: settings.collection_interval_ms,
        start_at_login: w.start_at_login,
        appearance_touched: false,
        material_touched: false,
        collection_touched: false,
    }
}

/// `togglePresence(key)`: hiding the main window needs the tray.
pub fn toggle_presence(presence: &Presence, key: &str) -> Presence {
    let mut next = presence.clone();
    match key {
        "mainWidget" => next.main_widget = !next.main_widget,
        "notch" if cfg!(target_os = "macos") => next.notch = !next.notch,
        "edgeDock" if cfg!(any(target_os = "macos", target_os = "windows")) => next.edge_dock = !next.edge_dock,
        "tray" => next.tray = !next.tray,
        _ => return next,
    }
    if !next.main_widget && !next.tray {
        if key == "mainWidget" {
            next.tray = true;
        } else {
            next.main_widget = true;
        }
    }
    next
}

/// The accent hex the selection resolves to.
pub fn accent_hex(accent_id: &str, dark: bool) -> u32 {
    let swatch = ACCENT_SWATCHES.iter().find(|s| s.0 == accent_id).unwrap_or(&ACCENT_SWATCHES[0]);
    if dark { swatch.1 } else { swatch.2 }
}

/// `resolveOnboardingAppearancePatch` applied to the appearance settings.
/// Returns whether the resolved palette is dark.
pub fn apply_appearance(
    settings: &mut Settings,
    selection: &Selection,
    mode: Mode,
    liquid_glass: bool,
    system_dark: bool,
) -> bool {
    let a = &mut settings.appearance;
    let preserve_material = mode == Mode::Replay && !selection.material_touched;
    if !preserve_material {
        match selection.material {
            "solid" => {
                a.system_glass = false;
                a.glass_opacity = 96.0;
                a.glass_blur = 0.0;
            }
            m if cfg!(target_os = "macos") => {
                a.system_glass = true;
                a.mac_backdrop = match m {
                    "liquid-glass-clear" if liquid_glass => glass::MAC_BACKDROP_LIQUID_GLASS_CLEAR,
                    "liquid-glass" if liquid_glass => glass::MAC_BACKDROP_LIQUID_GLASS,
                    _ => glass::MAC_BACKDROP_VIBRANCY,
                }
                .into();
                a.glass_opacity = 35.0;
                a.glass_blur = 0.0;
            }
            m if cfg!(target_os = "windows") => {
                a.system_glass = true;
                a.windows_backdrop = match m {
                    "mica" => "mica",
                    "accent" => "accent",
                    _ => "acrylic",
                }
                .into();
                a.glass_opacity = 35.0;
                a.glass_blur = 0.0;
            }
            _ => {
                a.system_glass = true;
                a.glass_opacity = 68.0;
                a.glass_blur = 0.0;
            }
        }
    }
    let dark = match selection.appearance {
        Appearance::Dark => true,
        Appearance::Light => false,
        Appearance::System => system_dark,
    };
    let swatch = ACCENT_SWATCHES.iter().find(|s| s.0 == selection.accent_id).unwrap_or(&ACCENT_SWATCHES[0]);
    let monochrome = swatch.3;
    let accent = |hex: u32| -> Overrides { [("accent".to_string(), presets::hex(hex))].into_iter().collect() };
    match selection.appearance {
        Appearance::System => {
            a.follow_system = true;
            a.dark_colors = if monochrome { Overrides::new() } else { accent(swatch.1) };
            a.light_colors = if monochrome { Overrides::new() } else { accent(swatch.2) };
        }
        Appearance::Dark | Appearance::Light => {
            let id = if dark { "dark" } else { "light" };
            let preset = presets::preset(id).map(|p| p.colors).unwrap_or(presets::DEFAULT_THEME);
            let mut colors = preset.to_overrides();
            colors.insert("accent".into(), presets::hex(if dark { swatch.1 } else { swatch.2 }));
            a.follow_system = false;
            a.theme_base = id.into();
            a.theme_colors = colors;
        }
    }
    dark
}

/// `buildOnboardingCompletionPatch` applied to `settings`; returns
/// `showMainWindowAfterExit`.
pub fn apply_completion(
    settings: &mut Settings,
    selection: &Selection,
    mode: Mode,
    liquid_glass: bool,
    system_dark: bool,
) -> bool {
    let p = &selection.presence;
    let tray = p.tray;
    let notch = cfg!(target_os = "macos") && p.notch;
    let edge_supported = cfg!(any(target_os = "macos", target_os = "windows"));
    let main_widget = p.main_widget || !tray;
    settings.appearance.onboarding_completed = true;
    settings.appearance.onboarding_version = ONBOARDING_VERSION;
    if !selection.language.is_empty() {
        settings.language = selection.language.clone();
    }
    if !selection.currency.is_empty() {
        settings.currency = tm_core::currency::normalize(&selection.currency).to_string();
    }
    settings.window.show_tray_icon = tray;
    settings.window.tray_mode = !main_widget && tray;
    settings.notch.enabled = notch;
    if edge_supported {
        settings.edge_dock.enabled = p.edge_dock;
    }
    if mode != Mode::Replay || selection.appearance_touched {
        apply_appearance(settings, selection, mode, liquid_glass, system_dark);
    }
    if mode != Mode::Replay || selection.collection_touched {
        match selection.collection_mode.as_str() {
            "live" | "smart" => settings.collection_mode = selection.collection_mode.clone(),
            "interval" if crate::settings::COLLECTION_INTERVALS_MS.contains(&selection.collection_interval_ms) => {
                settings.collection_mode = "interval".into();
                settings.collection_interval_ms = selection.collection_interval_ms;
            }
            _ => {}
        }
    }
    settings.window.start_at_login = selection.start_at_login;
    main_widget
}

/// `DiscoveredToolSummary`
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub client_id: String,
    pub display_name: String,
    pub month_tokens: u64,
    pub all_time_tokens: u64,
    pub accounts: usize,
    pub has_balance: bool,
    pub has_limits: bool,
    pub remaining_percent: Option<u32>,
}

/// `DiscoverySnapshot`
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Discovery {
    pub tools: Vec<Tool>,
    pub limits_count: usize,
    pub total_tokens_month: u64,
    /// `scanPhase === 'complete'`
    pub complete: bool,
}

/// `canonicalToolIdForLimitProvider`
fn canonical_tool_id(provider: &str) -> String {
    match provider.trim().to_lowercase().as_str() {
        "factory" => "droid".into(),
        "moonshot" => "kimi".into(),
        "xai" => "grok".into(),
        "zaiteam" => "zai".into(),
        other => other.to_string(),
    }
}

/// `extractDiscoveredTools(stats, { scanPhase })`
pub fn discover(
    summary: &tm_core::UsageSummary,
    providers: &[tm_core::limits::model::LimitProvider],
    complete: bool,
) -> Discovery {
    use std::collections::BTreeMap;
    let mut tools: BTreeMap<String, Tool> = BTreeMap::new();
    let entry = |tools: &mut BTreeMap<String, Tool>, id: &str| -> Option<()> {
        let id = id.trim().to_lowercase();
        if id.is_empty() || matches!(id.as_str(), "unknown" | "unattributed" | "synthetic") {
            return None;
        }
        tools.entry(id.clone()).or_insert_with(|| Tool {
            display_name: tm_core::catalog::client_label(&id),
            client_id: id,
            month_tokens: 0,
            all_time_tokens: 0,
            accounts: 0,
            has_balance: false,
            has_limits: false,
            remaining_percent: None,
        });
        Some(())
    };
    let ids: std::collections::BTreeSet<&String> = summary
        .today
        .clients
        .keys()
        .chain(summary.month.clients.keys())
        .chain(summary.all_time.clients.keys())
        .collect();
    for id in ids {
        let get = |p: &tm_core::usage::Period| p.clients.get(id).map(|t| t.tokens).unwrap_or(0);
        let (today, month, all) = (get(&summary.today), get(&summary.month), get(&summary.all_time));
        if today == 0 && month == 0 && all == 0 {
            continue;
        }
        if entry(&mut tools, id).is_none() {
            continue;
        }
        let t = tools.get_mut(&id.trim().to_lowercase()).expect("inserted");
        t.month_tokens = month;
        t.all_time_tokens = all;
    }
    let mut accounts: BTreeMap<String, std::collections::BTreeSet<String>> = BTreeMap::new();
    for row in providers.iter().filter(|p| !tm_core::limits::catalog::is_model_list(&p.provider)) {
        use tm_core::limits::model::LimitStatus;
        let connected =
            row.status == LimitStatus::Ok || (!row.windows.is_empty() && row.status != LimitStatus::NotConfigured);
        if !connected {
            continue;
        }
        let id = canonical_tool_id(&row.provider);
        if entry(&mut tools, &id).is_none() {
            continue;
        }
        let t = tools.get_mut(&id).expect("inserted");
        t.has_limits = true;
        let key = [&row.account_key, &row.account_email, &row.account_name, &row.account_label]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| "default".into());
        let seen = accounts.entry(id.clone()).or_default();
        seen.insert(key);
        t.accounts = seen.len();
        for w in &row.windows {
            if w.metric == Some(tm_core::limits::model::WindowMetric::Credits) {
                t.has_balance = true;
                continue;
            }
            let remaining = w.remaining_percent.or_else(|| w.used_percent.map(|u| 100.0 - u));
            if let Some(r) = remaining.filter(|r| r.is_finite()) {
                let r = r.round().clamp(0.0, 100.0) as u32;
                t.remaining_percent = Some(t.remaining_percent.map_or(r, |p| p.min(r)));
            }
        }
    }
    let mut list: Vec<Tool> = tools.into_values().collect();
    list.sort_by(|a, b| {
        b.month_tokens
            .cmp(&a.month_tokens)
            .then(b.all_time_tokens.cmp(&a.all_time_tokens))
            .then(b.accounts.cmp(&a.accounts))
            .then(a.display_name.cmp(&b.display_name))
    });
    Discovery {
        limits_count: list.iter().filter(|t| t.has_limits).count(),
        total_tokens_month: summary.month.totals.tokens,
        tools: list,
        complete,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn gate_decisions() {
        let s = Settings::default();
        assert_eq!(gate(&s, None, 0, false), Gate { show: Some(Mode::FirstLaunch), persist_migration: false });
        assert_eq!(gate(&s, Some(3), 0, false), Gate { show: None, persist_migration: true }, "existing user");
        assert_eq!(gate(&s, None, 1, false).show, None, "artifacts mean an existing install");
        assert_eq!(gate(&s, Some(3), 0, true).show, Some(Mode::Replay));
        let mut done = Settings::default();
        done.appearance.onboarding_completed = true;
        assert_eq!(gate(&done, Some(1), 0, false), Gate { show: None, persist_migration: false });
        assert!(forced(Some("yes"), &[]) && forced(None, &["--onboarding".into()]) && !forced(Some("0"), &[]));
    }

    #[::core::prelude::v1::test]
    fn presence_keeps_a_way_back() {
        let p = Presence { main_widget: true, notch: false, edge_dock: false, tray: false };
        let next = toggle_presence(&p, "mainWidget");
        assert!(!next.main_widget && next.tray, "hiding the window turns the tray on");
    }

    #[::core::prelude::v1::test]
    fn completion_patch() {
        let mut s = Settings::default();
        let mut sel = initial_selection(&s, Mode::FirstLaunch, false, true);
        sel.presence = Presence { main_widget: false, notch: false, edge_dock: true, tray: true };
        sel.appearance = Appearance::Light;
        sel.accent_id = "blue";
        sel.collection_mode = "interval".into();
        sel.collection_interval_ms = 900_000;
        let show = apply_completion(&mut s, &sel, Mode::FirstLaunch, false, true);
        assert!(!show && s.window.tray_mode && s.window.show_tray_icon);
        assert!(s.appearance.onboarding_completed && s.appearance.onboarding_version == 1);
        assert!(!s.appearance.follow_system && s.appearance.theme_base == "light");
        assert_eq!(s.appearance.theme_colors.get("accent").map(String::as_str), Some("#2563eb"));
        assert_eq!((s.collection_mode.as_str(), s.collection_interval_ms), ("interval", 900_000));
        // Replay leaves an untouched look alone.
        let mut r = Settings::default();
        r.appearance.glass_opacity = 50.0;
        let sel = initial_selection(&r, Mode::Replay, false, true);
        apply_completion(&mut r, &sel, Mode::Replay, false, true);
        assert_eq!(r.appearance.glass_opacity, 50.0);
    }

    #[::core::prelude::v1::test]
    fn discovery_sorts_by_month_tokens() {
        let summary = tm_core::demo::summary();
        let d = discover(&summary, &[], true);
        assert!(!d.tools.is_empty());
        assert!(d.tools.windows(2).all(|w| w[0].month_tokens >= w[1].month_tokens));
        assert_eq!(d.total_tokens_month, summary.month.totals.tokens);
    }
}
