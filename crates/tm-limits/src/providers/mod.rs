//! Built-in limits providers: one file per provider (`<id>.rs`), one
//! registration line per provider below, in catalog order. See the crate
//! README ("Adding a provider").

use std::sync::Arc;

use crate::provider::LimitsProvider;

/// A scriptable provider for runtime tests (never registered).
pub mod fake;
/// Shared provider helpers (`limits/providerHelpers.js`).
pub mod helpers;

// Provider modules (one line each, catalog order):
pub mod alibaba;
pub mod antigravity;
pub mod claude;
pub mod cline;
pub mod codex;
pub mod commandcode;
pub mod copilot;
pub mod cursor;
pub mod deepseek;
pub mod devin;
pub mod factory;
pub mod gemini;
pub mod grok;
mod group_a_util;
mod group_b_util;
mod group_c_util;
mod group_d_util;
pub mod hark;
pub mod hermes;
pub mod kimi;
pub mod kiro;
pub mod manus;
pub mod mimo;
pub mod minimax;
pub mod mistral;
pub mod muse;
pub mod notion;
pub mod ollama;
pub mod opencode;
pub mod opencode_free;
pub mod opendesign;
pub mod openrouter;
pub mod qoder;
pub mod stepfun;
pub mod thirdparty;
pub mod trae;
pub mod typesafe;
pub mod volcengine;
pub mod workbuddy;
pub mod zai;
pub mod zaiteam;
pub mod zed;

/// Every built-in provider.
pub fn builtin() -> Vec<Arc<dyn LimitsProvider>> {
    vec![
        // Registrations (one line each, catalog order):
        Arc::new(claude::ClaudeLimits::new()),
        Arc::new(codex::CodexLimits::new()),
        Arc::new(typesafe::TypesafeLimits::new()),
        Arc::new(factory::FactoryLimits::new()),
        Arc::new(qoder::QoderLimits::new()),
        Arc::new(hermes::HermesLimits::new()),
        Arc::new(devin::DevinLimits::new()),
        Arc::new(minimax::MinimaxLimits::new()),
        Arc::new(commandcode::CommandcodeLimits::new()),
        Arc::new(cline::ClineLimits::new()),
        Arc::new(kiro::KiroLimits::new()),
        Arc::new(copilot::CopilotLimits::new()),
        // No Cursor registration: Cursor merged into Grok (user decision).
        Arc::new(opencode::OpencodeLimits::new()),
        Arc::new(opencode_free::OpencodeFreeModels),
        Arc::new(opendesign::OpendesignLimits::new()),
        Arc::new(zai::ZaiLimits::new()),
        Arc::new(zaiteam::ZaiTeamLimits::new()),
        Arc::new(mistral::MistralLimits::new()),
        Arc::new(deepseek::DeepSeekLimits::new()),
        Arc::new(stepfun::StepfunLimits::new()),
        Arc::new(muse::MuseLimits::new()),
        Arc::new(antigravity::AntigravityLimits::new()),
        Arc::new(notion::NotionLimits::new()),
        Arc::new(zed::ZedLimits::new()),
        Arc::new(trae::TraeLimits::new()),
        Arc::new(alibaba::AlibabaLimits::new()),
        Arc::new(openrouter::OpenRouterLimits::new()),
        Arc::new(hark::HarkLimits::new()),
        Arc::new(manus::ManusLimits::new()),
        Arc::new(gemini::GeminiLimits::new()),
        Arc::new(kimi::KimiLimits::new()),
        Arc::new(grok::GrokLimits::new()),
        Arc::new(ollama::OllamaLimits::new()),
        Arc::new(volcengine::VolcengineLimits::new()),
        Arc::new(workbuddy::WorkbuddyLimits::new()),
        Arc::new(mimo::MimoLimits::new()),
        Arc::new(thirdparty::ThirdPartyLimits::new()),
    ]
}
