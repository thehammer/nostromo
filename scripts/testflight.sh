#!/usr/bin/env bash
# Archive the iOS app, verify the archive, export it and (unless --no-upload) upload it to
# TestFlight. The operator runs this on his Mac; CI never does. docs/testflight.md has the setup.
#
#   scripts/testflight.sh [--no-upload] [--allow-branch] [--dry-run]
#   scripts/testflight.sh --check [--allow-branch]   say whether a release can go now; runs no archive, export or upload
#   scripts/testflight.sh --since-last   how many iOS/Shared commits on origin/main came after the last upload
#   scripts/testflight.sh build-number   print the build number for HEAD and stop
#   (make testflight-check and make testflight wrap the first two forms)
#
#   --no-upload     stop after the export and its checks; nothing is sent to Apple
#   --allow-branch  allow a HEAD that is not origin/main (the tree must still be clean)
#   --dry-run       print what would happen; run no archive, export or upload
#   --check         one OK/FAIL line per precondition (never a value); exit 0 only when none is FAIL
#   --since-last    read-only: reads ~/.nostromo/testflight/last-upload.json, no network; always exit 0
#
# The archive is signed at archive time (the entitlements are embedded then; an unsigned archive loses them and the
# export is rejected) and exported once with MANUAL signing: an Apple Distribution certificate in the
# login keychain and two App Store provisioning profiles installed on this Mac. Nothing depends on Xcode being
# signed in to an Apple account, and the API key is never used for signing (cloud signing needs an Admin key).
# The signing setup comes from the environment (names only, no secrets):
#   NOSTROMO_DIST_IDENTITY   the certificate's name, e.g. "Apple Distribution: Your Name (TEAMID)"
#   NOSTROMO_PROFILE_APP     the App Store profile's name for the app (com.hammer.nostromo.ios)
#   NOSTROMO_PROFILE_NSE     the App Store profile's name for the notification extension
# Uploading
# sends that .ipa with `xcrun altool --upload-app` (iTMSTransporter if this Xcode's altool cannot upload),
# authenticating with an App Store Connect API key from the environment:
#   ASC_KEY_ID, ASC_ISSUER_ID, ASC_KEY_PATH (the .p8 under its Apple name AuthKey_<ASC_KEY_ID>.p8,
#   kept outside the repo, mode 0600). The key needs only the App Manager role.
# This script reads the key file's PATH only. It never reads, prints or logs the key, the key id or the
# issuer id. Tracing stays off throughout: there is no tracing flag in this file, and it turns it off.
# After a successful upload it records the commit, build number, marketing version and time (no
# credential, no path) in ~/.nostromo/testflight/last-upload.json.
#
# Tests inject NOSTROMO_COMMIT_COUNT (the build number), NOSTROMO_REPO (the git checkout),
# NOSTROMO_TESTFLIGHT_OUT (where the archive and export go) and NOSTROMO_TESTFLIGHT_MIN_FREE_GB
# (the free-disk floor of --check, default 10).

set +x
set -u

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="${NOSTROMO_REPO:-$(cd "$HERE/.." && pwd)}"
OUT="${NOSTROMO_TESTFLIGHT_OUT:-$REPO/iOS/build/testflight}"
CHECK=(python3 -I "$HERE/ios_archive_check.py")
RECORD="${HOME:-/nonexistent}/.nostromo/testflight/last-upload.json"
MIN_FREE_GB="${NOSTROMO_TESTFLIGHT_MIN_FREE_GB:-10}"
DOCS="docs/testflight.md"

die() { echo "testflight: $*" >&2; exit 1; }

# The pure part: the build number is the commit count at HEAD (on main, the number of commits on
# main). It must increase on every upload, so it is never committed.
build_number() {
  local n="${NOSTROMO_COMMIT_COUNT:-}"
  [ -n "$n" ] || n="$(git -C "$REPO" rev-list --count HEAD 2>/dev/null)" || die "cannot count commits in $REPO"
  [[ "$n" =~ ^[1-9][0-9]*$ ]] || die "the commit count is not a positive integer"
  echo "$n"
}

# Offline: which tool this Xcode can upload with. Prints altool or iTMSTransporter; fails when neither can.
upload_tool() {
  if xcrun altool --help 2>&1 | grep -q -e '--upload-app'; then
    echo altool
  elif xcrun --find iTMSTransporter >/dev/null 2>&1; then
    echo iTMSTransporter
  else
    return 1
  fi
}

