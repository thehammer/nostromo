#!/usr/bin/env bash
# Xcode "Bundle daemon" Run Script phase: put the daemon and its helpers inside Nostromo.app.
#
# Runs only when NOSTROMO_BUNDLE_DAEMON=1 (the distributed build: M4's release job and CI's bundle check).
# A from-source build (`make mac`, `make mac-install`, a plain Debug or Release build) leaves the variable
# unset and this script does nothing, so it needs no prebuilt binaries and the app carries no daemon or helper. (The launch agent plist is copied by an
# unconditional Copy Files phase; it is inert without the helper, and only the distributed app registers it.)
#
# It copies prebuilt binaries from $NOSTROMO_TARGET_DIR/release/ (default: <repo>/target, or CARGO_TARGET_DIR
# like the Makefile) into Contents/Helpers/, signs each with the app's identity (ad hoc when there is none)
# and the identifier the Makefile gives it, hardened runtime on, then marks the app's Info.plist
# NostromoBuildFlavor=distributed so the first-run window shows.
#
# The binaries must have been built with NOSTROMO_BUILD_FLAVOR=distributed; the script checks.

set -eu

[ "${NOSTROMO_BUNDLE_DAEMON:-}" = "1" ] || { echo "bundle-daemon: skipped (NOSTROMO_BUNDLE_DAEMON is not 1)"; exit 0; }

BINARIES="nostromd nostromo-guard nostromo-mcp-bridge nostromo-activity-hook nostromo-visual-encode nostromo"
root="${SRCROOT:?run from the Xcode build phase}/.."
target="${NOSTROMO_TARGET_DIR:-${CARGO_TARGET_DIR:-$root/target}}"
app="${TARGET_BUILD_DIR:?}/${FULL_PRODUCT_NAME:?}"
helpers="$app/Contents/Helpers"

missing=""
for b in $BINARIES; do
  [ -x "$target/release/$b" ] || missing="$missing $b"
done
if [ -n "$missing" ]; then
  echo "error: bundle-daemon: missing in $target/release:$missing. Run: NOSTROMO_BUILD_FLAVOR=distributed cargo build --release --bin nostromd --bin nostromo-guard --bin nostromo-mcp-bridge --bin nostromo-activity-hook --bin nostromo-visual-encode --bin nostromo" >&2
  exit 1
fi

flavor="$("$target/release/nostromd" --version | awk '{print $NF}')"
if [ "$flavor" != "distributed" ]; then
  echo "error: bundle-daemon: $target/release/nostromd reports flavor '$flavor'; rebuild it with NOSTROMO_BUILD_FLAVOR=distributed" >&2
  exit 1
fi

identity="${EXPANDED_CODE_SIGN_IDENTITY:-${CODE_SIGN_IDENTITY:--}}"
[ -n "$identity" ] || identity="-"
timestamp="--timestamp=none"
[ "$identity" = "-" ] || timestamp="--timestamp"

rm -rf "$helpers"
mkdir -p "$helpers"
for b in $BINARIES; do
  cp "$target/release/$b" "$helpers/$b"
  codesign --force -s "$identity" $timestamp -o runtime --identifier "$b" "$helpers/$b"
done

/usr/libexec/PlistBuddy -c "Delete :NostromoBuildFlavor" "$app/Contents/Info.plist" 2>/dev/null || true
/usr/libexec/PlistBuddy -c "Add :NostromoBuildFlavor string distributed" "$app/Contents/Info.plist"
echo "bundle-daemon: $BINARIES -> $helpers"
