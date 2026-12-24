//! Demo-mode records (`TOKEN_MONITOR_DEMO=1`): an in-memory list shaped
//! like upstream's showcase (`.github/assets/showcase/subscriptions-view.png`,
//! `dashboard-subscriptions.png`). Never written to disk.

use serde_json::{Value, json};
use tm_core::subscription::{self as model, Fx};

/// A monthly plan whose next renewal is `days` from `today`, started
/// `months` cycles earlier.
fn monthly(id: &str, provider: &str, plan: &str, usd: i64, today: &str, days: i64, months: i64) -> Value {
    let next = model::shift_days_str(today, days);
    let start = model::add_months_str(&next, -months);
    json!({"id": id, "provider": provider, "planName": plan, "amountMinor": usd * 100, "currency": "USD",
        "interval": "month", "intervalCount": 1, "startDate": start, "autoRenew": true,
        "updatedAt": "2026-12-01T00:00:00.000Z"})
}

pub fn records(today: &str) -> Vec<Value> {
    let mut list = vec![
        monthly("demo_antigravity", "antigravity", "Pro", 20, today, 3, 7),
        monthly("demo_claude", "claude", "Max", 100, today, 5, 9),
        {
            let mut v = monthly("demo_codex_pro", "codex", "Pro", 200, today, 10, 6);
            v["binding"] = json!({"accountEmail": "team@example.com"});
            v["note"] = json!("Main engineering account");
            v
        },
        monthly("demo_grok", "grok", "SuperGrok", 60, today, 13, 5),
        {
            let mut v = monthly("demo_codex_plus", "codex", "Plus", 20, today, 16, 4);
            v["binding"] = json!({"accountEmail": "codex@example.com"});
            v
        },
        {
            let mut v = monthly("demo_copilot", "copilot", "Pro", 10, today, 20, 8);
            v["bindingMode"] = json!("none");
            v
        },
        {
            let start = model::add_months_str(today, -9);
            let end = model::add_months_str(today, -3);
            json!({"id": "demo_devin", "provider": "devin", "planName": "Core", "amountMinor": 2000,
                "currency": "USD", "startDate": start, "endDate": end, "autoRenew": false,
                "updatedAt": "2026-12-01T00:00:00.000Z"})
        },
    ];
    let top = |m: i64, d: i64| model::shift_days_str(&model::add_months_str(today, -m), -d);
    list.push(json!({"id": "demo_openrouter", "provider": "openrouter", "kind": "topup", "currency": "USD",
        "topUps": [{"date": top(0, 4), "amountMinor": 5000}, {"date": top(2, 10), "amountMinor": 5000},
            {"date": top(4, 2), "amountMinor": 2500}],
        "updatedAt": "2026-12-01T00:00:00.000Z"}));
    model::normalize_subscriptions(Some(&Value::Array(list)), Fx::Codes)
}
