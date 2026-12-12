#!/usr/bin/env bash
# Archive the iOS app, verify the archive, export it and (unless --no-upload) upload it to
# TestFlight. The operator runs this on his Mac; CI never does. docs/testflight.md has the setup.
#
#   scripts/testflight.sh [--no-upload] [--allow-branch] [--dry-run]
#   scripts/testflight.sh build-number          print the build number for HEAD and stop
#
#   --no-upload     stop after the export and its checks; nothing is sent to Apple
#   --allow-branch  allow a HEAD that is not origin/main (the tree must still be clean)
#   --dry-run       print what would happen; run no archive, export or upload
#
# Uploading authenticates with an App Store Connect API key from the environment:
#   ASC_KEY_ID, ASC_ISSUER_ID, ASC_KEY_PATH (the .p8, kept outside the repo, mode 0600).
# This script reads the file PATH only. It never reads, prints or logs the key, the key id or the
# issuer id. Tracing stays off throughout: there is no tracing flag in this file, and it turns it off.
#
# Tests inject NOSTROMO_COMMIT_COUNT (the build number), NOSTROMO_REPO (the git checkout) and
# NOSTROMO_TESTFLIGHT_OUT (where the archive and export go).

set +x
set -u

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="${NOSTROMO_REPO:-$(cd "$HERE/.." && pwd)}"
OUT="${NOSTROMO_TESTFLIGHT_OUT:-$REPO/iOS/build/testflight}"
CHECK=(python3 -I "$HERE/ios_archive_check.py")

die() { echo "testflight: $*" >&2; exit 1; }

# The pure part: the build number is the commit count at HEAD (on main, the number of commits on
# main). It must increase on every upload, so it is never committed.
build_number() {
  local n="${NOSTROMO_COMMIT_COUNT:-}"
  [ -n "$n" ] || n="$(git -C "$REPO" rev-list --count HEAD 2>/dev/null)" || die "cannot count commits in $REPO"
  [[ "$n" =~ ^[1-9][0-9]*$ ]] || die "the commit count is not a positive integer"
  echo "$n"
}

if [ "${1:-}" = "build-number" ]; then
  build_number
  exit 0
fi

upload=1 allow_branch=0 dry=0
for arg in "$@"; do
  case "$arg" in
    --no-upload) upload=0 ;;
    --allow-branch) allow_branch=1 ;;
    --dry-run) dry=1 ;;
    *) die "unknown argument: $arg (see the header of scripts/testflight.sh)" ;;
  esac
done

# Tracked edits only, the same notion of dirty as NostromoBuildDirty (scripts/build-identity.sh).
if [ -n "$(git -C "$REPO" status --porcelain --untracked-files=no 2>/dev/null)" ]; then
  die "the working tree has uncommitted changes; commit or stash them (a TestFlight build must report a clean commit)"
fi
head_sha="$(git -C "$REPO" rev-parse HEAD 2>/dev/null)" || die "not a git checkout"
if [ "$allow_branch" = 0 ]; then
  main_sha="$(git -C "$REPO" rev-parse --verify --quiet origin/main 2>/dev/null)" || die "no origin/main here; fetch it, or pass --allow-branch"
  [ "$head_sha" = "$main_sha" ] || die "HEAD is not origin/main; check out and pull main, or pass --allow-branch"
fi

if [ "$upload" = 1 ]; then
  : "${ASC_KEY_ID:?ASC_KEY_ID is not set (see docs/testflight.md)}"
  : "${ASC_ISSUER_ID:?ASC_ISSUER_ID is not set (see docs/testflight.md)}"
  : "${ASC_KEY_PATH:?ASC_KEY_PATH is not set (see docs/testflight.md)}"
  "${CHECK[@]}" key-file "$ASC_KEY_PATH" || exit 1
fi

build="$(build_number)" || exit 1
archive="$OUT/Nostromo.xcarchive"
export_dir="$OUT/export"
project="$REPO/iOS/Nostromo.xcodeproj"

archive_cmd=(xcodebuild archive -project "$project" -scheme Nostromo -configuration Release
  -destination 'generic/platform=iOS' -archivePath "$archive" -allowProvisioningUpdates
  "CURRENT_PROJECT_VERSION=$build")
export_cmd=(xcodebuild -exportArchive -archivePath "$archive" -exportPath "$export_dir"
  -exportOptionsPlist "$OUT/ExportOptions.export.plist" -allowProvisioningUpdates)

if [ "$dry" = 1 ]; then
  echo "dry run: nothing below is executed"
  echo "commit:       $head_sha"
  echo "build number: $build"
  echo "1. ${archive_cmd[*]}"
  echo "2. verify the archive: clean commit, matching versions, privacy manifests, encryption declaration"
  echo "3. ${export_cmd[*]}"
  echo "4. check aps-environment = production in the exported app"
  if [ "$upload" = 1 ]; then
    echo "5. upload: export again with destination upload, authenticating with the App Store Connect API key from the environment"
  else
    echo "5. no upload (--no-upload)"
  fi
  exit 0
fi

rm -rf "$OUT"
mkdir -p "$OUT" || die "cannot create the output directory"

"${archive_cmd[@]}" || die "the archive failed"

"${CHECK[@]}" archive "$archive" --commit "$head_sha" --build "$build" || die "the archive failed verification; nothing was exported"

"${CHECK[@]}" export-options "$HERE/ExportOptions.plist" "$OUT/ExportOptions.export.plist" export || die "cannot write the export options"
"${export_cmd[@]}" || die "the export failed"

ipa="$(find "$export_dir" -maxdepth 1 -name '*.ipa' | head -n 1)"
[ -n "$ipa" ] || die "the export produced no .ipa"
unpacked="$OUT/ipa"
mkdir -p "$unpacked"
unzip -q "$ipa" -d "$unpacked" || die "cannot unpack the exported .ipa"
app="$(find "$unpacked/Payload" -maxdepth 1 -name '*.app' | head -n 1)"
[ -n "$app" ] || die "the exported .ipa holds no .app"
codesign -d --entitlements :- "$app" 2>/dev/null | "${CHECK[@]}" entitlement || die "the exported app is not signed for the production push environment"

if [ "$upload" = 1 ]; then
  "${CHECK[@]}" export-options "$HERE/ExportOptions.plist" "$OUT/ExportOptions.upload.plist" upload || die "cannot write the upload options"
  xcodebuild -exportArchive -archivePath "$archive" -exportPath "$OUT/upload" \
    -exportOptionsPlist "$OUT/ExportOptions.upload.plist" -allowProvisioningUpdates \
    -authenticationKeyPath "$ASC_KEY_PATH" -authenticationKeyID "$ASC_KEY_ID" \
    -authenticationKeyIssuerID "$ASC_ISSUER_ID" >"$OUT/upload.log" 2>&1 || die "the upload failed; the output is in $OUT/upload.log (not printed here: it can echo credentials)"
  result="uploaded"
else
  result="exported only (--no-upload): $ipa"
fi

summary="$("${CHECK[@]}" summary "$archive")" || exit 1
echo "$result"
echo "$summary" | sed -e 's/^version=/marketing version: /' -e 's/^build=/build number:      /' -e 's/^commit=/commit:            /'
echo "TestFlight builds expire after 90 days: upload a fresh build before then."
