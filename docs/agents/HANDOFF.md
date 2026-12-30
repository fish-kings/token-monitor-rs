
## Update 2026-12-22
- Commits since: 8abbf1b Claude/Codex providers, e3da5e0 Limits view/Home module/demo, 2d32ee8 WIP 15 providers.
- Weekly quota was exhausted running 4 agents in parallel -> run at most 2 agents at a time.
- Provider progress: A done opendesign zaiteam mistral deepseek stepfun muse (left gemini manus hark openrouter trae zed notion antigravity);
  B done typesafe factory qoder hermes devin (left cursor kiro copilot opencode commandcode cline);
  C done kimi ollama volcengine(fixing compile err) (left workbuddy mimo); D not started.
- Running now: group C agent + UI part 2 agent. A and B paused; resume them (SendMessage) after these finish.

## Update 2026-12-22 (later)
- macOS /tmp cleanup wiped the scratchpad briefs and most of the upstream clone. Now durable:
  briefs in docs/agents/ (BRIEF.md, M5_PROVIDERS.md, this HANDOFF.md); upstream clone at ../token-monitor-upstream.
- Group C done (kimi ollama volcengine workbuddy mimo). UI part 2 done (327eccb).
- Pending lead work: http::Request needs a no-follow-redirects option + per-hop Set-Cookie (ollama, mimo desktop exchange).
- Credential store paths: UI derives from key (deepseekApiKey → providers.deepseek.apiKey); verify per provider.
- Limits history card (UI part 2, task 4) not started.
- Group A done (4e6d37f). Running: group B (resumed), group D (new). After both: lead task "http no-follow redirect option + per-hop Set-Cookie" (needed by ollama, mimo, mistral, muse, gemini), then limits history card, then M5 final verify/commit → M6.
- Known gaps per provider are in the commit history / agent reports: stepfun renewed token not persisted; antigravity only cli source; muse generic slots.
- Group B done (87e9bd2). Running: group D, HTTP redirect-policy agent (http.rs + A/B/C provider files). Then: limits history card, final verify, commit M5 → M6.
- Redirect policy done (24277ef). Running: group D (told to apply error_on_redirect in thirdparty/minimax + fix clippy), limits history card agent. Then final M5 verify/commit → M6.
- Group D done (a21591d): all 37 providers in. Running: limits history card agent; provider cleanup agent (RustCrypto crates instead of hand-written AES/SHA/HMAC, disable CLI login-renewal paths like minimax mcode, minimax profiles store path, tm-limits clippy). Then M5 final verify/commit → M6.
- History card done (e3110bd). Waiting on provider cleanup agent, then M5 final verify/commit → M6.
- M5 DONE. Next: M6 (brief docs/agents/M6.md). Launch M6a tm-sync client + M6b tm-hub server (max 2 agents).
- M6 started: M6a tm-sync client agent + M6b tm-hub server agent running. Next: M6c iCloud, M6d UI (Devices multi-device, Settings → Sync), then reconcile tm-hub wire module onto tm-sync.
- USER INSTRUCTION (2026-12-22): after M6 is complete and committed, PAUSE development (do not start M7) and wait for the user.
- tm-hub done (0ed0223; 62 tests; Node uploader interop verified). Left: fixed ranges endpoints, clientHealth validation, provider-specific limit rules, wire/ duplicates of tm-sync (record/aggregate/limits/history) to dedupe later. Running: M6a remainder, M6c iCloud (crates/tm-sync/src/icloud). Next: M6d UI + wiring, then verify, commit, PAUSE.
- M6a done (16db0a1 WIP incl. iCloud in progress). Running: M6c iCloud (7 failing tests to fix), M6d UI+wiring (src/sync, settings, Devices, Settings → Sync). Then: dedupe tm-hub wire/ vs tm-sync, full verify, PORTING_PLAN M6 section, commit, PAUSE.
- Dedupe done (ff8f704, bb88fa0). Only M6d UI+wiring agent running. After it: full verify, PORTING_PLAN M6 section, commit, PAUSE.
- M6d done (ecb0345). Running: M6 finishing agent (History serializer in uploads, displayName/unpriced, iCloud runtime wiring, limits glue, device remove/hub profiles/additional sync/icon picker, locale keys, port display bug). After: full verify, PORTING_PLAN M6, commit, PAUSE.
- M6 DONE. Development PAUSED per user instruction; M7 not started. Resume only when the user says so.
- User 2026-12-22: Dashboard window (overview, skyline, trends, subscriptions page, topology beams, Trends click-through, Home Trends heatmap module) added to M8, together with Subscriptions + Status. Still PAUSED.
- User 2026-12-22: settings completeness = M11, done LAST (after M7–M9). Acceptance by settings-key coverage. Still PAUSED; next is M7 when user says continue.
- USER DESIGN RULE 2026-12-22: single-window app. Dashboard renders inside the main window (no new window). No new windows for features. Existing exception to revisit: Limits history card is a separate popup window (M5).
- CORRECTION (user 2026-12-22): only the Dashboard renders inside the main window. All other windows (tray, bubble, edge dock, notch, widget, limits history card) replicate upstream exactly — supersedes the 'single-window' note above.
- M7 STARTED (user said continue). Brief docs/agents/M7.md. Packages: M7a tray+behaviours+shortcuts+autostart, M7b edge dock, M7c notch, M7d bubble+widget+updater. Running first: M7a, M7b.
- M7b edge dock core done (96db2c7 WIP; upstream edge dock = 3 separate windows handle/rail/card, not main-window docking). M7b continuing: item composer, sliders, pinning, fullscreen probe, haptics, glass. M7a still running (also adds edge-dock settings hook).
- M7a done (6b36edd). Gaps: tray liveTokenRate/custom composer, limitsAllSessions image, codex account switch + plugin rows in tray menu, Linux/Windows tray+shortcuts, Windows keep-above-taskbar, Dashboard menu item (M8). Running: M7b remainder, M7c notch (also adds notch tray rows). Next: M7d bubble+widget+updater.
- M7b done (2b98155). Gaps: quota history in cards, TPM rate mode, Liquid Glass variants (plain blur), Windows material/fullscreen probe; fullscreen detection uses a private macOS API. Running: M7c notch, M7d bubble+widget+updater.
- Edge dock follow-up QUEUED (user asked why skipped; reasons were invalid): (1) TPM = upstream tok/s↔TPM click toggle on live-rate readout (controller.js ~1805), just ×60 display; (2) quota history rows in provider cards (renderer/edgeDock/dock.js data-limit-history, edgeDock:limitHistoryChanged) using rs-limits-history.sqlite (tm-limits history). Resume the edge dock agent when a slot frees.
- Glass/Windows follow-up QUEUED (user asked): port upstream macLiquidGlass.js (NSGlassEffectView via objc2, style regular/clear, setPath for shaped glass, fallback to vibrancy when unavailable), macBackdropMode.js, nativeMaterialVisibility.js, windowsBackdrop.js (Mica/Acrylic via DWM, cfg(windows)) as a shared src/native/glass.rs used by main window, edge dock, notch. User's Mac is macOS 15.5 → NSGlassEffectView (macOS 26) can't be visually verified here; Windows code can only be compile-checked. Edge-dock vibrancy should use NSVisualEffectView with a shape mask if upstream shapes it on <26.
- USER RULE 2026-12-22: "禁止偷懒" — no skipping. Lead verifies every agent "left out" item against upstream before accepting; BRIEF.md has a "No skipping" section.
- QUEUED (do next, "下一次完善"): (a) edge-dock TPM toggle + card quota history; (b) shared src/native/glass.rs (Liquid Glass/shaped glass/vibrancy fallback/Windows Mica-Acrylic) for main window, edge dock, notch; (c) GAP AUDIT: go through every "尚未实现/顺延/未移植/left out" item in PORTING_PLAN M1–M7 and agent reports, check each against upstream, classify (real blocker / owned by later milestone / must do now) and port the "must do now" ones.
- M7d checkpoint 3a8b138. Sent back: bubble must shrink the MAIN window (upstream setBounds on main BrowserWindow), port custom-layout bubble content + live-rate image, add noSource locale key x7. Accepted blockers: widget build needs Xcode (only CLT installed); updater install needs packaged app/release pipeline. NOTE: app packaging (.app bundle, signing, DMG) is not in any milestone — raise with user.
- M7c notch committed (5799f0b). Sent back for skipped items: progressive blur, swipe gestures/page motion, summary + limits composers, number roll, native wave/history, waiting session state (new tm-core module from upstream sessionLive.js — this was an M4 gap too). Disk was 632MB free: deleted target/debug/incremental + target/release → ~13GB free; target/debug/build is 33GB (consider cargo clean later).
- USER 2026-12-22: packaging = M7.5 (after M7): .app + DMG via hdiutil, widget included (needs full Xcode + user's free Apple ID personal team — USER ACTION; disk only ~13GB free, Xcode needs ~40GB), no notarization/paid account; updater installs from DMG.
- USER 2026-12-23: M7.5 packaging moved to the very END (after M11). Order: M7 → (follow-ups: edge-dock TPM/history, glass module, M1–M7 gap audit) → M8 → M9 → M11 → M7.5. AUTO-CONTINUE: after each stage finishes, commit and immediately start the next without asking; after any rate-limit reset, resume running agents automatically.
- Bubble rework done (79797af). Sent back: composer editor, Codex active account + tray switch, native sessions in recent. TPM + per-device/model live rate → M8 liveRate (edge-dock TPM toggle also lands there).
- Notch follow-ups done (2ea4d29): session_live in tm-core, collector session_activity readers (read-only), blur, gestures (horizontal unverified), animations, wave, history, limits composer. Notch summary composer handed to bubble agent (owns tray_layout.rs). Edge dock agent resumed for quota history in cards.
- Edge dock quota history done (0c59feb). Running: bubble/tray agent (composer editor, codex account, native recent, notch summary composer); GAP AUDIT agent (writes docs/agents/GAP_AUDIT.md only). Next: glass module + audit A-items work packages, then M7 close.
- USER 2026-12-23: Codex account switching NOT implemented (would rewrite ~/.codex/auth.json) — tray shows active account read-only. User approved agent edits to src/notch/ for the notch summary composer (agent resumed).
- Gap audit committed (510418f): A 68 / B 27 / C 5; WP1–WP6 in GAP_AUDIT.md. Running: WP1 Limits UI; notch composer (bubble agent). Next: WP3 → WP2 → WP4/WP5 → WP6, glass (A7.1) after notch agent; then close M7 → M8.
- Notch summary verified (hidden because this Space is fullscreen + upstream default 'hide in fullscreen'); condensed text done. Running: WP1 Limits UI, WP3 collector & data. Next: WP2, glass, WP4, WP5, WP6.
- WP1 committed (3af8c9e). WP1 agent doing follow-ups: real digit roll, read-only Codex active ✓. WP4 must add a reply channel to LimitsService::refresh (A1.5 hook). Running: WP1 follow-ups, WP3.
- WP1 fully done. WP4 hook: refresh_limit_row (src/views/limits.rs) + RefreshState::begin/settle (src/views/limits/rows.rs). Running: WP3, A7.1 glass module.
- WP3 committed (0cbb49d). WP3 agent now doing its app/settings/tm-sync/tokscale wiring + A3.8 live observer (tungstenite, loopback tests). Running: WP3 wiring, glass. Next: WP2 sessions (needs WP3 archive split — done), WP4, WP5, WP6.
- WP3 fully done (wiring + observer). Running: glass (A7.1), WP2 sessions. Next: WP4 (incl. LimitsService::refresh reply channel), WP5, WP6.
- Glass A7.1 committed (a779c57): vibrancy live on macOS 15.5 (shaped masks for dock/notch/history card, 9pt main window), Liquid Glass compile-only, Windows checked via stub harness (real windows build needs MSVC headers for ring). Glass agent doing Liquid Glass chrome restyle (styles.css:8394-8440). Running: glass restyle, WP2.
- Glass chrome restyle committed (4c30064); user approved glass agent editing tools.rs/projects.rs for 2 capsules. WP2 committed (72ff95d); WP2 agent porting cut items (other providers' metadata, Claude Desktop/T3, antigravity turns, other transcripts, Codex Dots/WSL fallback). For WP6: demo Sessions empty because tm-sync aggregate_devices doesn't merge sessions. For WP5: upstream update pill missing. Settings sessionContextMetric/sessionTitlesEnabled/homeSessionDisplayMode → M11.
- Glass fully done. Running: WP2 follow-ups, WP4 providers runtime (+ LimitsService::refresh reply channel wired into Limits row refresh). Next: WP5, WP6.
- WP2 follow-ups committed (a607843). WP2 agent sent back for Reasonix session list+detail and full Antigravity catalog dirs/title retention. Running: WP2, WP4.
- WP2 DONE (Reasonix unit-tested only — no local data). Running: WP4, white-background bug fix. Next: WP5, WP6.
- White background bug fixed (GPUI Kit root painted opaque theme bg; install_transparent_roots in glass.rs). Running: WP4, WP5 (+ update pill). Next: WP6 (incl. aggregate_devices merging sessions for demo), then M7 close → M8.
- WP4 committed (3660be6). USER 2026-12-23: Claude CLI /usage PTY fallback + Codex app-server fallback OFF by default (rs-only settings + switches); WP4 agent implementing + excluding rs-claude-probe from sessions. Not ported by privacy rule: Claude token refresh, Codex login. Running: WP4 follow-up, WP5.
- WP4 DONE (f6e3987). Running: WP5 (told to call cli_env::set_app_proxy_settings + fix shell.rs clippy), WP6 (+ aggregate_devices session merge). After both: M7 final verify, PORTING_PLAN M7 section, commit → M8.
- WP5 committed (2a3a9d8). Sent back: marquee in all views + 24px gradient fade, bg image 2000px downscale, onboarding hover-lift/exit anim, Windows single-instance (cfg), live try of Space/lock behaviour. Running: WP5 follow-up, WP6.
- WP5 DONE. Only WP6 running. Then M7 close.
- M8 brief committed (docs/agents/M8.md). M8a Dashboard core started in parallel with WP6 (no file overlap). M7 closes when WP6 is done.
- WP6 committed (5b311b3). WP6 agent continuing: A6.4 (tm-core history IndexMap + history.js), app building/uploading/reading fixed ranges. Running: WP6 follow-up, M8a Dashboard.
- WP6 follow-ups committed (18c8443). WP6 agent checking per-day session ranges (authorized tm-collector). Running: WP6 per-day, M8a Dashboard (app crate doesn't build until M8a settles).
- WP6 DONE (per-day ranges). Its one-line app.rs hook (line ~363) is uncommitted with M8a's app.rs edits. All M7 gap WPs done; M7 closes after M8a makes the app crate build again (then full verify + PORTING_PLAN M7 section).
- M8d started (live rate incl. TPM for tray/bubble/notch/edge dock, Status view, export, Discord RPC, diagnostics). Running: M8a, M8d. Next: M8b skyline + Home heatmap, M8c subscriptions.
- M7 CLOSED (fmt/clippy/1085 tests green). M8 in progress: M8a committed (7e24b36) — sending back simplified items; M8d running.
- 2026-12-23 disk full again (target 122GB): cargo clean + deleted scratch binary copies → 106GB free. Lead: check df at each commit; cargo clean when target > 60GB and no agent is building. BRIEF has a Disk hygiene section.
- M8d steps 1–4 committed (e70d958): live rate everywhere, Status view, export, Discord RPC. M8d agent doing diagnostics (full port) + real verification of edge dock/notch rate visuals (isolated HOME). M8a doing simplified items + rate_burn/tokenRateMode + failing motion test. Next: M8b skyline + Home heatmap, M8c subscriptions.
- M8a follow-ups committed (a475717). M8a doing last 2: demo session groups to verify member switcher, faithful topology sweep. Running: M8a last items, M8d diagnostics. Next: M8b, M8c.
- M8a DONE. M8b started (skyline, Home heatmap, day drawer entries). Running: M8b, M8d diagnostics. Next: M8c subscriptions, then M8 close → M9. (User is trying a release build launched from target/release.)
- M8d DONE (2b50c97 diagnostics). M8c subscriptions started. Running: M8b, M8c. After both: M8 close (verify + PORTING_PLAN) → M9.
- USER 2026-12-23: current Dashboard (main window swaps/resizes to a 1180×760 page) is NOT acceptable — it must be a normal main-window view displayed like the other views. Rework queued after M8b/M8c (they touch dashboard).
- M8b committed (c7fd3b8). M8b agent doing 'Turn on' scroll-to-history-field. Running: M8b small follow-up, M8c. Then Dashboard normal-view rework, M8 close.
- M8b DONE (12b30f5). M9 started early in parallel (crates/tm-cli, brief docs/agents/M9.md) since Dashboard rework must wait for M8c. Running: M8c subscriptions, M9 CLI. Next: Dashboard normal-view rework after M8c, then M8 close; M9 close; then M11, then M7.5.
- M8c committed (aac7ef2). M8c agent doing: calendar popover for dates, reuse appearance colour picker, edge-dock plan hover card. Then Dashboard normal-view rework. Running: M8c follow-up, M9.
- M9 committed (8062d8f). M9 agent doing: scanner timeout, read-only archive replay for preview, scanner download+checksum (fixtures only), app takes rs-collector-lock.sqlite. tm update install → M7.5. Running: M8c follow-up, M9 follow-up.
- M8c DONE (calendar, colour, dock card — dock hover only unit-tested; check in M8 close). Dashboard normal-view rework assigned to the M8a agent. Running: Dashboard rework, M9 follow-up.
- USER: after the Dashboard normal-view rework is done, build a release version and launch it for the user to try.
- M9 follow-ups committed (cc43c40; its 2 app.rs lines ride with the Dashboard rework commit). M9 agent verifying app start with/without collector lock. Running: Dashboard rework, M9 lock check. Then: release build for user, M8+M9 close, M11.
- M9 lock check: normal start + second launch OK; with tm running, app refuses to collect (dialog, as upstream main.js:7413-7423; dialog text not seen). M9 DONE. Waiting on Dashboard rework → release build for user.
- M11 settings coverage audit started (writes docs/agents/M11_SETTINGS_AUDIT.md only). Running: Dashboard rework, M11 audit.
- USER 2026-12-24: NO in-app provider logins in M11 (OAuth/web/device-code/Cursor import) — keep manual paste + auto-read of local tool logins only.
- M8 + M9 CLOSED (fmt/clippy/1210 tests). Release build launched for user (b1b9de9). Next: M11 per M11_SETTINGS_AUDIT.md (6 WPs: General, Main, Window, Appearance, Collection+Sync, Limits accounts minus in-app logins); lead owns settings/mod.rs registrations.
- M11 STARTED (brief docs/agents/M11.md). Running: WP-Main, WP-Limits accounts. Queue: WP-Window, WP-Appearance, WP-General, WP-Collection+Sync. Then M11 close → M7.5 packaging (needs user's Xcode).
- WP-Main committed (40d9236); agent adding keyboard reorder. Login-detection fix agent running (Cursor keychain consent, Factory, Copilot, OpenCode). Running: WP-Main kbd, WP-Limits, login fix (3).
- USER 2026-12-24: REMOVE Cursor entirely (limits AND usage/sessions); migrate past Cursor session/usage data so it shows under Grok (Cursor merged into Grok; Grok CLI shows the old Cursor sessions). Display-level remap only — never rewrite tool/upstream files. Factory/Copilot: keep upstream behaviour (no extra local reads).
- WP-Main DONE. Running: Cursor→Grok removal/remap, WP-Limits follow-ups. Next: WP-Window, WP-Appearance, WP-General, WP-Collection+Sync.
- WP-Limits DONE (c93952d + limits_slots; its start_limits line in src/views/limits.rs rides with the Cursor commit). Running: Cursor→Grok, WP-Appearance, WP-General. Next: WP-Window (after Cursor done — overlaps tray/notch/edge), WP-Collection+Sync.
- WP-Appearance committed. Known limit: zoom scales text only (GPUI has no runtime UI scale; Window::set_scale_factor test-only) — tell user / plan note. Its one-line hooks in views/{home,models,projects}.rs ride with Cursor commit.
- Cursor→Grok DONE (old Cursor CLI chats shown under Grok from ~/.cursor/chats read-only; 0 tokens since no token data). Status view still lists Cursor status page — asked user. Next: WP-Window.
- WP-General DONE. WP-Window started. Running: WP-Collection+Sync, WP-Window. After: M11 close (verify against M11_SETTINGS_AUDIT coverage) → M7.5 packaging (needs user's Xcode).
- WP-Collection+Sync committed (d127301); agent doing targeted forced-sync re-scan in runtime.rs. Running: that, WP-Window.
- WP-Collection+Sync DONE. Only WP-Window running. Then M11 close.
- WP-Window committed (2903405); agent wiring surface menus 'Settings…' → Window page. M11 coverage re-check agent running (appends §11 to M11_SETTINGS_AUDIT.md).
- WP-Window DONE. Waiting on M11 coverage re-check.
- M11 re-check committed (980869a): i18n 77.8%, settings.json 97.9%; MISSING L1–L9, G1–G6, S1. Running: Limits L-items agent, G/S agent. Note: agents from earlier sessions can't be resumed — start fresh ones.
- USER BUG: Claude (and possibly others) settings panel lacks the auto-detected account row ('✓ 已连接') and '自动检测' tag that Grok shows, though Claude reads OAuth fine. Assigned to Limits L-items agent (top priority), check all providers.
- G/S items committed (8fad67e). Only Limits L-items agent running (incl. connected-account rows bug + run_reset in limits_options.rs). Then M11 close.
- Limits L1–L9 + Claude connected row committed (c06607e). Agent verifying connected rows for every auto-detect provider + run_reset. Then M11 close + release build for user.
- M11 CLOSED (1247 tests). Remaining: M7.5 packaging (needs user's Xcode + Apple ID). Release trial build launched for user.
- USER 2026-12-24: PAUSE after M11 (M11 done). Do NOT start M7.5 until the user says continue.
- (During pause, user-requested fix) Unify multi-account credential UI: Claude Web + all providers whose upstream supports multiple saved credentials → account list with '+ 新增 X 账号'. Agent running; audit goes to M11_SETTINGS_AUDIT §12.
- (Pause, user-reported bugs) Running: multi-account credential UI; OpenCode ambient paused (rs-settings opencodeAmbientEnabled=false while default/upstream true) — find writer + verify new key; Dashboard/footer/tray live rate shows '—' on real data.
- USER 2026-12-24: '继续' → after the OpenCode + live-rate fixes, start M7.5 packaging (.app + DMG first; widget needs user's Xcode + Apple ID).
- OpenCode: an expired Go key answers 401 api_key_expired (same as upstream). Fixed hazard: demo/driver sessions were saving the real rs-settings.json.
- USER 2026-12-24: after the live-rate fix, give a trial release build; do NOT do packaging (M7.5) — supersedes the earlier 'start M7.5'.

## Status snapshot 2026-12-24 (before context clear)
- Done & committed: M1–M9, M11 (+ fixes: multi-account credential UI b47c691, settings save guard fdc1789, live rate local device 046fc92). Last commit 046fc92. fmt/clippy/tests green at M11 close (1247 tests).
- NOT doing now (user): M7.5 packaging. Give trial release builds after fixes (cargo build --release; run target/release/token-monitor; kill leftover debug/test instances first — single-instance lock hands off to them).
- Standing rules: subagents do development (max 2 at a time), lead verifies + commits; no skipping (verify every left-out item vs upstream); auto-resume after rate limits; Dashboard is a normal view; Cursor merged into Grok; no in-app logins; privacy rules in BRIEF.md.
- 2026-12-24 later: fixed limits demand gate (28575a1): core runtime now always demanded, as upstream (limitsDemand gates plugins only). Claude "未设置" after deleting a Web slot was this. OpenCode: a Console workspace without Go answers 403 EntitlementError → notConfigured / 无法连接, same as upstream.
- 2026-12-24: Grok duplicate row fixed (c2a7408): local mode now shows aggregateLimits over the local device; tray/subscriptions/history use it; history scope = currentHubStatsIdentity.
- 2026-12-24: Dashboard list-slide drift fixed (veil/ghosting/gaps) + attribution grid.
- 2026-12-24: edge dock + notch motion parity (8 files); notch content blur-in (notch.css:124) not ported: no GPUI element blur.
- 2026-12-25: dashboard native column scroll + rAF pacing (d480f8f); dock/notch sync gated by input key.
- 2026-12-25: notch swipe clip (3fdfae4); topology flicker = hover focus snapping, now eased + full lineage + gesture latch (98c7fed). Device/workspace topology tooltips (dashboard.js:2606) being ported. User launches a DEBUG binary from iTerm themselves (target/debug/build/.../out/token_monitor): do not kill it; judge smoothness on release only.
- 2026-12-25: topology tooltips (474e659) + partial totals, device narrowing, focusable cards. Known: focused-card tooltip survives scroll-into-view (upstream closes it); 1/95 missed hover, cause unproven.
- 2026-12-25: topology focus/tooltip/Escape parity (d09aecc, 9042a06); popover triggers toggle through ui::popover_trigger/popover_outside, subscription sheet rows and dates as upstream, device menu keys. Open: period menu keyboard (app.js:6951, 16034), sheet date bounds (syncDateBounds), colour picker closes on outside press, model alias/pricing help "i" as hover popovers. Xcode licence unaccepted since 10:36: build with DEVELOPER_DIR=/Library/Developer/CommandLineTools until the user accepts it.
- USER 2026-12-25: Copilot must read the Copilot CLI's own login (keychain service `copilot-cli`, read-only; token only to GitHub). Supersedes "Copilot keeps upstream behaviour" for this source only; Factory unchanged, no in-app logins still holds. Running: Copilot CLI agent + popover/period-menu follow-up agent.
- 2026-12-25: Copilot CLI login (9de99b4; real token still unverified by the user). Subscription editor compared with subscriptionEditor.js and ported (status switch, plan history, accounts, summary). In progress: picker tile grid, head-tile icon upload, unit dropdown, sheet grabber/scroll/focus return, reveal height animation, remaining identity flags.
- USER 2026-12-25: main window uses native macOS traffic lights at the top left, always visible, instead of the "−"/"×" at the top right (deliberate difference; pin button stays right). Copilot CLI login confirmed working on the user's machine (1/1 connected).
- USER 2026-12-25: (a) Dashboard Trends/Subscriptions tabs hide the main window's period tabs; (b) Dashboard settings button uses a sliders icon so it differs from the app settings gear; (c) footer: hovering the settings button ghosts the refresh button beside it. All with the traffic-lights agent.
- 2026-12-25: native traffic lights, Dashboard period tabs only on Overview, sliders icon, footer ghosting (Limits view had an extra refresh button), subscription sheet as upstream (picker grid, grabber, height motion, focus return). No agents running. Known: sheet has no backdrop blur (GPUI); 充值 badge is pale in light theme, as upstream (user to decide); 1200x1400 cap only after a bubble was expanded.

## Status snapshot 2026-12-25 (before context clear)
- HEAD d9db627 (+ this note), tree clean, release build at target/release/token-monitor matches it. fmt/clippy clean, 1324 tests. No development task open; the user is trying the build and reports issues with screenshots.
- Every fix goes: subagent develops (max 2 at a time, never two on the same files) → lead reviews the diff, runs fmt, clippy (with `--features driver`), tests, looks at screenshots → commit → release build → tell the user in Chinese what changed, why it happened, and what is unverified.
- User decisions that differ from upstream: native traffic lights top left; Copilot CLI login read from the keychain; Dashboard is a normal view, period tabs only on Overview, sliders icon; Cursor merged into Grok; no plugins; no in-app logins.
- Waiting on the user: (1) real-device feel of topology scrolling (could stop dimming while scrolling, deviates), notch swipe, title bar drag; (2) whether the 充值 badge gets a darker blue in the light theme (default: keep upstream's); (3) `sudo xcodebuild -license` — until then use DEVELOPER_DIR=/Library/Developer/CommandLineTools.
- Known gaps: no backdrop blur behind the subscription sheet and no notch content blur-in (GPUI); 1200x1400 cap only after a bubble was expanded; Windows/Linux branches not compile-checked; 1 in ~100 topology hovers missed its tooltip, cause unproven.
- Not now: M7.5 packaging (.app/DMG/widget) until the user asks.
- Never stop an app instance the user started (they run target/debug or target/release from iTerm); the single-instance lock hands a new launch to the running one.

### Addendum 2026-12-25 (after the snapshot): IP check page

- New fourth Dashboard tab "IP 检测" (user request, not upstream): `src/ip_check/`, `src/dashboard/ip_check.rs`; rules in PORTING_PLAN. Release built with it; tests 1354.
- Not seen on screen: bogon and public DNS addresses, SOCKS/PAC proxy rows, the pause while the window is hidden, saving the interval by a real click.
- The app's other requests keep the system proxy they read first until a restart (older behaviour, not changed).
- Later the same day: the overview's TOTAL TOKENS card shows IP, proxy address and proxy status (ping0.cc/geo only, fixed 30 s, shared state with the IP tab).
- Fixed: local Hubs went through the env proxy (upstream sends them direct); it also made `loopback_host_and_client_round_trip` flaky.
- Sync parity: the stats stream follows the app proxy setting and reconnects when it changes; device removal checks the backend afresh (`src/sync/removal.rs`). Client/host removal not clicked on screen.
- After building from a worktree with the shared target dir, touch the main tree's sources: cargo may link the worktree's artifacts.
- Rename cleanup (`src/sync/posted.rs`): the record under a former Device ID is deleted from the same destination before the first post under the new one. Tested on loopback only, not driven through the settings form. No development task is open; release built.

## Addendum 2026-12-25 (evening): overview table, OpenCode Free

- **Overview network block** (7861c02): the user prefers the labelled table (layout B). The compact lines (layout A) remain where usual values do not fit. The choice never depends on a check's result.
- **OpenCode Free** (`opencodefree`, this app's own provider): lists the zero-price models of `https://opencode.ai/zen/v1/models`, with no account and no credentials. Off by default. `providers/opencode.rs` is untouched, as the user asked.
  - `CatalogEntry::model_list` marks such a provider. It has no windows and is kept out of quota surfaces, history, sync upload and the CLI agent.
  - Automatic refreshes reuse a list younger than 30 minutes; a manual refresh always fetches.
  - Home shows 3 accounts by default, least remaining first, so this row may not appear there.
- **Not verified**: dock, notch, tray, widget, subscriptions and onboarding were not looked at on screen with the new provider; sync has unit tests only; es/ja/ko/pt-BR/zh-TW texts had no native review.
