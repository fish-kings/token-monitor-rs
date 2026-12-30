# M11 settings audit (2026-12-24)

Audit only, no code changes. Upstream = `../token-monitor-upstream`
(`src/electron/renderer/index.html` = **H**, `renderer/app.js` = **A**, `renderer/displaySettings.js` = **DS**,
`src/electron/settings/defaults.mts` = **D**). Rust paths are relative to this repo. Plugins excluded.

Status words:
- **done**: key + default + normalizer, UI row in upstream place, behaviour.
- **UI missing**: key and behaviour exist (often read-only from merged settings), no settings row.
- **key-only**: key is loaded/saved, but no row and the behaviour it controls is absent.
- **behaviour missing**: row exists, the setting has no effect (or only partly).
- **missing**: no key, no row, no behaviour.
- **placement**: row exists but not where/how upstream puts it.

## 0. Items explicitly deferred "→ M11" by earlier milestones

| # | Item | Source of deferral | Upstream |
| --- | --- | --- | --- |
| D1 | Show Source / Mask account emails toggles (view already honours values) | GAP A1.8, B21; PLAN M7 row; `src/views/limits/prefs.rs:1` | H:990–991 |
| D2 | Model alias form (behaviour A3.12 done) | GAP A3.12, B18 | H:830–884, `renderer/modelAliasForm.js` |
| D3 | Claude web cookie field + prepaid-balance toggle | GAP A4.1; `crates/tm-limits/src/providers/claude.rs:2799` | `LIMIT_PROVIDER_SETTINGS` A:14883 |
| D4 | Proxy URL / bypass fields (behaviour A5.2 done) | GAP A5.2, B20; `src/settings/appearance.rs:74` | H:139–145 |
| D5 | Period tab editor (`periodTabOrder`; titlebar done) | GAP A5.13, B21; `main_screen.rs:7` | H:238–246 |
| D6 | Provider account settings: multi-account slots, sources, profiles, cookies | GAP B14 | `limits/accountSlotsPanel.js`, `accountPanels.js` |
| D7 | Login flows into the rewrite's own managed accounts (Copilot device flow, Antigravity OAuth, WorkBuddy OAuth, Codex managed login in own `CODEX_HOME`, Claude web accounts) | GAP B15; `crates/tm-limits/src/providers/antigravity.rs:18` | `electron/providers/*/oauthLogin.js` |
| D8 | MiniMax profiles UI | GAP B16 | H:1232–1270 |
| D9 | Custom pricing form + `custom-pricing.json` writer + sync kind | GAP B17; `src/sync/content.rs:14,91`; `settings_panel/sync.rs:835`; `crates/tm-collector/src/pricing.rs:16` (says M8) | H:885–960, `customPricingForm.js` |
| D10 | Collection health drill-down (source probes, sync status, repair) | GAP B19; `collection.rs:11` | A:13155–13300, `clientHealthPresentation.js` |
| D11 | General: tokscale status, About + star count, proxy, update notes | GAP B20; `diagnostics/panel.rs:7` | H:146–200 |
| D12 | Qoder collection settings, Codex Dots visibility | GAP B21 | `qoderCollectionSettings.js`, A:13264 |
| D13 | `sessionContextMetric`, `sessionTitlesEnabled`, `homeSessionDisplayMode` | HANDOFF:58; `src/views/sessions.rs:14` | A:12390, 12678–12730 |
| D14 | Settings → Appearance background-image buttons (import/clear exist) | `src/shell.rs:362–461` | H:590–599 |
| D15 | Status view provider list + refresh rows (prefs helpers exist, dead code) | `src/service_status/prefs.rs:7,38,55,68` | A:12760–12800 |
| D16 | Dashboard: remaining settings rows | M8.md:27 | (dashboard keys all present in `src/dashboard/settings.rs`; rows live in the in-window Dashboard) |
| D17 | M7: "邮箱遮罩等设置项 → M11" | PORTING_PLAN.md:115 | = D1 |

Not M11 (owned elsewhere): auto-update download/install (`settings.appUpdate.download/install*/ready/restart`, ~20 keys) → **M7.5**.

## 1. General (H:56–213)

| Row | Upstream | Status | Rust |
| --- | --- | --- | --- |
| Preferences → Interface language | H:64 | done | `settings_panel/general.rs:15` |
| Preferences → Start at login (+ packaged note) | H:76 | done | `general.rs:57` |
| App Updates → version / status pill / checked-at / Check / View release | H:84–97 | done | `updater/settings_panel.rs:68` |
| App Updates → Download automatically (`automaticAppUpdates`) | H:99–104 | behaviour missing (download/install → M7.5); unsupported/blocked notes partial | `updater/settings_panel.rs:175` |
| App Updates → What's new / notes toggle (+ changes since, older releases) | H:107–117 | done (notes); `changesSince`/`olderReleases` missing | `updater/settings_panel.rs:233` |
| Integrations → Discord Rich Presence | H:119–127 | done | `discord_rpc/mod.rs:242` |
| Advanced (accordion, summary "Proxy & config") | H:129–137 | missing | — |
| Advanced → Network proxy URL / bypass, source label, error codes | H:139–145 | UI missing (keys `proxyUrl`/`noProxy` + behaviour done) | keys `settings/appearance.rs:76`; behaviour `app.rs` |
| Advanced → Tokscale installed / bundled build / Learn more | H:146–153 | missing (7 keys) | — |
| Advanced → Open Config (`settings.json`) | H:154–159 | missing | — |
| Advanced → Replay setup (onboarding) | H:160–165 | missing (onboarding itself done, `src/onboarding/`) | — |
| About → identity, description, Star on GitHub + star count, Website, Report issue | H:169–187 | missing | — |
| About → Diagnostics (generate/copy/preview/regenerate) | H:188–200 | placement (own card, not inside About) | `diagnostics/panel.rs:147` |
| Section summary (version / start at login / auto-update / proxy) | A:1060–1075 | partial (no `autoUpdate`/`proxy` parts) | `settings_panel/mod.rs:183` |

