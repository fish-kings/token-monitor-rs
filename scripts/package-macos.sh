#!/bin/bash
# Release build -> "Token Monitor RS.app" -> DMG with an Applications link.
#
#   scripts/package-macos.sh               build, bundle, sign, make the DMG
#   scripts/package-macos.sh --skip-build  reuse target/release/token-monitor
#
# SIGN_IDENTITY picks a codesigning identity; the default "-" is ad-hoc.
# Not notarized, and the desktop widget is not included yet.
set -euo pipefail

APP_NAME="Token Monitor RS"
BUNDLE_ID="com.javis.tokenmonitor.rs"
SIGN_IDENTITY="${SIGN_IDENTITY:--}"

skip_build=0
for arg in "$@"; do
  case "$arg" in
    --skip-build) skip_build=1 ;;
    -h | --help) sed -n '2,9s/^# \{0,1\}//p' "$0"; exit 0 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

[[ "$(uname -s)" == Darwin ]] || { echo "macOS only" >&2; exit 1; }
cd "$(dirname "$0")/.."

if [[ $skip_build == 0 ]]; then
  echo "==> cargo build --release"
  cargo build --release --locked --bin token-monitor
fi
binary="target/release/token-monitor"
[[ -x "$binary" ]] || { echo "missing $binary; run without --skip-build" >&2; exit 1; }

version="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
[[ -n "$version" ]] || { echo "no version in Cargo.toml" >&2; exit 1; }
build="$(git rev-list --count HEAD 2>/dev/null || echo 1)"
arch="$(lipo -archs "$binary" | tr ' ' '-')"

out="target/package"
app="$out/$APP_NAME.app"
dmg="$out/Token-Monitor-RS-$version-$arch.dmg"
mkdir -p "$out"
work="$(mktemp -d "$out/work.XXXXXX")"
trap 'rm -rf "$work"' EXIT

echo "==> $app ($version, build $build)"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/token-monitor"
cp assets/UPSTREAM_LICENSE "$app/Contents/Resources/UPSTREAM_LICENSE"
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

echo "==> codesign (identity: $SIGN_IDENTITY)"
xattr -cr "$app"
codesign --force --sign "$SIGN_IDENTITY" --identifier "$BUNDLE_ID" "$app"
codesign --verify --strict "$app"

echo "==> $dmg"
stage="$work/dmg"
mkdir "$stage"
ditto "$app" "$stage/$APP_NAME.app"
ln -s /Applications "$stage/Applications"
hdiutil create -quiet -volname "$APP_NAME" -srcfolder "$stage" -fs HFS+ -format ULFO -ov "$dmg"
hdiutil verify -quiet "$dmg"

echo "Done: $PWD/$dmg ($(du -h "$dmg" | cut -f1 | tr -d ' '))"
