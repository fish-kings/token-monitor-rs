#!/bin/sh
# Decode a snapshot written by the Rust feed with the extension's own decoder
# (TokenMonitorWidget/WidgetSnapshot.swift and the types it uses), compiled
# with plain swiftc from the Command Line Tools - no Xcode or signing.
#   native/macos/scripts/verify-snapshot.sh [snapshot.json]
# With no argument it regenerates the unit-test fixture via cargo first.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
snapshot=${1:-}
if [ -z "$snapshot" ]; then
  snapshot="$work/snapshot.json"
  (cd "$here/../.." && TM_WIDGET_FIXTURE_OUT="$snapshot" cargo test --quiet --features driver \
    mac_widget::tests::writes_atomically_and_skips_unchanged >/dev/null 2>&1)
fi
cat > "$work/main.swift" <<'SWIFT'
import Foundation
let url = URL(fileURLWithPath: CommandLine.arguments[1])
let data = try Data(contentsOf: url)
do {
    let s = try WidgetSnapshot.decoder.decode(WidgetSnapshot.self, from: data)
    print("decoded schema v\(s.schemaVersion): \(s.quota.count) quota rows, \(s.tools.count) tools, \(s.models.count) models, \(s.activity.days.count) activity days, \(s.trend.points.count) trend points, \(s.vendors.count) vendor styles, stale=\(s.status.isStale)")
} catch {
    print("decode failed: \(error)")
    exit(1)
}
SWIFT
# Every extension source except the @main bundle, plus the harness.
sources=$(find "$here/TokenMonitorWidget" -name '*.swift' ! -name TokenMonitorWidgetBundle.swift)
# shellcheck disable=SC2086
swiftc -o "$work/verify" $sources "$work/main.swift"
"$work/verify" "$snapshot"
