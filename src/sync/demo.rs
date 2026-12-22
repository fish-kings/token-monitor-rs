//! Demo fleet (`TOKEN_MONITOR_DEMO=1`): remote devices in the documented
//! ingest shape, after upstream's website demo (`site/app-demo/demoFleet.js`,
//! the source of the `devices-view.png` showcase). Each remote device's
//! totals are a share of the local demo usage, so the fleet keeps the
//! showcase's proportions (MacBook Pro 66 %, Mac mini 23 %, Windows PC 11 %).

use serde_json::{Map, Value, json};

/// `CLIENT_MODELS`: `(model, share, price per million)`.
fn client_models(client: &str) -> &'static [(&'static str, f64, f64)] {
    match client {
        "claude" => &[("claude-fable-5-2", 0.82, 3.0), ("claude-sonnet-5", 0.18, 1.5)],
        "codex" => &[("gpt-6.2-astra", 0.76, 1.25), ("gpt-5.6-mini", 0.24, 0.3)],
        "cursor" => &[("grok-4.7", 1.0, 0.9)],
        "opencode" => &[("deepseek-v4.1-flash", 0.78, 0.5), ("gpt-5.6-mini", 0.22, 0.3)],
        "kimi" => &[("kimi-k3", 1.0, 0.6)],
        "copilot" => &[("gpt-5.6-mini", 0.64, 0.3), ("claude-sonnet-5", 0.36, 1.5)],
        "antigravity" => &[("gemini-4-neon", 1.0, 1.1)],
        "droid" => &[("gpt-5.6-mini", 1.0, 0.3)],
        "amp" => &[("claude-sonnet-5", 1.0, 1.5)],
        _ => &[],
    }
}

struct DemoDevice {
    device_id: &'static str,
    hostname: &'static str,
    platform: &'static str,
    os_name: &'static str,
    os_version: &'static str,
    kind: &'static str,
    /// Share of the fleet (the local device holds [`LOCAL_SHARE`]).
    share: f64,
    today_clients: &'static [(&'static str, f64)],
    clients: &'static [(&'static str, f64)],
    /// Minutes since the device last synced.
    synced_minutes_ago: i64,
}

/// The local device's share in the showcase (MacBook Pro).
const LOCAL_SHARE: f64 = 0.66;

const DEVICES: [DemoDevice; 3] = [
    DemoDevice {
        device_id: "mac-mini",
        hostname: "Mac mini",
        platform: "darwin-arm64",
        os_name: "macOS",
        os_version: "26.1",
        kind: "desktop",
        share: 0.23,
        today_clients: &[("antigravity", 0.55), ("opencode", 0.45)],
        clients: &[("antigravity", 0.77), ("opencode", 0.14), ("codex", 0.06), ("amp", 0.03)],
        synced_minutes_ago: 0,
    },
    DemoDevice {
        device_id: "windows-pc",
        hostname: "Windows PC",
        platform: "win32-x64",
        os_name: "Windows",
        os_version: "11 25H2",
        kind: "workstation",
        share: 0.11,
        today_clients: &[("cursor", 1.0)],
        clients: &[("cursor", 0.78), ("codex", 0.1), ("kimi", 0.05), ("copilot", 0.04), ("droid", 0.03)],
        synced_minutes_ago: 0,
    },
    // Not in the showcase: an offline machine, so the stale marker shows.
    DemoDevice {
        device_id: "linux-server",
        hostname: "Build server",
        platform: "linux-x64",
        os_name: "Ubuntu",
        os_version: "24.04",
        kind: "server",
        share: 0.02,
        today_clients: &[],
        clients: &[("codex", 0.7), ("opencode", 0.3)],
        synced_minutes_ago: 3 * 24 * 60,
    },
];