## 2. Main (H:215–297, inspectors A:11989–12800)

| Row | Upstream | Status | Rust |
| --- | --- | --- | --- |
| View list: order (drag), visibility, hidden group, reset order | H:220–231, A:11815–12060 | done | `main_screen.rs:240,324` |
| Inspector header (badge, status, show-in-switcher switch; Trends → collection link) | A:12082–12135 | done | `main_screen.rs:446` |
| **Home** → Modules list: order, show/hide each module, reset | A:12427–12510 | key-only (`homeModuleOrder`, `hiddenHomeModules`; Home view honours them) → UI missing | `settings/mod.rs:57–59` |
| Home → per-module item count (`homeModuleCounts`) + session count note | A:12346–12388 | UI missing (key + behaviour) | `settings/mod.rs:61` |
| Home → Session display mode (`homeSessionDisplayMode`) | A:12390–12415 | missing | — |
| Home → Vendor colours (`homeVendorColors`) | A:12515–12521 | missing | — |
| Home → Limits: display mode (`homeLimitDisplayMode`) | A:12172–12186 | done | `settings_panel/limits.rs:974` |
| Home → Limits: show bars (`showHomeLimitBars`) | A:12198 | UI missing (read-only key) | `views/limits/prefs.rs` |
| Home → Limits: provider names (`showHomeLimitProviderNames`, required-without-icons rule) | A:12216–12235 | missing | — |
| Home → Limits: account count (`homeLimitAccountCount`) | A:12246–12256 | missing | — |
| Home → Limits: provider list (order `homeLimitProviderOrder`, hide `hiddenHomeLimitProviders`, note, reset) | A:12269–12340 | missing | — |
| Home → Activity: heatmap metric, active-days window, trend tokens exact/compact | A:12531–12570 | UI missing (keys `heatmapMetric`, `homeActiveDaysWindow`, `showExactHomeTrendTokens` + behaviour) | `settings/mod.rs:63–67` |
| **Limits** → Quota history open mode (`limitsHistoryOpenMode`) | A:12572–12600 | UI missing (read-only) | `views/limits/prefs.rs` |
| **Models** → Ranking metric | A:12603–12640 | done | `main_screen.rs:524` |
| **Projects** → Enable projects | A:12644–12675 | done | `main_screen.rs:554` |
| **Sessions** → Show titles (`sessionTitlesEnabled`) | A:12678–12700 | missing (hard-coded on) | `views/sessions.rs:14` |
| Sessions → Context metric used/remaining (`sessionContextMetric`) | A:12709–12730 | missing (hard-coded `used`) | `views/sessions.rs:14` |
| **Status** → refresh every (`serviceStatusRefreshMs`) + provider list order/hide/reset | A:12760–12800 | UI missing (keys + prefs helpers exist) | `service_status/prefs.rs`, `settings/mod.rs:85–88` |
| Stats & currency → Usage range buttons editor (`periodTabOrder`) + hint/error/reset | H:238–246 | UI missing (key + titlebar behaviour) | `settings/appearance.rs:76` |
| Stats & currency → Default usage range (`periodMonthMode`) | H:247–259 | done | `main_screen.rs:608` |
| Stats & currency → Currency | H:261–278 | done | `main_screen.rs:577` |
| Stats & currency → Exchange rate auto/manual + override | H:280–293 | done | `main_screen.rs:640` |

## 3. Window (H:299–543; re-laid out at runtime by DS:8–90)

Upstream turns the section into a **display-modes dock** (`display-settings-dock`: Main / Edge / Notch / Bubble / Tray
tiles with thumbnails and active summaries, DS:92–408) and regroups each surface's rows into titled cards
(`settings.displayModes.*`, 18 keys, 0 used in Rust). Rust renders the pre-DS linear list
(`settings_panel/window.rs:81`) → **placement** for every row below until the dock is ported.

