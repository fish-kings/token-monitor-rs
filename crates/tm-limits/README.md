# tm-limits

The limits (quota / balance) runtime of the Rust rewrite: provider registry,
scheduling, account slots, outbound HTTP, credentials and limits history.
The pure data model (rows, windows, normalizers, display text, schedule
math) lives in `tm_core::limits`.

| Module | Upstream | What |
| --- | --- | --- |
| `provider` | `providers/<id>/limits.js` contract | `LimitsProvider` trait, `ProbeOptions`, `ProbeContext` |
| `accounts` | `limits/accounts.js`, `providers/<id>/account.js` | `AccountDeclaration`: sources, fields, slot behaviour |
| `registry` | `limits/registry.js` | `Registry`: providers in catalog order, fetch dispatch |
| `providers/` | `src/shared/providers/*` | one file per provider + `fake.rs` for tests |
| `collector` | `limits/collector.js` | `probe_limit_provider` (error → status row, product ids), physical bound |
| `slot_fetcher` | `limits/accountSlotFetcher.js` | per-account dispatch, identity/alias settlement, retirements |
| `account_slots` | `accountSlots.js`, `ambientAccounts.js`, `ownerAccountSlots.js` | slots, discovered accounts, default account values, fingerprints |
| `runtime` | `limits/runtime.js` | lanes, retention, commit fencing, retry, reset/burn-rate timers, demand |
| `service` | main-process wiring | runtime on a background thread, probes on worker threads, snapshots on an async channel |
| `http` | `outboundFetch.js`, `electron/limits/fetch.js`, `browserUserAgent.js`, `fetchJson` | reqwest (rustls) client, env/OS proxy, status mapping, Retry-After |
| `error`, `probe` | `providerHelpers.js`, `probeDeadline.js`, `failureDetail.js` | `ProbeError`, cancellation, diagnostic observer |
| `credentials`, `history` | `credentialStore.js`, `electron/limits/history*` | stored keys, limits history SQLite |

## The provider trait

```rust
pub trait LimitsProvider: Send + Sync + 'static {
    fn declaration(&self) -> &AccountDeclaration;
    fn id(&self) -> &'static str { self.declaration().id }
    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<serde_json::Value>, ProbeError>;

    // Optional hooks (defaults shown in provider.rs):
    fn probe_jobs(&self, options: &ProbeOptions, env: &Env) -> Option<usize>;
    fn commit_accepted_reading(&self, raw: &Value, row: &LimitProvider, state: &ProviderRuntimeState);
    fn preserve_transient_metadata(&self) -> bool;
    fn discovered_accounts(&self, env: &Env, ctx: &ProbeContext) -> Result<Vec<DiscoveredAccount>, ProbeError>;
    fn proves_server_account(&self, key: &str, values: &Values, aliases: &[String]) -> bool;
    fn account_slot_row_key(&self, row: &Value) -> Option<String>;
    fn account_slot_is_secondary(&self, row: &Value, values: &Values, env: &Env) -> bool;
    fn account_slot_keys(&self, values: &Values) -> Vec<String>;
}
```

- `fetch` is **blocking** and runs on a worker thread. It returns loose JSON
  rows in upstream's wire shape (exactly what upstream's `map*ToProvider`
  builds); the runtime normalizes them with
  `tm_core::limits::normalize_limit_provider`. Return a status-only row
  (`{"provider": id, "status": "notConfigured"}`) when nothing is set up.
- `Err(ProbeError)` publishes a status row with `ProbeError::provider_status()`
  (`unauthorized`, `sourceRateLimited`, `unavailable`, … — `ENOENT` reads as
  `notConfigured`) and transient statuses enter the retry backoff. Errors
  carry enum-like fields (`code`, `http_status`, `stage`, `source`) for the
  redacted diagnostic report; the `message` is for logs only.
- Row fields the runtime consumes and strips: `removed: true` (retire an
  identity the provider confirmed gone), `invalidateCachedWindowLabels`,
  `replacementAccount`, `accountKeyAliases`.
