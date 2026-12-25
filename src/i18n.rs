//! Interface translations, ported from upstream `renderer/i18n.js`.
//!
//! The dictionaries live in `assets/locales/<code>.json`, generated from
//! upstream by `scripts/extract-locales.mjs`, and are embedded in the binary.
//! Lookup order (upstream `platformMessage`): `key@<platform>` then `key`, in
//! the active locale, then in English; missing everywhere → the key itself.
//! `{name}` placeholders are replaced from the arguments; unknown ones become
//! empty, except the platform parameters (`{devtoolsKeys}`) upstream supplies.

use std::collections::HashMap;
use std::sync::OnceLock;

use gpui_kit::SharedString;

/// One entry of the language picker (upstream `LANGUAGE_OPTIONS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Language {
    /// Setting value: `auto` or a locale code.
    pub code: &'static str,
    /// i18n key for the option label (translated, e.g. "Auto (system)").
    pub label_key: &'static str,
    /// Native label (upstream's labels are native names in every locale,
    /// except `auto`, which is translated — use `t(label_key)` for that one).
    pub native: &'static str,
}

/// Language picker options, in upstream order.
pub const LANGUAGES: &[Language] = &[
    Language { code: "auto", label_key: "settings.language.auto", native: "Auto (system)" },
    Language { code: "en", label_key: "settings.language.english", native: "English" },
    Language { code: "zh-TW", label_key: "settings.language.zhTW", native: "繁體中文" },
    Language { code: "zh-CN", label_key: "settings.language.zhCN", native: "简体中文" },
    Language { code: "ko", label_key: "settings.language.korean", native: "한국어" },
    Language { code: "ja", label_key: "settings.language.japanese", native: "日本語" },
    Language { code: "pt-BR", label_key: "settings.language.portugueseBR", native: "Português (Brasil)" },
    Language { code: "es", label_key: "settings.language.spanish", native: "Español" },
];

/// Locales with a dictionary (every `LANGUAGES` code except `auto`).
pub const LOCALES: &[&str] = &["en", "zh-TW", "zh-CN", "ko", "ja", "pt-BR", "es"];

const SOURCES: &[&str] = &[
    include_str!("../assets/locales/en.json"),
    include_str!("../assets/locales/zh-TW.json"),
    include_str!("../assets/locales/zh-CN.json"),
    include_str!("../assets/locales/ko.json"),
    include_str!("../assets/locales/ja.json"),
    include_str!("../assets/locales/pt-BR.json"),
    include_str!("../assets/locales/es.json"),
];

type Dictionary = HashMap<String, String>;

/// Parsed lazily, one dictionary at a time (upstream builds them on first use too).
fn dictionary(locale: &str) -> Option<&'static Dictionary> {
    static DICTS: [OnceLock<Dictionary>; 7] = [const { OnceLock::new() }; 7];
    let index = LOCALES.iter().position(|l| *l == locale)?;
    Some(DICTS[index].get_or_init(|| serde_json::from_str(SOURCES[index]).unwrap_or_default()))
}

/// `process.platform` equivalent used for `key@<platform>` variants.
pub const PLATFORM: &str = if cfg!(target_os = "macos") {
    "darwin"
} else if cfg!(target_os = "windows") {
    "win32"
} else {
    "linux"
};

// ---------------------------------------------------------------------------
// Language resolution (upstream localeFromTag / normalizeLanguage / resolveLocale)