| Row | Upstream | Status | Rust |
| --- | --- | --- | --- |
| Display-modes dock + per-surface pages + card headers | DS:8–408 | missing | — |
| Window behaviour | H:305–314 | done | `window.rs:97` |
| Keep above taskbar (Windows) | H:315–321 | missing (key `keepAboveTaskbar` absent) | — |
| Global shortcut recorder + clear | H:322–329 | done | `window.rs:136` |
| Edge Dock switch + note | H:333–337 | done (placement) | `edge_dock/settings_panel.rs:50` |
| Edge Dock → visibility, trigger range, all displays, side | H:338–364 | done (placement) | `edge_dock/settings_panel.rs:79–138` |
| Edge Dock → size / custom scale / bubble size / bubble custom scale | H:365–384 | done (placement) | `edge_dock/settings_panel.rs:147–202,283` |
| Edge Dock → more options: Windows backdrop, mac backdrop, haptic | H:385–394 | done (placement) | `edge_dock/settings_panel.rs:361` |
| Edge Dock → composer (items) | H:398–399 | done, except per-item quota-window select (`settings.edgeDock.window*`, `edgeDock/composer.js:313–358`) and add-button label | `edge_dock/composer.rs`, `edge_dock/settings_panel.rs:210` |
| Edge Dock → quota history open mode, warn colours, running indicator | H:401–409 | done (placement) | `edge_dock/settings_panel.rs:212–244` |
| Notch switch + intro | H:414–418 | done (placement; intro text is `displayModes.notchIntro` upstream) | `notch/settings_panel.rs:169` |
| Notch → hover action, hover delay (+ reset hover delay button) | H:420–427 | done; reset-delay button missing | `notch/settings_panel.rs:197–217` |
| Notch → shape, size, custom scale | H:428–444 | done (placement) | `notch/settings_panel.rs:234–280` |
| Notch → pages chips (order/show, reset, note, Option+arrow reorder) | H:445 | done; keyboard reorder missing | `notch/settings_panel.rs:299` |
| Notch → more options: style, progressive blur, summary, hide in fullscreen, running indicator, warn colours, haptic, swipe gestures, summary mode, custom composer | H:446–466 | done (placement) | `notch/settings_panel.rs:379–508` |
| Notch → limits items composer | H:466 | done | `notch/settings_panel.rs:293` |
| Floating bubble switch, trigger, content, composer, note | H:469–502 | done (placement) | `floating_bubble/settings_panel.rs:44` |
| Tray icon, tray content, composer, provider badge, tray mode (+ note), hide app icon (+ note) | H:504–540 | done (placement) | `window.rs:237`, `tray_composer.rs` |

## 4. Appearance (H:545–701)

| Row | Upstream | Status | Rust |
| --- | --- | --- | --- |
| Theme presets + reset all | H:550–556 | done | `settings_panel/appearance.rs:138` |
| Customize theme: colour grid, picker, theme code copy/apply | H:558–578 | done | `appearance.rs:255,408,589` |
| Background & glass: system glass, Windows backdrop, mac backdrop, glass opacity, native tints, depth | H:580–588 | done | `appearance.rs:669` |
| Background image: status, Choose, Clear, opacity slider (+ reset) | H:589–599 | UI missing (key `backgroundImageOpacity`, import/clear/render done) | `shell.rs:362–461` |
| Text & zoom: text size | H:603 | done | `appearance.rs:920` |
| Text & zoom: zoom slider (`zoomFactor`) + reset | H:604 | missing (no key, no behaviour) | — |
| Interface font / display font presets + custom + preview | H:606–640 | done | `appearance.rs:950` |
| Usage display: compact total tokens | H:647 | done | `appearance.rs:1154` |
| Usage display: detail tokens use compact units | H:648 | UI missing (key + behaviour) | `settings/appearance.rs` |
| Usage display: compact token units | H:649 | done | `appearance.rs:1180` |
| Usage display: live token rate + scope | H:650–651 | UI missing (keys + behaviour, `live_rate/`) | `settings/appearance.rs` |
| Motion card: reduce motion (system/on/off) | H:653–665 | UI missing (key + behaviour) | `settings/appearance.rs:70` |
| Motion card: number animation roll/count | H:666 | UI missing (key + behaviour) | `settings/appearance.rs:72` |
| Vendor colours accordion (`vendorColors`) + reset | H:668–685 | missing (no key; vendor colours fixed) | — |
| Advanced: swap settings/refresh, live indicator, tool icons, title icon | H:687–697 | done | `appearance.rs:1200` |
| Section summary (`settings.summary.appearance`: theme + custom vendors) | A:9438 | partial | `settings/appearance.rs` `summary()` |

## 5. Collection / Tools (H:703–963)

