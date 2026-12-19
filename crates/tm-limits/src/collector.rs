//! Probe wrapping (`limits/collector.js`): run one provider's fetcher,
//! turn a thrown error into a status row (reporting the cause), stamp a
//! single-product provider's windows with its product id, and size the
//! probe's physical deadline.

use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{iso_from_ms, now_ms};

use crate::Env;
use crate::provider::{DEFAULT_PROVIDER_PHYSICAL_BOUND_MS, ProbeContext, ProbeOptions};
use crate::registry::Registry;
use crate::slot_fetcher::account_slot_jobs;

/// `PROVIDER_CLEANUP_GRACE_MS`: added to the physical bound.
pub const PROVIDER_CLEANUP_GRACE_MS: u64 = 5_000;

/// `statusProvider`.
pub fn status_row(provider: &str, status: LimitStatus) -> Value {
    json!({ "provider": provider, "status": status.as_str(), "updatedAt": iso_from_ms(now_ms()), "windows": [] })
}

/// `probeLimitProvider`: never fails; a failed fetch is a status row.
pub fn probe_limit_provider(
    registry: &Registry,
    provider: &str,
    options: &ProbeOptions,
    ctx: &ProbeContext,
) -> Vec<Value> {
    let Some(result) = registry.fetch(provider, options, ctx) else {
        return vec![status_row(provider, LimitStatus::NotConfigured)];
    };
    match result {
        Ok(rows) => {
            let products = registry.get(provider).map(|p| p.declaration().products()).unwrap_or_default();
            rows.into_iter()
                .filter(|r| !r.is_null())
                .map(|mut row| {
                    if products.len() == 1
                        && let Some(Value::Array(windows)) = row.get_mut("windows")
                    {
                        for w in windows.iter_mut() {
                            if let Some(obj) = w.as_object_mut() {
                                let has =
                                    obj.get("productId").is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty()));
                                if !has {
                                    obj.insert("productId".into(), json!(products[0]));
                                }
                            }
                        }
                    }
                    row
                })
                .collect()
        }
        Err(error) => {
            ctx.note_failure(&error, "", "");
            if error.retry_after_ms.is_some_and(|ms| ms > 0.0) {
                ctx.note_retry_after(error.retry_after_ms.unwrap_or_default());
            }
            vec![status_row(provider, error.provider_status())]
        }
    }
}

/// `providerPhysicalBoundMs`: one job's budget times the jobs a
/// provider-wide probe runs.
pub fn provider_physical_bound_ms(
    registry: &Registry,
    provider: &str,
    options: &ProbeOptions,
    ctx: &ProbeContext,
    base_override: Option<u64>,
) -> u64 {
    let base = base_override.filter(|b| *b > 0).unwrap_or(DEFAULT_PROVIDER_PHYSICAL_BOUND_MS);
    let Some(p) = registry.get(provider) else { return base };
    let env: &Env = &ctx.env;
    let jobs = p.probe_jobs(options, env).unwrap_or_else(|| {
        let decl = p.declaration();
        if decl.account_slots && !decl.account_slot_owner { account_slot_jobs(p.as_ref(), options, ctx) } else { 1 }
    });
    base * jobs.max(1) as u64
}
