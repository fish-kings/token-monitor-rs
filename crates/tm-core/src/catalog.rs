//! Client and vendor identity: id, label, brand colour and icon.
//!
//! Mirrors upstream `src/shared/clientCatalog.js` (identity and display order)
//! and `src/shared/vendorPresentation.js` (colour and mark). The table below is
//! generated from those files; edit them upstream and regenerate rather than
//! hand-editing rows.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vendor {
    pub id: &'static str,
    pub label: &'static str,
    /// Brand colour, `#rrggbb`.
    pub color: Option<&'static str>,
    /// The widget's colour when it differs from `color`.
    pub widget_color: Option<&'static str>,
    /// Paint the bar with the text colour: the brand colour is black or too
    /// dark to read on the glass.
    pub widget_ink: bool,
    /// File stem under `assets/icons/brands/`.
    pub icon: &'static str,
    pub default_tracked: bool,
}

/// Fallback bar colour (`DEFAULT_VENDOR_COLOR`).
pub const DEFAULT_VENDOR_COLOR: u32 = 0x6ab4f0;

/// How a row's bar is painted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarPaint {
    Rgb(u32),
    /// The theme's text colour.
    Ink,
}

impl Vendor {
    pub fn bar_paint(&self) -> BarPaint {
        if self.widget_ink {
            return BarPaint::Ink;
        }
        self.widget_color
            .or(self.color)
            .and_then(parse_hex)
            .map(BarPaint::Rgb)
            .unwrap_or(BarPaint::Rgb(DEFAULT_VENDOR_COLOR))
    }
}

pub fn parse_hex(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    (hex.len() == 6).then(|| u32::from_str_radix(hex, 16).ok()).flatten()
}

/// Clients folded into another one (user decision, a deliberate deviation
/// from upstream): Cursor merged into Grok, so Cursor-attributed usage,
/// sessions and history display as Grok and Cursor is no client of its own.
pub const MERGED_CLIENTS: &[(&str, &str)] = &[("cursor", "grok")];

/// The client `id` displays as ([`MERGED_CLIENTS`]); other ids unchanged.
pub fn merged_client_id(id: &str) -> &str {
    MERGED_CLIENTS.iter().find(|(from, _)| *from == id).map_or(id, |(_, to)| to)
}

pub fn client(id: &str) -> Option<&'static Vendor> {
    CLIENTS.iter().find(|c| c.id == id)
}

pub fn vendor(id: &str) -> Option<&'static Vendor> {
    client(id).or_else(|| VENDORS.iter().find(|v| v.id == id))
}

pub fn client_label(id: &str) -> String {
    client(id).map(|c| c.label.to_string()).unwrap_or_else(|| id.to_string())
}

pub fn default_client_ids() -> Vec<&'static str> {
    CLIENTS.iter().filter(|c| c.default_tracked).map(|c| c.id).collect()
}

/// Display position of a client in the catalog; unknown ids sort last.
pub fn display_index(id: &str) -> usize {
    CLIENTS.iter().position(|c| c.id == id).unwrap_or(usize::MAX)
}

