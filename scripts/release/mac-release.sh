#!/usr/bin/env bash
# Build, sign (Developer ID), notarize and staple Nostromo.app, zip it, and render the Homebrew cask.
# The operator runs this on his Mac; CI only ever runs --dry-run. docs/release-mac.md has the setup and
# lists the human-only steps (certificate, notary profile, tap, upload) this script never performs.
#
#   scripts/release/mac-release.sh [--version X.Y.Z] [--previous-zip PATH] [--app PATH]   the real release
#   scripts/release/mac-release.sh --dry-run [--version X.Y.Z] [--app PATH]               print the steps; run none
#   scripts/release/mac-release.sh --check                                                  one OK/FAIL line per precondition
#   (make mac-notarized-release-check and make mac-notarized-release wrap these; ARGS= passes flags through)
#
#   --version      the release version; by default the vX.Y.Z tag at HEAD. A real run requires it to equal that tag
#                (--dry-run accepts any X.Y.Z). The built app's CFBundleShortVersionString must equal it too.
#   --previous-zip the previous release's zip: run check-signing-stability.sh old vs new and stop on a mismatch
#   --app          the app bundle to sign (default: the Release build product; --dry-run reads its Helpers if it exists)
#   --dry-run      print each command (credentials as $NAME, never their values); run no build, signature or upload
#   --check        report preconditions; prints OK/FAIL and never a value; exit 0 only when none is FAIL
#
# Credentials come from the environment and are never committed; this script never prints their values (--dry-run shows
# $NAME). A real run does print the certificate name, because xcodebuild, codesign and spctl echo it:
#   NOSTROMO_DEVELOPER_ID      the Developer ID Application certificate's common name
#   NOSTROMO_NOTARY_PROFILE    a `xcrun notarytool store-credentials` keychain profile name
#   NOSTROMO_GITHUB_REPO       owner/repo that hosts the release (default: parsed from origin)
# Tests inject NOSTROMO_REPO (the git checkout) and NOSTROMO_RELEASE_OUT (where the zip and cask go).
# Tracing stays off throughout.

set +x
set -eo pipefail
set -u

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="${NOSTROMO_REPO:-$(cd "$HERE/../.." && pwd)}"
OUT="${NOSTROMO_RELEASE_OUT:-$REPO/dist/homebrew/out}"
DOCS="docs/release-mac.md"
BINARIES="nostromd nostromo-guard nostromo-mcp-bridge nostromo-activity-hook nostromo-visual-encode nostromo"
DEFAULT_APP="$REPO/macOS/build/Build/Products/Release/Nostromo.app"
ENTITLEMENTS="$REPO/macOS/signing/Nostromo.installed.entitlements"

die() { echo "mac-release: $*" >&2; exit 1; }

version_from_tag() {
  git -C "$REPO" tag --points-at HEAD 2>/dev/null | sed -n 's/^v\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)$/\1/p' | head -n 1
}

github_repo() {
  local r="${NOSTROMO_GITHUB_REPO:-}"
  if [ -z "$r" ]; then
    r="$(git -C "$REPO" remote get-url origin 2>/dev/null | sed -E 's#^(git@github\.com:|https://github\.com/)##; s#\.git$##')" || r=""
  fi
  [[ "$r" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || return 1
  echo "$r"
}

# --check: one line per precondition, never a value.
run_check() {
  local failed=0 names head_sha main_sha n
  ok() { echo "OK   $*"; }
  bad() { echo "FAIL $*"; failed=1; }

  if git -C "$REPO" rev-parse --verify --quiet HEAD >/dev/null 2>&1; then
    git -C "$REPO" fetch --quiet origin main >/dev/null 2>&1 || bad "cannot fetch origin/main (offline?); behind-ness is unknown"
    head_sha="$(git -C "$REPO" rev-parse HEAD)" || head_sha=""
    main_sha="$(git -C "$REPO" rev-parse --verify --quiet origin/main 2>/dev/null)" || main_sha=""
    if [ -z "$main_sha" ]; then
      bad "there is no origin/main here"
    elif [ "$head_sha" = "$main_sha" ]; then
      ok "HEAD is origin/main, up to date"
    else
      bad "HEAD is not origin/main: check out and pull main"
    fi
    names="$(git -C "$REPO" status --porcelain --untracked-files=no 2>/dev/null | cut -c4- | tr '\n' ' ')" || names=""
    if [ -z "$names" ]; then ok "no tracked edits"; else bad "tracked edits in: ${names% }"; fi
    if [ -n "$(version_from_tag)" ]; then ok "a vX.Y.Z tag is at HEAD"; else bad "no vX.Y.Z tag at HEAD: git tag vX.Y.Z"; fi
    if github_repo >/dev/null; then ok "the GitHub owner/repo is known"; else bad "NOSTROMO_GITHUB_REPO is not set and origin is not a GitHub remote"; fi
  else
    bad "$REPO is not a git checkout"
  fi

  for n in NOSTROMO_DEVELOPER_ID NOSTROMO_NOTARY_PROFILE; do
    if [ -n "${!n:-}" ]; then ok "$n is set"; else bad "$n is not set (see $DOCS)"; fi
  done
  if xcrun --find notarytool >/dev/null 2>&1; then ok "xcrun notarytool is present"; else bad "xcrun notarytool is missing (install Xcode command line tools)"; fi
  if [ -x "$HERE/check-signing-stability.sh" ]; then
    ok "check-signing-stability.sh is present"
  else
    echo "NOTE check-signing-stability.sh is not here yet (distribution M3); --previous-zip cannot run it"
  fi
  echo "NOTE the certificate in the keychain and the notary profile's validity cannot be checked offline"
  return "$failed"
}

dry=0 check=0 version="" previous_zip="" app=""
while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) dry=1 ;;
    --check) check=1 ;;
    --version) shift; version="${1:-}" ;;
    --previous-zip) shift; previous_zip="${1:-}" ;;
    --app) shift; app="${1:-}" ;;
    *) die "unknown argument: $1 (see the header of scripts/release/mac-release.sh)" ;;
  esac
  shift
