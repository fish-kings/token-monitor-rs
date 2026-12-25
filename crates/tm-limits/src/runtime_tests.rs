//! Scheduler behaviour with the fake provider: lanes, concurrency, retry
//! backoff, retention, fencing, deadlines, demand and account slots. No
//! network: dispatches are completed by hand under a fake clock.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use serde_json::{Value, json};
use tm_core::limits::schedule::RefreshMode;
use tm_core::limits::{LimitStatus, LimitsSummary, RefreshScope};

use super::*;
use crate::provider::{LimitsProvider, ProbeContext};
use crate::providers::fake::FakeProvider;

const T0: i64 = 1_800_000_000_000;

struct Harness {
    clock: Arc<AtomicI64>,
    rt: LimitsRuntime,
    dispatches: Vec<DispatchRequest>,
    events: Vec<RuntimeEvent>,
    last: LimitsSummary,
}

fn registry(providers: Vec<Arc<dyn LimitsProvider>>) -> Arc<Registry> {
    Arc::new(Registry::new(providers).unwrap())
}

fn fakes(ids: &[&'static str]) -> Arc<Registry> {
    registry(ids.iter().map(|id| Arc::new(FakeProvider::new(id)) as Arc<dyn LimitsProvider>).collect())
}

fn config(providers: &[&str]) -> LimitsConfig {
    LimitsConfig {
        providers: Some(providers.iter().map(|s| s.to_string()).collect()),
        refresh_ms: Some(300_000),
        ..LimitsConfig::default()
    }
}

impl Harness {
    fn new(registry: Arc<Registry>, config: LimitsConfig) -> Self {
        Self::with_env(registry, config, Env::new())
    }

    fn with_env(registry: Arc<Registry>, config: LimitsConfig, env: Env) -> Self {
        let clock = Arc::new(AtomicI64::new(T0));
        let c = clock.clone();
        let deps = RuntimeDeps {
            now: Arc::new(move || c.load(Ordering::SeqCst)),
            random: Box::new(|| 0.5),
            physical_bound_ms: Some(Arc::new(|_| 10_000)),
            env: Arc::new(env),
            ..RuntimeDeps::default()
        };
        let rt = LimitsRuntime::new(registry, config, deps);
        let mut h = Harness { clock, rt, dispatches: Vec::new(), events: Vec::new(), last: LimitsSummary::default() };
        h.drain();
        h
    }

    fn drain(&mut self) {
        for e in self.rt.take_effects() {
            match e {
                Effect::Dispatch(d) => self.dispatches.push(*d),
                Effect::Update { snapshot, .. } => self.last = snapshot,
                Effect::Event(ev) => self.events.push(ev),
                Effect::Settled { .. } => {}
            }
        }
    }

    fn advance(&mut self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
        self.rt.fire_due();
        self.drain();
    }

    fn take(&mut self) -> Vec<DispatchRequest> {
        std::mem::take(&mut self.dispatches)
    }

    fn complete(&mut self, id: u64, rows: Vec<Value>) {
        self.rt.complete(id, ProbeOutcome::rows(rows));
        self.drain();
    }

    fn rows(&self, provider: &str) -> Vec<&tm_core::limits::LimitProvider> {
        self.last.providers.iter().filter(|r| r.provider == provider).collect()
    }
}

fn ok(id: &str, key: &str, used: f64) -> Value {
    FakeProvider::ok_row(id, key, used)
}

fn status(id: &str, s: &str) -> Value {
    json!({ "provider": id, "status": s })
}

#[test]
fn startup_dispatches_each_provider_and_commits() {
    let mut h = Harness::new(fakes(&["claude", "codex"]), config(&["claude", "codex"]));
    h.rt.start();
    h.drain();
    let d = h.take();
    assert_eq!(d.iter().map(|d| d.provider.as_str()).collect::<Vec<_>>(), ["claude", "codex"]);
    assert!(d.iter().all(|d| d.reason == "startup" && d.options.refresh_scope.is_none()));
    assert_eq!(d[0].deadline_ms, 15_000);
    h.complete(d[0].id, vec![ok("claude", "k1", 40.0)]);
    let rows = h.rows("claude");
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].status, rows[0].windows[0].used_percent), (LimitStatus::Ok, Some(40.0)));
    // The interval refreshes every provider after refresh_ms.
    h.complete(d[1].id, vec![ok("codex", "c1", 1.0)]);
    h.advance(299_000);
    assert!(h.take().is_empty());
    h.advance(1_000);
    let d = h.take();
    assert_eq!(d.len(), 2);
    assert!(d.iter().all(|d| d.reason == "interval"));
    // previousLimits carries the accepted rows to the probe.
    assert_eq!(d[0].options.previous_limits.len(), 1);
}