| Row | Upstream | Status | Rust |
| --- | --- | --- | --- |
| Tools note, reset order, search, tracked list (track/show/pin, drag) | H:708–718, A:13155–13300 | done (row labels `settings.tools.track/show/pinClient…` partly) | `collection.rs:236,422` |
| Tool status pills (`settings.tools.status.*`: active/detected/hasData/missing/signIn/openApp/attention) | A:13200–13260 | partial (only `waiting`) | `collection.rs:450` |
| Health drill-down: custom sources | A:13300+ | done | `collection.rs:613` |
| Health drill-down: source probes, sync status, usage, last success/attempt, rescan, repair, reveal | A:13300+, `clientHealthPresentation.js` | missing (D10; data exists, A3.1) | — |
| Qoder collection settings (separate display, global/partial) | A:13168, `qoderCollectionSettings.js` | UI missing (key `separateQoderClients` + Tools behaviour) | `views/tools.rs:59` |
| Codex Dots enable + visible (`codexDotsEnabled`, `codexDotsVisible`) | A:13264–13290 | enable: UI missing (key + collector); visible: missing | `settings/mod.rs:160` |
| Usage collection: cadence, collect trends, trend interval, full scan | H:720–763 | done | `collection.rs:864` |
| WSL card + WSL panel states | H:765–775 | toggle done (Windows only); panel (`settings.collection.wslPanel.*`, 10 keys) missing | `collection.rs:90` |
| Data retention: archive toggle, status, clear | H:776–789 | done | `collection.rs:109` |
| Data export: auto, folder, interval, manual | H:790–827 | done | `export/card.rs:48` |
| Models & pricing → Model aliases (grouping off/duplicates/prefix + help, list, add/edit form) | H:828–884 | UI missing (keys + behaviour) | `settings/mod.rs:152–154` |
| Models & pricing → Custom pricing (list, form, lookup current price, cache rates) | H:885–960 | missing (no `customModelPricing` key in app, no writer; D9) | — |
| Section summary (`settings.summary.toolsHealth`) | A:1024 | partial | `settings_panel/mod.rs:200` |

## 6. AI Tool Limits (H:965–1396, list A:14209–14500, account panels A:14638+)

| Row | Upstream | Status | Rust |
| --- | --- | --- | --- |
| Reorder note, search, provider list (enabled/disabled groups, drag, status dot, n accounts) | H:970–974, A:14209–14420 | done (order kept inside `limitProviders`, no separate `limitProviderOrder`) | `settings_panel/limits.rs:228,312,432` |
| Row → reading-devices indicator (`settings.limits.readingsFrom`) | A:14343–14370 | missing | — |
| Row → options: connection detail / sources (`limitProviderConnectionDetail`) | A:14427, 14733 | partial (title + auto-detect pill only) | `limits.rs:586` |
| Row → generic credential fields (cookie / API key per declared field) | `accountForm` (`accountSettings.js:263`) | done (rs credential store) | `limits.rs:614` |
| Row → account slot panels (multi-account add/replace/remove/pause, plan label, default identity, ambient accounts; `settings.slots.*` 39 of 44 keys missing) | `limits/accountSlotsPanel.js` | key-only (slots read via `format!("{id}AccountSlots")`, no editor) | `crates/tm-limits/src/account_slots.rs` |
| Row → automatic account list (CLI/desktop/OAuth/file sources) | A:14465–14480, `automaticAccountList.js` | missing | — |
| Row → usage items list (`limitProviderHiddenItems`) | A:15054 | UI missing (read-only) | `views/limits/prefs.rs` |
| Row → provider settings: Claude prepaid balance, Claude CLI fallback, Codex reset forecast, WorkBuddy quota total, OpenCode local limits | A:14883–14915, 14969 | prepaid/forecast/quota-total/local: UI missing (read-only); CLI fallback: placement (rs opt-in card, default off by user decision) | `views/limits/prefs.rs`, `limits.rs:244` |
| Row → Antigravity quota source (cli/oauth/auto + confirm) | A:14760–14840 | key-only (read by provider; no row) | `crates/tm-limits/src/providers/antigravity.rs` |
| Codex accounts panel (list, add, workspace select, login URL open/copy/cancel) | H:1004–1037 | missing (D7) | — |
| OpenCode profiles (cookie/API key profiles, merge, ambient) | H:1039–1105 | partial (generic field only; `opencodeAmbientEnabled` read) | `limits.rs:614` |
| Cursor (keychain toggle, accounts, login, manual) | H:1107–1154 | partial (generic field) | `limits.rs:614` |
| Antigravity accounts (add via OAuth, cancel) | H:1156–1172 | missing (D7) | — |
| MiMo accounts (list, add, open console, save) | H:1174–1211 | partial (generic field) | `limits.rs:614` |
| WorkBuddy accounts (CN / AI login, cancel) | H:1213–1230 | missing (D7) | — |
| MiniMax keys (list, billing mode, API region, key) | H:1232–1270 | partial (generic field; D8) | `limits.rs:614` |
| Third-party profiles (platform, mode, base URL, tokens, endpoint/auth/paths, divisor, currency) | H:1272–1390 | partial (31/90 keys) | `limits.rs:614` |
| Updates → Refresh | H:975–987 | done | `limits.rs:857` |
| Display → Show Source (`showLimitSource`) | H:990 | UI missing (view honours it; D1) | `views/limits/prefs.rs` |
| Display → Mask account emails (`maskLimitAccountEmails`) | H:991 | UI missing (D1) | `views/limits/prefs.rs` |
| Display → Bars show remaining/used | H:993–997 | done | `limits.rs:943` |

## 7. Subscriptions (H:1398–1449)

| Row | Upstream | Status | Rust |
| --- | --- | --- | --- |
| Orphan adopt/discard, add, ended toggle, editor, list, total | H:1414–1446 | done (74/74 keys) | `subscriptions/settings_section.rs` |

## 8. Sync (H:1451–1639)