done

if [ "$check" = 1 ]; then
  run_check
  exit $?
fi

app="${app:-$DEFAULT_APP}"
[ -n "$version" ] || version="$(version_from_tag)" || version=""
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "no version: pass --version X.Y.Z or tag HEAD vX.Y.Z"
if [ "$dry" = 0 ]; then
  tag_version="$(version_from_tag)" || tag_version=""
  [ "$version" = "$tag_version" ] || die "--version $version is not the tag at HEAD (${tag_version:+v$tag_version}${tag_version:-none}); release what is tagged"
fi

if [ "$dry" = 0 ]; then
  run_check >/dev/null 2>&1 || { run_check >&2 || :; die "a precondition failed (above); see $DOCS"; }
else
  echo "dry-run: preconditions are not checked (run --check); no command below is executed"
fi

zip="$OUT/Nostromo-$version.zip"
cask="$OUT/nostromo.rb"

# step <display> <cmd...>: show the command (credentials as $NAME), run it unless --dry-run.
step() {
  local shown="$1"; shift
  echo "+ $shown"
  [ "$dry" = 1 ] || "$@" || die "failed: $shown"
}

# Helpers to sign: what the bundle holds, else (no bundle yet, as in --dry-run) the six the build bundles.
helpers=()
if [ -d "$app/Contents/Helpers" ]; then
  for f in "$app"/Contents/Helpers/*; do [ -f "$f" ] && helpers+=("$(basename "$f")"); done
fi
if [ ${#helpers[@]} -eq 0 ]; then
  # shellcheck disable=SC2206
  helpers=($BINARIES)
fi

[ "$dry" = 1 ] || mkdir -p "$OUT" 2>/dev/null || die "cannot create $OUT"

# 2. Build. The helpers must be the `distributed` flavor; the app build bundles them (macOS/scripts/bundle-daemon.sh).
step "NOSTROMO_BUILD_FLAVOR=distributed cargo build --release --bin nostromd --bin nostromo-guard --bin nostromo-mcp-bridge --bin nostromo-activity-hook --bin nostromo-visual-encode --bin nostromo" \
  env NOSTROMO_BUILD_FLAVOR=distributed cargo build --release --manifest-path "$REPO/Cargo.toml" \
  --bin nostromd --bin nostromo-guard --bin nostromo-mcp-bridge --bin nostromo-activity-hook --bin nostromo-visual-encode --bin nostromo
step "xcodebuild -project macOS/Nostromo.xcodeproj -scheme Nostromo -configuration Release CODE_SIGN_IDENTITY=\"\$NOSTROMO_DEVELOPER_ID\" ENABLE_HARDENED_RUNTIME=YES OTHER_CODE_SIGN_FLAGS=--timestamp build" \
  env NOSTROMO_BUNDLE_DAEMON=1 NOSTROMO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO/target}" \
  xcodebuild -project "$REPO/macOS/Nostromo.xcodeproj" -scheme Nostromo -configuration Release \
  -derivedDataPath "$REPO/macOS/build" CODE_SIGN_IDENTITY="${NOSTROMO_DEVELOPER_ID:-}" CODE_SIGN_STYLE=Manual \
  ENABLE_HARDENED_RUNTIME=YES OTHER_CODE_SIGN_FLAGS=--timestamp CODE_SIGNING_ALLOWED=YES build

# The app must say it is the version being released (Info.plist's CFBundleShortVersionString, set in
# macOS/Nostromo/Info.plist before tagging). Read from the built bundle; a --dry-run checks a bundle only if one exists.
app_version() {
  python3 -I -c 'import plistlib,sys; print(plistlib.load(open(sys.argv[1],"rb")).get("CFBundleShortVersionString",""))' \
    "$app/Contents/Info.plist" 2>/dev/null
}
if [ "$dry" = 0 ] || [ -f "$app/Contents/Info.plist" ]; then
  echo "+ check CFBundleShortVersionString of \"$app\" is $version"
  built_version="$(app_version)" || built_version=""
  [ "$built_version" = "$version" ] || die "the built app is version '${built_version:-unreadable}' but the release is $version: set CFBundleShortVersionString in macOS/Nostromo/Info.plist, commit and re-tag"
fi

# 3. Sign inside-out: every helper, then the app. `--timestamp` (a secure timestamp) is required for notarization.
for h in "${helpers[@]}"; do
  step "codesign --force --sign \"\$NOSTROMO_DEVELOPER_ID\" --timestamp --options runtime --identifier $h \"$app/Contents/Helpers/$h\"" \
    codesign --force --sign "${NOSTROMO_DEVELOPER_ID:-}" --timestamp --options runtime --identifier "$h" "$app/Contents/Helpers/$h"
done
step "codesign --force --sign \"\$NOSTROMO_DEVELOPER_ID\" --timestamp --options runtime --entitlements Nostromo.installed.entitlements \"$app\"" \
  codesign --force --sign "${NOSTROMO_DEVELOPER_ID:-}" --timestamp --options runtime --entitlements "$ENTITLEMENTS" "$app"
step "codesign --verify --deep --strict --verbose=2 \"$app\"" \
  codesign --verify --deep --strict --verbose=2 "$app"

# 4. Zip, notarize, staple, re-zip (the stapled ticket must be inside the zip users download), checksum.
submit_zip="$OUT/Nostromo-$version.submit.zip"
step "ditto -c -k --keepParent \"$app\" \"$submit_zip\"" ditto -c -k --keepParent "$app" "$submit_zip"
step "xcrun notarytool submit \"$submit_zip\" --keychain-profile \"\$NOSTROMO_NOTARY_PROFILE\" --wait" \
  xcrun notarytool submit "$submit_zip" --keychain-profile "${NOSTROMO_NOTARY_PROFILE:-}" --wait
step "xcrun stapler staple \"$app\"" xcrun stapler staple "$app"
step "xcrun stapler validate \"$app\"" xcrun stapler validate "$app"
step "spctl -a -vv \"$app\"" spctl -a -vv "$app"
step "rm -f \"$submit_zip\" \"$zip\"" rm -f "$submit_zip" "$zip"
step "ditto -c -k --keepParent \"$app\" \"$zip\"" ditto -c -k --keepParent "$app" "$zip"

# 5. Same designated requirement as the previous release, or stop: a changed requirement breaks the
# Keychain items and TCC grants users already have (distribution M3).
if [ -n "$previous_zip" ]; then
  if [ -x "$HERE/check-signing-stability.sh" ] || [ "$dry" = 1 ]; then
    step "scripts/release/check-signing-stability.sh \"$previous_zip\" \"$zip\"" \
      "$HERE/check-signing-stability.sh" "$previous_zip" "$zip"
  else
    die "--previous-zip given but scripts/release/check-signing-stability.sh is not in this checkout (distribution M3)"
  fi
fi

# 6. The cask.
step "shasum -a 256 \"$zip\"" true
if [ "$dry" = 1 ]; then
  echo "+ render_cask.py --version $version --sha256 <sha256 of the zip> --repo <owner/repo> --out \"$cask\""
else
  sha="$(shasum -a 256 "$zip" | awk '{print $1}')" || die "cannot checksum $zip"
  repo_slug="$(github_repo)" || die "cannot tell the GitHub owner/repo"
  python3 -I "$HERE/render_cask.py" --version "$version" --sha256 "$sha" --repo "$repo_slug" --out "$cask" || die "cannot render the cask"
  echo "sha256 $sha"
fi

# 7. Human-only next steps.
cat <<NEXT

Next, by hand (this script does none of it; $DOCS has the detail):
  1. Create GitHub release v$version and upload $zip
  2. Copy $cask into the tap as Casks/nostromo.rb
  3. Commit and push the tap
  4. On a clean Mac: brew tap, brew install --cask nostromo, open it, spctl -a -vv /Applications/Nostromo.app
NEXT