- `options.settings` holds the provider's settings and resolved credentials
  by upstream key; `options.previous_limits` the rows the runtime accepted
  (compare against these to emit removals); `options.refresh_scope` is set
  for an account-scoped refresh (only declare `account_refresh: true` if
  `fetch` honours it and returns just that account's row).
- `ctx.http` is the only way to the network: `get_json(url, headers,
  &JsonOptions)` implements `fetchJson` (12 s timeout, 401 → `unauthorized`,
  429 → `sourceRateLimited`, Cloudflare challenge detection), `send(Request)`
  for anything else. It records HTTP error statuses, `Retry-After` and
  transport codes for the retry policy and report, checks cancellation and
  respects the dispatch deadline. Use `Request::browser()` only for
  web-session providers upstream sends `BROWSER_USER_AGENT` for.
- Long probes call `ctx.cancel.check()?` between steps. Caught failures that
  still produce a row are reported with `ctx.note_failure(&err, source, stage)`.

## Adding a provider (step by step)

1. **Read upstream**: `src/shared/providers/<id>/{account,limits}.js` (and
   `probe.js`, `paths.js`, `corePolicy.js` if present), its tests under
   `tests/` and `docs/providers/<id>.md`. Note every file it reads, every
   endpoint it calls, every env var and settings key.
2. **Create `src/providers/<id>.rs`** with a unit struct and a
   `fn declaration() -> AccountDeclaration` built once (e.g. in
   `new()`/`OnceLock`): `id` (must be a `tm_core::limits::catalog` id),
   `sources` (id, kind, relation, `products` exactly as upstream),
   `fields` (`AccountField::credential("<id>ApiKey").env_fallback(&["…"])`),
   `status_credential`, `account_refresh`, `account_slots` + `form_fields`
   when upstream declares `accountSlots`.
3. **Implement `fetch`** as a faithful port of the upstream fetch and its
   `map*ToProvider`, building the same JSON. Split pure parsing into
   functions (`parse_usage(&Value) -> Value`) so tests can feed fixtures.
4. **Register it**: add `pub mod <id>;` and one
   `Arc::new(<id>::<Name>::new()),` line in `providers/mod.rs`, keeping
   catalog order. Nothing else is wired by hand.
5. **Tests** (see below), then `cargo fmt`, `cargo clippy -p tm-limits
   --all-targets` (0 warnings) and `cargo test -p tm-limits`.
6. **Real-account check** (optional, manual): at most a handful of read-only
   quota requests, never in unit tests, never printing secrets.

Provider-specific runtime retention quirks upstream hard-codes in
`runtime.js` (Alibaba plan variants, Antigravity's OAuth/CLI/RPC readers,
MiniMax's API lane, Muse sources, OpenCode's Console account, WorkBuddy) and
slot-fetcher legacy imports (OpenRouter, Copilot) are not in the generic
runtime yet: when porting such a provider, add a narrowly named hook to
`LimitsProvider` (default no-op) and call it from the matching spot.

## Test conventions

- **No network in unit tests.** Use `http::FixtureTransport` (canned
  responses by URL; records requests) with `ProbeContext::for_test(env,
  transport)`; a loopback `TcpListener` is fine for transport-level tests.
- **Fixtures from upstream tests**: port the payloads and expected rows from
  `tests/**/<id>*.test.js` verbatim (JSON literals in the test module or
  `tests/fixtures/<id>/*.json`), and assert on the normalized
  `LimitProvider` (or the raw JSON when the test pins wire shape).
- **No real files**: point file-reading code at a `tempdir`/scratch path
  via env (`HOME`, `CLAUDE_CONFIG_DIR`, …) passed in `ctx.env`, never the
  user's home.
- Scheduler behaviour is tested with `providers::fake::FakeProvider` and a
  fake clock (`runtime_tests.rs`); providers only need fetch-level tests.

## Privacy rules (hard)

- Read credentials only from the sources upstream reads (CLI credential
  files, Keychain items the tools themselves create, env vars, keys the user
  entered in this app). Never read upstream Token Monitor's own
  `credentials.json` or its keychain entries.
- Send a credential only to that provider's own endpoints that upstream
  calls. No other destinations, no telemetry.
- Never modify a tool's login state: no logins/logouts, and no token refresh
  that rewrites a CLI's credential file unless upstream does exactly that —
  and then never exercise it against real accounts in tests.
- Never log, print or put secrets in errors, test output or reports; mask
  them (`credentials::secret` has a non-printing wrapper).
- This app's own stored secrets go to the OS keychain under `Token Monitor
  RS` or an `rs-` file in the data dir (see `credentials`); never write
  upstream files.