#[test]
fn executor_runs_at_most_three_providers() {
    let ids = ["claude", "codex", "opencode", "hermes", "grok"];
    let mut h = Harness::new(fakes(&ids), config(&ids));
    h.rt.start();
    h.drain();
    let first = h.take();
    assert_eq!(first.len(), 3);
    h.complete(first[0].id, vec![ok(&first[0].provider, "a", 1.0)]);
    let next = h.take();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].provider, "hermes");
    assert_eq!(h.rt.diagnostics().active, 3);
}

#[test]
fn transient_failures_back_off_and_retry() {
    let mut h = Harness::new(fakes(&["claude"]), config(&["claude"]));
    h.rt.start();
    h.drain();
    let d = h.take();
    h.complete(d[0].id, vec![status("claude", "unavailable")]);
    // attempt 1: cap 5 s, equal jitter at 0.5 → 3.75 s.
    let retry = h.events.iter().find_map(|e| match e {
        RuntimeEvent::RetryScheduled { attempt, delay_ms, reason, .. } => Some((*attempt, *delay_ms, reason.clone())),
        _ => None,
    });
    assert_eq!(retry, Some((1, 3750.0, "unavailable".to_string())));
    // An ordinary refresh during backoff is deferred; a user change is not.
    let r = h.rt.refresh(&RefreshScope::provider("claude"), "interval");
    assert!(matches!(r[0], QueueResult::Deferred { .. }));
    assert!(h.take().is_empty());
    h.advance(3_750);
    let d = h.take();
    assert_eq!((d.len(), d[0].reason.as_str()), (1, "retry"));
    // A second failure doubles the cap (10 s → 7.5 s).
    h.events.clear();
    h.complete(d[0].id, vec![status("claude", "rateLimited")]);
    assert!(
        h.events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::RetryScheduled { attempt: 2, delay_ms, .. } if *delay_ms == 7500.0))
    );
    let r = h.rt.refresh(&RefreshScope::provider("claude"), "settings-change");
    assert_eq!(r[0], QueueResult::Queued);
    h.drain();
    let d = h.take();
    // Success resets the policy.
    h.complete(d[0].id, vec![ok("claude", "k", 5.0)]);
    assert_eq!(h.rt.diagnostics().providers[0].retry_attempt, 0);
}

#[test]
fn retry_after_wins_over_backoff() {
    let mut h = Harness::new(fakes(&["claude"]), config(&["claude"]));
    h.rt.start();
    h.drain();
    let d = h.take();
    let mut outcome = ProbeOutcome::rows(vec![status("claude", "sourceRateLimited")]);
    outcome.observations.retry_after_ms = Some(30_000.0);
    outcome.observations.http_statuses = vec![429];
    h.rt.complete(d[0].id, outcome);
    h.drain();
    // 30 s + 0.5 × min(5 s, 3 s) jitter.
    assert!(h.events.iter().any(|e| matches!(e,
        RuntimeEvent::RetryScheduled { delay_ms, retry_after: true, .. } if *delay_ms == 31_500.0)));
    let detail = h.rt.diagnostics().providers[0].last_failure_detail.clone().unwrap();
    assert_eq!(detail.http_statuses, vec![429]);
}