/// Whether `device_id` is one of the demo fleet's remote devices.
pub fn is_demo_device(device_id: &str) -> bool {
    DEVICES.iter().any(|d| d.device_id == device_id)
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// `periodFrom(totalTokens, clientMix)`: one period in the ingest shape.
fn period_from(total_tokens: f64, mix: &[(&str, f64)]) -> Value {
    let mut p = json!({
        "totalTokens": 0, "costUsd": 0.0, "cacheReadTokens": 0, "cacheWriteTokens": 0, "outputTokens": 0,
        "clients": {}, "clientCosts": {}, "clientCacheReads": {}, "clientCacheWrites": {}, "clientOutputs": {},
        "models": {}, "modelCosts": {}, "modelCacheReads": {}, "modelCacheWrites": {}, "modelOutputs": {},
        "clientModels": {}, "clientModelCosts": {}
    });
    let (mut total, mut cost_total, mut reads, mut writes, mut outs) = (0u64, 0.0f64, 0u64, 0u64, 0u64);
    for (client, share) in mix {
        let client_tokens = (total_tokens * share).round();
        let mut client_cost = 0.0;
        let (mut r, mut w, mut o) = (0u64, 0u64, 0u64);
        let mut models = Map::new();
        let mut model_costs = Map::new();
        for (model, model_share, price) in client_models(client) {
            let tokens = (client_tokens * model_share).round();
            let cost = round2(tokens / 1e6 * price * 0.72);
            let (read, write, out) =
                ((tokens * 0.88).round() as u64, (tokens * 0.04).round() as u64, (tokens * 0.05).round() as u64);
            let add = |p: &mut Value, field: &str, value: f64| {
                let current = p[field][*model].as_f64().unwrap_or(0.0);
                p[field][*model] = json!(current + value);
            };
            add(&mut p, "models", tokens);
            add(&mut p, "modelCosts", cost);
            add(&mut p, "modelCacheReads", read as f64);
            add(&mut p, "modelCacheWrites", write as f64);
            add(&mut p, "modelOutputs", out as f64);
            models.insert((*model).into(), json!(tokens as u64));
            model_costs.insert((*model).into(), json!(cost));
            client_cost += cost;
            r += read;
            w += write;
            o += out;
        }
        p["clientModels"][*client] = Value::Object(models);
        p["clientModelCosts"][*client] = Value::Object(model_costs);
        p["clients"][*client] = json!(client_tokens as u64);
        p["clientCosts"][*client] = json!(round2(client_cost));
        p["clientCacheReads"][*client] = json!(r);
        p["clientCacheWrites"][*client] = json!(w);
        p["clientOutputs"][*client] = json!(o);
        total += client_tokens as u64;
        cost_total += client_cost;
        reads += r;
        writes += w;
        outs += o;
    }
    p["totalTokens"] = json!(total);
    p["costUsd"] = json!(round2(cost_total));
    p["cacheReadTokens"] = json!(reads);
    p["cacheWriteTokens"] = json!(writes);
    p["outputTokens"] = json!(outs);
    p
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

/// The remote demo devices as ingest records, sized against the local
/// device's `(today, month, allTime)` totals.
pub fn remote_records(local_totals: [u64; 3], now_ms: i64) -> Vec<Value> {
    DEVICES
        .iter()
        .map(|device| {
            let scale = |total: u64| total as f64 * device.share / LOCAL_SHARE;
            let at = iso(now_ms - device.synced_minutes_ago * 60_000);
            let today_mix = if device.synced_minutes_ago > 0 { &[][..] } else { device.today_clients };
            json!({
                "deviceId": device.device_id,
                "hostname": device.hostname,
                "platform": device.platform,
                "osName": device.os_name,
                "osVersion": device.os_version,
                "deviceKind": device.kind,
                "agentRuntime": "electron-widget",
                "agentVersion": "0.108.0",
                "updatedAt": at,
                "receivedAt": at,
                "projectsEnabled": true,
                "trackedClients": device.clients.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
                "today": period_from(scale(local_totals[0]), today_mix),
                "month": period_from(scale(local_totals[1]), device.clients),
                "allTime": period_from(scale(local_totals[2]), device.clients),
                "limits": { "providers": [] },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn fleet_keeps_shares_and_one_stale_device() {
        let now = 1_766_400_000_000;
        let records = remote_records([660, 6_600, 66_000], now);
        assert_eq!(records.len(), 3);
        let windows = &records[1];
        let month = windows["month"]["totalTokens"].as_u64().unwrap();
        assert!((1_090..=1_110).contains(&month), "{month}");
        assert_eq!(windows["today"]["clients"]["cursor"], 110);
        let stats = tm_sync::aggregate::aggregate_devices(&records, 10 * 60_000, now);
        let stale: Vec<bool> = stats["devices"].as_array().unwrap().iter().map(|d| d["stale"] == true).collect();
        assert_eq!(stale.iter().filter(|s| **s).count(), 1);
    }
}