/// Map a BCP-47-ish tag (`zh_Hant_HK`, `pt-PT`, `en-GB`) to a supported locale.
pub fn locale_from_tag(value: &str) -> Option<&'static str> {
    let tag = value.replace('_', "-").trim().to_lowercase();
    if tag.is_empty() {
        return None;
    }
    // `-(tw|hk|mo)\b`: the subtag must end at a word boundary.
    let has_region = |regions: &[&str]| {
        regions.iter().any(|r| {
            let needle = format!("-{r}");
            tag.match_indices(&needle)
                .any(|(i, _)| tag[i + needle.len()..].chars().next().is_none_or(|c| !(c.is_alphanumeric() || c == '_')))
        })
    };
    if tag == "zh" {
        return Some("zh-TW");
    }
    if tag.starts_with("zh-hant") || has_region(&["tw", "hk", "mo"]) {
        return Some("zh-TW");
    }
    if tag.starts_with("zh-hans") || has_region(&["cn", "sg", "my"]) {
        return Some("zh-CN");
    }
    let lang = |code: &str| tag == code || tag.starts_with(&format!("{code}-"));
    if lang("ko") || tag == "kr" {
        return Some("ko");
    }
    if lang("ja") {
        return Some("ja");
    }
    if lang("pt") {
        return Some("pt-BR");
    }
    if lang("es") {
        return Some("es");
    }
    if lang("en") {
        return Some("en");
    }
    None
}

/// Normalise a language setting: `auto` or a supported locale (unknown → `auto`).
pub fn normalize_language(value: &str) -> &'static str {
    let raw = value.replace('_', "-");
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("auto") {
        return "auto";
    }
    locale_from_tag(raw).unwrap_or("auto")
}

/// Resolve a language setting against the preferred system languages.
pub fn resolve_locale(language: &str, preferred: &[String]) -> &'static str {
    match normalize_language(language) {
        "auto" => preferred.iter().find_map(|p| locale_from_tag(p)).unwrap_or("en"),
        locale => locale,
    }
}

/// Regional locale for calendar rules (upstream `resolveRegionalLocale`): the
/// first well-formed preferred tag, canonicalised (`en_gb` → `en-GB`).
#[allow(dead_code)] // calendar rules arrive with the fixed period ranges (M4)
pub fn resolve_regional_locale(preferred: &[String]) -> String {
    preferred
        .iter()
        .map(|t| t.replace('_', "-").trim().to_string())
        .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("auto"))
        .find_map(|t| canonical_tag(&t))
        .unwrap_or_else(|| "en".to_string())
}

/// Minimal `new Intl.Locale(tag).toString()`: language-Script-REGION casing;
/// `None` for malformed tags.
#[allow(dead_code)]
fn canonical_tag(tag: &str) -> Option<String> {
    let mut parts = tag.split('-');
    let language = parts.next()?;
    if !(2..=8).contains(&language.len()) || !language.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut out = language.to_ascii_lowercase();
    for (i, part) in parts.enumerate() {
        if part.is_empty() || part.len() > 8 || !part.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        out.push('-');
        if i == 0 && part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic()) {
            let (head, tail) = part.split_at(1);
            out.push_str(&head.to_ascii_uppercase());
            out.push_str(&tail.to_ascii_lowercase());
        } else if part.len() == 2 && part.chars().all(|c| c.is_ascii_alphabetic())
            || part.len() == 3 && part.chars().all(|c| c.is_ascii_digit())
        {
            out.push_str(&part.to_ascii_uppercase());
        } else {
            out.push_str(&part.to_ascii_lowercase());
        }
    }
    Some(out)
}

/// The system's preferred languages, most preferred first (Electron's
/// `app.getPreferredSystemLanguages()`; on macOS the AppleLanguages list).
/// POSIX suffixes such as `.UTF-8` / `@euro` are stripped.
pub fn system_languages() -> &'static [String] {
    static LANGS: OnceLock<Vec<String>> = OnceLock::new();
    LANGS.get_or_init(|| {
        let mut langs: Vec<String> = sys_locale::get_locales()
            .map(|l| l.split(['.', '@']).next().unwrap_or("").to_string())
            .filter(|l| !l.is_empty() && l != "C" && l != "POSIX")
            .collect();
        if langs.is_empty() {
            langs.push("en".to_string());
        }
        langs
    })
}

