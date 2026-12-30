#!/usr/bin/env bash
# Archive the iOS app (or, with --platform tvos, the Apple TV app), verify the archive, export it and
# (unless --no-upload) upload it to TestFlight. The operator runs this on his Mac; CI never does. docs/testflight.md has the setup.
#
#   scripts/testflight.sh [--platform ios|tvos] [--no-upload] [--allow-branch] [--dry-run]
#   scripts/testflight.sh --check [--allow-branch]   say whether a release can go now; runs no archive, export or upload
#   scripts/testflight.sh --since-last   how many iOS/Shared commits on origin/main came after the last upload
#   scripts/testflight.sh build-number   print the build number for HEAD and stop
#   (make testflight-check and make testflight wrap the first two forms; the -tv
#   targets are the same for --platform tvos)
#
#   --platform      ios (default: iPhone and iPad) or tvos (Apple TV); applies to --check and --since-last too
#   --no-upload     stop after the export and its checks; nothing is sent to Apple
#   --allow-branch  allow a HEAD that is not origin/main (the tree must still be clean)
#   --dry-run       print what would happen; run no archive, export or upload
#   --check         one OK/FAIL line per precondition (never a value); exit 0 only when none is FAIL
#   --since-last    read-only: reads ~/.nostromo/testflight/last-upload.json, no network; always exit 0
#
# The archive is signed at archive time (the entitlements are embedded then; an unsigned archive loses them and the
# export is rejected) and exported once with MANUAL signing: an Apple Distribution certificate in the
# login keychain and App Store provisioning profiles installed on this Mac. Nothing depends on Xcode being
# signed in to an Apple account, and the API key is never used for signing (cloud signing needs an Admin key).
# The signing setup comes from the environment (names only, no secrets):
#   NOSTROMO_DIST_IDENTITY   the certificate's name, e.g. "Apple Distribution: Your Name (TEAMID)"
#   NOSTROMO_PROFILE_APP     the App Store profile's name for the app (com.hammer.nostromo.ios)
#   NOSTROMO_PROFILE_NSE     the App Store profile's name for the notification extension
#   NOSTROMO_PROFILE_TV      --platform tvos only, instead of the two above: the tvOS App Store profile's name
# The watch app is LEFT OUT of the iOS upload unless these are set: the script then archives a temporary copy of
# HEAD (scripts/ios_without_watch.py) whose project does not build or embed it; the committed project is untouched.
#   NOSTROMO_PROFILE_WATCH          the watch app's App Store profile (com.hammer.nostromo.ios.watchkitapp)
#   NOSTROMO_PROFILE_WATCH_WIDGETS  its widgets' profile (...watchkitapp.widgets); needed, together with the one
#                                   above, only when the project has a NostromoWatchWidgets target
# Uploading sends that .ipa with `xcrun altool --upload-app` (iTMSTransporter if this Xcode's altool cannot upload),
# authenticating with an App Store Connect API key from the environment:
#   ASC_KEY_ID, ASC_ISSUER_ID, ASC_KEY_PATH (the .p8 under its Apple name AuthKey_<ASC_KEY_ID>.p8,
#   kept outside the repo, mode 0600). The key needs only the App Manager role.
# This script reads the key file's PATH only. It never reads, prints or logs the key, the key id or the
# issuer id. Tracing stays off throughout: there is no tracing flag in this file, and it turns it off.
# After a successful upload it records the commit, build number, marketing version and time (no
# credential, no path), per platform, in ~/.nostromo/testflight/last-upload.json.
#
# Tests inject NOSTROMO_COMMIT_COUNT (the build number), NOSTROMO_REPO (the git checkout),
# NOSTROMO_TESTFLIGHT_OUT (where the archive and export go; iOS/build/testflight, -tv for tvOS) and NOSTROMO_TESTFLIGHT_MIN_FREE_GB
# (the free-disk floor of --check, default 10).

