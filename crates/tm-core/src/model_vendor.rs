//! Model → vendor mark, and the model colour fallbacks.
//!
//! Port of upstream `modelVendorFor` (`src/shared/vendorPresentation.js`),
//! `modelColor`/`fallbackModelColors` (`renderer/usageCharts.js`) and
//! `stableColor` (`renderer/app.js`). The patterns are kept verbatim and in
//! the same order: the first match wins.

use std::sync::LazyLock;

use regex::Regex;

use crate::catalog::{self, BarPaint};

/// `(pattern, vendor)` in upstream order. `\b` is ASCII-only in JS, hence
/// `(?-u:\b)`.
const PATTERNS: &[(&str, &str)] = &[
    // Cursor merged into Grok (user decision): its Auto model wears Grok's mark.
    (r"^(cursor-)?auto$", "grok"),
    (r"(?:^\s*|[/])ernie(?:[-_.:\s][^/]*)?$", "ernie"),
    (r"claude|anthropic|sonnet|opus|haiku", "claude"),
    (r"gpt|openai|codex|^o[134](?:-|$)|o[134]-(mini|pro|preview)|chatgpt", "codex"),
    (r"gemini|gemma|google", "gemini"),
    (r"grok|xai", "xai"),
    (r"deepseek", "deepseek"),
    (r"nemotron|nvidia", "nvidia"),
    (r"llama|meta|(?:^|[^a-z0-9])muse-(?:spark|wonder|glimmer|image|voice)(?:-|$)", "meta"),
    (r"mistral|mixtral|codestral", "mistral"),
    (r"qwen|qwq|qvq|qmodel", "qwen"),
    (r"kimi|moonshot|k2d6-agent|k3-agent|(?:^|[^a-z0-9])k[23](?:[^a-z0-9]|$)", "kimi"),
    (r"chatglm|(?-u:\b)glm-|(?-u:\b)zai(?-u:\b)|z\.ai|zhipu", "zai"),
    (r"cohere|command-r", "cohere"),
    (r"mimo|xiaomi", "xiaomi"),
    (r"minimax|(?-u:\b)abab", "minimax"),
    (r"doubao|(?-u:\b)seed(?:-|$)", "doubao"),
    (r"stepfun|step-", "stepfun"),
    (r"hy[0-9]|hunyuan", "hunyuan"),
    (r"^swe[-_]|devin|cognition", "devin"),
    (r"inkling|thinking[ -]?machines", "thinkingmachines"),
    (r"^big-pickle$", "opencode"),
];

static COMPILED: LazyLock<Vec<(Regex, &'static str)>> =
    LazyLock::new(|| PATTERNS.iter().map(|(p, v)| (Regex::new(p).expect("model vendor pattern"), *v)).collect());

/// `modelVendorFor(model)`: the vendor mark id for a model name, if any.
pub fn model_vendor_for(model: &str) -> Option<&'static str> {
    let name = model.to_lowercase();
    COMPILED.iter().find(|(re, _)| re.is_match(&name)).map(|(_, v)| *v)
}

/// `fallbackModelColors` (usageCharts.js).
pub const FALLBACK_MODEL_COLORS: [u32; 6] = [0x6ab4f0, 0x5fbf8a, 0xa57df0, 0xd97bc4, 0xf0d66a, 0xf06a7b];

/// How a model vendor's mark looks in a breakdown row: artwork stem and bar
/// paint. The model vendor `gemini` keeps its own mark and blue
/// (`VENDOR_PRESENTATION`), not the Gemini CLI client's (`CLIENT_PRESENTATION`).
pub fn vendor_mark(vendor: &str) -> Option<(&'static str, BarPaint)> {
    if vendor == "gemini" {
        return Some(("gemini", BarPaint::Rgb(0x4285f4)));
    }
    catalog::vendor(vendor).map(|v| (v.icon, v.bar_paint()))
}

/// The hash `modelColor` uses for an unrecognised model: UTF-16 units of the
/// lower-cased name, `hash * 31 + unit`, wrapped to i32.
pub fn fallback_model_color(model: &str) -> u32 {
    let name = model.to_lowercase();
    let mut hash: i32 = 0;
    for unit in name.encode_utf16() {
        hash = hash.wrapping_mul(31).wrapping_add(unit as i32);
    }
    FALLBACK_MODEL_COLORS[((hash as i64).abs() % FALLBACK_MODEL_COLORS.len() as i64) as usize]
}

