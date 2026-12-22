//! Hub build identity and comparison. Ports upstream
//! `src/shared/hubBuildIdentity.js` and `src/shared/hubBuildComparison.js`
//! (with the same `hubBuildRegistry.json`).

use std::sync::LazyLock;

use serde_json::{Value, json};

static REGISTRY: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("hubBuildRegistry.json")).unwrap_or(Value::Null));

fn schema_version() -> i64 {
    REGISTRY.get("schemaVersion").and_then(Value::as_i64).unwrap_or(0)
}

fn entries(component: &str) -> &'static [Value] {
    REGISTRY
        .get("components")
        .and_then(|c| c.get(component))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// `normalizeRuntime`: `node-hub`, `cloudflare-worker` or empty.
pub fn normalize_runtime(value: &str) -> &'static str {
    match value.trim().to_lowercase().as_str() {
        "node" | "hub" | "node-hub" => "node-hub",
        "worker" | "cloudflare-worker" => "cloudflare-worker",
        _ => "",
    }
}

/// `currentHubBuild(runtime)`: the identity this release's hub reports.
pub fn current_hub_build(runtime: &str) -> Option<Value> {
    let runtime = normalize_runtime(runtime);
    if runtime.is_empty() {
        return None;
    }
    let core = entries("core").last()?;
    let adapter = entries(runtime).last()?;
    Some(json!({
        "schemaVersion": schema_version(),
        "runtime": runtime,
        "coreRevision": core["revision"],
        "coreBuildId": core["buildId"],
        "runtimeRevision": adapter["revision"],
        "runtimeBuildId": adapter["buildId"],
    }))
}

fn finite_revision(value: Option<&Value>) -> Option<i64> {
    let n = crate::interval::json_number(value);
    (n.is_finite() && n.fract() == 0.0 && n > 0.0).then_some(n as i64)
}

/// `validBuildId`: `sha256:` + 64 lowercase hex digits.
pub fn valid_build_id(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .and_then(|s| s.strip_prefix("sha256:"))
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// `entryForRevision`.
pub fn entry_for_revision(component: &str, revision: i64) -> Option<&'static Value> {
    entries(component).iter().find(|e| finite_revision(e.get("revision")) == Some(revision))
}

fn known_revision_matches(component: &str, revision: i64, build_id: Option<&Value>, expected: i64) -> bool {
    match entry_for_revision(component, revision) {
        Some(entry) => entry.get("buildId") == build_id,
        None => revision > expected,
    }
}

/// `compareHubBuild` status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildStatus {
    Legacy,
    Unknown,
    Current,
    UpdateAvailable,
    RemoteNewer,
}

impl BuildStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            BuildStatus::Legacy => "legacy",
            BuildStatus::Unknown => "unknown",
            BuildStatus::Current => "current",
            BuildStatus::UpdateAvailable => "updateAvailable",
            BuildStatus::RemoteNewer => "remoteNewer",
        }
    }
}