#[test]
fn transient_failure_retains_last_good_and_terminal_drops_it() {
    let mut h = Harness::new(fakes(&["claude"]), config(&["claude"]));
    h.rt.start();
    h.drain();
    let d = h.take();
    h.complete(d[0].id, vec![ok("claude", "k1", 40.0)]);
    h.rt.refresh(&RefreshScope::provider("claude"), "manual");
    h.drain();
    let d = h.take();
    h.complete(d[0].id, vec![json!({ "provider": "claude", "accountKey": "k1", "status": "unavailable" })]);
    let rows = h.rows("claude");
    assert_eq!((rows[0].status, rows[0].windows.len()), (LimitStatus::Unavailable, 1));
    assert_eq!(rows[0].windows[0].used_percent, Some(40.0));
    h.rt.refresh(&RefreshScope::provider("claude"), "settings-change");
    h.drain();
    let d = h.take();
    h.complete(d[0].id, vec![json!({ "provider": "claude", "accountKey": "k1", "status": "unauthorized" })]);
    let rows = h.rows("claude");
    assert_eq!((rows[0].status, rows[0].windows.len()), (LimitStatus::Unauthorized, 0));
}

#[test]
fn missing_account_is_kept_as_unavailable_and_removal_retires_it() {
    let mut h = Harness::new(fakes(&["codex"]), config(&["codex"]));
    h.rt.start();
    h.drain();
    let d = h.take();
    h.complete(d[0].id, vec![ok("codex", "a", 10.0), ok("codex", "b", 20.0)]);
    assert_eq!(h.rows("codex").len(), 2);
    h.rt.refresh(&RefreshScope::provider("codex"), "manual");
    h.drain();
    let d = h.take();
    h.complete(d[0].id, vec![ok("codex", "a", 11.0)]);
    let rows = h.rows("codex");
    assert_eq!(rows.len(), 2);
    let b = rows.iter().find(|r| r.account_key == "b").unwrap();
    assert_eq!((b.status, b.windows[0].used_percent), (LimitStatus::Unavailable, Some(20.0)));
    let detail = h.rt.diagnostics().providers[0].last_failure_detail.clone().unwrap();
    assert_eq!(detail.failures[0].kind, "not-returned");
    h.rt.refresh(&RefreshScope::provider("codex"), "settings-change");
    h.drain();
    let d = h.take();
    h.complete(
        d[0].id,
        vec![ok("codex", "a", 12.0), json!({ "provider": "codex", "accountKey": "b", "removed": true })],
    );
    assert_eq!(h.rows("codex").iter().map(|r| r.account_key.as_str()).collect::<Vec<_>>(), ["a"]);
}

#[test]
fn provider_wide_refresh_fences_the_superseded_probe() {
    let mut h = Harness::new(fakes(&["claude"]), config(&["claude"]));
    h.rt.start();
    h.drain();
    let old = h.take().remove(0);
    h.rt.refresh(&RefreshScope::provider("claude"), "manual");
    h.drain();
    assert!(old.cancel.is_cancelled());
    let new = h.take().remove(0);
    assert_eq!(new.reason, "manual");
    // The old probe's late answer is discarded.
    h.complete(old.id, vec![ok("claude", "stale", 99.0)]);
    assert!(h.rows("claude").is_empty());
    h.complete(new.id, vec![ok("claude", "fresh", 1.0)]);
    assert_eq!(h.rows("claude")[0].account_key, "fresh");
}

