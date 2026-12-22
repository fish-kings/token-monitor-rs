//! Ports scenarios of `tests/electron/syncContentRuntime.test.js` against an
//! in-memory Hub that uses the real policy/document rules from
//! [`crate::content`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::{Value, json};

use super::*;
use crate::content::{empty_shared_sync_document, update_title_policy};

#[derive(Default)]
struct Hub {
    context: Value,
    saved: Value,
    values: HashMap<String, Value>,
    docs: HashMap<String, Value>,
    applied: Vec<(String, Value)>,
    policies: HashMap<String, Value>,
    requests: Vec<(Value, String, String, Option<Value>)>,
    offline: bool,
    offline_hub: Option<String>,
    server_enabled: bool,
    supported: bool,
    scoped: bool,
    time: i64,
    fail: HashSet<&'static str>,
    cleanup: HashMap<String, Value>,
    identities: HashMap<String, String>,
}

#[derive(Clone)]
struct Host(Rc<RefCell<Hub>>);

impl SyncContentHost for Host {
    fn context(&self) -> Value {
        self.0.borrow().context.clone()
    }
    fn state(&self) -> anyhow::Result<Value> {
        Ok(self.0.borrow().saved.clone())
    }
    fn save_state(&self, state: &Value) -> anyhow::Result<()> {
        let mut h = self.0.borrow_mut();
        if h.fail.contains("preferences")
            || (h.fail.contains("consent") && state["enabled"]["sessionTitles"] == json!(true))
        {
            anyhow::bail!("disk full");
        }
        h.saved = state.clone();
        Ok(())
    }
    fn local_value(&self, kind: &str) -> Value {
        self.0.borrow().values.get(kind).cloned().unwrap_or(Value::Null)
    }
    fn apply_local_value(&self, kind: &str, value: Value) -> anyhow::Result<()> {
        let mut h = self.0.borrow_mut();
        h.applied.push((kind.into(), value.clone()));
        h.values.insert(kind.into(), value);
        Ok(())
    }
    fn request(&self, ctx: &Value, path: &str, method: &str, body: Option<&Value>) -> Option<(u16, Value)> {
        let mut h = self.0.borrow_mut();
        h.requests.push((ctx.clone(), path.into(), method.into(), body.cloned()));
        let url = ctx["url"].as_str().unwrap_or("").to_string();
        if h.offline || h.offline_hub.as_deref() == Some(url.as_str()) {
            return None;
        }
        if !h.supported {
            return Some((404, Value::Null));
        }
        if path == "/api/sync/content" {
            let mut titles = json!({ "enabled": h.server_enabled });
            if h.scoped {
                titles["scopedCleanup"] = json!(true);
            }
            return Some((200, json!({ "ok": true, "version": 1, "sharedSettings": true, "sessionTitles": titles })));
        }
        let body = body.cloned().unwrap_or(Value::Null);
        if path.contains("/titles/") {
            let enabled = body["enabled"] == json!(true);
            if enabled && !h.server_enabled {
                return Some((403, Value::Null));
            }
            let previous = h.policies.get(&url).cloned().unwrap_or(json!({ "enabled": false, "generation": 1 }));
            match update_title_policy(Some(&previous), enabled, body["owner"].as_str(), body["claim"] == json!(true)) {
                Ok((current, changed)) => {
                    if changed {
                        h.policies.insert(url, current.clone());
                    }
                    let mut out = current;
                    out["ok"] = json!(true);
                    return Some((200, out));
                }
                Err(e) => return Some((403, json!({ "error": e.code }))),
            }
        }
        let kind = path.rsplit('/').next().unwrap_or("").to_string();
        let doc = h.docs.get(&kind).cloned().unwrap_or_else(empty_shared_sync_document);
        if method == "PUT" {
            if body["baseRevision"] != doc["revision"] {
                return Some((409, doc));
            }
            let next = json!({ "version": 1, "revision": doc["revision"].as_i64().unwrap_or(0) + 1, "updatedAt": "now", "value": body["value"] });
            h.docs.insert(kind, next.clone());
            return Some((200, next));
        }
        Some((200, doc))
    }
    fn now_ms(&self) -> i64 {
        self.0.borrow().time
    }
}

#[derive(Clone)]
struct Store(Rc<RefCell<Hub>>);