/// `compareHubBuild(remoteBuild, expectedBuild)`. `remote == None` means the
/// field was absent (`legacy`).
pub fn compare_hub_build(remote: Option<&Value>, expected: Option<&Value>) -> (BuildStatus, &'static str) {
    let Some(remote) = remote else { return (BuildStatus::Legacy, "") };
    if !remote.is_object() {
        return (BuildStatus::Unknown, "");
    }
    let runtime = normalize_runtime(remote.get("runtime").and_then(Value::as_str).unwrap_or(""));
    if runtime.is_empty() {
        return (BuildStatus::Unknown, "");
    }
    let current;
    let expected = match expected {
        Some(e) => e,
        None => match current_hub_build(runtime) {
            Some(c) => {
                current = c;
                &current
            }
            None => return (BuildStatus::Unknown, runtime),
        },
    };
    let Some(remote_schema) = finite_revision(remote.get("schemaVersion")) else {
        return (BuildStatus::Unknown, runtime);
    };
    if remote_schema > schema_version() {
        return (BuildStatus::RemoteNewer, runtime);
    }
    if remote_schema < schema_version() {
        return (BuildStatus::UpdateAvailable, runtime);
    }
    let core = finite_revision(remote.get("coreRevision"));
    let rt = finite_revision(remote.get("runtimeRevision"));
    let (Some(core), Some(rt)) = (core, rt) else { return (BuildStatus::Unknown, runtime) };
    if !valid_build_id(remote.get("coreBuildId")) || !valid_build_id(remote.get("runtimeBuildId")) {
        return (BuildStatus::Unknown, runtime);
    }
    let exp_core = expected.get("coreRevision").and_then(Value::as_i64).unwrap_or(0);
    let exp_rt = expected.get("runtimeRevision").and_then(Value::as_i64).unwrap_or(0);
    if !known_revision_matches("core", core, remote.get("coreBuildId"), exp_core)
        || !known_revision_matches(runtime, rt, remote.get("runtimeBuildId"), exp_rt)
    {
        return (BuildStatus::Unknown, runtime);
    }
    let dirs = [(core - exp_core).signum(), (rt - exp_rt).signum()];
    let older = dirs.contains(&-1);
    let newer = dirs.contains(&1);
    let status = match (older, newer) {
        (true, true) => BuildStatus::Unknown,
        (true, false) => BuildStatus::UpdateAvailable,
        (false, true) => BuildStatus::RemoteNewer,
        _ => BuildStatus::Current,
    };
    (status, runtime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_build_matches_registry_tail() {
        let build = current_hub_build("node").expect("node build");
        assert_eq!(build["runtime"], "node-hub");
        assert!(valid_build_id(build.get("coreBuildId")));
        assert_eq!(compare_hub_build(Some(&build), None), (BuildStatus::Current, "node-hub"));
        assert!(current_hub_build("lambda").is_none());
        assert_eq!(normalize_runtime(" Worker "), "cloudflare-worker");
    }

    #[test]
    fn comparison_statuses() {
        let current = current_hub_build("cloudflare-worker").expect("worker build");
        assert_eq!(compare_hub_build(None, None).0, BuildStatus::Legacy);
        assert_eq!(compare_hub_build(Some(&json!(null)), None).0, BuildStatus::Unknown);
        assert_eq!(compare_hub_build(Some(&json!({"runtime": "x"})), None).0, BuildStatus::Unknown);
        let mut newer_schema = current.clone();
        newer_schema["schemaVersion"] = json!(schema_version() + 1);
        assert_eq!(compare_hub_build(Some(&newer_schema), None).0, BuildStatus::RemoteNewer);
        // An older registered core revision with its real build id.
        if let Some(first) = entries("core").first().filter(|f| f["revision"] != current["coreRevision"]) {
            let mut older = current.clone();
            older["coreRevision"] = first["revision"].clone();
            older["coreBuildId"] = first["buildId"].clone();
            assert_eq!(compare_hub_build(Some(&older), None).0, BuildStatus::UpdateAvailable);
            older["coreBuildId"] = json!(format!("sha256:{}", "0".repeat(64)));
            assert_eq!(compare_hub_build(Some(&older), None).0, BuildStatus::Unknown);
        }
        // An unregistered future revision is newer.
        let mut future = current.clone();
        future["runtimeRevision"] = json!(current["runtimeRevision"].as_i64().unwrap_or(0) + 50);
        future["runtimeBuildId"] = json!(format!("sha256:{}", "a".repeat(64)));
        assert_eq!(compare_hub_build(Some(&future), None).0, BuildStatus::RemoteNewer);
        let mut bad = current.clone();
        bad["coreBuildId"] = json!("sha256:XYZ");
        assert_eq!(compare_hub_build(Some(&bad), None).0, BuildStatus::Unknown);
    }
}