#[test]
fn account_scoped_refresh_and_clear_fence_by_revision() {
    let mut h = Harness::new(fakes(&["codex"]), config(&["codex"]));
    h.rt.start();
    h.drain();
    let d = h.take();
    h.complete(d[0].id, vec![ok("codex", "a", 10.0), ok("codex", "b", 20.0)]);
    let scope = RefreshScope { provider: "codex".into(), account_key: "a".into(), ..Default::default() };
    h.rt.refresh(&scope, "manual");
    h.drain();
    let scoped = h.take().remove(0);
    assert_eq!(scoped.options.refresh_scope.as_ref().map(|s| s.account_key.as_str()), Some("a"));
    // Clearing that account while it is in flight fences the answer.
    h.rt.clear(&scope, "removed");
    h.drain();
    assert!(scoped.cancel.is_cancelled());
    assert_eq!(h.rows("codex").iter().map(|r| r.account_key.as_str()).collect::<Vec<_>>(), ["b"]);
    h.complete(scoped.id, vec![ok("codex", "a", 50.0)]);
    assert_eq!(h.rows("codex").len(), 1);
    // A scoped answer only touches its own identity; a keyless one is filed
    // under the scope's identity (as upstream, the row keeps no key).
    h.rt.refresh(&RefreshScope { account_key: "b".into(), ..scope.clone() }, "manual");
    h.drain();
    let d = h.take().remove(0);
    h.complete(
        d.id,
        vec![json!({ "provider": "codex", "status": "ok", "windows": [{ "kind": "weekly", "usedPercent": 7 }] })],
    );
    let rows = h.rows("codex");
    assert_eq!((rows.len(), rows[0].windows[0].used_percent), (1, Some(7.0)));
}

#[test]
fn deadline_times_out_a_hung_probe() {
    let mut h = Harness::new(fakes(&["claude"]), config(&["claude"]));
    h.rt.start();
    h.drain();
    let d = h.take().remove(0);
    h.advance(15_000);
    assert!(d.cancel.is_cancelled());
    let rows = h.rows("claude");
    // `timeout` publishes as `error` and is retried.
    assert_eq!(rows[0].status, LimitStatus::Error);
    assert!(h.events.iter().any(|e| matches!(e, RuntimeEvent::RetryScheduled { reason, .. } if reason == "timeout")));
    let detail = h.rt.diagnostics().providers[0].last_failure_detail.clone().unwrap();
    assert_eq!(detail.failures[0].kind, "timeout");
    // The real answer arriving afterwards is ignored.
    h.complete(d.id, vec![ok("claude", "k", 1.0)]);
    assert_eq!(h.rows("claude")[0].status, LimitStatus::Error);
}

#[test]
fn demand_pauses_and_resumes_polling() {
    let mut h = Harness::new(fakes(&["claude"]), config(&["claude"]));
    h.rt.start();
    h.drain();
    let d = h.take().remove(0);
    h.complete(d.id, vec![ok("claude", "k", 1.0)]);
    // No surface shows limits: timers stop, refreshes are refused.
    h.rt.set_demand(false);
    h.drain();
    assert_eq!(h.rt.next_deadline(), None);
    assert_eq!(h.rt.refresh(&RefreshScope::default(), "manual"), vec![QueueResult::Paused]);
    h.advance(600_000);
    assert!(h.take().is_empty());
    // Retained readings stay published.
    assert_eq!(h.rows("claude").len(), 1);
    // Back after the interval elapsed: refresh at once.
    h.rt.set_demand(true);
    h.drain();
    let d = h.take();
    assert_eq!((d.len(), d[0].reason.as_str()), (1, "startup"));
    h.complete(d[0].id, vec![ok("claude", "k", 2.0)]);
    // A quick hide/show inside the interval does not re-probe.
    h.rt.set_demand(false);
    h.advance(60_000);
    h.rt.set_demand(true);
    h.drain();
    assert!(h.take().is_empty());
    h.advance(240_000);
    assert_eq!(h.take().len(), 1);
}

#[test]
fn demand_off_fences_in_flight_probe() {
    let mut h = Harness::new(fakes(&["claude"]), config(&["claude"]));
    h.rt.start();
    h.drain();
    let d = h.take().remove(0);
    h.rt.set_demand(false);
    h.drain();
    assert!(d.cancel.is_cancelled());
    h.complete(d.id, vec![ok("claude", "k", 1.0)]);
    assert!(h.rows("claude").is_empty());
}

#[test]
fn starting_without_demand_waits() {
    let mut h = Harness::new(fakes(&["claude"]), config(&["claude"]));
    h.rt.set_demand(false);
    h.rt.start();
    h.drain();
    assert!(h.take().is_empty());
    h.rt.set_demand(true);
    h.drain();
    assert_eq!(h.take().len(), 1);
}

