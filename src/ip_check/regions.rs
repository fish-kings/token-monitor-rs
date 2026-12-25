//! Country names for the IP check. The lookup names countries in English;
//! Chinese interfaces show them in Chinese (`ccZh2` uses the browser's
//! `Intl.DisplayNames`, which has no counterpart here).

/// `code zh-CN zh-TW` per line.
const TABLE: &str = include_str!("regions-zh.txt");

fn rows() -> impl Iterator<Item = [&'static str; 3]> {
    TABLE.lines().filter(|l| !l.starts_with('#')).filter_map(|line| {
        let mut parts = line.split(' ');
        Some([parts.next()?, parts.next()?, parts.next()?])
    })
}

/// `ccZh2(cc, fallback)` for `locale`: the Chinese name in a Chinese
/// interface, else the lookup's own name, else the code.
pub fn name(code: &str, fallback: &str, locale: &str) -> String {
    let code = code.trim().to_uppercase();
    let column = match locale {
        "zh-CN" => Some(1),
        "zh-TW" => Some(2),
        _ => None,
    };
    if let Some(column) = column
        && let Some(row) = rows().find(|row| row[0] == code)
    {
        return row[column].to_string();
    }
    if fallback.trim().is_empty() { code } else { fallback.trim().to_string() }
}

/// The code of the country a Chinese address starts with
/// (`美国 加利福尼亚州 …`), for its flag while there are no details.
pub fn code_of_address(address: &str) -> Option<&'static str> {
    let country = address.split_whitespace().next()?;
    let country = country.strip_prefix("中国").filter(|rest| !rest.is_empty()).unwrap_or(country);
    let known = |row: &[&str; 3]| row[1] == country || (row[0] == "TW" && matches!(country, "台湾" | "台灣"));
    rows().find(known).map(|row| row[0])
}

/// The flag emoji of a two-letter code.
pub fn flag(code: &str) -> Option<String> {
    let code = code.trim().to_uppercase();
    if code.len() != 2 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
        return None;
    }
    code.bytes().map(|b| char::from_u32(0x1f1e6 + u32::from(b - b'A'))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn names_follow_the_interface_language() {
        assert_eq!(rows().count(), 250);
        assert_eq!(name("us", "United States", "zh-CN"), "美国");
        assert_eq!(name("US", "United States", "zh-TW"), "美國");
        assert_eq!(name("us", "United States", "en"), "United States");
        assert_eq!(name("us", "", "ja"), "US");
        assert_eq!((name("tw", "", "zh-CN"), name("hk", "", "zh-CN")), ("台湾省".into(), "香港".into()));
        assert_eq!(name("zz", "Nowhere", "zh-CN"), "Nowhere");
        assert_eq!(name("", "", "zh-CN"), "");
    }

    #[::core::prelude::v1::test]
    fn flags_and_addresses() {
        assert_eq!(flag("us").as_deref(), Some("🇺🇸"));
        assert_eq!(flag("usa"), None);
        assert_eq!(flag("é"), None);
        assert_eq!(code_of_address("美国 加利福尼亚州 洛杉矶 — DMIT"), Some("US"));
        assert_eq!(code_of_address("中国 上海 — 电信"), Some("CN"));
        assert_eq!(code_of_address("中国香港 — X"), Some("HK"));
        assert_eq!(code_of_address(""), None);
    }
}