| Row | Upstream | Status | Rust |
| --- | --- | --- | --- |
| Mode select, Hub profile picker, connection editor (name, URL, secret) | H:1460–1517 | done; paste-secret button missing | `settings_panel/sync.rs:1013` |
| Status row, host addresses (copy), host secret (copy/regenerate), port, HTTPS toggle/URL | H:1527–1556 | done | `sync.rs:1152,1237` |
| Device id, remove profile, cancel, save | H:1572–1576 | done | `sync.rs` |
| Synced device list (icon picker, remove) | H:1585 | done | `sync.rs` |
| This device: icon, upload interval | H:1588–1591 | done | `sync.rs` |
| Sync content: host permission, session titles, model aliases, custom pricing, retry/cleanup | H:1598–1632 | done except custom pricing kind (D9) | `sync.rs:687,835` |
| iCloud delete-data action (`settings.sync.icloudDelete*`) | A (iCloud panel) | missing | — |

## 9. Coverage numbers

**i18n keys** (upstream `settings.*` in `assets/locales/en.json`): 1949 total, 53 plugin → **1896 in scope**
(29 of them are `@platform` or dashed-code variants, resolved by `src/i18n.rs` or by data codes).
Rust references (string literals + `format!` patterns, whole tree): **905 (47.7 %)**; unresolved **962**.
By area: limits/accounts 654 · tools 58 · appearance 48 · customPricing 33 · home 25 · appUpdate 20 (M7.5) ·
modelAliases 19 · displayModes 18 · collection 16 · proxy 13 · sync 8 · tokscale 7 · edgeDock 6 · summary 6 ·
about 5 · session 5 · views 5 · display 4 · notch 4 · clientDisplay 3 · advanced 2 · general 2 · fullScan 1.
Fully covered groups: subscriptions, alibaba, currency, tray, export, language, windowBehavior, sections, shortcut.
Some unresolved keys are only accessibility labels (aria-label / aria-description). GPUI has no aria, so those go on
the "not applicable" list once each WP confirms them.

**settings.json keys** (D defaults + `collection.mts` + 131 registry account fields): 346, minus 9 plugin keys → **337**.
Present in Rust: **262 (77.7 %)**. Missing 75:
- 57 per-provider `…AccountSlots` / `…DefaultAccountIdentity` / `…AmbientAccounts`. They are read generically
  (`account_slots.rs:511`), but there is no editor. Counted as key-only.
- 18 have no key at all: `codexDotsVisible`, `hiddenHomeLimitProviders`, `homeLimitAccountCount`, `homeLimitProviderOrder`,
  `homeSessionDisplayMode`, `homeVendorColors`, `keepAboveTaskbar`, `limitProviderOrder` (folded into `limitProviders`),
  `limitsHistoryWindows`, `sessionContextMetric`, `sessionTitlesEnabled`, `showHomeLimitProviderNames`, `vendorColors`,
  `zoomFactor`, `lastViewState`, `windowMaximized`, `syncContentState` (kept by tm-sync instead of the settings model)
  and `limitsRefresh` (a reset alias, n/a).
- "Present" keys that are still **read-only** (no write path): `showLimitSource`, `maskLimitAccountEmails`,
  `limitProviderHiddenItems`, `limitsHistoryOpenMode`, `codexResetForecastEnabled`, `showCodexAdditionalLimits`,
  `claudePrepaidBalanceEnabled`, `workbuddyQuotaTotalEnabled`, `limitAccountPresentation`, `showHomeLimitBars`,
  `antigravityQuotaSource`, `opencodeAmbientEnabled`, `opencodeLocalLimitsEnabled`.

## 10. Proposed work packages (non-overlapping files)

Shared-file rule: `src/settings/mod.rs` is touched only by the lead. To add keys, each WP adds a field struct in
its **own new file** (`src/settings/<wp>.rs`), and the lead wires it with a one-line `load/write_json` hook.

1. **WP-General**: `settings_panel/general.rs`, `updater/settings_panel.rs`, `diagnostics/panel.rs`, new
   `src/settings/general.rs`. Covers Advanced (proxy rows with source/error, tokscale status, Open Config, Replay setup),
   the About card (identity, star count, links) with Diagnostics moved inside it, the section summary, and the
   update notes' changes-since and older-releases. D4, D11, D14 excluded.
2. **WP-Main**: `settings_panel/main_screen.rs`, the Home-limit block moved out of `settings_panel/limits.rs:974`,
   `service_status/prefs.rs`, `views/sessions.rs` (read path only), new `src/settings/home.rs`. Covers all Home
   inspector rows (modules, counts, session mode, vendor colours, limits names/count/provider list, activity), the
   Limits/Sessions/Status inspectors and the period-tab editor. D5, D13, D15.
3. **WP-Window**: `settings_panel/window.rs`, `edge_dock/settings_panel.rs`, `edge_dock/composer.rs`,
   `notch/settings_panel.rs`, `floating_bubble/settings_panel.rs`, `settings_panel/tray_composer.rs`,
   `settings/window.rs`, `native/window_behavior.rs`. Covers the display-modes dock and cards (DS), Keep above taskbar
   (Windows, compile-check only), the edge-dock window select, notch reset-delay and keyboard reorder.