#[test]
fn reset_boundary_refreshes_after_the_window_turns_over() {
    let mut h = Harness::new(fakes(&["claude"]), config(&["claude"]));
    h.rt.start();
    h.drain();
    let d = h.take().remove(0);
    let resets = tm_core::limits::util::iso_from_ms(T0 + 60_000);
    h.complete(
        d.id,
        vec![json!({ "provider": "claude", "status": "ok", "accountKey": "k",
        "windows": [{ "kind": "session", "usedPercent": 90, "resetsAt": resets }] })],
    );
    h.advance(89_999);
    assert!(h.take().is_empty());
    h.advance(1);
    let d = h.take();
    assert_eq!((d.len(), d[0].reason.as_str()), (1, "reset-boundary"));
    assert_eq!(d[0].scope.account_key, "k");
}

#[test]
fn reconfigure_adds_removes_and_disables() {
    let mut h = Harness::new(fakes(&["claude", "codex"]), config(&["claude"]));
    h.rt.start();
    h.drain();
    let d = h.take().remove(0);
    h.complete(d.id, vec![ok("claude", "k", 1.0)]);
    h.rt.reconfigure(config(&["claude", "codex"]));
    h.drain();
    let d = h.take();
    assert_eq!((d.len(), d[0].provider.as_str(), d[0].reason.as_str()), (1, "codex", "provider-added"));
    h.rt.reconfigure(config(&["codex"]));
    h.drain();
    assert!(h.rows("claude").is_empty());
    h.rt.reconfigure(LimitsConfig { enabled: false, ..config(&["codex"]) });
    h.drain();
    assert!(h.last.providers.is_empty());
    assert_eq!(h.rt.next_deadline(), None);
    h.rt.reconfigure(config(&["codex"]));
    h.drain();
    assert_eq!(h.take().iter().filter(|d| d.reason == "enabled").count(), 1);
}

#[test]
fn adaptive_mode_uses_its_own_baseline() {
    let cfg = LimitsConfig { refresh_mode: RefreshMode::Adaptive, refresh_ms: Some(60_000), ..config(&["claude"]) };
    let h = Harness::new(fakes(&["claude"]), cfg);
    assert_eq!(h.rt.refresh_ms(), 300_000);
    assert_eq!(h.last.refresh_ms, 300_000);
}

#[test]
fn seeded_rows_are_retained_until_a_probe_answers() {
    let seed = tm_core::limits::model::normalize_limits_summary(&json!({
        "providers": [{ "provider": "claude", "accountKey": "k", "status": "unavailable",
                        "updatedAt": "2026-01-01T00:00:00Z", "windows": [{ "kind": "weekly", "usedPercent": 30 }] },
                      { "provider": "codex", "accountKey": "c", "status": "ok" }]
    }));
    let cfg = LimitsConfig { previous_limits: Some(seed), ..config(&["claude"]) };
    let h = Harness::new(fakes(&["claude", "codex"]), cfg);
    assert_eq!(h.last.providers.len(), 1);
    assert_eq!((h.last.providers[0].status, h.last.providers[0].windows.len()), (LimitStatus::Unavailable, 1));
}

// ---------------------------------------------------------------------------
// Account slots
// ---------------------------------------------------------------------------

fn slot_settings() -> serde_json::Map<String, Value> {
    let mut settings = serde_json::Map::new();
    settings.insert(
        "openrouterAccountSlots".into(),
        json!([
            { "id": "work", "label": "Work", "values": { "openrouterApiKey": "slot-key-1" } },
            { "id": "home", "values": { "openrouterApiKey": "slot-key-2" } },
            { "id": "off", "enabled": false, "values": { "openrouterApiKey": "slot-key-3" } }
        ]),
    );
    settings
}