// ---------------------------------------------------------------------------
// Translation

/// Placeholders upstream fills in without the caller passing them.
fn platform_param(platform: &str, name: &str) -> Option<&'static str> {
    match name {
        "devtoolsKeys" => Some(if platform == "darwin" { "Cmd+Opt+I" } else { "F12" }),
        _ => None,
    }
}

fn lookup(locale: &str, key: &str, platform: Option<&str>) -> Option<&'static str> {
    let with_platform = platform.map(|p| format!("{key}@{p}"));
    let chain: &[&str] = if locale == "en" { &["en"] } else { &[locale, "en"] };
    for language in chain {
        let Some(dict) = dictionary(language) else { continue };
        for candidate in with_platform.iter().map(String::as_str).chain([key]) {
            if let Some(v) = dict.get(candidate) {
                return Some(v.as_str());
            }
        }
    }
    None
}

/// Upstream `translate(locale, key, params, platform)`, as a pure function.
pub fn translate(locale: &str, key: &str, args: &[(&str, &str)], platform: Option<&str>) -> SharedString {
    let resolved = match normalize_language(locale) {
        "auto" => "en",
        l => l,
    };
    let template = lookup(resolved, key, platform);
    if let Some(t) = template
        && !t.contains('{')
    {
        return SharedString::new_static(t);
    }
    let template = template.unwrap_or(key);
    let arg = |name: &str| args.iter().find(|(n, _)| *n == name).map(|(_, v)| *v);
    // Spanish cadence phrases need the plural unit when the interval spans
    // several units (the subscription formatter passes a singular unit).
    let plural_unit = if resolved == "es"
        && key == "settings.subscriptions.everyN"
        && arg("count").and_then(|c| c.trim().parse::<f64>().ok()) != Some(1.0)
    {
        match arg("unit") {
            Some("mes") => Some("meses"),
            Some("año") => Some("años"),
            _ => None,
        }
    } else {
        None
    };
    let platform_name = platform.unwrap_or("default");

    // Replace /\{([a-zA-Z0-9_]+)\}/g.
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let name_len = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(after.len());
        if name_len > 0 && after[name_len..].starts_with('}') {
            let name = &after[..name_len];
            let value = if name == "unit" {
                plural_unit.or_else(|| arg(name))
            } else {
                arg(name).or_else(|| platform_param(platform_name, name))
            };
            out.push_str(value.unwrap_or(""));
            rest = &after[name_len + 1..];
        } else {
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out.into()
}

// ---------------------------------------------------------------------------
// Active language

#[derive(Clone, Copy)]
struct Active {
    #[allow(dead_code)]
    /// Normalised setting: `auto` or a locale code.
    language: &'static str,
    /// Resolved dictionary locale.
    locale: &'static str,
}

impl Active {
    fn new(language: &'static str) -> Self {
        Active { language, locale: resolve_locale(language, system_languages()) }
    }
}

#[cfg(not(test))]
mod store {
    use std::sync::RwLock;

    use super::*;

    fn active() -> &'static RwLock<Active> {
        static ACTIVE: OnceLock<RwLock<Active>> = OnceLock::new();
        ACTIVE.get_or_init(|| RwLock::new(Active::new("auto")))
    }

    pub fn get() -> Active {
        active().read().map(|a| *a).unwrap_or(Active { language: "auto", locale: "en" })
    }

    pub fn set(value: Active) {
        if let Ok(mut a) = active().write() {
            *a = value;
        }
    }
}

/// Tests run side by side, each on its own thread with its own language: one
/// that changes it cannot disturb those that compare translated text.
#[cfg(test)]
mod store {
    use super::*;

    thread_local! {
        static ACTIVE: std::cell::Cell<Active> = std::cell::Cell::new(Active::new("auto"));
    }

    pub fn get() -> Active {
        ACTIVE.get()
    }

    pub fn set(value: Active) {
        ACTIVE.set(value);
    }
}

