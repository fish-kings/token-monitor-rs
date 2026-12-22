# Native macOS Widget (rewrite)

This is upstream's WidgetKit extension (`token-monitor/native/macos`, copied
unchanged except for identifiers) for the Rust rewrite. The Rust app feeds it
through `src/mac_widget/`: the same schema-v10 `snapshot.json`
(`src/shared/macWidgetSnapshot.js` ported to `src/mac_widget/snapshot.rs`),
written atomically (0600 temp file, fsync, rename) only when its fingerprint
changes or the 5-minute freshness heartbeat is due.

## Kept apart from the installed upstream widget

| Setting | Upstream default | Rewrite default |
| --- | --- | --- |
| `TOKEN_MONITOR_APP_GROUP` | `group.com.example.tokenmonitor` | `group.com.example.token-monitor-rs` |
| `TOKEN_MONITOR_WIDGET_BUNDLE_ID` | `com.example.tokenmonitor.widget` | `com.example.token-monitor-rs.widget` |
| `TOKEN_MONITOR_WIDGET_KIND` | `com.tokenmonitor.dashboard` | `com.tokenmonitor-rs.dashboard` |

The Rust feed is inert unless an App Group is configured, and it refuses any
App Group that is not rs-namespaced (last segment `rs` or ending in `-rs`), so
it can never write into upstream's container:

- `TOKEN_MONITOR_RS_APP_GROUP=group.<your-team-or-domain>.token-monitor-rs`, or
- `<App>.app/Contents/Resources/token-monitor-rs-widget.json` containing
  `{ "appGroup": "group.<…>.token-monitor-rs" }`.

The container is resolved with `NSFileManager
containerURLForSecurityApplicationGroupIdentifier:` (as upstream's
`macAppGroupContainer.js`), and the file is `<container>/snapshot.json`.

## Building (needs Xcode + an Apple Developer account)

Not built in this repo's CI or dev setup: only the Command Line Tools are
installed here (`xcodebuild` requires full Xcode), and a working widget needs
the host app and the extension signed with the same team and App Group.

1. Install Xcode, register an App Group (e.g. `group.com.you.token-monitor-rs`)
   and two identifiers: the host (e.g. `com.you.token-monitor-rs`) and the
   extension inside its namespace (e.g. `com.you.token-monitor-rs.widget`).
2. Build the extension with your values:

   ```sh
   xcodebuild -project native/macos/TokenMonitorWidget.xcodeproj \
     -scheme TokenMonitorWidget -configuration Release \
     DEVELOPMENT_TEAM=<TEAMID> \
     TOKEN_MONITOR_APP_GROUP=group.com.you.token-monitor-rs \
     TOKEN_MONITOR_WIDGET_BUNDLE_ID=com.you.token-monitor-rs.widget \
     TOKEN_MONITOR_WIDGET_KIND=com.tokenmonitor-rs.dashboard build
   ```

   Upstream's packaging also copies the brand SVGs into the extension's
   `icons/` resource folder (`scripts/` in upstream); without them rows fall
   back to coloured dots.
3. Bundle the Rust binary as `Token Monitor RS.app` (bundle id = the host id),
   put the built `TokenMonitorWidget.appex` in `Contents/PlugIns/`, add
   `Contents/Resources/token-monitor-rs-widget.json` with the App Group, sign
   the extension first and then the app, both with the
   `com.apple.security.application-groups` entitlement for that group.
4. Launch the app once, then add the widget from the macOS widget gallery
   (it appears as "Token Monitor"; the kind keeps it distinct from upstream's).

Unit tests (no signing needed):

```sh
xcodebuild -project native/macos/TokenMonitorWidget.xcodeproj -scheme TokenMonitorWidget \
  -destination 'platform=macOS' test CODE_SIGNING_ALLOWED=NO
```

## Verifying the Rust snapshot without Xcode

`scripts/verify-snapshot.sh [snapshot.json]` compiles the extension's own
sources (all but the `@main` bundle) with `swiftc` and decodes a snapshot with
`WidgetSnapshot.decoder`. Without an argument it uses the Rust unit-test
fixture (`cargo test mac_widget::tests::writes_atomically_and_skips_unchanged`
with `TM_WIDGET_FIXTURE_OUT`).

## Not ported (yet)

- `demand.js` (demand markers): the snapshot is written whenever it changes,
  which is cheap; no marker files are created.
- `reloader.js` + `WidgetTimelineReload.swift`: the reload helper needs the
  signed bundle. Without it WidgetKit picks up the new file on its own timeline
  policy (15 minutes, as upstream's fallback).
- `history.js` / `historyStore.js` (hub history cache): the activity and trend
  come from this machine's collector history (`Trends`).
- `launchServicesRecovery.js`: only relevant to a registered app bundle.

Upstream's original README (identifiers, release workflow) is in
`token-monitor/native/macos/README.md`.