fn slot_provider() -> Arc<FakeProvider> {
    FakeProvider::with_slots("openrouter", "openrouterApiKey")
        .handler(|options, ctx| {
            let key = Some(options.text("openrouterApiKey"))
                .filter(|k| !k.is_empty())
                .or_else(|| ctx.env.get("FAKE_API_KEY").cloned())
                .unwrap_or_default();
            // Slots never see environment credentials.
            assert_eq!(ctx.slot.as_ref().is_some_and(|s| s.values.is_some()), !ctx.env.contains_key("FAKE_API_KEY"));
            Ok(vec![json!({ "provider": "openrouter", "status": "ok", "accountKey": format!("server-{key}"),
                "accountName": format!("name-{key}"), "windows": [{ "kind": "billing", "usedPercent": 1 }] })])
        })
        .into_arc()
}

#[test]
fn slot_fetcher_dispatches_each_account_in_isolation() {
    let provider = slot_provider();
    let reg = registry(vec![provider.clone()]);
    let env: Env = [("FAKE_API_KEY".to_string(), "env-key".to_string())].into();
    let options = ProbeOptions {
        settings: slot_settings(),
        previous_limits: vec![
            tm_core::limits::model::normalize_limit_provider(
                &json!({ "provider": "openrouter", "accountKey": "gone", "status": "ok" }),
            )
            .unwrap(),
        ],
        ..Default::default()
    };
    let ctx = ProbeContext::for_test(env, Arc::new(crate::http::FixtureTransport::default()));
    let rows = reg.fetch("openrouter", &options, &ctx).unwrap().unwrap();
    let keys: Vec<String> = provider.calls.lock().unwrap().iter().map(|c| c.api_key.clone()).collect();
    assert_eq!(keys, ["env-key", "slot-key-1", "slot-key-2"]);
    let row = |k: &str| rows.iter().find(|r| r["accountKey"] == k).unwrap();
    // A labelled slot publishes its label as the account name.
    assert_eq!(row("server-slot-key-1")["accountName"], "Work");
    assert_eq!(row("server-slot-key-2")["accountName"], "name-slot-key-2");
    // A held identity no account answered is retired.
    assert_eq!(row("gone")["removed"], true);
    // Identities are remembered for the next pass.
    assert!(
        ctx.runtime_state
            .get(&format!(
                "account-slot:openrouter:slot:work:{}",
                crate::account_slots::account_values_fingerprint(
                    &[("openrouterApiKey".to_string(), "slot-key-1".to_string())].into()
                )
            ))
            .is_some()
    );
}

