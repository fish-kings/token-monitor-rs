#!/bin/bash
# Release build -> "Token Monitor RS.app" -> DMG with an Applications link.
#
#   scripts/package-macos.sh               build, bundle, sign, make the DMG
#   scripts/package-macos.sh --skip-build  reuse target/release/token-monitor
#   scripts/package-macos.sh --no-widget   leave the desktop widget out
#   scripts/package-macos.sh --public      a DMG to share, in target/public-package:
#                                          ad hoc (a personal certificate names its
#                                          owner), no widget, no local paths inside
#
# The pinned tokscale scanner is shipped inside the app (downloaded once).
# Signed with the first valid Apple Development identity in the keychain (a
# free Personal Team is enough), else ad hoc. The desktop widget needs Xcode
# and a real identity: its App Group is "<team id>.token-monitor-rs", which
# macOS accepts without a provisioning profile. Not notarized.
#   SIGN_IDENTITY  another identity (name or SHA-1), or "-" for ad hoc
#   TEAM_ID        the team, if it cannot be read from the certificate
set -euo pipefail

APP_NAME="Token Monitor RS"
BUNDLE_ID="com.llmeiflower.token-monitor-rs"
WIDGET_ID="$BUNDLE_ID.widget"
WIDGET_KIND="com.tokenmonitor-rs.dashboard" # src/mac_widget/reload.rs
WIDGET_SCHEMA_VERSION=10
WIDGET_UI_VERSION=49 # upstream scripts/build-macos-widget.js
RELOAD_LIBRARY="libTokenMonitorWidgetReload.dylib"

skip_build=0
widget=1
public=0
for arg in "$@"; do
  case "$arg" in
    --skip-build) skip_build=1 ;;
    --no-widget) widget=0 ;;
    --public) public=1; widget=0; SIGN_IDENTITY="-" ;;
    -h | --help) sed -n '2,19s/^#$//p;2,19s/^# //p' "$0"; exit 0 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

[[ "$(uname -s)" == Darwin ]] || { echo "macOS only" >&2; exit 1; }
cd "$(dirname "$0")/.."

# The signing identity (as its SHA-1) and its team, before the long build.
identities="$(security find-identity -v -p codesigning)"
if [[ -z "${SIGN_IDENTITY:-}" ]]; then
  SIGN_IDENTITY="$(awk '/"Apple Development: /{print $2; exit}' <<< "$identities")"
  SIGN_IDENTITY="${SIGN_IDENTITY:--}"
elif [[ "$SIGN_IDENTITY" != "-" ]]; then
  SIGN_IDENTITY="$(awk -v wanted="$SIGN_IDENTITY" 'index($0, wanted) && $1 ~ /\)$/ {print $2; exit}' <<< "$identities")"
  [[ -n "$SIGN_IDENTITY" ]] || { echo "no valid codesigning identity matches SIGN_IDENTITY" >&2; exit 1; }
fi
team="${TEAM_ID:-}"
if [[ -z "$team" && "$SIGN_IDENTITY" != "-" ]]; then
  certificate="$(security find-certificate -a -Z -p | awk -v sha="$SIGN_IDENTITY" \
    '/^SHA-1 hash: /{on = ($3 == sha)} on && /^-----BEGIN/{p = 1} p{print} /^-----END/{p = 0}')"
  team="$(openssl x509 -noout -subject -nameopt multiline <<< "$certificate" \
    | awk '/organizationalUnitName/{print $NF; exit}')"
fi
if [[ $widget == 1 && -z "$team" ]]; then
  echo "WARNING: no valid signing identity: the app is signed ad hoc, WITHOUT the desktop widget." >&2
  echo "         Check with: security find-identity -v -p codesigning" >&2
  widget=0
fi
if [[ $widget == 1 ]]; then
  [[ "$team" =~ ^[A-Z0-9]{10}$ ]] || { echo "not a team id; set TEAM_ID" >&2; exit 1; }
  xcodebuild -version > /dev/null 2>&1 || { echo "the widget needs Xcode; or use --no-widget" >&2; exit 1; }
fi
app_group="$team.token-monitor-rs"