set +x
set -u

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="${NOSTROMO_REPO:-$(cd "$HERE/.." && pwd)}"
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

  if [ "$platform" = ios ]; then
    if [ -n "$watch_missing" ]; then
      bad "$watch_missing is not set: set both watch profile variables, or neither to leave the watch app out (see $DOCS)"
    else
      ok "$watch_line"
    fi
  fi

  for n in NOSTROMO_DIST_IDENTITY "${profile_vars[@]}"; do
    if [ -n "${!n:-}" ]; then ok "$n is set"; else bad "$n is not set (see $DOCS)"; fi
  done
  if [ -n "${NOSTROMO_DIST_IDENTITY:-}" ]; then
    if security find-identity -v -p codesigning 2>/dev/null | grep -qF -- "\"$NOSTROMO_DIST_IDENTITY\""; then
      ok "the distribution certificate is in the keychain with its private key"
    else
      bad "no valid code-signing identity named as NOSTROMO_DIST_IDENTITY in the keychain (security find-identity -v -p codesigning)"
    fi
  fi
  # A tvOS profile must also be for tvOS and this bundle id: the iOS app's profile shares the id.
  local profile_args=() kind=""
  if [ "$platform" = tvos ]; then
    profile_args=(--tvos "$HERE/ExportOptions.plist")
    kind=" for the tvOS app"
  fi
  for n in "${profile_vars[@]}"; do
    if [ -n "${!n:-}" ]; then
      if "${CHECK[@]}" profile-installed "${!n}" ${profile_args[@]+"${profile_args[@]}"} >/dev/null 2>&1; then
        ok "$n: that provisioning profile is installed and not expired$kind"
      else
        bad "$n: no installed, unexpired provisioning profile$kind has that name (double-click the downloaded .mobileprovision)"
      fi
    fi
  done

  if [ "$platform" = tvos ]; then
    if xcodebuild -showsdks 2>/dev/null | grep -q -e '-sdk appletvos'; then
      ok "the tvOS SDK is installed"
    else
      bad "xcodebuild -showsdks lists no appletvos SDK: add the tvOS platform in Xcode (Settings, Components)"
    fi
  fi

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
  if ! rec="$("${CHECK[@]}" record-read "$RECORD" "$platform" 2>/dev/null)"; then
    if [ "$platform" = tvos ]; then
      echo "no tvOS upload recorded yet (none in ~/.nostromo/testflight/last-upload.json): the first tvOS release has no baseline"
    else
      echo "no upload recorded yet (nothing at ~/.nostromo/testflight/last-upload.json): the first release has no baseline"
    fi
    return 0
  fi
  commit="$(sed -n 's/^commit=//p' <<<"$rec")" build="$(sed -n 's/^build=//p' <<<"$rec")"
  version="$(sed -n 's/^version=//p' <<<"$rec")" when="$(sed -n 's/^time=//p' <<<"$rec")"
  echo "last ${label}upload: build $build, version $version, commit ${commit:0:12}, $when"
  if ! git -C "$REPO" rev-parse --verify --quiet "${commit}^{commit}" >/dev/null 2>&1 \
     || ! git -C "$REPO" rev-parse --verify --quiet origin/main >/dev/null 2>&1; then
    echo "cannot compare: that commit or origin/main is not in this checkout (git fetch, then try again)"
    return 0
  fi
  n="$(git -C "$REPO" rev-list --count "$commit..origin/main" -- "${source_paths[@]}" 2>/dev/null)"
  echo "$n commit(s) on origin/main since then touched $source_names (the paths the $app_name is built from; as of the last fetch)"
  git -C "$REPO" log --format='  %h %s' -n 10 "$commit..origin/main" -- "${source_paths[@]}" 2>/dev/null
  return 0
}

if [ "${1:-}" = "build-number" ]; then
  build_number
  exit 0
fi

upload=1 allow_branch=0 dry=0 check=0 since_last=0 platform=ios
while [ $# -gt 0 ]; do
  case "$1" in
    --platform)
      case "${2:-}" in
        ios | tvos) platform="$2" ;;
        *) die "--platform takes ios or tvos" ;;
      esac
      shift
      ;;
    --no-upload) upload=0 ;;
    --allow-branch) allow_branch=1 ;;
    --dry-run) dry=1 ;;
    --check) check=1 ;;
    --since-last) since_last=1 ;;
    *) die "unknown argument: $1 (see the header of scripts/testflight.sh)" ;;
  esac
  shift
