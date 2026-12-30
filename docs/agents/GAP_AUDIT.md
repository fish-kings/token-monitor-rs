# Gap audit M1–M7 (2026-12-23)

Scope: every "尚未实现 / 顺延 / 未移植 / not ported / left out" note in `docs/PORTING_PLAN.md` §4, `docs/agents/HANDOFF.md`,
commit bodies and in-code `//!` notes, plus an independent feature-level sweep of upstream
(`../token-monitor-upstream`, paths below are relative to its `src/`) against `src/` and `crates/`.
Excluded by user decision: plugins (M10), settings-panel *controls* (M11; behaviours driven by those settings are listed),
packaging (M7.5). Upstream paths are relative to `src/`; Rust paths are relative to the repo root.

Classes: **A** = do now (no real blocker) · **B** = owned by a later milestone · **C** = real blocker (rule / OS / tool / user decision).
Size: S ≈ < 300 lines, M ≈ 300–1000, L ≈ > 1000.

Totals: **A 68** (two of them already queued: glass and Windows/Linux parity) · **B 27** · **C 5** · in progress elsewhere, not audited: 4.

---

## A — must do now

### A1 Limits view (main window) — the biggest hole
The Rust Limits view (`src/views/limits.rs`) says so itself (line 1–5: "a minimal reading … full card layout … is the Limits UI
task's"). That task was never scheduled. Edge dock and notch draw their own cards, so this gap only affects the main window.

| # | Gap | Upstream | Rust today | Size |
|---|---|---|---|---|
| A1.1 | Per-provider window presentation (35 `renderer/providers/*/windows.js` + `presentation.js`, e.g. Claude session/weekly/model-scoped weekly/"Usage credits"/balance, OpenRouter balance, MiniMax tiers, Codex extra rows) | `electron/renderer/providers/*/windows.js`; dispatcher `renderer/limits/windowsView.js:733 renderProviderWindows`, `:758 renderGenericWindows` | One generic `limit_windows` sorts by `additional`/kind (`src/views/limits.rs:697`) | L |
| A1.2 | Balance / spend / credits values and meters (`provider.balance`, spend windows, `formatBalanceAmount`, credits rows) | `windowsView.js:217–234, 537 providerSpendNode, 587 creditsBalanceValue, 679 genericCreditWindowNode` | `provider.balance` is never read in `src/views/limits.rs` | M |
| A1.3 | Reset credits (Codex/Claude "reset coupons") with expiry labels | `windowsView.js:234–350 resetCreditsNode`; data already in `tm-limits` (`providers/codex.rs:370,508`) | not drawn | S |
| A1.4 | Note rows and ⓘ detail tooltips | `windowsView.js:51 detailTooltipNode, 364 limitNoteRowNode, 411–535` | none | M |
| A1.5 | Per-row refresh button with spinner / failure state | `windowsView.js:924–1077 limitRefreshControl` | only the footer "refresh all" (`limits.rs:495`) | S |
| A1.6 | Pending ghost rows that keep the last row shape until first data | `windowsView.js:1231–1350`, `app.js:5212 storedLimitRowShapes` | status text only | S |
| A1.7 | Hidden usage items (`limitProviderHiddenItems`) and window-pair repair | `windowsView.js:786 hideUsageItems, 808 repairWindowPairs, 823` | not applied | S |
| A1.8 | Email masking + source tag behaviour (`maskLimitAccountEmails`, `showLimitSource`) — controls are M11, but the view must honour the values (upstream `settings.json` is read as base) | `windowsView.js:866 limitProviderMeta, 1368 limitAccountEmailsMasked, 1372–1394` | titles always unmasked (`limits.rs:244`) | S |
| A1.9 | Account order / presentation (`applyAccountOrder` with `limitAccountPresentation`) | `renderer/app.js:4689`, `renderer/limits/accountSlotsPanel.js applyAccountOrder` | catalog order only | S |
| A1.10 | Codex reset forecast (opt-in `codexResetForecastEnabled`) | `electron/providers/codex/resetForecast.js` (356), `renderer/app.js:5114`, `providers/codex/windows.js` | none | M |
| A1.11 | `limitsHistoryOpenMode` (hover / click / off) and Escape closes the card | `windowsView.js:1168–1195` | always hover+click (`src/views/limits_history.rs:46`) | S |
| A1.12 | Home Limits low/exhausted highlight (`showHomeLimitBars`) and even-pace marker | `renderer/app.js:7436–7452`, `renderer/homeOverview.js:133–160` | none (`src/views/home_limits.rs`) | S |
| A1.13 | Bar entry and reset animations | `renderer/limits/resetAnimator.js`, `resetMotion.js`, `homeMotion.js`, `app.js:5254 animateCachedLimitBarsFromZero` | none | M |

### A2 Sessions pipeline
`crates/tm-core/src/sessions.rs:11–14` defers these to "when the collector records the inputs". M4 never picked them up. The M7 notch
work then ported the readers (`crates/tm-collector/src/session_activity.rs`, `crates/tm-core/src/session_live.rs`), so the old reason no longer holds.

| # | Gap | Upstream | Rust today | Size |
|---|---|---|---|---|
| A2.1 | Session metadata fold: reasoning effort, latest model, session kind, native id, parent/T3 links, title/project from tokscale `sessions`/`workspaces` | `shared/sessionMetadata.js` (622), `shared/t3/sessionMetadata.js`, `shared/providers/*/sessionMetadata.js` | only workspace path (`tm-core/src/usage.rs:619`) | L |
| A2.2 | Identity propagation on delta ticks (Today → Month/All Time/Yesterday: title, project, parent links, retained Antigravity turns) | `shared/collector.js:669 propagateTodayProjects, 776, 796 propagateIdentity, 814 copySessionLinks, 839, 1474–1514` | `crates/tm-collector/src/delta.rs` has none | M |
| A2.3 | Subagent / background-review / Grok-bot grouping and the group detail page | `renderer/sessionRows.js` grouping, `renderer/app.js:5933 renderSessionGroupDetail` | flat list | M |
| A2.4 | Running / waiting / ended state in Sessions rows and the Home Sessions module (currently a crude "last use < window" check) | `shared/sessionLive.js`, `renderer/app.js:7954 renderHomeSessionModule` | `src/views/home.rs:182–221`; `session_live` used only by the notch | S |
| A2.5 | Context-headroom and Claude prompt-cache gauges + tooltip | `renderer/app.js:2807 updateRowContext`, `sessionRows.setSessionTooltip` | none (`tm_core::session_live::context_for_row` exists, unused by views) | S |
| A2.6 | Prompt-level session detail (transcript exchanges, ghost rows while loading, token sort) | `shared/sessionDetail.js` (796), `sessionDetailResolver.js`, `sessionDetailWorker.js`, `renderer/app.js:5646–5930` | models only (`src/views/sessions.rs:560`) | L |
| A2.7 | Remote source device label on synced sessions | `electron/sessionDeviceSources.js`, `renderer/sessionRows.js` | none | S |
| A2.8 | Archive keeps `latestModel` / `reasoningEffort` | `shared/usage/sessionUsageArchive.js` | `crates/tm-core/src/archive.rs:26–29` ("Session has no such fields") | S |

### A3 Collector and data correctness

| # | Gap | Upstream | Rust today | Size |
|---|---|---|---|---|
| A3.1 | `clientHealth` derivation (source roots, self-sync result, last-usage day), published and uploaded to the Hub | `shared/clientHealth.js` (533), `shared/collector.js:1897, 2024 deriveClientHealth` | not produced. The Hub side only normalises it (`crates/tm-sync/src/aggregate.rs:128`) | M |
| A3.2 | Daily history archive (`daily-history-calendars.json`, keeps days tokscale can no longer see) | `shared/dailyHistoryArchive.js` (1053), used by `collector.js`, `anchorSeed.js`, `runtimeConfig.js` | none (M4 "顺延", no blocker) | L |
| A3.3 | Archived client usage: untracking a client keeps its past usage | `shared/usage/clientUsageArchive.js` (650), `usage/usageTransform.js:147`, `electron/main.js:2116–2128` | none (not listed anywhere) | M |
| A3.4 | Client identity splits (Oh-My-Pi split out of Pi) and the archive guards: Reasonix synthetic sessions, Proma fork era, legacy Cursor CSV linking | `shared/clientIdentitySplits.js`, `usage/sessionUsageArchive.js:20,112,140`, `providers/reasonix/sessionGuard.js` | `crates/tm-core/src/archive.rs:26–29` "not ported" | M |
| A3.5 | Antigravity self-sync run | `shared/providers/antigravity/selfSync.js`, `shared/selfSyncThrottle.js:3–6` | throttle kind only (`crates/tm-collector/src/selfsync.rs:17–20`) | S |
| A3.6 | Cursor source-event catch-up timer | `shared/collector.js` self-sync scheduling | waits for next tick (PORTING_PLAN M4) | S |
| A3.7 | Scanner priority (renice during long scans) | `shared/subprocessPriority.js` | none | S |
| A3.8 | Codex Dots local ledger (opt-in `codexDotsEnabled`, sends Codex creds only to the Codex backend upstream uses) | `shared/providers/codex/localUsageSource.js` (383), `localUsageStore.js`, `localUsage.js`; `electron/settings/defaults.mts:177` | none (only the wire tag, `tm-sync/src/normalize.rs:875`) | M |
| A3.9 | History `tokenComponentSummary` (cache/output split for History-derived ranges). The "Dashboard only" note is wrong: `renderer/fixedPeriodRanges.js:200–257` uses it for the range fallback | `shared/history.js:258` | `crates/tm-core/src/history.rs:11` | S |
| A3.10 | Legacy `session-usage-archive.json` migration (low value: the rewrite seeds from upstream SQLite) | `shared/usage/sessionUsageArchiveStore.js` | `crates/tm-collector/src/archive.rs:17` | S |
| A3.11 | NFC normalisation of model names and project labels (`unicode-normalization` is already a dependency of tm-core) | `shared/usage.js:390,469,499`, `renderer/projectRows.js:168,193,216` | `crates/tm-core/src/projects.rs:9` "no Unicode tables" (false) | S |
| A3.12 | Model alias presentation (aliases from settings regroup model rows everywhere) | `electron/modelAliasPresentation.js` (471), `renderer/modelAliases.js`, `main.js:192` | none. The alias form is M11 | M |
| A3.13 | Qoder / Qoder CN grouped into one Tools row | `renderer/qoderDisplay.js`, `renderer/app.js:3567` | separate rows | S |
| A3.14 | Live exchange-rate refresh (rewrite-owned cache) | `shared/exchangeRates.js`, `electron/main.js:4019, 7533` | reads upstream's `exchange-rates.json` only (`src/settings/mod.rs:486`) | S |

### A4 Limits providers runtime (`crates/tm-limits`)

| # | Gap | Upstream | Rust today | Size |
|---|---|---|---|---|
| A4.1 | Claude web (cookie) lane + prepaid balance (cookie supplied by the user, M11 field) | `shared/providers/claude/*web*`, `electron/providers/claude/webFetch.js` | `providers/claude.rs:10` | M |
| A4.2 | Claude CLI/PTY `/usage` fallback | `shared/providers/claude/limits.js` | `providers/claude.rs:11` | M |
| A4.3 | Codex `app-server` JSON-RPC fallback + empty-quota retry | `shared/providers/codex/limits.js`, `localExecutor.js` | stub error `providers/codex.rs:991` | M |
| A4.4 | OpenCode web lanes (Go page / Zen balance) + local Go spend estimate (opt-in) | `shared/providers/opencode/web.js, console.js, goLimits.js` | `providers/opencode.rs` header | M |
| A4.5 | Antigravity local language-server probe | `shared/providers/antigravity/probe.js` | `providers/antigravity.rs` header | M |
| A4.6 | Credential-probe distinction (cline, factory) | `deps.probe` in the providers | `providers/cline.rs`, `factory.rs` headers | S |
| A4.7 | Account-slot snapshot hooks (alibaba, volcengine, muse) | `shared/providers/{alibaba,volcengine,muse}/…fetchAccountSlotSnapshot` | generic slot fetcher | S |
| A4.8 | StepFun / Sub2API renewed-token persistence (into the rewrite's own store, allowed) | `onStepfunTokenRenewed` | `providers/stepfun.rs:9`, `thirdparty.rs:751` | S |
| A4.9 | Login-shell CLI environment (PATH/proxy) for CLI providers (kiro, agy, claude), needed when launched from Finder | `electron/limits/cliEnvironment.js:57` | `providers/kiro.rs` header | S |
| A4.10 | Windows Credential Manager / WSL credential discovery (cfg, compile-check only, unverified) | claude/grok providers | `claude.rs:11`, `grok.rs:148` | S |

### A5 Shell, app behaviour, extra windows

| # | Gap | Upstream | Rust today | Size |
|---|---|---|---|---|
| A5.1 | Single-instance lock + second instance focuses the window | `electron/main.js:576, 8866` | none (`src/main.rs`) | S |
| A5.2 | Settings proxy (`proxyUrl`/`noProxy`) applied to all HTTP. The UI is M11 | `electron/networkProxy.js:290`, `main.js:7734,7917` | env/OS proxy only (`crates/tm-limits/src/http.rs:81–98`) | S |
| A5.3 | macOS Space behaviour in tray mode (visible on all Spaces, hidden in Mission Control, move-to-active-space) | `electron/main.js:2206 applyMacSpaceBehavior`, `electron/macosSpaceBehavior.js` | none in `src/native/window_behavior.rs` / `mod.rs` | S |
| A5.4 | Lock-screen suspend / unlock resume of screen UI | `electron/main.js:7442` | none | S |
| A5.5 | Footer update pill + popover + release notes ("What's new") | `renderer/app.js:1671 renderAppUpdatePill, 1788, 1866`, `index.html:1727` | `src/updater/settings_panel.rs:3`, `release.rs:4` "not ported" | M |
| A5.6 | First-launch onboarding window (not in any milestone) | `electron/onboardingWindow.mts` (501), `onboardingState.mts` (790), `renderer/onboarding/*` | none | L |
| A5.7 | Background image. "GPUI can't" is wrong: `img()` + opacity works | `electron/backgroundImage.js`, appearance settings | PORTING_PLAN M3 claim | S |
| A5.8 | Number roll on the total and on row numbers (`src/notch/number_roll.rs` already exists) | `electron/tokenNumberAnimation.js`, `renderer/rowNumberMotion.js` | none in main window | S |
| A5.9 | Reduce motion (OS + setting) gating all animations | `electron/motionPreference.js` | M3 claim "can't". It is just a flag | S |
| A5.10 | Hover marquee for overflowing labels | `renderer/overflowText.js`, `bindHoverMarquee` | none | S |
| A5.11 | View switcher long-press (420 ms) opens the menu, hover-close 160 ms | `renderer/app.js:312–313, 7032–7046, 7122, 15538` | click-only (`src/app.rs:839`) | S |
| A5.12 | Trends bar entry animation | `renderer/app.js renderTrends` | `src/views/trends.rs` | S |
| A5.13 | Custom range tabs in the titlebar (`periodTabOrder`; the settings UI is M11, the titlebar behaviour is not) | `renderer/fixedPeriodRanges.js`, `index.html #periodTabs` | `src/settings_panel/main_screen.rs:8` | M |
| A5.14 | Compact detail numbers (`detailTokensUseCompactUnits`) + click-for-exact override. This is not M8 content | `renderer/detailTokenDisplay.js` | setting stored (`src/settings/appearance.rs:45`), never applied | S |
| A5.15 | Widget demand markers (skip snapshot work when no widget is installed) | `electron/macWidget/demand.js` | `src/mac_widget/mod.rs:15` | S |

### A6 Sync / Hub

| # | Gap | Upstream | Rust today | Size |
|---|---|---|---|---|
| A6.1 | Hub `/api/fixed-ranges` endpoint (and the `fixed-ranges` SSE notify) | `hub/server.js:211, 611` | absent from `crates/tm-hub/src/server.rs` routes; `hub.rs:179` | M |
| A6.2 | Full `clientHealth` validator on the Hub | `shared/clientHealth.js` validate | `crates/tm-sync/src/aggregate.rs:10` | S |
| A6.3 | Provider aggregation rules (OpenCode component merge, Qoder/MiniMax, `suppressCandidates`) | `shared/limits/*` aggregation | `crates/tm-sync/src/limits.rs:8–9` | S |
| A6.4 | History per-client/model key insertion order (rewrite sorts alphabetically) | `shared/history.js` | PORTING_PLAN M6 | S |
| A6.5 | iCloud change detection via file watching instead of a 2 s poll | `electron/icloudSyncRuntime.js` | PORTING_PLAN M6 | S |
| A6.6 | Model aliases / custom pricing in additional sync (after A3.12) | `shared/syncContent.js` | `src/sync/content.rs:8–10` | S |

### A7 Already-queued native tracks (listed for completeness)

| # | Gap | Upstream | Rust today | Size |
|---|---|---|---|---|
| A7.1 | Shared glass module: Liquid Glass (NSGlassEffectView, macOS 26: compile-check only on this macOS 15.5), shaped vibrancy fallback, backdrop modes | `electron/macLiquidGlass.js`, `macBackdropMode.js`, `nativeMaterialVisibility.js` | plain blur. Queued in HANDOFF | M |
| A7.2 | Windows/Linux parity (cfg, unverified): tray + shortcuts, keep-above-taskbar, Mica/Acrylic, fullscreen probe, bubble drag, foreground hook, non-activating input, taskbar z-order, Linux display server | `electron/windows*.js`, `linuxDisplayServer.js`, `windowsBackdrop*.js` | `src/native/tray.rs:439`, `shortcuts.rs:215` stubs | L |

---

## B — owned by a later milestone

| # | Item | Owner | Upstream ref |
|---|---|---|---|
| B1 | Dashboard (overview, skyline, charts, topology) | M8 | `renderer/dashboard/` |
| B2 | Trends click opens Dashboard | M8 | `renderer/app.js:6252` (`trends-open-hint`) |
| B3 | Home Trends heatmap module | M8 | `renderer/app.js:8234`, `home/activityHeatmap.js` |
| B4 | Subscriptions view + Home module | M8 | `renderer/app.js:4087–4310, 8409` |
| B5 | Subscription decoration in Limits rows / tooltips | M8 | `windowsView.js:1477–1904` |
| B6 | iCloud subscription snapshots; Hub subscription entry validation | M8 | `electron/icloudSync.js`, `hub/` |
| B7 | Service Status view | M8 | `renderer/app.js:5333` |
| B8 | Export | M8 | `shared/exporter.js` |
| B9 | Discord RPC | M8 | `electron/discordRpc.js` |
| B10 | Diagnostics panel / report | M8 | `renderer/diagnosticsPanel.js` |
| B11 | Live token rate: footer card, title rate, TPM toggle (edge dock, bubble), per-device/model rate | M8 | `renderer/app.js:1383–1480`, `liveRateCard.js`, `electron/liveRate/` |
| B12 | Tray "Dashboard" menu item | M8 | `src/native/mod.rs:325` |
| B13 | `tm` CLI / agent / TUI | M9 | `agent/` |
| B14 | Provider account settings: multi-account, sources, profiles, cookies, account slot panels | M11 | `renderer/limits/accountSlotsPanel.js`, `accountPanels.js` |
| B15 | Login flows into the rewrite's *own* managed accounts (Copilot device flow, Antigravity Google OAuth, WorkBuddy OAuth, Codex managed login in a separate `CODEX_HOME`, Claude web accounts) | M11 | `electron/providers/*/oauthLogin.js`, `codex/accountService.js` |
| B16 | MiniMax profiles UI (`store_path` already declared) | M11 | `electron/providers/minimax/apiKeys.js` |
| B17 | Custom pricing form (writes `custom-pricing.json`). The note in `crates/tm-collector/src/pricing.rs:16` says M8, but this is a settings form | M11 | `renderer/customPricingForm.js` |
| B18 | Model alias form | M11 | `renderer/modelAliasForm.js` |
| B19 | Collection health drill-down UI (source probes, sync status, repair) | M11 (data is A3.1) | `renderer/clientHealthPresentation.js` |
| B20 | Settings → General: tokscale status, About + star count, proxy fields, update notes row | M11 | `renderer/app.js:2202, 2065–2200` |
| B21 | Qoder collection settings, `periodTabOrder` editor, Show Source / Mask emails toggles | M11 | `qoderCollectionSettings.js`, `index.html #periodTabSettings` |
| B22 | Updater download + install from DMG, quit hand-off | M7.5 | `electron/updateInstallQuit.js` |
| B23 | Widget build/embedding (Xcode) | M7.5 (needs full Xcode, see C1) | `native/macos/` |
| B24 | WidgetKit reload helper dylib (`libTokenMonitorWidgetReload.dylib`, Swift) | M7.5 | `electron/macWidget/reloader.js` |
| B25 | LaunchServices widget registration recovery | M7.5 | `electron/macWidget/launchServicesRecovery.js` |
| B26 | Plugins (tray rows, edge-dock plugin cells, Home plugin modules) | M10 (not doing) | `electron/plugins/` |
| B27 | Cloudflare Worker Hub | not ported (plan §2) | `worker/` |

## C — real blockers

| # | Item | Blocker | Upstream ref |
|---|---|---|---|
| C1 | Building/verifying the WidgetKit extension | Only Command Line Tools installed, about 13 GB free (Xcode needs about 40 GB); user action | `native/macos/` |
| C2 | **Codex system account switch** (tray/bubble "switch account") | It renames and rewrites `~/.codex` / `auth.json` (`electron/providers/codex/accountService.js:391–531`, `performCodexSystemAccountSwitch`), which breaks the BRIEF rule "never modify other tools' login state". **The bubble/tray agent is working on "Codex active account + tray switch" now, so the lead should check that no write path is ported.** Showing the active account is fine | `electron/providers/codex/accountControl.js:83` |
| C3 | Cursor desktop import / `tokscale cursor login` | It writes tokscale's credential store (another tool's login state) | `electron/providers/cursor/keychain.js`, `accountService.js`; `crates/tm-collector/src/selfsync.rs:17` |
| C4 | OAuth token refresh that writes another CLI's store (Claude Code, Gemini, …) and MiniMax `mcode` renewal | BRIEF rule; the read-only re-read is already in place | `providers/claude.rs:11–14` |
| C5 | Visual check of Liquid Glass (macOS 26) and of Windows/Linux code | OS not available. Implement anyway, compile-check, mark unverified (A7) | — |

## In progress elsewhere (not audited)
Bubble composer editor, notch summary composer, Codex active-account display, native sessions in the bubble's recent list (bubble/tray
agent, `src/native/tray*`, `src/notch/*`).