impl CleanupStore for Store {
    fn load(&self) -> anyhow::Result<Vec<(String, Value)>> {
        Ok(self.0.borrow().cleanup.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
    }
    fn save(&self, context: &Value) -> anyhow::Result<()> {
        let mut h = self.0.borrow_mut();
        if h.fail.contains("credentials") {
            anyhow::bail!("disk full");
        }
        h.cleanup.insert(context["identity"].as_str().unwrap_or("").into(), context.clone());
        Ok(())
    }
    fn remove(&self, identity: &str) -> anyhow::Result<()> {
        let mut h = self.0.borrow_mut();
        if h.fail.contains("credentialRemoval") {
            anyhow::bail!("disk full");
        }
        h.cleanup.remove(identity);
        Ok(())
    }
    fn resolve_identity(&self, context: &Value) -> anyhow::Result<String> {
        let Some(b) = destination_binding(context) else { return Ok(String::new()) };
        let key = serde_json::to_string(&b)?;
        let mut h = self.0.borrow_mut();
        Ok(h.identities.entry(key).or_insert_with(|| uuid::Uuid::new_v4().to_string()).clone())
    }
}

struct Fixture {
    hub: Rc<RefCell<Hub>>,
    rt: SyncContentRuntime<Host, Store>,
}

impl Fixture {
    fn new(scoped: bool) -> Self {
        let hub = Rc::new(RefCell::new(Hub {
            context: json!({ "mode": "client", "url": "https://hub.example", "secret": "private", "deviceId": "one" }),
            saved: normalize_sync_content_state(None),
            server_enabled: true,
            supported: true,
            scoped,
            time: 100_000,
            ..Default::default()
        }));
        {
            let mut h = hub.borrow_mut();
            h.values.insert(
                "modelAliases".into(),
                json!({ "modelAliases": { "vendor/a": "a" }, "modelAliasGrouping": "off" }),
            );
            h.values.insert("customPricing".into(), json!([{ "modelId": "a", "inputPerM": 0, "outputPerM": 2 }]));
        }
        let rt = SyncContentRuntime::new(Host(hub.clone()), Some(Store(hub.clone())));
        Fixture { hub, rt }
    }

    fn restart(&mut self) {
        self.rt = SyncContentRuntime::new(Host(self.hub.clone()), Some(Store(self.hub.clone())));
    }

    fn identity(&mut self) -> String {
        self.rt.status()["identity"].as_str().unwrap_or("").to_string()
    }

    fn enable_titles(&mut self) -> Value {
        let identity = self.identity();
        self.rt.configure(&ConfigureOptions {
            kind: "sessionTitles".into(),
            enabled: true,
            identity,
            confirmed: true,
            ..Default::default()
        })
    }

    fn switch(&mut self, patch: Value) {
        let mut next = self.hub.borrow().context.clone();
        for (k, v) in patch.as_object().expect("patch") {
            next[k] = v.clone();
        }
        self.rt.before_destination_change(&next).expect("preflight");
        self.hub.borrow_mut().context = next;
        self.rt.invalidate();
    }

    fn saved(&self) -> Value {
        self.hub.borrow().saved.clone()
    }

