#!/usr/bin/env bash
# build-icon.sh — regenerate every icon file from the one source, nostromo-icon.svg.
#
# Writes (repo-relative):
#   iOS/Nostromo/AppIcon.icon/                   layered Icon Composer package (icon.json + Assets/*.svg: frame,
#                                                reticle, four star layers, nebula glow; four groups, the format's limit)
#   macOS/Nostromo/AppIcon.icon/                 byte-identical copy (each app builds from its own directory)
#   macOS/icon/nostromo-glyph.svg                one-colour glyph (brackets and reticle)
#   macOS/icon/preview/glass-appearances.png     review sheet: six renditions, small sizes, generation 26, real fallbacks
#   macOS/icon/icon-manifest.json                source + output sha256 (checked by tests/ios_policy)
#   macOS/icon/build/                            ictool exports, actool output, scratch (gitignored)
#
# It also compile-checks the package with actool (iOS 17.0, macOS 14.0) and fails on any error or warning, or
# if the flattened fallbacks lose the mark. Never commit an Assets.car.
#
# Requires: python3 (stdlib only), xcrun actool and assetutil, iconutil, and ictool from Icon Composer
# ($ICTOOL overrides the path). Reproducible: a second run changes no byte.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
SVG="$HERE/nostromo-icon.svg"
TOOLS="$HERE/icon_tools.py"
BUILD="$HERE/build"
IOS_PKG="$REPO/iOS/Nostromo/AppIcon.icon"
MAC_PKG="$REPO/macOS/Nostromo/AppIcon.icon"
GLYPH="$HERE/nostromo-glyph.svg"
SHEET="$HERE/preview/glass-appearances.png"
MANIFEST="$HERE/icon-manifest.json"
ICTOOL="${ICTOOL:-/Applications/Xcode.app/Contents/Applications/Icon Composer.app/Contents/Executables/ictool}"
GENERATION=27

command -v python3 >/dev/null 2>&1 || { echo "error: python3 not found" >&2; exit 1; }
command -v iconutil >/dev/null 2>&1 || { echo "error: iconutil not found (macOS)" >&2; exit 1; }
xcrun --find actool >/dev/null 2>&1 || { echo "error: xcrun actool not found (install Xcode)" >&2; exit 1; }
xcrun --find assetutil >/dev/null 2>&1 || { echo "error: xcrun assetutil not found (install Xcode)" >&2; exit 1; }
[ -x "$ICTOOL" ] || { echo "error: ictool not found at $ICTOOL (install Xcode 26+ or set ICTOOL)" >&2; exit 1; }
[ -f "$SVG" ] || { echo "error: missing $SVG" >&2; exit 1; }

tools() { python3 -I "$TOOLS" "$@"; }
# export <rendition> <px> <out.png> [generation-args...]
export_png() {
    local rendition="$1" px="$2" out="$3"
    shift 3
    "$ICTOOL" "$BUILD/AppIcon.icon" --export-image --output-file "$out" --platform iOS --rendition "$rendition" \
        --width "$px" --height "$px" --scale 1 "$@" > /dev/null
}

rm -rf "$BUILD"
mkdir -p "$BUILD/exports" "$BUILD/actool-ios" "$BUILD/actool-mac" "$HERE/preview"

# --- the package, and one identical copy per app ---
tools glass-layers "$SVG" "$BUILD/AppIcon.icon"
for dst in "$IOS_PKG" "$MAC_PKG"; do
    rm -rf "$dst"
    cp -R "$BUILD/AppIcon.icon" "$dst"
done
tools glyph "$SVG" "$GLYPH"

# --- ictool exports ---
for r in Default Dark ClearLight ClearDark TintedLight TintedDark; do
    export_png "$r" 256 "$BUILD/exports/$r-256.png"
done
for px in 16 32 58 87; do export_png Default "$px" "$BUILD/exports/Default-$px.png"; done
for r in Default TintedDark; do
    export_png "$r" 256 "$BUILD/exports/$r-256-gen26.png" --design-generation 26
done

# --- compile check: what Xcode compiles (each app's catalog plus its package) ---
mkdir -p "$BUILD/src-ios" "$BUILD/src-mac"
cp -R "$REPO/iOS/Nostromo/Assets.xcassets" "$IOS_PKG" "$BUILD/src-ios/"
cp -R "$REPO/macOS/Nostromo/Assets.xcassets" "$MAC_PKG" "$BUILD/src-mac/"
check() { # check <log> <actool args...>
    local log="$1"
    shift
    xcrun actool "$@" --warnings --notices --errors > "$log" 2>&1 || { cat "$log" >&2; echo "error: actool failed" >&2; exit 1; }
    if grep -qiE 'error|warning|notice' "$log"; then cat "$log" >&2; echo "error: actool reported an error, warning or notice" >&2; exit 1; fi
}
check "$BUILD/actool-ios.log" --compile "$BUILD/actool-ios" --platform iphoneos --target-device iphone \
    --target-device ipad --minimum-deployment-target 17.0 --app-icon AppIcon \
    --output-partial-info-plist "$BUILD/actool-ios.plist" "$BUILD/src-ios/Assets.xcassets" "$BUILD/src-ios/AppIcon.icon"
check "$BUILD/actool-mac.log" --compile "$BUILD/actool-mac" --platform macosx \
    --minimum-deployment-target 14.0 --app-icon AppIcon \
    --output-partial-info-plist "$BUILD/actool-mac.plist" "$BUILD/src-mac/Assets.xcassets" "$BUILD/src-mac/AppIcon.icon"
xcrun assetutil -I "$BUILD/actool-ios/Assets.car" > "$BUILD/actool-ios-car.json"
xcrun assetutil -I "$BUILD/actool-mac/Assets.car" > "$BUILD/actool-mac-car.json"
iconutil -c iconset "$BUILD/actool-mac/AppIcon.icns" -o "$BUILD/fallback-mac.iconset"
tools fallback-check "$BUILD"

# --- sheet and manifest (last: it hashes everything above) ---
tools glass-sheet "$SHEET" "$BUILD"
files=("$IOS_PKG/icon.json" "$IOS_PKG"/Assets/* "$MAC_PKG/icon.json" "$MAC_PKG"/Assets/* "$GLYPH" "$SHEET")
tools manifest "$REPO" "$MANIFEST" "$SVG" "$("$ICTOOL" --version)" "$(xcrun actool --version --output-format xml1 | python3 -I -c '
import json, plistlib, sys
print(json.dumps(plistlib.loads(sys.stdin.buffer.read())))')" "$GENERATION" "${files[@]}"

for f in "${files[@]}" "$MANIFEST"; do echo "→ ${f#"$REPO"/}"; done
echo "actool compile check passed (iOS 17.0, macOS 14.0)"
echo "done."
