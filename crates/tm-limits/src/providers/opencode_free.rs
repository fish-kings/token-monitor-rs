//! OpenCode's free models (this app's own provider, not upstream's): the
//! public model list of OpenCode Zen, reduced to the models that cost
//! nothing. It needs no account and sends no credentials; `opencode.rs`
//! (the quota of an OpenCode account) is independent of it.
//!
//! The row has no windows. Its models travel in `freeModels`
//! (`tm_core::limits::free_models`).

use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::catalog::OPENCODE_FREE;
use tm_core::limits::free_models::parse_free_models;
use tm_core::limits::policy::MODEL_LIST_KEPT_MS;
use tm_core::limits::util::{iso_from_ms, now_ms};

use crate::accounts::AccountDeclaration;
use crate::error::ProbeError;
use crate::http::{JsonOptions, Request, token_monitor_user_agent};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const MODELS_URL: &str = "https://opencode.ai/zen/v1/models";
/// The answer is about 190 KB.
const MAX_BODY: usize = 4 * 1024 * 1024;
/// Refreshes nobody asked for: these reuse a young list.
const AUTOMATIC: [&str; 5] = ["startup", "interval", "enabled", "reset-boundary", "burn-rate"];

pub struct OpencodeFreeModels;

impl LimitsProvider for OpencodeFreeModels {
    fn declaration(&self) -> &AccountDeclaration {
        static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
        // No sources: there is nothing to sign in to.
        DECL.get_or_init(|| AccountDeclaration::new(OPENCODE_FREE, Vec::new()))
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_at(options, ctx, now_ms())
    }
}

fn fetch_at(options: &ProbeOptions, ctx: &ProbeContext, now: i64) -> Result<Vec<Value>, ProbeError> {
    if let Some(row) = kept_reading(options, &ctx.reason, now) {
        return Ok(vec![row]);
    }
    let request = Request::get(MODELS_URL)
        .header("Accept", "application/json")
        .header("User-Agent", token_monitor_user_agent())
        .max_body(MAX_BODY);
    let answer = ctx.http.json(request, &JsonOptions::default()).map_err(|error| {
        // No account is involved, so a refusal is an outage, not a sign-in.
        if error.provider_status() == LimitStatus::Unauthorized {
            ProbeError { status: LimitStatus::Unavailable.as_str().into(), ..error }
        } else {
            error
        }
    })?;
    let models = parse_free_models(&answer).map_err(|_| ProbeError::parse("the answer is not a model list"))?;
    Ok(vec![json!({
        "provider": OPENCODE_FREE,
        "status": "ok",
        "source": "web",
        "updatedAt": iso_from_ms(now),
        "freeModels": models,
    })])
}

/// The last list, when an automatic refresh may reuse it. After a failure the
/// row is not `ok`, so the next refresh asks again.
fn kept_reading(options: &ProbeOptions, reason: &str, now: i64) -> Option<Value> {
    if !AUTOMATIC.contains(&reason) {
        return None;
    }
    let row = options.previous_limits.iter().find(|r| r.provider == OPENCODE_FREE && r.status == LimitStatus::Ok)?;
    row.free_models.as_ref()?;
    let age = now - row.updated_at_ms()?;
    (0..MODEL_LIST_KEPT_MS as i64).contains(&age).then(|| row.to_value())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    use super::*;
    use crate::Env;
    use crate::http::{FixtureTransport, Response};

    const NOW: i64 = 1_798_200_000_000;

    fn list() -> Value {
        serde_json::from_str(include_str!("../../../tm-core/src/limits/fixtures/zen-models.json")).unwrap()
    }

    fn run(
        transport: &Arc<FixtureTransport>,
        reason: &str,
        previous: &[LimitProvider],
        now: i64,
    ) -> Result<LimitProvider, ProbeError> {
        let mut ctx = ProbeContext::for_test(Env::new(), transport.clone());
        ctx.reason = reason.into();
        let options = ProbeOptions { previous_limits: previous.to_vec(), ..Default::default() };
        fetch_at(&options, &ctx, now).map(|rows| normalize_limit_provider(&rows[0]).unwrap())
    }

    fn sent(transport: &FixtureTransport) -> usize {
        transport.requests.lock().unwrap().len()
    }

    #[test]
    fn a_reading_has_models_and_no_quota_and_sends_no_credentials() {
        let t = FixtureTransport::new();
        t.respond_json(MODELS_URL, 200, &list());
        let row = run(&t, "manual", &[], NOW).unwrap();
        assert_eq!((row.status, row.free_models.as_ref().unwrap().len()), (LimitStatus::Ok, 4));
        assert!(row.windows.is_empty() && row.balance.is_none() && !row.has_quota_reading() && !row.is_configured());
        let requests = t.requests.lock().unwrap();
        let names: Vec<&str> = requests[0].headers.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["Accept", "User-Agent"]);
        assert!(requests[0].max_body.is_some());
    }

    #[test]
    fn automatic_refreshes_reuse_a_young_list() {
        let t = FixtureTransport::new();
        t.respond_json(MODELS_URL, 200, &list());
        let first = run(&t, "startup", &[], NOW).unwrap();
        let minute = 60_000;
        let kept = run(&t, "interval", std::slice::from_ref(&first), NOW + 29 * minute).unwrap();
        assert_eq!((sent(&t), &kept), (1, &first), "same models, same fetch time");
        for (reason, at) in [("interval", 30 * minute), ("manual", 1), ("account-panel", 1), ("provider-added", 1)] {
            let before = sent(&t);
            let row = run(&t, reason, std::slice::from_ref(&first), NOW + at).unwrap();
            assert_eq!((sent(&t), row.updated_at_ms()), (before + 1, Some(NOW + at)), "{reason}");
        }
        // A list kept through a failure is asked for again.
        let failed = LimitProvider { status: LimitStatus::Unavailable, ..first };
        run(&t, "interval", &[failed], NOW + minute).unwrap();
        assert_eq!(sent(&t), 6);
    }

    #[test]
    fn anything_but_a_model_list_is_an_error() {
        let html = || Response::new(200, vec![], b"<!doctype html><title>OpenCode</title>".to_vec());
        let json = |status: u16, v: Value| Response::new(status, vec![], v.to_string().into_bytes());
        for answer in [html(), json(200, json!({ "data": [] })), json(200, json!({ "ok": true })), json(403, json!({}))]
            .into_iter()
            .chain([json(401, json!({})), json(500, list())])
        {
            let t = FixtureTransport::new();
            t.respond(MODELS_URL, Ok(answer));
            assert_eq!(run(&t, "manual", &[], NOW).unwrap_err().provider_status(), LimitStatus::Unavailable);
        }
        // A list without free models is an answer.
        let t = FixtureTransport::new();
        let paid = json!({ "data": [{ "id": "p", "cost": { "text": { "input": { "price": 2 } } } }] });
        t.respond_json(MODELS_URL, 200, &paid);
        assert_eq!(run(&t, "manual", &[], NOW).unwrap().free_models, Some(Vec::new()));
    }
}
