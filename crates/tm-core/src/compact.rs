//! Compact token counts (upstream `shared/compactTokens.js`): western
//! `K/M/B`, or the East Asian `萬/億` family when the user picked localized
//! units and the interface locale is Chinese, Japanese or Korean.
//!
//! The app sets the active unit system and locale once per change
//! (`set_active`); `format` then renders like upstream `formatCompact`.

use std::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Units {
    Western,
    Localized,
}

impl Units {
    /// `normalizeCompactTokenUnits`
    pub fn from_setting(value: &str) -> Self {
        if value == "localized" { Units::Localized } else { Units::Western }
    }
}

fn normalized_locale(locale: &str) -> String {
    locale.replace('_', "-").to_lowercase()
}

/// `supportsLocalizedCompactTokenUnits`: zh, ja and ko.
pub fn supports_localized(locale: &str) -> bool {
    let l = normalized_locale(locale);
    ["zh", "ja", "ko"].iter().any(|p| l == *p || l.starts_with(&format!("{p}-")))
}

/// `effectiveCompactTokenUnits`
pub fn effective_units(units: Units, locale: &str) -> Units {
    if units == Units::Localized && supports_localized(locale) { Units::Localized } else { Units::Western }
}

/// `localizedSuffixes`
fn localized_suffixes(locale: &str) -> [&'static str; 2] {
    let l = normalized_locale(locale);
    if l.starts_with("ko") {
        return ["만", "억"];
    }
    let simplified = l.starts_with("zh-hans")
        || ((l == "zh" || l.starts_with("zh-")) && l.split('-').skip(1).any(|part| matches!(part, "cn" | "sg" | "my")));
    if simplified {
        return ["万", "亿"];
    }
    if l.starts_with("ja") {
        return ["万", "億"];
    }
    ["萬", "億"]
}

/// `compactTokenUnitThreshold`: the smallest value that gets a unit.
pub fn threshold(units: Units, locale: &str) -> u64 {
    if effective_units(units, locale) == Units::Localized { 10_000 } else { 1_000 }
}

/// `formatCompactTokens(value, unitSystem, locale)` with default options.
pub fn format_tokens(value: f64, units: Units, locale: &str) -> String {
    let effective = effective_units(units, locale);
    let num = value.round();
    let abs = num.abs();
    let table: Vec<(f64, &str)> = match effective {
        Units::Western => vec![(1e3, "K"), (1e6, "M"), (1e9, "B")],
        Units::Localized => {
            let [ten_thousand, hundred_million] = localized_suffixes(locale);
            vec![(1e4, ten_thousand), (1e8, hundred_million)]
        }
    };
    let Some(mut index) = table.iter().rposition(|(divisor, _)| abs >= *divisor) else {
        return format!("{num}");
    };
    let scaled = |i: usize| {
        let v = num / table[i].0;
        let digits = if effective == Units::Localized && v.abs() < 10.0 { 2 } else { 1 };
        format!("{v:.digits$}")
    };
    let mut display = scaled(index);
    let boundary = if effective == Units::Localized { 10_000.0 } else { 1_000.0 };
    if display.parse::<f64>().unwrap_or(0.0).abs() >= boundary && index < table.len() - 1 {
        index += 1;
        display = scaled(index);
    }
    if display.contains('.') {
        display = display.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    format!("{display}{}", table[index].1)
}

static ACTIVE: RwLock<Option<(Units, String)>> = RwLock::new(None);

/// Set the unit preference and interface locale `format` uses.
pub fn set_active(units: Units, locale: &str) {
    if let Ok(mut a) = ACTIVE.write() {
        *a = Some((units, locale.to_string()));
    }
}

/// The active preference (western / `en` until the app sets one).
pub fn active() -> (Units, String) {
    ACTIVE.read().ok().and_then(|a| a.clone()).unwrap_or((Units::Western, "en".into()))
}

/// Upstream `formatCompact(value)`: the active units and locale.
pub fn format(value: f64) -> String {
    let (units, locale) = active();
    format_tokens(value, units, &locale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn western() {
        let f = |v: f64| format_tokens(v, Units::Western, "en");
        assert_eq!(f(999.0), "999");
        assert_eq!(f(1_000.0), "1K");
        assert_eq!(f(121_600_000.0), "121.6M");
        assert_eq!(f(999_960.0), "1M");
        assert_eq!(f(1_383_268_511.0), "1.4B");
        // Localized units fall back to western outside CJK locales.
        assert_eq!(format_tokens(12_345.0, Units::Localized, "en"), "12.3K");
    }

    #[test]
    fn localized() {
        assert_eq!(format_tokens(12_345.0, Units::Localized, "zh-CN"), "1.23万");
        assert_eq!(format_tokens(123_456.0, Units::Localized, "zh-TW"), "12.3萬");
        assert_eq!(format_tokens(9_999.0, Units::Localized, "ja"), "9999");
        assert_eq!(format_tokens(250_000_000.0, Units::Localized, "ja"), "2.5億");
        assert_eq!(format_tokens(99_999_999.0, Units::Localized, "ko"), "1억");
        assert_eq!(format_tokens(1_383_268_511.0, Units::Localized, "zh-CN"), "13.8亿");
        assert_eq!(threshold(Units::Localized, "zh-CN"), 10_000);
        assert_eq!(threshold(Units::Localized, "es"), 1_000);
    }
}