#[test]
fn slot_fetcher_scoped_refresh_reads_one_account() {
    let provider = slot_provider();
    let reg = registry(vec![provider.clone()]);
    let mut settings = slot_settings();
    settings["openrouterAccountSlots"][0]["accountKey"] = json!("server-slot-key-1");
    let options = ProbeOptions {
        settings,
        refresh_scope: Some(RefreshScope {
            provider: "openrouter".into(),
            account_key: "server-slot-key-1".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let ctx = ProbeContext::for_test(Env::new(), Arc::new(crate::http::FixtureTransport::default()));
    let rows = reg.fetch("openrouter", &options, &ctx).unwrap().unwrap();
    assert_eq!(provider.call_count(), 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["accountKey"], "server-slot-key-1");
}

#[test]
fn runtime_orders_and_labels_slot_rows() {
    let reg = registry(vec![slot_provider()]);
    let cfg = LimitsConfig { settings: slot_settings(), ..config(&["openrouter"]) };
    let mut settings = cfg.settings.clone();
    settings["openrouterAccountSlots"][0]["accountKey"] = json!("server-slot-key-1");
    settings["openrouterAccountSlots"][1]["accountKey"] = json!("server-slot-key-2");
    let mut h = Harness::new(reg, LimitsConfig { settings, ..cfg });
    h.rt.start();
    h.drain();
    let d = h.take().remove(0);
    // Answered out of order; published in slot order with local labels.
    h.complete(
        d.id,
        vec![
            json!({ "provider": "openrouter", "status": "ok", "accountKey": "server-slot-key-2", "accountName": "srv" }),
            json!({ "provider": "openrouter", "status": "ok", "accountKey": "server-slot-key-1", "accountName": "srv" }),
        ],
    );
    let rows = h.rows("openrouter");
    assert_eq!(
        rows.iter().map(|r| r.account_key.as_str()).collect::<Vec<_>>(),
        ["server-slot-key-1", "server-slot-key-2"]
    );
    assert_eq!(rows[0].account_name, "Work");
    // An unlabelled slot without a native name shows none.
    assert_eq!(rows[1].account_name, "");
    assert_eq!(h.last.multi_account_providers, vec!["openrouter".to_string()]);
}

// ---------------------------------------------------------------------------
// Service (real threads, fake provider, no network)
// ---------------------------------------------------------------------------

#[test]
fn service_publishes_snapshots_from_worker_threads() {
    let provider = FakeProvider::new("claude");
    provider.push(Ok(vec![ok("claude", "k", 42.0)]));
    let reg = registry(vec![Arc::new(provider)]);
    let service = crate::service::LimitsService::start(crate::service::ServiceOptions {
        registry: reg,
        config: config(&["claude"]),
        env: Env::new(),
        resolver: None,
        on_slot_resolved: None,
        on_credential_renewed: None,
        snapshot_path: None,
        initial_demand: vec!["test".into()],
    });
    let updates = service.updates();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut got = None;
    while std::time::Instant::now() < deadline {
        if let Ok(crate::service::LimitsUpdate::Snapshot(s)) = updates.try_recv()
            && s.providers.iter().any(|r| r.status == LimitStatus::Ok)
        {
            got = Some(s);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let snapshot = got.expect("snapshot with an ok row");
    assert_eq!(snapshot.providers[0].windows[0].used_percent, Some(42.0));
    // The single product id is stamped on windows.
    assert_eq!(snapshot.providers[0].windows[0].product_id.as_deref(), Some("fake"));
}

/// OpenCode Free: a failure keeps the last list under the failed status, also
/// across a restart, and the row turns stale by the usual rule.
#[test]
fn a_model_list_is_kept_through_failures_and_restarts() {
    use tm_core::limits::catalog::OPENCODE_FREE;
    use tm_core::limits::model::{DeviceLimits, aggregate_limits};
    let list = || registry(vec![Arc::new(crate::providers::opencode_free::OpencodeFreeModels)]);
    let mut h = Harness::new(list(), config(&[OPENCODE_FREE]));
    h.rt.start();
    h.drain();
    let d = h.take();
    let row = json!({ "provider": OPENCODE_FREE, "status": "ok", "updatedAt": iso_from_ms(T0),
        "freeModels": [{ "id": "a-free", "name": "A", "type": "chat" }] });
    h.complete(d[0].id, vec![row]);
    let stale = |h: &Harness, minutes: i64| {
        let device = DeviceLimits { device_id: "mac".into(), limits: h.last.clone(), ..Default::default() };
        aggregate_limits(&[device], 0, T0 + minutes * 60_000).providers[0].stale
    };
    // Young for the 30 minutes it is reused plus twice the interval.
    assert!(!stale(&h, 39) && stale(&h, 41));

    h.advance(300_000);
    let d = h.take();
    assert_eq!(d[0].options.previous_limits[0].free_models.as_ref().unwrap().len(), 1);
    h.rt.complete(d[0].id, ProbeOutcome::error(ProbeError::unavailable("down")));
    h.drain();
    let kept = h.rows(OPENCODE_FREE);
    assert_eq!((kept.len(), kept[0].status), (1, LimitStatus::Unavailable));
    assert_eq!((kept[0].free_models.as_ref().unwrap().len(), kept[0].updated_at_ms()), (1, Some(T0)));
    assert!(!stale(&h, 9) && stale(&h, 11), "a failed list gets no extra time");

    let mut next = config(&[OPENCODE_FREE]);
    next.previous_limits = Some(LimitsSummary::from_value(&h.last.to_value()));
    let restarted = Harness::new(list(), next);
    let kept = restarted.rows(OPENCODE_FREE);
    assert_eq!((kept[0].status, kept[0].free_models.as_ref().unwrap().len()), (LimitStatus::Unavailable, 1));
}