no_upload_tool_message="this Xcode has neither 'xcrun altool --upload-app' nor 'xcrun iTMSTransporter'; nothing was built (see $DOCS)"

# --check: one line per precondition, never a value. Runs no archive, export or upload.
run_check() {
  local failed=0 line n behind names tool
  ok() { echo "OK   $*"; }
  bad() { echo "FAIL $*"; failed=1; }

  if git -C "$REPO" rev-parse --verify --quiet HEAD >/dev/null 2>&1; then
    git -C "$REPO" fetch --quiet origin main >/dev/null 2>&1 || bad "cannot fetch origin/main (offline?); behind-ness is unknown"
    local head_sha main_sha
    head_sha="$(git -C "$REPO" rev-parse HEAD)"
    main_sha="$(git -C "$REPO" rev-parse --verify --quiet origin/main 2>/dev/null)"
    if [ -z "$main_sha" ]; then
      bad "there is no origin/main here"
    elif [ "$head_sha" = "$main_sha" ]; then
      ok "HEAD is origin/main, up to date"
    elif [ "$allow_branch" = 1 ]; then
      ok "HEAD is not origin/main (--allow-branch)"
    else
      behind="$(git -C "$REPO" rev-list --count HEAD..origin/main 2>/dev/null)"
      if [ "${behind:-0}" -gt 0 ]; then
        bad "HEAD is $behind commit(s) behind origin/main: git pull"
      else
        bad "HEAD is not origin/main: check out main, or pass --allow-branch"
      fi
    fi
    names="$(git -C "$REPO" status --porcelain --untracked-files=no 2>/dev/null | cut -c4- | tr '\n' ' ')"
    if [ -z "$names" ]; then
      ok "no tracked edits"
    else
      bad "tracked edits in: ${names% }; set them aside with git stash (git stash pop afterwards)"
    fi
  else
    bad "$REPO is not a git checkout"
  fi

  for n in ASC_KEY_ID ASC_ISSUER_ID ASC_KEY_PATH; do
    if [ -n "${!n:-}" ]; then ok "$n is set"; else bad "$n is not set (see $DOCS)"; fi
  done
  if [ -n "${ASC_KEY_ID:-}" ] && [ -n "${ASC_KEY_PATH:-}" ]; then
    if line="$("${CHECK[@]}" key-file "$ASC_KEY_PATH" "$ASC_KEY_ID" 2>&1)"; then
      ok "key file is present, mode 0600 or tighter, under its Apple filename"
    else
      while IFS= read -r n; do bad "key file: ${n#ios_archive_check: }"; done <<<"$line"
    fi
  else
    bad "key file not checked: ASC_KEY_ID and ASC_KEY_PATH are both needed"
  fi

  for n in NOSTROMO_DIST_IDENTITY NOSTROMO_PROFILE_APP NOSTROMO_PROFILE_NSE; do
    if [ -n "${!n:-}" ]; then ok "$n is set"; else bad "$n is not set (see $DOCS)"; fi
  done
  if [ -n "${NOSTROMO_DIST_IDENTITY:-}" ]; then
    if security find-identity -v -p codesigning 2>/dev/null | grep -qF -- "\"$NOSTROMO_DIST_IDENTITY\""; then
      ok "the distribution certificate is in the keychain with its private key"
    else
      bad "no valid code-signing identity named as NOSTROMO_DIST_IDENTITY in the keychain (security find-identity -v -p codesigning)"
    fi
  fi
  for n in NOSTROMO_PROFILE_APP NOSTROMO_PROFILE_NSE; do
    if [ -n "${!n:-}" ]; then
      if "${CHECK[@]}" profile-installed "${!n}" >/dev/null 2>&1; then
        ok "$n: that provisioning profile is installed and not expired"
      else
        bad "$n: no installed, unexpired provisioning profile has that name (double-click the downloaded .mobileprovision)"
      fi
    fi
  done

  if tool="$(upload_tool)"; then
    ok "upload tool: $tool"
  else
    bad "$no_upload_tool_message"
  fi

  if line="$("${CHECK[@]}" disk-free "$REPO" "$MIN_FREE_GB" 2>&1)"; then
    ok "free disk space is above the ${MIN_FREE_GB} GB floor (an archive needs several GB)"
  else
    bad "${line#ios_archive_check: }"
  fi

  echo "NOTE signing uses the keychain certificate and the installed profiles only; Xcode's Apple account is not used"
  return "$failed"
}