    fn policy(&self) -> Value {
        let h = self.hub.borrow();
        let url = h.context["url"].as_str().unwrap_or("").to_string();
        h.policies.get(&url).cloned().unwrap_or(json!({ "enabled": false, "generation": 1 }))
    }
}

#[test]
fn destination_bindings() {
    let a = json!({ "mode": "client", "url": "https://hub.example/#x", "secret": "s", "deviceId": "d" });
    assert_eq!(destination_binding(&a).expect("binding")["url"], "https://hub.example");
    assert!(destination_binding(&json!({ "mode": "off", "url": "https://hub.example" })).is_none());
    assert!(destination_binding(&json!({ "mode": "client", "url": "https://u:p@hub.example" })).is_none());
    assert!(destination_binding(&json!({ "mode": "client", "url": "ftp://hub.example" })).is_none());
    assert!(same_destination(
        &a,
        &json!({ "mode": "client", "url": "https://hub.example/", "secret": "s", "deviceId": "d" })
    ));
    assert_eq!(destination_label(&json!({ "url": "http://127.0.0.1:8787/x" })), "127.0.0.1:8787");
}

#[test]
fn titles_require_consent_and_server_permission() {
    let mut f = Fixture::new(false);
    assert!(!f.rt.prepare_upload().sync_session_titles);
    let identity = f.identity();
    let unconfirmed = f.rt.configure(&ConfigureOptions {
        kind: "sessionTitles".into(),
        enabled: true,
        identity,
        ..Default::default()
    });
    assert_eq!(unconfirmed["ok"], false);
    assert_eq!(f.saved()["enabled"]["sessionTitles"], false);
    assert_eq!(f.enable_titles()["ok"], true);
    let upload = f.rt.prepare_upload();
    assert!(upload.sync_session_titles);
    assert_eq!(upload.session_title_sync_generation, f.policy()["generation"].as_i64());
    f.hub.borrow_mut().server_enabled = false;
    assert!(!f.rt.prepare_upload().sync_session_titles, "revalidate before sending text");
}

#[test]
fn failed_revocation_stops_uploads_and_retries() {
    for store in ["credentials", "preferences"] {
        let mut f = Fixture::new(false);
        f.enable_titles();
        let upload = f.rt.prepare_upload();
        let identity = f.identity();
        {
            let mut h = f.hub.borrow_mut();
            h.fail.insert(store);
            h.offline = true;
        }
        let off = f.rt.configure(&ConfigureOptions {
            kind: "sessionTitles".into(),
            enabled: false,
            identity,
            ..Default::default()
        });
        assert!(f.rt.is_aborted(upload.epoch), "{store}");
        assert_eq!(f.rt.status()["enabled"]["sessionTitles"], false);
        assert_eq!(off["status"]["pendingTitleCleanup"], true);
        assert!(!f.rt.prepare_upload().sync_session_titles);
        {
            let mut h = f.hub.borrow_mut();
            h.fail.clear();
            h.offline = false;
        }
        assert_eq!(f.rt.retry_cleanup()["ok"], true, "{store}");
        f.restart();
        assert_eq!(f.rt.status()["enabled"]["sessionTitles"], false);
        assert_eq!(f.rt.status()["pendingTitleCleanup"], false);
    }
}

#[test]
fn connection_change_clears_consent_and_cleans_the_old_hub() {
    let mut f = Fixture::new(false);
    let previous = f.identity();
    f.enable_titles();
    f.switch(json!({ "url": "https://different.example", "secret": "different" }));
    assert_eq!(f.rt.status()["enabled"]["sessionTitles"], false);
    let stale = f.rt.configure(&ConfigureOptions {
        kind: "sessionTitles".into(),
        enabled: true,
        identity: previous,
        confirmed: true,
        ..Default::default()
    });
    assert_eq!(stale["ok"], false);
    f.restart();
    f.rt.retry_cleanup();
    let last = f.hub.borrow().requests.last().cloned().expect("request");
    assert_eq!(last.0["url"], "https://hub.example");
    assert_eq!(f.saved()["pendingTitleCleanup"], json!([]));
}

#[test]
fn scoped_cleanup_of_previous_hub_keeps_current_policy() {
    let mut f = Fixture::new(true);
    assert_eq!(f.enable_titles()["ok"], true);
    f.hub.borrow_mut().offline_hub = Some("https://hub.example".into());
    f.switch(json!({ "url": "https://different.example", "secret": "different" }));
    f.restart();
    let current = f.rt.refresh();
    assert_eq!(current["pendingTitleCleanup"], true);
    assert_eq!(current["currentTitleCleanupPending"], false);
    assert_eq!(f.enable_titles()["ok"], true);
    let upload = f.rt.prepare_upload();
    assert!(upload.sync_session_titles);
    f.hub.borrow_mut().offline_hub = None;
    let result = f.rt.retry_cleanup();
    assert_eq!(result["ok"], true);
    let last = f.hub.borrow().requests.last().cloned().expect("request");
    assert_eq!(last.0["url"], "https://hub.example");
    assert_eq!(last.3.expect("body")["enabled"], false);
    assert_eq!(result["status"]["enabled"]["sessionTitles"], true);
    assert_eq!(f.policy()["generation"].as_i64(), upload.session_title_sync_generation);
}

#[test]
fn shared_settings_first_enable_and_server_adoption() {
    let mut f = Fixture::new(false);
    let preview = f.rt.preview("customPricing");
    assert_eq!(preview["hasServerValue"], false);
    let opts = |p: &Value, source: &str| ConfigureOptions {
        kind: p["kind"].as_str().unwrap_or("").into(),
        enabled: true,
        identity: p["identity"].as_str().unwrap_or("").into(),
        source: source.into(),
        revision: p["revision"].as_i64().unwrap_or(-1),
        local_fingerprint: p["localFingerprint"].as_str().unwrap_or("").into(),
        confirmed: false,
    };
    assert_eq!(f.rt.configure(&opts(&preview, "local"))["ok"], true);
    assert_eq!(f.hub.borrow().docs["customPricing"]["value"][0]["inputPerM"], 0);
    assert_eq!(f.saved()["enabled"]["customPricing"], true);

    let mut g = Fixture::new(false);
    g.hub.borrow_mut().docs.insert(
        "customPricing".into(),
        json!({ "version": 1, "revision": 3, "updatedAt": "now", "value": [{ "modelId": "b", "inputPerM": 4 }] }),
    );
    let p = g.rt.preview("customPricing");
    assert_eq!(g.rt.configure(&opts(&p, "server"))["ok"], true);
    assert_eq!(g.hub.borrow().applied[0], ("customPricing".to_string(), json!([{ "modelId": "b", "inputPerM": 4 }])));

    // A stale preview conflicts.
    let mut h = Fixture::new(false);
    let p = h.rt.preview("modelAliases");
    h.hub.borrow_mut().docs.insert("modelAliases".into(),
        json!({ "version": 1, "revision": 1, "updatedAt": "later", "value": { "modelAliases": {}, "modelAliasGrouping": "prefix" } }));
    assert_eq!(h.rt.configure(&opts(&p, "local"))["error"], "conflict");
    assert_eq!(h.saved()["enabled"]["modelAliases"], false);
}

#[test]
fn shared_edits_keep_revision_and_refuse_offline_forks() {
    let mut f = Fixture::new(false);
    let p = f.rt.preview("modelAliases");
    f.rt.configure(&ConfigureOptions {
        kind: "modelAliases".into(),
        enabled: true,
        identity: p["identity"].as_str().unwrap_or("").into(),
        source: "local".into(),
        revision: p["revision"].as_i64().unwrap_or(0),
        local_fingerprint: p["localFingerprint"].as_str().unwrap_or("").into(),
        confirmed: false,
    });
    let old = f.rt.status();
    f.hub.borrow_mut().docs.get_mut("modelAliases").expect("doc")["revision"] = json!(2);
    let base = json!({ "identity": old["identity"], "revisions": old["revisions"] });
    assert_eq!(f.rt.publish_patch(&json!({ "modelAliases": {} }), &base).unwrap_err().code, "conflict");
    assert_eq!(f.hub.borrow().values["modelAliases"]["modelAliases"]["vendor/a"], "a");
    assert!(f.rt.publish_patch(&json!({ "theme": "dark" }), &base).is_ok(), "unrelated patches pass");
}

#[test]
fn legacy_hubs_get_bounded_probes() {
    let mut f = Fixture::new(false);
    f.hub.borrow_mut().supported = false;
    for _ in 0..5 {
        assert!(!f.rt.prepare_upload().sync_session_titles);
    }
    assert_eq!(f.hub.borrow().requests.len(), 1);
    f.hub.borrow_mut().time += 60_001;
    f.rt.prepare_upload();
    assert_eq!(f.hub.borrow().requests.len(), 2);
}

#[test]
fn new_shared_revisions_catch_up() {
    let mut f = Fixture::new(false);
    let p = f.rt.preview("customPricing");
    f.rt.configure(&ConfigureOptions {
        kind: "customPricing".into(),
        enabled: true,
        identity: p["identity"].as_str().unwrap_or("").into(),
        source: "local".into(),
        revision: 0,
        local_fingerprint: p["localFingerprint"].as_str().unwrap_or("").into(),
        confirmed: false,
    });
    f.hub.borrow_mut().docs.insert(
        "customPricing".into(),
        json!({ "version": 1, "revision": 2, "updatedAt": "x", "value": [{ "modelId": "z", "outputPerM": 1 }] }),
    );
    assert!(f.rt.notify_stats(&json!({ "syncSettingsRevisions": { "customPricing": 2 } }), false, false));
    assert_eq!(f.hub.borrow().values["customPricing"][0]["modelId"], "z");
    assert!(!f.rt.notify_stats(&json!({ "syncSettingsRevisions": { "customPricing": 2 } }), false, false));
    assert!(
        !f.rt.notify_stats(&json!({ "syncSettingsRevisions": { "customPricing": 3 } }), true, false),
        "cached copies are ignored"
    );
}

#[test]
fn receiver_permission_off_revokes_consent() {
    let mut f = Fixture::new(false);
    f.enable_titles();
    f.rt.receiver_permission_changed(false);
    assert_eq!(f.rt.status()["enabled"]["sessionTitles"], false);
    f.rt.receiver_permission_changed(true);
    assert_eq!(f.rt.status()["enabled"]["sessionTitles"], false, "ON never re-enables");
}

#[test]
fn successful_admission_survives_restart() {
    let mut f = Fixture::new(true);
    assert_eq!(f.enable_titles()["ok"], true);
    assert!(f.hub.borrow().cleanup.is_empty(), "admission journal is retired");
    f.restart();
    assert_eq!(f.rt.status()["enabled"]["sessionTitles"], true);
    assert!(f.rt.prepare_upload().sync_session_titles);
}