## Stale notes to fix
- `src/edge_dock/settings_panel.rs:3` says the composer and size sliders are not ported. Commit 2b98155 ported them.
- `src/notch/settings_panel.rs:4`, `src/notch/data.rs:783`, `src/notch/settings.rs:162` say the composer is not ported. Commit 2ea4d29 ported the limits composer.
- `src/views/home.rs:6,236` still lists Limits (M5) as skipped.
- `src/views/devices.rs:5` still says "until multi-device sync lands (M6)".
- `src/settings_panel/limits.rs:14` reason ("Limits view has no source tags") becomes void with A1.8.

---

## Proposed work packages (A items; file sets do not overlap)

| WP | Contents | Files owned | Size |
|---|---|---|---|
| **WP1 Limits UI** | A1.1–A1.13 | `src/views/limits.rs` (+ new `src/views/limits/` presentation modules), `src/views/limits_history.rs`, `src/views/home_limits.rs`; forecast fetch in a new `crates/tm-limits/src/codex_forecast.rs` | L |
| **WP2 Sessions** | A2.1–A2.8 | `crates/tm-collector/src/{session_metadata.rs (new), session_detail.rs (new), delta.rs}`, `crates/tm-core/src/{sessions.rs, archive.rs (latestModel/effort fields only)}`, `src/views/sessions.rs`, `src/views/home.rs` | L |
| **WP3 Collector & data** | A3.1–A3.14 (+ A3.12 alias apply, A3.13 Qoder group) | `crates/tm-collector/src/{runtime.rs, selfsync.rs, subprocess.rs, archive.rs, hooks.rs, graph.rs}` + new `client_health.rs`, `daily_archive.rs`, `client_archive.rs`, `codex_dots.rs`; `crates/tm-core/src/{usage.rs, projects.rs, history.rs, client_prefs.rs, model_alias.rs (new), currency.rs}`; `src/views/{tools.rs, models.rs, projects.rs}` (alias/Qoder/NFC only). Coordinate with WP2 on `tm-core/src/archive.rs` (WP3 owns the split/guard section, WP2 only adds the two session fields) | L |
| **WP4 Providers runtime** | A4.1–A4.10 | `crates/tm-limits/src/providers/{claude,codex,opencode,antigravity,cline,factory,alibaba,volcengine,muse,stepfun,thirdparty,kiro,grok}.rs`, new `crates/tm-limits/src/cli_env.rs` | L |
| **WP5 Shell & app** | A5.1–A5.15 | `src/main.rs`, `src/app.rs`, `src/native/{mod.rs, window_behavior.rs}` (not `tray*`), `src/updater/*`, new `src/onboarding/*`, `src/theme.rs` / `src/settings/appearance.rs` (background image, reduce motion), `src/views/trends.rs`, `src/mac_widget/*`, `crates/tm-limits/src/http.rs` (settings proxy) | L |
| **WP6 Sync / Hub** | A6.1–A6.6 | `crates/tm-hub/*`, `crates/tm-sync/*`, `src/sync/*` | M |

Queued separately: A7.1 glass (`src/native/glass.rs`, after the tray/notch agent finishes) and A7.2 Windows/Linux parity
(low priority, cfg-gated, unverifiable here).
Suggested order: WP1 and WP3 first (data and the biggest visible holes), then WP2 (needs WP3's archive split), then WP4/WP5, then WP6
(A6.6 waits for A3.12). Run at most two agents at a time.