# --since-last: read-only, no network. Always succeeds.
run_since_last() {
  local rec commit build version when n
  if ! rec="$("${CHECK[@]}" record-read "$RECORD" 2>/dev/null)"; then
    echo "no upload recorded yet (nothing at ~/.nostromo/testflight/last-upload.json): the first release has no baseline"
    return 0
  fi
  commit="$(sed -n 's/^commit=//p' <<<"$rec")" build="$(sed -n 's/^build=//p' <<<"$rec")"
  version="$(sed -n 's/^version=//p' <<<"$rec")" when="$(sed -n 's/^time=//p' <<<"$rec")"
  echo "last upload: build $build, version $version, commit ${commit:0:12}, $when"
  if ! git -C "$REPO" rev-parse --verify --quiet "${commit}^{commit}" >/dev/null 2>&1 \
     || ! git -C "$REPO" rev-parse --verify --quiet origin/main >/dev/null 2>&1; then
    echo "cannot compare: that commit or origin/main is not in this checkout (git fetch, then try again)"
    return 0
  fi
  n="$(git -C "$REPO" rev-list --count "$commit..origin/main" -- iOS Shared 2>/dev/null)"
  echo "$n commit(s) on origin/main since then touched iOS/ or Shared/ (the paths the iOS app is built from; as of the last fetch)"
  git -C "$REPO" log --format='  %h %s' -n 10 "$commit..origin/main" -- iOS Shared 2>/dev/null
  return 0
}

if [ "${1:-}" = "build-number" ]; then
  build_number
  exit 0
fi

upload=1 allow_branch=0 dry=0 check=0 since_last=0
for arg in "$@"; do
  case "$arg" in
    --no-upload) upload=0 ;;
    --allow-branch) allow_branch=1 ;;
    --dry-run) dry=1 ;;
    --check) check=1 ;;
    --since-last) since_last=1 ;;
    *) die "unknown argument: $arg (see the header of scripts/testflight.sh)" ;;
  esac
done

if [ "$since_last" = 1 ]; then
  run_since_last
  exit 0
fi
if [ "$check" = 1 ]; then
  run_check
  exit $?
fi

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
  "${CHECK[@]}" key-file "$ASC_KEY_PATH" "$ASC_KEY_ID" || exit 1
fi

if [ "$dry" = 0 ]; then
  : "${NOSTROMO_DIST_IDENTITY:?NOSTROMO_DIST_IDENTITY is not set (see docs/testflight.md)}"
  : "${NOSTROMO_PROFILE_APP:?NOSTROMO_PROFILE_APP is not set (see docs/testflight.md)}"
  : "${NOSTROMO_PROFILE_NSE:?NOSTROMO_PROFILE_NSE is not set (see docs/testflight.md)}"
fi

build="$(build_number)" || exit 1
archive="$OUT/Nostromo.xcarchive"
export_dir="$OUT/export"
project="$REPO/iOS/Nostromo.xcodeproj"

# Each target picks its own profile: the specifier expands NOSTROMO_PROFILE_FOR_<target name> (set just below).
team_id="$(python3 -I -c 'import plistlib,sys; print(plistlib.load(open(sys.argv[1], "rb")).get("teamID", ""))' "$HERE/ExportOptions.plist" 2>/dev/null)"
[ -n "$team_id" ] || die "cannot read the team id from scripts/ExportOptions.plist"
archive_cmd=(xcodebuild archive -project "$project" -scheme Nostromo -configuration Release
  -destination 'generic/platform=iOS' -archivePath "$archive"
  "CURRENT_PROJECT_VERSION=$build" CODE_SIGN_STYLE=Manual "CODE_SIGN_IDENTITY=${NOSTROMO_DIST_IDENTITY:-}"
  "DEVELOPMENT_TEAM=$team_id" 'PROVISIONING_PROFILE_SPECIFIER=$(NOSTROMO_PROFILE_FOR_$(TARGET_NAME))'
  "NOSTROMO_PROFILE_FOR_Nostromo=${NOSTROMO_PROFILE_APP:-}"
  "NOSTROMO_PROFILE_FOR_NostromoNotificationService=${NOSTROMO_PROFILE_NSE:-}")
export_cmd=(xcodebuild -exportArchive -archivePath "$archive" -exportPath "$export_dir"
  -exportOptionsPlist "$OUT/ExportOptions.export.plist")

