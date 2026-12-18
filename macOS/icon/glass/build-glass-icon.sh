#!/usr/bin/env bash
# build-glass-icon.sh — derive the layered glass icon package from the one source, nostromo-icon.svg.
# EXPERIMENT: the package is not wired into either app.
#
# Writes (repo-relative):
#   macOS/icon/glass/NostromoGlass.icon/        icon.json + Assets/*.svg  (Icon Composer package)
#   macOS/icon/preview/glass-appearances.png    six renditions, 8x small sizes, design generation 26 row
#   macOS/icon/glass/glass-manifest.json        source + output sha256 (checked by tests/ios_policy)
#   macOS/icon/build/glass/                     ictool exports and actool output (gitignored)
#
# Requires: python3 (stdlib only) and ictool from Icon Composer ($ICTOOL overrides the path), xcrun actool.
# Reproducible: a second run changes no byte.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ICON="$(cd "$HERE/.." && pwd)"
REPO="$(cd "$ICON/../.." && pwd)"
SVG="$ICON/nostromo-icon.svg"
TOOLS="$ICON/icon_tools.py"
PKG="$HERE/NostromoGlass.icon"
SHEET="$ICON/preview/glass-appearances.png"
MANIFEST="$HERE/glass-manifest.json"
BUILD="$ICON/build/glass"
ICTOOL="${ICTOOL:-/Applications/Xcode.app/Contents/Applications/Icon Composer.app/Contents/Executables/ictool}"

command -v python3 >/dev/null 2>&1 || { echo "error: python3 not found" >&2; exit 1; }
[ -x "$ICTOOL" ] || { echo "error: ictool not found at $ICTOOL (install Xcode 26+ or set ICTOOL)" >&2; exit 1; }
[ -f "$SVG" ] || { echo "error: missing $SVG" >&2; exit 1; }

tools() { python3 -I "$TOOLS" "$@"; }
# export <rendition> <px> <out.png> [generation-args...]
export_png() {
    local rendition="$1" px="$2" out="$3"
    shift 3
    "$ICTOOL" "$PKG" --export-image --output-file "$out" --platform iOS --rendition "$rendition" \
        --width "$px" --height "$px" --scale 1 "$@" > /dev/null
}

rm -rf "$BUILD" "$PKG"
mkdir -p "$BUILD/exports" "$BUILD/actool-ios" "$BUILD/actool-mac" "$ICON/preview"

tools glass-layers "$SVG" "$PKG"

for r in Default Dark ClearLight ClearDark TintedLight TintedDark; do
    export_png "$r" 256 "$BUILD/exports/$r-256.png"
done
for px in 16 32 58 87; do export_png Default "$px" "$BUILD/exports/Default-$px.png"; done
for r in Default TintedDark; do
    export_png "$r" 256 "$BUILD/exports/$r-256-gen26.png" --design-generation 26
done
tools glass-sheet "$SHEET" "$BUILD/exports"

# Compile check. actool also writes the flattened fallbacks; an `error` in its output fails the build.
# actool reads the package by the name AppIcon, so compile a scratch copy (never the shipped catalogs).
mkdir -p "$BUILD/src"
cp -R "$PKG" "$BUILD/src/AppIcon.icon"
check() { # check <log> <actool args...>
    local log="$1"
    shift
    xcrun actool "$@" > "$log" 2>&1 || { cat "$log" >&2; echo "error: actool failed" >&2; exit 1; }
    if grep -qiE 'error' "$log"; then cat "$log" >&2; echo "error: actool reported an error" >&2; exit 1; fi
}
check "$BUILD/actool-ios.log" --compile "$BUILD/actool-ios" --platform iphoneos --target-device iphone \
    --target-device ipad --minimum-deployment-target 17.0 --app-icon AppIcon \
    --output-partial-info-plist "$BUILD/actool-ios.plist" "$BUILD/src/AppIcon.icon"
check "$BUILD/actool-mac.log" --compile "$BUILD/actool-mac" --platform macosx \
    --minimum-deployment-target 14.0 --app-icon AppIcon \
    --output-partial-info-plist "$BUILD/actool-mac.plist" "$BUILD/src/AppIcon.icon"

files=("$PKG/icon.json" "$PKG"/Assets/* "$SHEET")
tools glass-manifest "$REPO" "$MANIFEST" "$SVG" "$("$ICTOOL" --version)" 27 "${files[@]}"

echo "wrote:"
for f in "${files[@]}" "$MANIFEST"; do echo "  ${f#"$REPO"/}"; done
echo "actool compile check passed (iOS 17.0, macOS 14.0)"
