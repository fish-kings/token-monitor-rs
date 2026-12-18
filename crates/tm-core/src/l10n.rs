//! Translation hook for the few labels tm-core formats itself.
//!
//! tm-core has no dictionaries: the app installs its translator (upstream
//! `t(key, params)`) once at startup. Until then — and in tm-core's own
//! tests — every call renders the English template passed alongside the key,
//! which is the upstream English text of that key.

use std::sync::OnceLock;

/// `t(key, params)`: the translated, substituted text (or `None` to fall
/// back to the English template).
pub type Translator = fn(key: &str, args: &[(&str, &str)]) -> Option<String>;

static TRANSLATOR: OnceLock<Translator> = OnceLock::new();

/// Install the app's translator (first call wins).
pub fn set_translator(translator: Translator) {
    let _ = TRANSLATOR.set(translator);
}

/// Translate `key`, falling back to `english` with `{name}` placeholders
/// replaced from `args`.
pub fn tr(key: &str, english: &str, args: &[(&str, &str)]) -> String {
    if let Some(text) = TRANSLATOR.get().and_then(|t| t(key, args)) {
        return text;
    }
    let mut out = english.to_string();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_fallback_substitutes() {
        assert_eq!(tr("x.y", "{n} of {total}", &[("n", "1"), ("total", "3")]), "1 of 3");
    }
}