// Generated from upstream src/shared/clientCatalog.js + vendorPresentation.js.
pub const CLIENTS: &[Vendor] = &[
    Vendor {
        id: "claude",
        label: "Claude",
        color: Some("#cc7c5e"),
        widget_color: None,
        widget_ink: false,
        icon: "claude",
        default_tracked: true,
    },
    Vendor {
        id: "codex",
        label: "Codex",
        color: Some("#49a3b0"),
        widget_color: None,
        widget_ink: false,
        icon: "codex",
        default_tracked: true,
    },
    Vendor {
        id: "opencode",
        label: "OpenCode",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "opencode",
        default_tracked: true,
    },
    Vendor {
        id: "hermes",
        label: "Hermes Agent",
        color: Some("#d4af37"),
        widget_color: None,
        widget_ink: false,
        icon: "hermes-agent",
        default_tracked: true,
    },
    Vendor {
        id: "openclaw",
        label: "OpenClaw",
        color: Some("#ff4d4d"),
        widget_color: None,
        widget_ink: false,
        icon: "openclaw",
        default_tracked: true,
    },
    Vendor {
        id: "antigravity",
        label: "Antigravity",
        color: Some("#4285f4"),
        widget_color: None,
        widget_ink: false,
        icon: "antigravity",
        default_tracked: true,
    },
    Vendor {
        id: "gemini",
        label: "Gemini CLI",
        color: Some("#1E1E2E"),
        widget_color: None,
        widget_ink: true,
        icon: "gemini-cli",
        default_tracked: true,
    },
    Vendor {
        id: "cline",
        label: "Cline",
        color: Some("#9D4EDD"),
        widget_color: Some("#53616D"),
        widget_ink: false,
        icon: "cline",
        default_tracked: true,
    },
    Vendor {
        id: "amp",
        label: "Amp",
        color: Some("#F34E3F"),
        widget_color: None,
        widget_ink: false,
        icon: "amp",
        default_tracked: true,
    },
    Vendor {
        id: "droid",
        label: "Factory Droid",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "droid",
        default_tracked: true,
    },
    Vendor {
        id: "kimi",
        label: "Kimi",
        color: Some("#16191e"),
        widget_color: None,
        widget_ink: true,
        icon: "kimi",
        default_tracked: true,
    },
    Vendor {
        id: "qwen",
        label: "Qwen",
        color: Some("#615ced"),
        widget_color: Some("#7771F4"),
        widget_ink: false,
        icon: "qwen",
        default_tracked: true,
    },
    Vendor {
        id: "grok",
        label: "Grok Build",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "xai",
        default_tracked: true,
    },
    Vendor {
        id: "copilot",
        label: "GitHub Copilot",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "copilot",
        default_tracked: true,
    },
    Vendor {
        id: "pi",
        label: "Pi",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "pi",
        default_tracked: true,
    },
    Vendor {
        id: "omp",
        label: "Oh My Pi",
        color: Some("#ED4ABF"),
        widget_color: None,
        widget_ink: false,
        icon: "omp",
        default_tracked: true,
    },
    Vendor {
        id: "senpi",
        label: "OmO Native",
        color: Some("#00D4FF"),
        widget_color: None,
        widget_ink: false,
        icon: "senpi",
        default_tracked: true,
    },
    Vendor {
        id: "goose",
        label: "Goose",
        color: Some("#FFFFFF"),
        widget_color: None,
        widget_ink: false,
        icon: "goose",
        default_tracked: true,
    },
    Vendor {
        id: "zed",
        label: "Zed",
        color: Some("#4173e7"),
        widget_color: Some("#5C8BFF"),
        widget_ink: false,
        icon: "zed",
        default_tracked: true,
    },
    Vendor {
        id: "kilo",
        label: "Kilo",
        color: Some("#F8F676"),
        widget_color: None,
        widget_ink: false,
        icon: "kilo",
        default_tracked: true,
    },
    Vendor {
        id: "commandcode",
        label: "Command Code",
        color: Some("#8C4EDD"),
        widget_color: Some("#9D66E7"),
        widget_ink: false,
        icon: "commandcode",
        default_tracked: true,
    },
    Vendor {
        id: "mimo",
        label: "Xiaomi MiMo",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "xiaomi",
        default_tracked: true,
    },
    Vendor {
        id: "muse",
        label: "Muse Code",
        color: Some("#0866FF"),
        widget_color: None,
        widget_ink: false,
        icon: "meta",
        default_tracked: true,
    },
    Vendor {
        id: "zcode",
        label: "ZCode",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "zai",
        default_tracked: true,
    },
    Vendor {
        id: "kiro",
        label: "Kiro",
        color: Some("#9046FF"),
        widget_color: Some("#A66AFF"),
        widget_ink: false,
        icon: "kiro",
        default_tracked: true,
    },
    Vendor {
        id: "codebuddy",
        label: "CodeBuddy",
        color: Some("#6C4DFF"),
        widget_color: Some("#8064FF"),
        widget_ink: false,
        icon: "codebuddy",
        default_tracked: true,
    },
    Vendor {
        id: "workbuddy",
        label: "WorkBuddy",
        color: Some("#0DC8A5"),
        widget_color: None,
        widget_ink: false,
        icon: "workbuddy",
        default_tracked: true,
    },
    Vendor {
        id: "proma",
        label: "Proma",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "proma",
        default_tracked: true,
    },
    Vendor {
        id: "catpaw",
        label: "CatPaw",
        color: Some("#00FFA2"),
        widget_color: None,
        widget_ink: false,
        icon: "catpaw",
        default_tracked: false,
    },
    Vendor {
        id: "qoder",
        label: "Qoder",
        color: Some("#2ADB5C"),
        widget_color: None,
        widget_ink: false,
        icon: "qoder",
        default_tracked: true,
    },
    Vendor {
        id: "qodercn",
        label: "Qoder CN",
        color: Some("#2ADB5C"),
        widget_color: None,
        widget_ink: false,
        icon: "qodercn",
        default_tracked: true,
    },
    Vendor {
        id: "reasonix",
        label: "Reasonix",
        color: Some("#4d6bfe"),
        widget_color: None,
        widget_ink: false,
        icon: "reasonix",
        default_tracked: true,
    },
    Vendor {
        id: "dsh",
        label: "DeepSeek Harness",
        color: Some("#4d6bfe"),
        widget_color: None,
        widget_ink: false,
        icon: "dsh",
        default_tracked: true,
    },
    Vendor {
        id: "cherrystudio",
        label: "Cherry Studio",
        color: Some("#EA5E5D"),
        widget_color: None,
        widget_ink: false,
        icon: "cherrystudio",
        default_tracked: true,
    },
    Vendor {
        id: "lmstudio",
        label: "LM Studio",
        color: Some("#6C5CE7"),
        widget_color: Some("#8074E8"),
        widget_ink: false,
        icon: "lmstudio",
        default_tracked: true,
    },
    Vendor {
        id: "unsloth",
        label: "Unsloth",
        color: Some("#40B85A"),
        widget_color: None,
        widget_ink: false,
        icon: "unsloth",
        default_tracked: true,
    },
    Vendor {
        id: "devin",
        label: "Devin",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "devin",
        default_tracked: true,
    },
    Vendor {
        id: "fx",
        label: "fx",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "fx",
        default_tracked: true,
    },
    Vendor {
        id: "mcode",
        label: "MiniMax Code",
        color: Some("#f23f5d"),
        widget_color: None,
        widget_ink: false,
        icon: "minimax",
        default_tracked: true,
    },
    Vendor {
        id: "mistral",
        label: "Mistral Vibe",
        color: Some("#fa520f"),
        widget_color: None,
        widget_ink: false,
        icon: "mistral",
        default_tracked: true,
    },
    Vendor {
        id: "prime-agent",
        label: "Prime Agent",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "prime-agent",
        default_tracked: true,
    },
    Vendor {
        id: "jcode",
        label: "Jcode",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "jcode",
        default_tracked: true,
    },
    Vendor {
        id: "junie",
        label: "Junie",
        color: Some("#47E054"),
        widget_color: None,
        widget_ink: false,
        icon: "junie",
        default_tracked: true,
    },
    Vendor {
        id: "opencodereview",
        label: "OpenCodeReview",
        color: Some("#2BDE5E"),
        widget_color: None,
        widget_ink: false,
        icon: "opencodereview",
        default_tracked: true,
    },
];