if [ "$dry" = 1 ]; then
  echo "dry run: nothing below is executed"
  echo "commit:       $head_sha"
  echo "build number: $build"
  echo "1. ${archive_cmd[*]}"
  echo "2. verify the archive: clean commit, matching versions, privacy manifests, encryption declaration"
  echo "3. ${export_cmd[*]} (manual signing: the certificate and profiles named in NOSTROMO_DIST_IDENTITY, NOSTROMO_PROFILE_APP, NOSTROMO_PROFILE_NSE)"
  echo "4. check aps-environment = production in the exported app"
  if [ "$upload" = 1 ]; then
    echo "5. upload the exported .ipa with xcrun altool --upload-app (xcrun iTMSTransporter if this Xcode's altool cannot upload), authenticating with the App Store Connect API key from the environment; then record the upload in ~/.nostromo/testflight/last-upload.json"
  else
    echo "5. no upload (--no-upload)"
  fi
  exit 0
fi

# Before ten minutes of archive: can this Xcode upload at all?
tool=""
if [ "$upload" = 1 ]; then
  tool="$(upload_tool)" || die "$no_upload_tool_message"
fi

rm -rf "$OUT"
mkdir -p "$OUT" || die "cannot create the output directory"

"${archive_cmd[@]}" || die "the archive failed"

"${CHECK[@]}" archive "$archive" --commit "$head_sha" --build "$build" || die "the archive failed verification; nothing was exported"

"${CHECK[@]}" export-options "$HERE/ExportOptions.plist" "$OUT/ExportOptions.export.plist" export "$NOSTROMO_DIST_IDENTITY" "$NOSTROMO_PROFILE_APP" "$NOSTROMO_PROFILE_NSE" || die "cannot write the export options"
"${export_cmd[@]}" || die "the export failed"

ipa="$(find "$export_dir" -maxdepth 1 -name '*.ipa' | head -n 1)"
[ -n "$ipa" ] || die "the export produced no .ipa"
unpacked="$OUT/ipa"
mkdir -p "$unpacked"
unzip -q "$ipa" -d "$unpacked" || die "cannot unpack the exported .ipa"
app="$(find "$unpacked/Payload" -maxdepth 1 -name '*.app' | head -n 1)"
[ -n "$app" ] || die "the exported .ipa holds no .app"
codesign -d --entitlements :- "$app" 2>/dev/null | "${CHECK[@]}" entitlement || die "the exported app is not signed for the production push environment and the shared app group"
# Re-check after the export that both bundles carry their entitlements (the extension too).
appex="$(find "$app/PlugIns" -maxdepth 1 -name '*.appex' 2>/dev/null | head -n 1)"
[ -n "$appex" ] || die "the exported app holds no notification extension"
codesign -d --entitlements :- "$appex" 2>/dev/null | "${CHECK[@]}" entitlement --no-push || die "the exported notification extension lacks the shared app group entitlement"

summary="$("${CHECK[@]}" summary "$archive")" || exit 1

if [ "$upload" = 1 ]; then
  # altool finds the key as AuthKey_<key id>.p8 in API_PRIVATE_KEYS_DIR: set for that one command only.
  # The key id and issuer are on its command line (visible to other local users through ps for the
  # duration of the upload; docs/testflight.md says so). Its output can echo credentials: log only.
  keys_dir="$(dirname "$ASC_KEY_PATH")"
  fail="the upload failed; the output is in $OUT/upload.log (not printed here: it can echo credentials)"
  if [ "$tool" = altool ]; then
    API_PRIVATE_KEYS_DIR="$keys_dir" xcrun altool --upload-app -f "$ipa" -t ios \
      --apiKey "$ASC_KEY_ID" --apiIssuer "$ASC_ISSUER_ID" >"$OUT/upload.log" 2>&1 || die "$fail"
  else
    API_PRIVATE_KEYS_DIR="$keys_dir" xcrun iTMSTransporter -m upload -assetFile "$ipa" \
      -apiKey "$ASC_KEY_ID" -apiIssuer "$ASC_ISSUER_ID" >"$OUT/upload.log" 2>&1 || die "$fail"
  fi
  result="uploaded"
  marketing="$(sed -n 's/^version=//p' <<<"$summary")"
  "${CHECK[@]}" record "$RECORD" "$head_sha" "$build" "$marketing" \
    || echo "testflight: the upload succeeded but the upload record could not be written (--since-last will not see it)" >&2
else
  result="exported only (--no-upload): $ipa"
fi

echo "$result"
echo "$summary" | sed -e 's/^version=/marketing version: /' -e 's/^build=/build number:      /' -e 's/^commit=/commit:            /'
echo "TestFlight builds expire after 90 days: upload a fresh build before then."
