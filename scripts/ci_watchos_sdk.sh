#!/usr/bin/env bash
# watchOS checks for the PR-check Swift jobs (docs/ci.md, "The Swift jobs" > "watchOS").
#
#   ci_watchos_sdk.sh --check
#       Used by `swift-tests-kit` and `ios-simulator-build`. Prints `xcodebuild -version` and
#       `xcodebuild -showsdks` in full, and requires a `watchos` and a `watchsimulator` SDK. When one is
#       missing it tries `xcodebuild -downloadPlatform watchOS` once and re-checks. Still missing: one
#       failing line naming the Xcode path and version.
#   ci_watchos_sdk.sh --check --platform tvOS
#       The same check for the tvOS and tvOS Simulator SDKs (`appletvos`, `appletvsimulator`), used by
#       `tvos-simulator-build`. Same test hooks; `CI_WATCHOS_DOWNLOAD_CMD` defaults to
#       `xcodebuild -downloadPlatform tvOS` there.
#   ci_watchos_sdk.sh --has-watchos [FILE]
#       Reads `-showsdks` text from FILE or stdin; exit 0 when both SDKs are listed, 1 otherwise.
#   ci_watchos_sdk.sh --kit-decision MAKEFILE PACKAGE_SWIFT
#       Whether the NostromoKit job builds the kit for watchOS. Stdout is `build` or `none`; the reason
#       goes to stderr. Exit 1 (no stdout) when Package.swift declares `.watchOS(` but the Makefile has
#       no `kit-build-watchos` target, so a renamed or deleted target fails the required check.
#
# Test hooks (never download or call xcodebuild in a test): CI_WATCHOS_SHOWSDKS_CMD, CI_WATCHOS_VERSION_CMD,
# CI_WATCHOS_DOWNLOAD_CMD, CI_WATCHOS_XCODE_PATH_CMD replace the commands `--check` runs.
set -euo pipefail

# An SDK is listed by its `-sdk` identifier at the end of a line (`-sdk watchos27.2`), never by the word
# `watchOS` in a header or a path.
has_sdk() { # prefix, text
  grep -Eq -- "-sdk[[:space:]]+$1[0-9.]*[[:space:]]*\$" <<<"$2"
}

has_watchos_text() {
  has_sdk watchos "$1" && has_sdk watchsimulator "$1"
}

has_tvos_text() {
  has_sdk appletvos "$1" && has_sdk appletvsimulator "$1"
}

check() {
  local platform="${1:-watchOS}" has_fn download_default
  case "$platform" in
    watchOS) has_fn=has_watchos_text; download_default="xcodebuild -downloadPlatform watchOS" ;;
    tvOS) has_fn=has_tvos_text; download_default="xcodebuild -downloadPlatform tvOS" ;;
    *) echo "unknown platform: $platform (watchOS or tvOS)" >&2; return 2 ;;
  esac
  local sdks_cmd="${CI_WATCHOS_SHOWSDKS_CMD:-xcodebuild -showsdks}"
  local version_cmd="${CI_WATCHOS_VERSION_CMD:-xcodebuild -version}"
  local download_cmd="${CI_WATCHOS_DOWNLOAD_CMD:-$download_default}"
  local path_cmd="${CI_WATCHOS_XCODE_PATH_CMD:-xcode-select -p}"
  local version sdks xcode_path

  version="$(sh -c "$version_cmd")"
  printf '%s\n' "$version"
  sdks="$(sh -c "$sdks_cmd")"
  printf '%s\n' "$sdks"
  if "$has_fn" "$sdks"; then
    echo "$platform and $platform Simulator SDKs present"
    return 0
  fi

  echo "$platform SDK or $platform Simulator SDK missing; trying: $download_cmd"
  SECONDS=0
  sh -c "$download_cmd" || echo "download command exited non-zero"
  echo "download attempt took ${SECONDS}s"
  sdks="$(sh -c "$sdks_cmd")"
  printf '%s\n' "$sdks"
  if "$has_fn" "$sdks"; then
    echo "$platform and $platform Simulator SDKs present after download"
    return 0
  fi

  xcode_path="$(sh -c "$path_cmd")"
  local prefix; prefix="$([ "$platform" = tvOS ] && echo "appletvos and appletvsimulator" || echo "watchos and watchsimulator")"
  echo "$platform platform is not installed on this runner image: Xcode at ${xcode_path} ($(printf '%s\n' "$version" | head -n 1)) has no ${prefix} SDK" >&2
  return 1
}

# Package.swift with // and /* */ comments removed, so a commented-out platform does not count.
strip_swift_comments() {
  awk '
    { line = $0; out = ""
      while (length(line) > 0) {
        if (inblock) {
          i = index(line, "*/")
          if (i == 0) { line = "" } else { line = substr(line, i + 2); inblock = 0 }
        } else {
          b = index(line, "/*"); l = index(line, "//")
          if (l > 0 && (b == 0 || l < b)) { out = out substr(line, 1, l - 1); line = "" }
          else if (b > 0) { out = out substr(line, 1, b - 1); line = substr(line, b + 2); inblock = 1 }
          else { out = out line; line = "" }
        }
      }
      print out }' "$1"
}

kit_decision() {
  local makefile="$1" package="$2" declares=0 has_target=0
  if strip_swift_comments "$package" | grep -Eq '\.watchOS\('; then declares=1; fi
  # A recipe line starts with a tab and a comment with `#`, so only a real rule matches; `:=` is a variable.
  if grep -Eq '^kit-build-watchos[[:space:]]*:([^=]|$)' "$makefile"; then has_target=1; fi

  if [ "$has_target" = 1 ]; then
    echo "Makefile has kit-build-watchos; building NostromoKit for watchOS" >&2
    echo build
  elif [ "$declares" = 0 ]; then
    echo "NostromoKit does not declare watchOS yet (no .watchOS in Package.swift); watchOS build not run" >&2
    echo none
  else
    echo "Package.swift declares .watchOS( but the Makefile has no kit-build-watchos target; the watchOS build cannot run" >&2
    return 1
  fi
}

case "${1:-}" in
  --check)
    if [ "${2:-}" = "--platform" ]; then check "${3:-}"; else check; fi ;;
  --has-watchos) has_watchos_text "$(cat -- "${2:--}")" ;;
  --kit-decision) [ "$#" -eq 3 ] || { echo "usage: $0 --kit-decision MAKEFILE PACKAGE_SWIFT" >&2; exit 2; }; kit_decision "$2" "$3" ;;
  *) echo "usage: $0 --check [--platform tvOS] | --has-watchos [FILE] | --kit-decision MAKEFILE PACKAGE_SWIFT" >&2; exit 2 ;;
esac
