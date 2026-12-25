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

## Building

`scripts/package-macos.sh` does it all when Xcode and a valid Apple Development
identity are there (a free Personal Team is enough): it builds the extension
unsigned, puts it in `Contents/PlugIns/`, writes
`Contents/Resources/token-monitor-rs-widget.json`, builds the reload helper and
signs inside out (tokscale, helper, extension, app).

- The App Group is `<team id>.token-monitor-rs`; the team comes from the signing
  certificate (`TEAM_ID` overrides it). macOS authorises a team-prefixed group by
  the signing team, so no provisioning profile and no registration on Apple's
  site are needed (Apple: "Accessing app group containers"). A `group.` name
  would need a profile, which expires after 7 days on a free team.
- The extension's id must stay inside the app's: `com.llmeiflower.token-monitor-rs.widget`.
- Brand SVGs come from `assets/icons/brands` (a folder reference in the project).
- If a valid certificate is not listed by `security find-identity -v -p
  codesigning`, Apple's WWDR intermediate (G3) is probably missing.

Launch the app once, then add the widget from the macOS widget gallery (it
appears as "Token Monitor"). Launching any packaged copy registers its
extension with the system, a test copy included; drop that with
`pluginkit -r <appex>`.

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

- `history.js` / `historyStore.js` (hub history cache): the activity and trend
  come from this machine's collector history (`Trends`).
- `launchServicesRecovery.js`: re-registering the app and stopping the old
  extension process after an update.

Upstream's original README (identifiers, release workflow) is in
`token-monitor/native/macos/README.md`.