done

# What differs between the two apps. Each entry of `targets` is <Xcode target>:<variable naming its profile>.
if [ "$platform" = tvos ]; then
  label="tvOS " app_name="tvOS app" out_name=testflight-tv
  scheme=NostromoTV destination='generic/platform=tvOS' upload_type=appletvos
  targets=(NostromoTV:NOSTROMO_PROFILE_TV)
  source_paths=(iOS/NostromoTV iOS/Nostromo.xcodeproj iOS/Version.xcconfig Shared)
  source_names="iOS/NostromoTV, the Xcode project, iOS/Version.xcconfig or Shared/"
  check_flags=(--tvos)
else
  label="" app_name="iOS app" out_name=testflight
  scheme=Nostromo destination='generic/platform=iOS' upload_type=ios
  targets=(Nostromo:NOSTROMO_PROFILE_APP NostromoNotificationService:NOSTROMO_PROFILE_NSE)
  source_paths=(iOS Shared)
  source_names="iOS/ or Shared/"
  check_flags=()
fi
# The watch app is in the iOS build only when every profile it needs is named; otherwise a copy without it is built.
watch=0 widgets=0 watch_missing="" watch_line=""
if [ "$platform" = ios ]; then
  grep -q 'name = NostromoWatchWidgets;' "$REPO/iOS/Nostromo.xcodeproj/project.pbxproj" 2>/dev/null && widgets=1
  watch_vars=NOSTROMO_PROFILE_WATCH
  if [ "$widgets" = 1 ]; then
    watch_vars="NOSTROMO_PROFILE_WATCH and NOSTROMO_PROFILE_WATCH_WIDGETS"
  fi
  if [ -n "${NOSTROMO_PROFILE_WATCH:-}" ]; then
    if [ "$widgets" = 1 ] && [ -z "${NOSTROMO_PROFILE_WATCH_WIDGETS:-}" ]; then
      watch_missing=NOSTROMO_PROFILE_WATCH_WIDGETS
    else
      watch=1
    fi
  elif [ -n "${NOSTROMO_PROFILE_WATCH_WIDGETS:-}" ]; then
    watch_missing=NOSTROMO_PROFILE_WATCH
  fi
  if [ "$watch" = 1 ]; then
    watch_line="watch app:    included in this build"
    targets+=(NostromoWatch:NOSTROMO_PROFILE_WATCH)
    if [ "$widgets" = 1 ]; then
      targets+=(NostromoWatchWidgets:NOSTROMO_PROFILE_WATCH_WIDGETS)
    fi
  else
    watch_line="watch app:    not in this build (set $watch_vars to include it; see $DOCS)"
  fi
fi
profile_vars=("${targets[@]#*:}")
OUT="${NOSTROMO_TESTFLIGHT_OUT:-$REPO/iOS/build/$out_name}"

if [ "$since_last" = 1 ]; then
  run_since_last
  exit 0
fi
if [ "$check" = 1 ]; then
  run_check
  exit $?
fi

[ -z "$watch_missing" ] || die "$watch_missing is not set: set both watch profile variables, or neither to leave the watch app out (see $DOCS)"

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
  for name in NOSTROMO_DIST_IDENTITY "${profile_vars[@]}"; do
    [ -n "${!name:-}" ] || die "$name is not set (see $DOCS)"
  done
fi

build="$(build_number)" || exit 1
archive="$OUT/$scheme.xcarchive"
export_dir="$OUT/export"
project="$REPO/iOS/Nostromo.xcodeproj"
staged=""
if [ "$platform" = ios ] && [ "$watch" = 0 ]; then
  staged="$OUT/without-watch"
  project="$staged/iOS/Nostromo.xcodeproj"
fi

