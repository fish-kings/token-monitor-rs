# Agent brief — shared by every porting subagent

Goal: faithfully port Token Monitor (Electron, https://github.com/Javis603/token-monitor) to this Rust + GPUI Kit 1.0
rewrite. "Faithful" = same layout, measurements, colours, copy, sorting, interactions, number formatting, endpoints,
credential sources and data formats as upstream.

## Where things are
- This repo: the repository root (read `README.md`, `docs/PORTING_PLAN.md`).
- Upstream clone (read-only reference): `../token-monitor-upstream`
  - renderer: `src/electron/renderer/` — `app.js` (huge; grep, don't read whole), `styles.css` (grep selectors),
    `i18n.js`, helper modules. Screenshots: `.github/assets/showcase/*.png` (downscale with
    `sips -Z 1400 in.png --out <scratch>/x.png` before viewing).
  - shared logic: `src/shared/` (providers in `src/shared/providers/<id>/`), main process: `src/electron/`.
- Crates: `tm-core` (pure data model), `tm-collector` (tokscale scanner), `tm-limits` (limits runtime + providers;
  see `crates/tm-limits/README.md`), root crate `token-monitor` (GPUI UI).

## UI architecture
- **Dashboard in-window (user rule):** only the Dashboard deviates from upstream: it is a normal view of the main window, shown exactly like Tools/Models/etc. (view switcher, same window size and chrome) — no pop-out window and no resizing/swapping the main window into a separate full-size page. Every other upstream window (tray menu, floating bubble, edge dock, notch panel, widget, limits history card, …) is replicated exactly as upstream.
- `src/app.rs` window shell (`TokenMonitor` entity). `src/views/mod.rs` view enum + hooks. `src/views/<view>.rs` one
  file per view (`impl TokenMonitor` block + state struct). `src/views/tools.rs` is the style reference.
- `src/theme.rs` colour tokens (`theme::text()`, `theme::ts(n)`), `crate::i18n::t(key)` with upstream keys
  (`assets/locales/*.json`), settings in `src/settings/`, settings panel in `src/settings_panel/`.
- App-crate tests use `#[::core::prelude::v1::test]` (the gpui_kit glob shadows `#[test]`).

## Concurrency rules (other agents edit the same tree)
- Only edit files your task assigns you. Never edit, revert or "fix" another agent's file.
- If the build fails only in files you don't own, wait and retry.
- Keep your files compiling (small steps). `rustfmt <your files>` only — no workspace-wide `cargo fmt`.
- Don't commit to git (the lead commits).

## Build / verify
- Rust 1.100 is pinned. `cargo build --features driver`; `cargo clippy --workspace --all-targets --features driver`
  (0 warnings in your files); `cargo test -p <crate>`.
- Screenshots via the GPUI Kit driver (no screen-recording permission):
  `cp target/debug/token-monitor <scratch>/tm && (sleep 6; echo "click id:<id>"; sleep 1; echo "screenshot <scratch>/1.png"; echo quit) | GPUI_KIT_DRIVER=stdin TOKEN_MONITOR_DEMO=1 <scratch>/tm`
  Elements need `.id(...)` + `.test_support()`. Views: click `id:view-switcher-disclosure` then `view-<Label>`.
- Put scratch files under your session scratchpad, not in the repo.

## Disk hygiene
- `target/` grows fast (it reached 100+ GB). Don't keep binary copies: delete any `tm` copy in your scratchpad when you finish a
  screenshot run. Never run `cargo build --release` unless asked.

## Data / privacy rules (strict)
- Never write upstream app data in `~/Library/Application Support/Token Monitor` (settings.json,
  collector-anchor.json, session-usage-archive.sqlite, limits-history.sqlite, credentials.json, project-roots.json).
  The rewrite uses `rs-*` files there.
- Credentials: read only from the same sources upstream reads. Never print secrets (mask them). Send credentials only
  to the provider's own endpoints that upstream calls. Never modify other tools' login state: no token refresh that
  rewrites a CLI's credential file, no logins/logouts (never run `cursor login` etc.). The rewrite's own stored
  credentials go to keychain service `Token Monitor RS` or `rs-credentials.json` — never upstream's entries. Reading
  upstream's stored credentials is not allowed.
- Live network calls only when the task explicitly allows it: read-only usage endpoints, a handful of requests.

## No skipping (user rule, strict)
- Port everything in your scope. "Hard", "needs a new helper/data", "lives in another view" or "upstream code is large"
  are NOT reasons to skip. Only a concrete blocker counts: needs hardware/OS we don't have (then implement it anyway,
  compile-check it, and say it is unverified), an explicit user decision, or a later milestone that owns it (name it).
- For every item you leave out, cite the upstream file/line and the exact blocker. The lead verifies each one against
  upstream; unjustified skips are sent back.

## Report back (< 250 words)
Files changed, what's ported, what's left out (with reason / later milestone), how you verified, and any change you
need from the lead in files you don't own.