target="target"
out="target/package"
if [[ $public == 1 ]]; then
  target="target/public"
  out="target/public-package"
  # Panic messages and C sources carry their build paths: name neutral ones.
  export CARGO_TARGET_DIR="$target"
  export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=/build"$'\x1f'"--remap-path-prefix=$PWD=/build/token-monitor-rs"
  export CFLAGS="${CFLAGS:-} -ffile-prefix-map=$HOME=/build"
  export CXXFLAGS="${CXXFLAGS:-} -ffile-prefix-map=$HOME=/build"
fi

if [[ $skip_build == 0 ]]; then
  echo "==> cargo build --release"
  cargo build --release --locked --bin token-monitor
fi
binary="$target/release/token-monitor"
[[ -x "$binary" ]] || { echo "missing $binary; run without --skip-build" >&2; exit 1; }
if [[ $public == 1 ]] && LC_ALL=C grep -qaF "$HOME" "$binary"; then
  echo "$binary still contains $HOME" >&2
  exit 1
fi

version="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
[[ -n "$version" ]] || { echo "no version in Cargo.toml" >&2; exit 1; }
build="$(git rev-list --count HEAD 2>/dev/null || echo 1)"
arch="$(lipo -archs "$binary" | tr ' ' '-')"

app="$out/$APP_NAME.app"
dmg="$out/Token-Monitor-RS-$version-$arch.dmg"
mkdir -p "$out"
work="$(mktemp -d "$out/work.XXXXXX")"
trap 'rm -rf "$work"' EXIT

# The pinned scanner: crates/tm-collector/vendor/tokscale.json names the build
# and its SHA-256; a cached copy is reused only when it matches.
manifest="crates/tm-collector/vendor/tokscale.json"
case "$arch" in
  arm64) platform="darwin-arm64" ;;
  x86_64) platform="darwin-x64" ;;
  *) echo "no pinned tokscale for architecture $arch" >&2; exit 1 ;;
esac
field() { plutil -extract "$1" raw -o - "$manifest"; }
asset="$(field "platforms.$platform.asset")"
sha="$(field "platforms.$platform.sha256")"
url="https://github.com/$(field releaseRepo)/releases/download/$(field releaseTag)/$asset"
sha_of() { shasum -a 256 "$1" | cut -d' ' -f1; }
scanner="$out/tokscale-cache/$sha/tokscale"
if [[ ! -f "$scanner" || "$(sha_of "$scanner")" != "$sha" ]]; then
  echo "==> download $url"
  curl -fsSL --retry 2 --connect-timeout 20 --max-time 600 -o "$work/tokscale" "$url"
  actual="$(sha_of "$work/tokscale")"
  [[ "$actual" == "$sha" ]] || { echo "tokscale sha256 mismatch: expected $sha, got $actual" >&2; exit 1; }
  mkdir -p "$(dirname "$scanner")"
  mv "$work/tokscale" "$scanner"
fi

echo "==> $app ($version, build $build)"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/token-monitor"
install -m 755 "$scanner" "$app/Contents/MacOS/tokscale"
cp assets/UPSTREAM_LICENSE "$app/Contents/Resources/UPSTREAM_LICENSE"
cp packaging/TOKSCALE_LICENSE "$app/Contents/Resources/TOKSCALE_LICENSE"
sed -e "s/@APP_NAME@/$APP_NAME/g" -e "s/@BUNDLE_ID@/$BUNDLE_ID/g" \
  -e "s/@VERSION@/$version/g" -e "s/@BUILD@/$build/g" \
  packaging/macos/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist" > /dev/null

iconset="$work/AppIcon.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
  sips -z $size $size packaging/macos/icon.png --out "$iconset/icon_${size}x${size}.png" > /dev/null
  double=$((size * 2))
  sips -z $double $double packaging/macos/icon.png --out "$iconset/icon_${size}x${size}@2x.png" > /dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/AppIcon.icns"

# $1: output file, $2: "sandbox" for the extension.
write_entitlements() {
  plutil -create xml1 "$1"
  [[ "${2:-}" != sandbox ]] || plutil -insert 'com\.apple\.security\.app-sandbox' -bool true "$1"
  plutil -insert 'com\.apple\.security\.application-groups' -json "[\"$app_group\"]" "$1"
}