# Each target picks its own profile: the specifier expands NOSTROMO_PROFILE_FOR_<target name> (set just below).
team_id="$(python3 -I -c 'import plistlib,sys; print(plistlib.load(open(sys.argv[1], "rb")).get("teamID", ""))' "$HERE/ExportOptions.plist" 2>/dev/null)"
[ -n "$team_id" ] || die "cannot read the team id from scripts/ExportOptions.plist"
# A signing variable as it goes on the xcodebuild line. A tvOS dry run shows its name, never its value.
signing_value() {
  if [ "$dry" = 1 ] && [ "$platform" = tvos ]; then echo "\$$1"; else echo "${!1:-}"; fi
}
# shellcheck disable=SC2016  # the single-quoted $(...) is an Xcode build-setting reference, not shell
archive_cmd=(xcodebuild archive -project "$project" -scheme "$scheme" -configuration Release
  -destination "$destination" -archivePath "$archive"
  "CURRENT_PROJECT_VERSION=$build" CODE_SIGN_STYLE=Manual "CODE_SIGN_IDENTITY=$(signing_value NOSTROMO_DIST_IDENTITY)"
  "DEVELOPMENT_TEAM=$team_id" 'PROVISIONING_PROFILE_SPECIFIER=$(NOSTROMO_PROFILE_FOR_$(TARGET_NAME))')