/// `modelColor(model)`: the vendor's paint, else the stable fallback colour.
pub fn model_paint(model: &str) -> BarPaint {
    model_vendor_for(model)
        .and_then(vendor_mark)
        .map(|(_, paint)| paint)
        .unwrap_or_else(|| BarPaint::Rgb(fallback_model_color(model)))
}

/// `stableColor(value, colors)` (app.js): iterates code points and hashes the
/// first UTF-16 unit of each.
pub fn stable_color(value: &str, colors: &[u32]) -> u32 {
    let mut hash: i32 = 0;
    for ch in value.chars() {
        let mut buf = [0u16; 2];
        let unit = ch.encode_utf16(&mut buf)[0];
        hash = (hash << 5).wrapping_sub(hash).wrapping_add(unit as i32);
    }
    colors[((hash as i64).abs() % colors.len() as i64) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_vendors_in_upstream_order() {
        let cases = [
            ("auto", Some("grok")),
            ("cursor-auto", Some("grok")),
            ("ernie-4.5-turbo", Some("ernie")),
            ("baidu/ernie-x1", Some("ernie")),
            ("claude-opus-4-1", Some("claude")),
            ("Claude-Sonnet-4", Some("claude")),
            ("gpt-5.2-codex", Some("codex")),
            ("o3", Some("codex")),
            ("o4-mini", Some("codex")),
            ("gemini-2.5-pro", Some("gemini")),
            ("gemma-3", Some("gemini")),
            ("grok-4", Some("xai")),
            ("deepseek-v3", Some("deepseek")),
            ("nemotron-70b", Some("nvidia")),
            ("llama-3.1", Some("meta")),
            ("muse-spark-1", Some("meta")),
            ("codestral-latest", Some("mistral")),
            ("qwen3-coder", Some("qwen")),
            ("kimi-k2", Some("kimi")),
            ("k3", Some("kimi")),
            ("k3-256k", Some("kimi")),
            ("glm-4.6", Some("zai")),
            ("z.ai/foo", Some("zai")),
            ("command-r-plus", Some("cohere")),
            ("mimo-v2", Some("xiaomi")),
            ("minimax-m2", Some("minimax")),
            ("abab6.5", Some("minimax")),
            ("doubao-pro", Some("doubao")),
            ("seed-1.6", Some("doubao")),
            ("step-3", Some("stepfun")),
            ("hy3-preview", Some("hunyuan")),
            ("swe-1.5", Some("devin")),
            ("inkling-2-small", Some("thinkingmachines")),
            ("big-pickle", Some("opencode")),
            ("unknown", None),
            ("my-model", None),
        ];
        for (model, vendor) in cases {
            assert_eq!(model_vendor_for(model), vendor, "{model}");
        }
    }

    #[test]
    fn earlier_patterns_win() {
        // "claude" is checked before "codex"/"gpt".
        assert_eq!(model_vendor_for("claude-gpt-bridge"), Some("claude"));
        // `k2` inside a word is not Kimi.
        assert_eq!(model_vendor_for("tok2x"), None);
        // `glm-` needs a word boundary.
        assert_eq!(model_vendor_for("xglm-1"), None);
    }

    #[test]
    fn hashes_match_js() {
        // JS: let h=0; for (c of 'my-model') h=(h*31+c.charCodeAt(0))|0; Math.abs(h)%6
        let mut h: i64 = 0;
        for c in "my-model".chars() {
            h = ((h * 31 + c as i64) as i32) as i64;
        }
        assert_eq!(fallback_model_color("My-Model"), FALLBACK_MODEL_COLORS[(h.abs() % 6) as usize]);
        assert_eq!(stable_color("my-model", &FALLBACK_MODEL_COLORS), FALLBACK_MODEL_COLORS[(h.abs() % 6) as usize]);
        assert_eq!(stable_color("", &[1, 2, 3]), 1);
    }

    #[test]
    fn gemini_keeps_model_vendor_mark() {
        assert_eq!(vendor_mark("gemini"), Some(("gemini", BarPaint::Rgb(0x4285f4))));
        assert_eq!(model_paint("gemini-3-pro"), BarPaint::Rgb(0x4285f4));
        assert!(matches!(model_paint("claude-x"), BarPaint::Rgb(0xcc7c5e)));
    }
}