if [[ $widget == 1 ]]; then
  echo "==> desktop widget"
  derived="$out/widget-build"
  if ! xcodebuild -project native/macos/TokenMonitorWidget.xcodeproj -scheme TokenMonitorWidget \
    -configuration Release -derivedDataPath "$derived" build \
    CODE_SIGNING_ALLOWED=NO ARCHS="$arch" ONLY_ACTIVE_ARCH=YES \
    TOKEN_MONITOR_APP_GROUP="$app_group" \
    TOKEN_MONITOR_WIDGET_BUNDLE_ID="$WIDGET_ID" \
    TOKEN_MONITOR_WIDGET_KIND="$WIDGET_KIND" \
    TOKEN_MONITOR_WIDGET_SCHEMA_VERSION="$WIDGET_SCHEMA_VERSION" \
    TOKEN_MONITOR_WIDGET_UI_VERSION="$WIDGET_UI_VERSION" \
    TOKEN_MONITOR_PACKAGE_VERSION="$version" \
    TOKEN_MONITOR_MARKETING_VERSION="$version" \
    TOKEN_MONITOR_BUNDLE_VERSION="$build" \
    TOKEN_MONITOR_WIDGET_GIT_REVISION="$(git rev-parse --short=12 HEAD 2>/dev/null || echo unknown)" \
    TOKEN_MONITOR_WIDGET_BUILD_TIMESTAMP="$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
    > "$out/widget-build.log" 2>&1; then
    tail -30 "$out/widget-build.log" >&2
    echo "widget build failed: $out/widget-build.log" >&2
    exit 1
  fi
  appex="$app/Contents/PlugIns/TokenMonitorWidget.appex"
  mkdir -p "$app/Contents/PlugIns" "$app/Contents/Frameworks"
  ditto "$derived/Build/Products/Release/TokenMonitorWidget.appex" "$appex"
  [[ -f "$appex/Contents/Resources/brands/claude.svg" ]] || { echo "the widget has no icons" >&2; exit 1; }
  # Asks WidgetKit for new timelines when the snapshot changed.
  swiftc -O -target "$arch-apple-macos14.0" -emit-library -module-name TokenMonitorWidgetReload \
    -Xlinker -install_name -Xlinker "@rpath/$RELOAD_LIBRARY" \
    -o "$app/Contents/Frameworks/$RELOAD_LIBRARY" native/macos/WidgetTimelineReload.swift
  printf '{ "appGroup": "%s" }\n' "$app_group" > "$app/Contents/Resources/token-monitor-rs-widget.json"
  write_entitlements "$work/widget.entitlements" sandbox
  write_entitlements "$work/app.entitlements"
fi

echo "==> codesign ($([[ "$SIGN_IDENTITY" == "-" ]] && echo "ad hoc" || echo "keychain identity"))"
xattr -cr "$app"
# Ad hoc, tokscale keeps the signature (and bytes) of its release build.
if [[ "$SIGN_IDENTITY" != "-" ]]; then
  codesign --force --sign "$SIGN_IDENTITY" "$app/Contents/MacOS/tokscale"
fi
# Inside out; no hardened runtime, which only notarization asks for.
if [[ $widget == 1 ]]; then
  codesign --force --sign "$SIGN_IDENTITY" "$app/Contents/Frameworks/$RELOAD_LIBRARY"
  codesign --force --sign "$SIGN_IDENTITY" --entitlements "$work/widget.entitlements" "$appex"
  codesign --force --sign "$SIGN_IDENTITY" --identifier "$BUNDLE_ID" --entitlements "$work/app.entitlements" "$app"
  for signed in "$appex" "$app"; do
    entitlements="$(codesign -d --entitlements - --xml "$signed" 2> /dev/null)"
    [[ "$entitlements" == *"<string>$app_group</string>"* ]] \
      || { echo "missing App Group entitlement: $signed" >&2; exit 1; }
  done
else
  codesign --force --sign "$SIGN_IDENTITY" --identifier "$BUNDLE_ID" "$app"
fi
codesign --verify --deep --strict "$app"

echo "==> $dmg"
stage="$work/dmg"
mkdir "$stage"
ditto "$app" "$stage/$APP_NAME.app"
ln -s /Applications "$stage/Applications"
hdiutil create -quiet -volname "$APP_NAME" -srcfolder "$stage" -fs HFS+ -format ULFO -ov "$dmg"
hdiutil verify -quiet "$dmg"

echo "Done: $PWD/$dmg ($(du -h "$dmg" | cut -f1 | tr -d ' '))"
