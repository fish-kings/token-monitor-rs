//! The headless client-identity migration (upstream
//! `src/agent/seedClients.js` + `clientTracking.clientsCsvForSetting`).
//!
//! The record lives in the rewrite's `rs-seeded-client-splits.json`.

use serde_json::{Value, json};

use crate::config::{Env, read_json, shared_data_dir, write_json_atomic};

const LEGACY_CLIENT_ID_ALIASES: &[(&str, &str)] =
    &[("kilocode", "kilo"), ("devin-cli", "devin"), ("devin-desktop", "devin"), ("micode", "mimo")];

/// `normalizeTrackedClientId`.
pub fn normalize_tracked_client_id(value: &str) -> String {
    let id = value.trim().to_lowercase();
    LEGACY_CLIENT_ID_ALIASES.iter().find(|(k, _)| *k == id).map(|(_, v)| v.to_string()).unwrap_or(id)
}

/// `normalizeClientsCsv`.
pub fn normalize_clients_csv(value: &str) -> String {
    let mut seen = Vec::<String>::new();
    for part in value.split(',') {
        let client = normalize_tracked_client_id(part);
        if !client.is_empty() && !seen.contains(&client) {
            seen.push(client);
        }
    }
    seen.join(",")
}

/// `clientsCsvForSetting(value)`: the CSV, or the default tools.
pub fn clients_csv_for_setting(value: Option<&str>) -> String {
    match value {
        Some(v) => normalize_clients_csv(v),
        None => normalize_clients_csv(&tm_core::catalog::default_client_ids().join(",")),
    }
}

/// `seedAgentClients(resolved, {persist})`.
pub fn seed_agent_clients(resolved: &str, env: &Env, persist: bool) -> String {
    let marker = shared_data_dir(env).join("rs-seeded-client-splits.json");
    let stored = read_json(&marker).filter(Value::is_object);
    if let Some(stored) = &stored
        && stored.get("sourceCsv").and_then(Value::as_str) == Some(resolved)
        && let Some(clients) = stored.get("clients").and_then(Value::as_str).filter(|c| !c.is_empty())
    {
        return clients.to_string();
    }
    let applied: Vec<String> = stored
        .as_ref()
        .filter(|s| s.get("sourceCsv").is_some_and(Value::is_string))
        .and_then(|s| s.get("applied"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let tracked: Vec<String> = resolved.split(',').map(String::from).collect();
    let seeded = tm_core::client_prefs::seed_split_clients(&tracked, &applied.join(","));
    let clients = seeded.clients.join(",");
    if persist {
        let mut next = applied.clone();
        for value in seeded.evaluated {
            if !next.contains(&value) {
                next.push(value);
            }
        }
        let doc = json!({ "version": 1, "applied": next, "sourceCsv": resolved, "clients": clients });
        if let Err(error) = write_json_atomic(&marker, &doc) {
            eprintln!("[agent] could not record the client-identity migration: {error}");
        }
    }
    clients
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_once_and_keeps_the_seeded_list() {
        let dir = std::env::temp_dir().join(format!("tm-cli-seed-{}", uuid::Uuid::new_v4()));
        let env: Env = [("TOKEN_MONITOR_SHARED_DIR".to_string(), dir.display().to_string())].into();
        assert_eq!(seed_agent_clients("claude,pi", &env, false), "claude,pi,omp");
        assert!(!dir.join("rs-seeded-client-splits.json").exists());
        assert_eq!(seed_agent_clients("claude,pi", &env, true), "claude,pi,omp");
        assert_eq!(seed_agent_clients("claude,pi", &env, true), "claude,pi,omp");
        // An edited CSV is a new declaration; the split was already applied.
        assert_eq!(seed_agent_clients("pi", &env, true), "pi");
        assert_eq!(normalize_clients_csv(" Claude,kilocode,claude"), "claude,kilo");
        let _ = std::fs::remove_dir_all(dir);
    }
}