pub const VENDORS: &[Vendor] = &[
    Vendor {
        id: "openrouter",
        label: "OpenRouter",
        color: Some("#6566F1"),
        widget_color: None,
        widget_ink: false,
        icon: "openrouter",
        default_tracked: false,
    },
    Vendor {
        id: "deepseek",
        label: "DeepSeek",
        color: Some("#4d6bfe"),
        widget_color: None,
        widget_ink: false,
        icon: "deepseek",
        default_tracked: false,
    },
    Vendor {
        id: "ernie",
        label: "ERNIE",
        color: Some("#167ADF"),
        widget_color: None,
        widget_ink: false,
        icon: "ernie",
        default_tracked: false,
    },
    Vendor {
        id: "xai",
        label: "xAI",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "grok",
        default_tracked: false,
    },
    Vendor {
        id: "meta",
        label: "Meta",
        color: Some("#1d65c1"),
        widget_color: Some("#4385DB"),
        widget_ink: false,
        icon: "meta",
        default_tracked: false,
    },
    Vendor {
        id: "moonshot",
        label: "Moonshot",
        color: Some("#16191e"),
        widget_color: None,
        widget_ink: true,
        icon: "moonshot",
        default_tracked: false,
    },
    Vendor {
        id: "zai",
        label: "GLM",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "zai",
        default_tracked: false,
    },
    Vendor {
        id: "zaiteam",
        label: "GLM Team",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "zai",
        default_tracked: false,
    },
    Vendor {
        id: "cohere",
        label: "Cohere",
        color: Some("#39594d"),
        widget_color: Some("#66937D"),
        widget_ink: false,
        icon: "cohere",
        default_tracked: false,
    },
    Vendor {
        id: "xiaomi",
        label: "Xiaomi",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "xiaomi",
        default_tracked: false,
    },
    Vendor {
        id: "minimax",
        label: "MiniMax",
        color: Some("#f23f5d"),
        widget_color: None,
        widget_ink: false,
        icon: "minimax",
        default_tracked: false,
    },
    Vendor {
        id: "doubao",
        label: "Doubao",
        color: Some("#1E37FC"),
        widget_color: Some("#5064FF"),
        widget_ink: false,
        icon: "doubao",
        default_tracked: false,
    },
    Vendor {
        id: "hunyuan",
        label: "Hunyuan",
        color: Some("#0053E0"),
        widget_color: Some("#277DE3"),
        widget_ink: false,
        icon: "hunyuan",
        default_tracked: false,
    },
    Vendor {
        id: "volcengine",
        label: "Volcengine",
        color: Some("#006EFF"),
        widget_color: Some("#2A88FF"),
        widget_ink: false,
        icon: "volcengine",
        default_tracked: false,
    },
    Vendor {
        id: "ollama",
        label: "Ollama",
        color: Some("#888888"),
        widget_color: None,
        widget_ink: true,
        icon: "ollama",
        default_tracked: false,
    },
    Vendor {
        id: "trae",
        label: "Trae CN",
        color: Some("#32F08C"),
        widget_color: None,
        widget_ink: false,
        icon: "trae",
        default_tracked: false,
    },
    Vendor {
        id: "alibaba",
        label: "Alibaba Cloud",
        color: Some("#615CED"),
        widget_color: Some("#7771F4"),
        widget_ink: false,
        icon: "alibaba",
        default_tracked: false,
    },
    Vendor {
        id: "stepfun",
        label: "StepFun",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "stepfun",
        default_tracked: false,
    },
    Vendor {
        id: "nvidia",
        label: "NVIDIA",
        color: Some("#74B71B"),
        widget_color: None,
        widget_ink: false,
        icon: "nvidia",
        default_tracked: false,
    },
    Vendor {
        id: "thinkingmachines",
        label: "Thinking Machines",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "thinkingmachines",
        default_tracked: false,
    },
    Vendor {
        id: "typesafe",
        label: "TypeSafe",
        color: Some("#000000"),
        widget_color: None,
        widget_ink: true,
        icon: "typesafe",
        default_tracked: false,
    },
    Vendor {
        id: "notion",
        label: "Notion AI",
        color: Some("#FFFFFF"),
        widget_color: None,
        widget_ink: false,
        icon: "notion",
        default_tracked: false,
    },
    Vendor {
        id: "manus",
        label: "Manus",
        color: Some("#FFFFFF"),
        widget_color: None,
        widget_ink: false,
        icon: "manus",
        default_tracked: false,
    },
    Vendor {
        id: "hark",
        label: "Hark",
        color: Some("#1C1C1C"),
        widget_color: None,
        widget_ink: true,
        icon: "hark",
        default_tracked: false,
    },
    Vendor {
        id: "opendesign",
        label: "OpenDesign",
        color: Some("#FFFFFF"),
        widget_color: None,
        widget_ink: false,
        icon: "opendesign",
        default_tracked: false,
    },
    Vendor {
        id: "thirdparty",
        label: "Third-party APIs",
        color: Some("#8090A6"),
        widget_color: None,
        widget_ink: false,
        icon: "thirdparty",
        default_tracked: false,
    },
    Vendor {
        id: "factory",
        label: "factory",
        color: None,
        widget_color: None,
        widget_ink: true,
        icon: "droid",
        default_tracked: false,
    },
    Vendor {
        id: "newapi",
        label: "newapi",
        color: None,
        widget_color: None,
        widget_ink: false,
        icon: "newapi",
        default_tracked: false,
    },
    Vendor {
        id: "sub2api",
        label: "sub2api",
        color: None,
        widget_color: None,
        widget_ink: false,
        icon: "sub2api",
        default_tracked: false,
    },
];