/// Select the interface language: `auto` or a code such as `zh-CN`
/// (anything unrecognised means `auto`, like upstream `normalizeLanguage`).
pub fn set_language(code: &str) {
    store::set(Active::new(normalize_language(code)));
}

/// The normalised language setting (`auto` or a locale code).
#[allow(dead_code)]
pub fn current_language() -> &'static str {
    store::get().language
}

/// The locale actually used for lookups (`auto` resolved from the system).
pub fn resolved_language() -> &'static str {
    store::get().locale
}

/// Regional locale for calendar rules such as the first weekday
/// (upstream `currentCalendarLocale`, without the hidden settings overrides).
#[allow(dead_code)] // week starts for the fixed period ranges (M4)
pub fn calendar_locale() -> String {
    resolve_regional_locale(system_languages())
}

/// Translate `key` in the active language, falling back to English.
pub fn t(key: &str) -> SharedString {
    translate(resolved_language(), key, &[], Some(PLATFORM))
}

/// Translate with `{name}` placeholders replaced.
pub fn t_with(key: &str, args: &[(&str, &str)]) -> SharedString {
    translate(resolved_language(), key, args, Some(PLATFORM))
}

/// Let tm-core's own labels (relative ages, page ranges, …) follow the
/// active language.
pub fn install_core_translator() {
    tm_core::l10n::set_translator(|key, args| Some(t_with(key, args).to_string()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn langs(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[::core::prelude::v1::test]
    fn every_locale_parses_with_the_same_keys() {
        let en = dictionary("en").unwrap();
        assert!(en.len() > 2000);
        for locale in LOCALES {
            let dict = dictionary(locale).unwrap();
            assert_eq!(dict.len(), en.len(), "{locale}");
        }
        for language in LANGUAGES {
            assert_eq!(translate("en", language.label_key, &[], None), language.native);
        }
    }

    #[::core::prelude::v1::test]
    fn translates_and_falls_back() {
        assert_eq!(translate("en", "settings.language.title", &[], None), "Language");
        assert_eq!(translate("zh-TW", "settings.language.title", &[], None), "語言");
        assert_eq!(translate("ja", "settings.language.english", &[], None), "English");
        // `auto` and unknown locales read English.
        assert_eq!(translate("auto", "settings.language.title", &[], None), "Language");
        assert_eq!(translate("fr", "settings.language.title", &[], None), "Language");
        // Missing everywhere → the key.
        assert_eq!(translate("ko", "no.such.key", &[], None), "no.such.key");
    }

    #[::core::prelude::v1::test]
    fn falls_back_to_english_for_missing_keys() {
        // No real gaps exist today, so check the lookup chain directly.
        assert_eq!(lookup("es", "settings.language.title", None), Some("Idioma"));
        assert!(dictionary("xx").is_none());
        assert_eq!(lookup("xx", "settings.language.title", None), Some("Language"));
    }

    #[::core::prelude::v1::test]
    fn platform_variants() {
        assert_eq!(translate("en", "settings.display.hideAppIcon@darwin", &[], None), "Hide Dock icon");
        assert_eq!(translate("en", "settings.display.hideAppIcon", &[], Some("darwin")), "Hide Dock icon");
        let base = translate("en", "settings.display.hideAppIcon", &[], None);
        assert_ne!(base, "Hide Dock icon");
        assert_eq!(translate("en", "settings.display.hideAppIcon", &[], Some("linux")), base);
    }

    #[::core::prelude::v1::test]
    fn placeholders() {
        assert_eq!(
            translate("en", "settings.appUpdate.latestWithStatus", &[("version", "1.2"), ("status", "ok")], None),
            "v1.2 (ok)"
        );
        // Missing params become empty, like upstream.
        assert_eq!(translate("en", "settings.appUpdate.latestWithStatus", &[("version", "1.2")], None), "v1.2 ()");
        // Unknown key keeps its text but still substitutes.
        assert_eq!(translate("en", "x {a} {b-c} {", &[("a", "1")], None), "x 1 {b-c} {");
        // Platform params fill in without being passed.
        assert_eq!(translate("en", "{devtoolsKeys}", &[], Some("darwin")), "Cmd+Opt+I");
        assert_eq!(translate("en", "{devtoolsKeys}", &[], None), "F12");
    }

    #[::core::prelude::v1::test]
    fn spanish_plural_units() {
        let key = "settings.subscriptions.everyN";
        let two = translate("es", key, &[("count", "2"), ("unit", "mes")], None);
        assert!(two.contains("meses"), "{two}");
        let one = translate("es", key, &[("count", "1"), ("unit", "mes")], None);
        assert!(!one.contains("meses") && one.contains("mes"), "{one}");
        let en = translate("en", key, &[("count", "2"), ("unit", "month")], None);
        assert!(en.contains("month") && !en.contains("months"), "{en}");
    }

    #[::core::prelude::v1::test]
    fn resolves_tags_like_upstream() {
        let cases = [
            ("zh", Some("zh-TW")),
            ("zh-Hant-CN", Some("zh-TW")),
            ("zh_HK", Some("zh-TW")),
            ("zh-Hans", Some("zh-CN")),
            ("zh-CN", Some("zh-CN")),
            ("zh-SG", Some("zh-CN")),
            ("ko-KR", Some("ko")),
            ("kr", Some("ko")),
            ("ja_JP", Some("ja")),
            ("pt-PT", Some("pt-BR")),
            ("pt", Some("pt-BR")),
            ("es-419", Some("es")),
            ("en-GB", Some("en")),
            ("fr-FR", None),
            ("", None),
            // `-tw\b`: a longer subtag is not a region match.
            ("en-twx", Some("en")),
        ];
        for (tag, want) in cases {
            assert_eq!(locale_from_tag(tag), want, "{tag}");
        }
        assert_eq!(normalize_language("AUTO"), "auto");
        assert_eq!(normalize_language("fr"), "auto");
        assert_eq!(normalize_language("zh_cn"), "zh-CN");
    }

    #[::core::prelude::v1::test]
    fn resolves_auto_from_preferences() {
        assert_eq!(resolve_locale("auto", &langs(&["fr-FR", "ja-JP", "en"])), "ja");
        assert_eq!(resolve_locale("auto", &langs(&["fr-FR"])), "en");
        assert_eq!(resolve_locale("auto", &[]), "en");
        assert_eq!(resolve_locale("ko", &langs(&["ja"])), "ko");
        assert_eq!(resolve_locale("bogus", &langs(&["es-MX"])), "es");
        assert_eq!(resolve_regional_locale(&langs(&["auto", "en_gb"])), "en-GB");
        assert_eq!(resolve_regional_locale(&langs(&["zh-hant-tw"])), "zh-Hant-TW");
        assert_eq!(resolve_regional_locale(&langs(&["!!", "es-419"])), "es-419");
        assert_eq!(resolve_regional_locale(&[]), "en");
    }

    #[::core::prelude::v1::test]
    fn active_language() {
        set_language("zh_CN");
        assert_eq!(current_language(), "zh-CN");
        assert_eq!(resolved_language(), "zh-CN");
        assert_eq!(t("settings.language.title"), "语言");
        assert_eq!(t_with("settings.appUpdate.availableShort", &[("version", "2.0")]), "v2.0 可更新");
        set_language("nonsense");
        assert_eq!(current_language(), "auto");
        assert_eq!(resolved_language(), resolve_locale("auto", system_languages()));
        set_language("en");
        assert_eq!(t("settings.language.title"), "Language");
        // Another test's thread keeps its own.
        let other = std::thread::spawn(current_language).join().unwrap();
        assert_eq!(other, "auto");
    }
}
