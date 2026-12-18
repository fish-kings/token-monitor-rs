//! Interface translations (upstream `renderer/i18n.js`).
//! Placeholder: owned by the M3 i18n work. `t` returns the key until the
//! locale tables land.

use gpui_kit::SharedString;

/// Translate `key` in the active language, falling back to English.
pub fn t(key: &str) -> SharedString {
    SharedString::from(key.to_string())
}

/// Translate with `{name}` placeholders replaced.
pub fn t_with(key: &str, args: &[(&str, &str)]) -> SharedString {
    let mut s = t(key).to_string();
    for (name, value) in args {
        s = s.replace(&format!("{{{name}}}"), value);
    }
    s.into()
}

/// Select the interface language: `auto` or a code such as `zh-CN`.
pub fn set_language(_code: &str) {}