4. **WP-Appearance**: `settings_panel/appearance.rs`, `settings/appearance.rs`, `shell.rs` (background-image
   hooks). Covers the background image block, zoom (`zoomFactor` key + window zoom), detail compact units, live
   token rate and scope, the Motion card, vendor colours (key + consumers via a theme helper) and the summary. D14.
5. **WP-Collection+Sync**: `settings_panel/collection.rs`, `export/card.rs` (untouched), `settings_panel/sync.rs`,
   `src/sync/content.rs`, `crates/tm-collector/src/pricing.rs`. Covers the health drill-down, status pills, Qoder
   and Codex Dots rows, the WSL panel, the model-alias form, custom pricing (key, `custom-pricing.json` writer, sync
   kind), paste-secret and iCloud delete. D2, D9, D10, D12.
6. **WP-Limits accounts**: `settings_panel/limits.rs` (minus the Home block), `views/limits/prefs.rs` (made
   writable), `views/limits/credential_store.rs`, `crates/tm-limits/src/{accounts,account_slots}.rs`. Covers Show
   Source / Mask emails, usage items, provider settings toggles, Antigravity source, connection detail, reading
   devices, account-slot panels, automatic account lists and the hand-built panels (OpenCode, Cursor, MiMo,
   MiniMax, third-party). D1, D3, D6, D8. **D7 managed logins need an explicit user go-ahead first** (brief:
   never touch other tools' login state; own-store logins only).

## 11. Post-M11 re-check (2026-12-24, after 2903405)

Re-check only, no code changes. Same method as §9, now scripted so it can be re-run: upstream non-plugin `settings.*` keys
from `assets/locales/en.json`; a key counts as referenced when a Rust or JSON string literal under `src/` or `crates/`
equals it (an `@platform` variant counts when its base key does), or a `format!` pattern matches it (one `{…}` = one
key segment). Upstream locations: **A** = `renderer/app.js`, **H** = `renderer/index.html`, **PO** =
`renderer/limits/providerOwners/`, **SP** = `renderer/limits/accountSlotsPanel.js`.

### 11.1 Coverage

| Measure | Pre-M11 (`d650432`) | Now |
| --- | --- | --- |
| i18n keys referenced (of 1896) | 918 (48.4 %)¹ | **1476 (77.8 %)**, unresolved **420** |
| …from `.rs` files only | 918 | 1300 (68.6 %); 176 come only from `settings_panel/limits_forms.json` |
| settings.json keys present (of 340²) | 262 / 337 | **333 (97.9 %)** (the 57 slot keys through `format!("{id}AccountSlots" …)`, now with an editor) |

¹ The script gives 918 where §9 counted 905. §9 left the 29 variant keys out of the count; the script counts a variant
when its base key is referenced.
² 214 `createDefaultSettings` + 2 collection + 72 literal account fields + 63 generated slot keys (29 providers with
`accountSlots: true`), minus 9 plugin keys. Note that the slot keys are `persist: 'never'` upstream (provider store,
not settings.json).

Caveat on the JSON hits: `limits_slots.rs` never reads the form fields `titleKey`, `emptyKey`, `failedKey`,
`clearKey` or `messages.invalidFormat`. The title keys are harmless, because upstream hides that header inside provider options
(`styles.css:3759`, `.limit-provider-account-group > .settings-group-header { display: none }`). The `invalidFormat`
keys appear as gap L3.

### 11.2 Unresolved keys: what they are

| Bucket | Keys | Verdict |
| --- | --- | --- |
| No reference anywhere in upstream `src/` (no literal and no dynamic pattern): `common.checkingEllipsis/current/logout/notFound`, `display.title/windowTitle`, `sync.icloudDelete*`, `volcengine.agent*`, `openrouter.*` profile keys, `profiles.rename/delete*`, `clientDisplay.*`, `tools.title/show/track`, `tokscale.title`, `fullScan.historyFailed`, `collection.mode*/interval`, `kimi.webFallback`, `limits.sources.current/get/using/envDescription`, per-provider `remove/toggle*/empty/disabled` | 63 | n/a: dead upstream strings. This closes §8 "iCloud delete". |
| `limits.capability.*`, `limits.device.*`, `summary.off/plugins`, `limits.moveUp/Down` | 28 | n/a, **no plugins**: upstream shows capability and device tags only for plugin modules (A:14309–14311 keeps only `kind === 'status'` for built-ins) |
| `cursor.*`, `tools.status.signIn` (Cursor-only, `clientStatusPresentation.js:13`) | 31 | n/a, **Cursor removed** (user decision, 15ee7be) |
| `codex.*` managed accounts and login (H:1004–1037, PO/codex.js, tray switcher `tray.js:308`), `antigravity.*` OAuth (H:1156–1172, PO/antigravity.js), `workbuddy.*` (H:1213–1230, PO/workbuddy.js), `copilot.*` device flow | 87 | n/a, **no in-app logins** (user decision). Every one of these lists only accounts that an in-app login created. |
| `appUpdate.*` download/install/ready/automatic* (A:1665–1960, `appUpdatePresentation.js`) | 18 | deferred to **M7.5**, which the user scheduled after M11 |
| aria-label / aria-description only (the control exists in Rust): views/home/tools reorder, show and pin labels, `sync.copy*/pasteSecret/regenerateSecret/hubPicker/copyUrl`, `appearance.reset*`/`colorPlane/Hue`/`themeCode*`, `notch.reorderKeys/previousPage/nextPage/resetHoverDelay`, `edgeDock.add`, `limits.providerOptions/sources.reading/usageItemsRestore`, `slots.actions`, `opencode.rename/delete*/moveCredential/removeCredential/showCredentials/nameAmbient`, `modelAliases.groupingHelp`, `common.resetSetting` | ≈55 | n/a, **GPUI has no aria** |
| Hidden upstream: `display.presenceTitle`, `display.showTrayIcon(@darwin)`, `edgeDock.moreOptions` (DS:164, 288 hide the old group); account-group titles `opencode/mimo/minimax/thirdparty.title` (CSS 3759); source `descriptionKey`s (`limits.sources.*Description`, `mimo.description`, `minimax.codeNote`), which the renderer never reads | 20 | n/a, never visible |
| `limits.claudeCliFallbackDesc` (A:14893) | 1 | n/a, user decision: the CLI fallback is an rs opt-in with its own note |
| `about.diagnostics.copyError` (`diagnosticsPanel.js:174`) | 1 | n/a, **GPUI limit**: `write_to_clipboard` cannot fail |
| `tools.health.tokensValue` (A:13357) | 1 | n/a: the fallback branch runs only when a group has no `periods`, and Rust always fills them |
| The rest | 113 | **MISSING** (rows below) |

### 11.3 MISSING: remaining gaps with no valid blocker

| # | Gap | Upstream | Rust now |
| --- | --- | --- | --- |
| L1 | Per-provider status phrases on provider rows and slot status: `statusLabels` / `statusLabel` policies ("Add API key", "Update API key", "Run grok login", "Check arkcli login and plan", "Open Antigravity to verify", …; `limits.status.*` ×17, `antigravity.verificationRequired`); generic notConfigured is "Not set up", not "Sign in"; `Linked` / `No synced data` | `providerPresentation.js:278–296`, `renderer/providers/*/presentation.js` | `views/limits.rs:244` uses one generic map |
| L2 | API-key account status pill states: env / invalid / limited / unavailable / checking / not checked, plus `zai.statusLinked`, `factory.statusDroidEnv`, `cline.statusSignin*` (`<id>.statusEnv`/`statusInvalid` ×~40 keys) | A:19158–19194, A:19283–19290 | `limits.rs:631` shows only set / not set |
| L3 | Credential save verdicts: invalid format (`common.credentialInvalidFormat` + form `messages.invalidFormat`), "saved, rate-limited" notice (`common.credentialSavedRateLimited`) | A:14539–14556 | `limits_slots.rs:1477–1498` (required / rejected / unconfirmed only) |
| L4 | Claude web cookie → organization discovery and select (`claude.organization*`, `discover.listClaudeWebOrganizations`) | A:14523–14531, PO/claude.js:27–53 | `limits_forms.json` `discover` block is never read, so the select only has "Choose" |
| L5 | MiMo add: validation probe before save (missing cookies, invalid, rate-limited, unavailable), "Checking…" label, account named by its email, the desktop-app account row, status pill / open-console failure | PO/mimo.js:25–135, `electron/providers/mimo/accountService.js:103–113` | `limits_custom.rs:1243` saves without validating |
| L6 | MiniMax key-save error texts (`minimax.statusInvalid`, invalid format, unavailable) | PO/minimax.js:33–40 | none |
| L7 | OpenCode per-profile status words (disabled / expired / needs rebind on the ambient credential), load-failure status, cookie-mode "open browser" label | PO/opencode.js:136, 242, 377, 535–546, 614 | profile rows have no status words; `openBrowserKeys` only |
| L8 | Third-party profile status and error codes (checking, invalid key, unavailable, invalid adapter / endpoint / auth / currency / divisor / credential, scope denied, legacy token, sub2api, missing usage scope; `profiles.disabled`) | PO/thirdparty.js:104–172, 380 | none |
| L9 | Account slots: synced-device rows per slot (device list toggle, "updated …", "quota source"), remote-slot menu note, discovered-account note | SP:850–935, 728, 1067 | `limits_slots.rs` has no device or remote handling |
| G1 | Tools section summary with health counts (`summary.toolsHealth`) | A:1018–1024 | `settings_panel/mod.rs:226` uses the plain `summary.tools` |
| G2 | Trend interval options localized (`collection.trendIntervalMinutes`, zh "{n} 分钟") | A:11585 | `collection.rs:999` hard-codes `"{n}m"` |
| G3 | Sync "Change connection" button text (icon **and** label) | H:1508, `styles.css:2093–2116` | `sync.rs:1079` icon only |
| G4 | Appearance: font-preset option descriptions and per-option font preview in the select (`fontPreset*Desc`); Interface / Display font reset buttons | H:606–628, `appSelects.js:23–29`, A:10277 | `settings_panel/appearance.rs:1129–1170` (no descriptions, no reset) |
| G5 | Colour picker "invalid HEX" message (`appearance.invalidHex`) | `appearanceColorPicker.js:179, 246` | `appearance.rs:371` only tints the field |
| G6 | Minor fallbacks: `common.error` when the hub error has no code (A:10409); `common.resetSettingFailed` alert when a reset write fails (A:11478) | — | `sync.rs:1108` shows an empty code; save errors are silent |
| S1 | Non-panel settings.json state not persisted: `lastViewState` (period and view restored at launch, `main.js:1341–1354`), `limitsHistoryWindows` (history card remembers the window per provider, `main.js:2545–2555`; Rust keeps it in memory only, `edge_dock/window.rs:276`), `windowMaximized` (`windowState.js:40–64`) | — | missing |
| ? | `tools.trackingScanPending`: upstream refuses an untrack in sync mode before the first scan (`main.js:2105–2114`, A:15477–15485). Rust captures the archive in the collector hook, so this race is probably impossible, but that is **unverified** | — | — |

Not gaps: `limitProviderOrder` is folded into `limitProviders` (§9), `syncContentState` lives in tm-sync, and
`openrouterEnvConfigured`/`thirdPartyEnvConfigured` are renderer projections (Rust reads the environment directly).
`settings.limits.rsCliFallbackGroup` is an orphan rs-only key that nothing references.

## 12. Multi-account credential UI (2026-12-24)

User bug: Claude's "手动粘贴 Web 凭证" was one paste box + 保存 (one cookie), but upstream lists any number of Claude Web
accounts. Audit of every upstream provider that saves credentials, against the rewrite. **SP** =
`renderer/limits/accountSlotsPanel.js` (`createPanel` SP:145, `.slot-add` SP:805), **LAL** =
`renderer/limits/legacyAccountList.js` (`create`, the owner lists drawn with SP's parts, `.slot-add` LAL:184),
**PO** = `renderer/limits/providerOwners/`.

| Provider(s) | Upstream multi-account UI | Credentials per account | Rewrite before | Rewrite now |
| --- | --- | --- | --- | --- |
| alibaba, cline, commandcode, copilot, deepseek, devin, factory, gemini, hark, kimi, manus, mistral, muse, notion, ollama, opendesign, openrouter, qoder, stepfun, trae, typesafe, volcengine, zai, zaiteam, zed (25) | generic slot panel, A:14698 `createPanel` (`accountSlots: true`, no owner) | form fields of `account.js` | generic slot panel | unchanged (`limits_slots.rs`) |
| **claude** | LAL via PO/claude.js:137 (`claudeManagedAccounts` owner slots, `managedAccounts.js`); Web rows + automatic OAuth/CLI rows; header `connectedCount` (PO/claude.js:124) | Web cookie + organization (discover / select), prepaid toggle stays in provider settings | **single paste box + 保存 (one cookie)** | **converted**: generic slot panel over owner slots (`limits_claude.rs`): any number of Web accounts, rename pencil, status, `⋯` menu, `+ 新增 Claude 账号`, `N/M 已连接` (saved + automatic rows); save = normalize → organization discovery (select required with several) → Web probe → store; legacy fixed-lane cookie migrated to slot `legacy-web-cookie`; `CLAUDE_WEB_COOKIE` listed as a fixed environment row. Runtime reads `claudeAccountSlots` (`merged_owner_accounts`), so the Limits view shows one row per saved account. |
| **minimax** | LAL via PO/minimax.js:58 (rows named `minimax.accountFallback`, :71) | API key + billing mode + region | hand-built list | **converted** to the shared LAL shell (`limits_shell.rs`) |
| **opencode** | LAL via PO/opencode.js:332 | cookie / API-key profiles + detected login | hand-built list | **converted** to the shared LAL shell |
| **thirdparty** | LAL via PO/thirdparty.js:201 (status text :216–219) | named API profiles | hand-built list | **converted** to the shared LAL shell |
| **mimo** | LAL via PO/mimo.js:44 | Web cookie accounts + desktop-app account | hand-built list | **converted** to the shared LAL shell |
| codex, antigravity, workbuddy | LAL via PO/codex.js:62, PO/antigravity.js:45, PO/workbuddy.js | none pasted: accounts come only from in-app login (PO/codex.js:141, PO/antigravity.js:80, PO/workbuddy.js:102) | local-login rows | unchanged: **no in-app logins** (user decision); local logins listed read-only |
| cursor | LAL via PO/cursor.js:62 | — | — | n/a, **Cursor removed** (user decision) |

Single-credential (non-list) providers left as-is: **none**. Every upstream provider whose `account.js` declares a
pasteable credential either has `accountSlots: true` (generic panel) or a provider-owned LAL list; the remaining
providers (amp, catpaw, codebuddy, droid, dsh, grok, hermes, kiro, mcode, omp, pi, prime-agent, proma, reasonix, senpi,
zcode) declare no credential field and only read local tool data. Hidden fields (`workbuddyAccessToken` etc., `config:
false`, `shared/providers/workbuddy/account.js:21–26`) are not user-pasteable upstream either.
