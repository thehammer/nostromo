#!/usr/bin/env bash
# build-icon.sh — regenerate every icon file from the one source, nostromo-icon.svg.
#
# Writes (repo-relative):
#   macOS/Nostromo/Assets.xcassets/AppIcon.appiconset/  icon_{16,32,64,128,256,512,1024}.png + Contents.json
#   iOS/Nostromo/Assets.xcassets/AppIcon.appiconset/    icon_1024.png (opaque, full-bleed), _dark, _tinted + Contents.json
#   macOS/icon/nostromo-glyph.svg                       one-colour glyph
#   macOS/icon/preview/small-sizes-8x.png               small-size review sheet
#   macOS/icon/icon-manifest.json                       source + output sha256 (checked by tests/ios_policy)
#   macOS/icon/build/                                   variant SVGs and AppIcon.icns (gitignored)
#
# Requires: rsvg-convert (brew install librsvg), iconutil (macOS), python3 (stdlib only).
# Reproducible: a second run changes no byte.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
SVG="$HERE/nostromo-icon.svg"
TOOLS="$HERE/icon_tools.py"
BUILD="$HERE/build"
ICONSET="$BUILD/AppIcon.iconset"
MAC_SET="$REPO/macOS/Nostromo/Assets.xcassets/AppIcon.appiconset"
IOS_SET="$REPO/iOS/Nostromo/Assets.xcassets/AppIcon.appiconset"
GLYPH="$HERE/nostromo-glyph.svg"
PREVIEW="$HERE/preview/small-sizes-8x.png"
MANIFEST="$HERE/icon-manifest.json"

for tool in rsvg-convert iconutil python3; do
    command -v "$tool" >/dev/null 2>&1 || { echo "error: $tool not found (rsvg-convert: brew install librsvg)" >&2; exit 1; }
done
[ -f "$SVG" ] || { echo "error: missing $SVG" >&2; exit 1; }

tools() { python3 -I "$TOOLS" "$@"; }
render() { rsvg-convert -w "$2" -h "$2" "$BUILD/$1.svg" -o "$3"; }   # render <variant> <px> <out.png>

rm -rf "$BUILD"
mkdir -p "$BUILD" "$ICONSET" "$MAC_SET" "$IOS_SET" "$HERE/preview"
tools variants "$SVG" "$BUILD"

# --- Mac: 824/1024 grid; 64 px drops glow+halo; 16 and 32 also use the heavier stroke ---
rm -f "$MAC_SET"/icon_*.png
for px in 1024 512 256 128; do render mac "$px" "$MAC_SET/icon_$px.png"; done
render mac-small 64 "$MAC_SET/icon_64.png"
for px in 32 16; do render mac-tiny "$px" "$MAC_SET/icon_$px.png"; done
cat > "$MAC_SET/Contents.json" <<'JSON'
{
  "images" : [
    { "size":"16x16",   "idiom":"mac", "scale":"1x", "filename":"icon_16.png"   },
    { "size":"16x16",   "idiom":"mac", "scale":"2x", "filename":"icon_32.png"   },
    { "size":"32x32",   "idiom":"mac", "scale":"1x", "filename":"icon_32.png"   },
    { "size":"32x32",   "idiom":"mac", "scale":"2x", "filename":"icon_64.png"   },
    { "size":"128x128", "idiom":"mac", "scale":"1x", "filename":"icon_128.png"  },
    { "size":"128x128", "idiom":"mac", "scale":"2x", "filename":"icon_256.png"  },
    { "size":"256x256", "idiom":"mac", "scale":"1x", "filename":"icon_256.png"  },
    { "size":"256x256", "idiom":"mac", "scale":"2x", "filename":"icon_512.png"  },
    { "size":"512x512", "idiom":"mac", "scale":"1x", "filename":"icon_512.png"  },
    { "size":"512x512", "idiom":"mac", "scale":"2x", "filename":"icon_1024.png" }
  ],
  "info" : { "author":"xcode", "version":1 }
}
JSON

# --- .icns (not committed) from the same renders ---
cp "$MAC_SET/icon_16.png"   "$ICONSET/icon_16x16.png"
cp "$MAC_SET/icon_32.png"   "$ICONSET/icon_16x16@2x.png"
cp "$MAC_SET/icon_32.png"   "$ICONSET/icon_32x32.png"
cp "$MAC_SET/icon_64.png"   "$ICONSET/icon_32x32@2x.png"
cp "$MAC_SET/icon_128.png"  "$ICONSET/icon_128x128.png"
cp "$MAC_SET/icon_256.png"  "$ICONSET/icon_128x128@2x.png"
cp "$MAC_SET/icon_256.png"  "$ICONSET/icon_256x256.png"
cp "$MAC_SET/icon_512.png"  "$ICONSET/icon_256x256@2x.png"
cp "$MAC_SET/icon_512.png"  "$ICONSET/icon_512x512.png"
cp "$MAC_SET/icon_1024.png" "$ICONSET/icon_512x512@2x.png"
iconutil -c icns "$ICONSET" -o "$BUILD/AppIcon.icns"

# --- iOS: light is opaque and full-bleed (alpha stripped); dark and tinted keep alpha ---
rm -f "$IOS_SET"/icon_*.png
render ios-light 1024 "$BUILD/ios-light-rgba.png"
tools strip-alpha "$BUILD/ios-light-rgba.png" "$IOS_SET/icon_1024.png"
render ios-dark   1024 "$IOS_SET/icon_1024_dark.png"
render ios-tinted 1024 "$IOS_SET/icon_1024_tinted.png"
cat > "$IOS_SET/Contents.json" <<'JSON'
{
  "images": [
    {
      "idiom": "universal",
      "platform": "ios",
      "size": "1024x1024",
      "filename": "icon_1024.png"
    },
    {
      "appearances": [
        {
          "appearance": "luminosity",
          "value": "dark"
        }
      ],
      "idiom": "universal",
      "platform": "ios",
      "size": "1024x1024",
      "filename": "icon_1024_dark.png"
    },
    {
      "appearances": [
        {
          "appearance": "luminosity",
          "value": "tinted"
        }
      ],
      "idiom": "universal",
      "platform": "ios",
      "size": "1024x1024",
      "filename": "icon_1024_tinted.png"
    }
  ],
  "info": {
    "author": "xcode",
    "version": 1
  }
}
JSON

# --- glyph, preview, manifest (last: it hashes everything above) ---
tools glyph "$SVG" "$GLYPH"
render ios-light 58 "$BUILD/ios-light-58.png"
render ios-light 87 "$BUILD/ios-light-87.png"
tools preview "$PREVIEW" "$MAC_SET/icon_16.png" "$MAC_SET/icon_32.png" "$MAC_SET/icon_64.png" \
    "$BUILD/ios-light-58.png" "$BUILD/ios-light-87.png"
OUTPUTS=("$MAC_SET"/icon_*.png "$MAC_SET/Contents.json" "$IOS_SET"/icon_*.png "$IOS_SET/Contents.json" "$GLYPH" "$PREVIEW")
tools manifest "$REPO" "$MANIFEST" "$SVG" "$(rsvg-convert --version)" "${OUTPUTS[@]}"

for f in "${OUTPUTS[@]}" "$MANIFEST" "$BUILD/AppIcon.icns"; do echo "→ ${f#"$REPO"/}"; done
echo "done."