for target in "${targets[@]}"; do
  archive_cmd+=("NOSTROMO_PROFILE_FOR_${target%%:*}=$(signing_value "${target#*:}")")
done
# The copy has no .git of its own, so the build identity is read here, from the checkout it was made from.
if [ -n "$staged" ]; then
  while IFS= read -r setting; do
    archive_cmd+=("$setting")
  done < <(SRCROOT="$REPO" "$HERE/build-identity.sh" print)
fi
export_cmd=(xcodebuild -exportArchive -archivePath "$archive" -exportPath "$export_dir"
  -exportOptionsPlist "$OUT/ExportOptions.export.plist")

if [ "$dry" = 1 ]; then
  echo "dry run: nothing below is executed"
  echo "commit:       $head_sha"
  echo "build number: $build"
  [ -z "$watch_line" ] || echo "$watch_line"
  [ -z "$staged" ] || echo "0. copy HEAD to $staged and remove the watch app from that copy of the project"
  echo "1. ${archive_cmd[*]}"
  signing_names="NOSTROMO_DIST_IDENTITY$(printf ', %s' "${profile_vars[@]}")"
  if [ "$platform" = tvos ]; then
    verify="build number, privacy manifest, encryption declaration"
    after_export="check the exported .ipa holds the app"
    altool_type=" -t $upload_type"
  else
    verify="clean commit, matching versions, privacy manifests, encryption declaration"
    after_export="check aps-environment = production in the exported app"
    altool_type=""
  fi
  echo "2. verify the archive: $verify"
  echo "3. ${export_cmd[*]} (manual signing: the certificate and profiles named in $signing_names)"
  echo "4. $after_export"
  if [ "$upload" = 1 ]; then
    echo "5. upload the exported .ipa with xcrun altool --upload-app$altool_type (xcrun iTMSTransporter if this Xcode's altool cannot upload), authenticating with the App Store Connect API key from the environment; then record the upload in ~/.nostromo/testflight/last-upload.json"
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

if [ -n "$staged" ]; then
  trap 'rm -rf "$staged"' EXIT
  python3 -I "$HERE/ios_without_watch.py" stage "$REPO" "$staged" || die "cannot make the copy without the watch app; nothing was built"
fi

"${archive_cmd[@]}" || die "the archive failed"
if [ -n "$staged" ]; then rm -rf "$staged"; fi

# The TV target stamps no build commit: the clean-tree and HEAD guards above are what vouch for it.
if [ "$platform" = tvos ]; then commit_check=(); else commit_check=(--commit "$head_sha"); fi
if [ -n "$staged" ]; then commit_check+=(--no-watch); fi
"${CHECK[@]}" archive "$archive" ${check_flags[@]+"${check_flags[@]}"} ${commit_check[@]+"${commit_check[@]}"} --build "$build" || die "the archive failed verification; nothing was exported"

profile_names=()
for name in "${profile_vars[@]}"; do profile_names+=("${!name}"); done
"${CHECK[@]}" export-options "$HERE/ExportOptions.plist" "$OUT/ExportOptions.export.plist" export "$NOSTROMO_DIST_IDENTITY" "${profile_names[@]}" || die "cannot write the export options"
"${export_cmd[@]}" || die "the export failed"

ipa="$(find "$export_dir" -maxdepth 1 -name '*.ipa' | head -n 1)"
[ -n "$ipa" ] || die "the export produced no .ipa"
unpacked="$OUT/ipa"
mkdir -p "$unpacked"
unzip -q "$ipa" -d "$unpacked" || die "cannot unpack the exported .ipa"
app="$(find "$unpacked/Payload" -maxdepth 1 -name '*.app' | head -n 1)"
[ -n "$app" ] || die "the exported .ipa holds no .app"
# The TV app has no push, app group or extension, so there is no entitlement to look for.
if [ "$platform" = ios ]; then
  codesign -d --entitlements :- "$app" 2>/dev/null | "${CHECK[@]}" entitlement || die "the exported app is not signed for the production push environment and the shared app group"
  # Re-check after the export that both bundles carry their entitlements (the extension too).
  appex="$(find "$app/PlugIns" -maxdepth 1 -name '*.appex' 2>/dev/null | head -n 1)"
  [ -n "$appex" ] || die "the exported app holds no notification extension"
  codesign -d --entitlements :- "$appex" 2>/dev/null | "${CHECK[@]}" entitlement --no-push || die "the exported notification extension lacks the shared app group entitlement"
  # The shape that was announced is the shape that ships.
  if [ "$watch" = 0 ]; then
    [ ! -e "$app/Watch" ] || die "the exported app holds a Watch directory, but the watch app was to be left out"
  else
    [ -d "$app/Watch/NostromoWatch.app" ] || die "the exported app holds no watch app"
    [ "$widgets" = 0 ] || [ -d "$app/Watch/NostromoWatch.app/PlugIns/NostromoWatchWidgets.appex" ] || die "the exported watch app holds no widgets extension"
  fi
fi

summary="$("${CHECK[@]}" summary "$archive" ${check_flags[@]+"${check_flags[@]}"})" || exit 1
if [ "$platform" = tvos ]; then summary="$summary"$'\n'"commit=${head_sha:0:12}"; fi

if [ "$upload" = 1 ]; then
  # altool finds the key as AuthKey_<key id>.p8 in API_PRIVATE_KEYS_DIR: set for that one command only.
  # The key id and issuer are on its command line (visible to other local users through ps for the
  # duration of the upload; docs/testflight.md says so). Its output can echo credentials: log only.
  keys_dir="$(dirname "$ASC_KEY_PATH")"
  fail="the upload failed; the output is in $OUT/upload.log (not printed here: it can echo credentials)"
  if [ "$tool" = altool ]; then
    API_PRIVATE_KEYS_DIR="$keys_dir" xcrun altool --upload-app -f "$ipa" -t "$upload_type" \
      --apiKey "$ASC_KEY_ID" --apiIssuer "$ASC_ISSUER_ID" >"$OUT/upload.log" 2>&1 || die "$fail"
  else
    API_PRIVATE_KEYS_DIR="$keys_dir" xcrun iTMSTransporter -m upload -assetFile "$ipa" \
      -apiKey "$ASC_KEY_ID" -apiIssuer "$ASC_ISSUER_ID" >"$OUT/upload.log" 2>&1 || die "$fail"
  fi
  result="uploaded"
  marketing="$(sed -n 's/^version=//p' <<<"$summary")"
  "${CHECK[@]}" record "$RECORD" "$head_sha" "$build" "$marketing" "$platform" \
    || echo "testflight: the upload succeeded but the upload record could not be written (--since-last will not see it)" >&2
else
  result="exported only (--no-upload): $ipa"
fi

echo "$result"
[ -z "$watch_line" ] || echo "$watch_line"
echo "$summary" | sed -e 's/^version=/marketing version: /' -e 's/^build=/build number:      /' -e 's/^commit=/commit:            /'
echo "TestFlight builds expire after 90 days: upload a fresh build before then."
