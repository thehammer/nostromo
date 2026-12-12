#!/usr/bin/env bash
# The build identity the Swift apps report (docs/message-queue.md, "What the agent is told"):
# the short commit (12 hex), its date (UTC, YYYY-MM-DD) and whether the tree has edits.
#
#   build-identity.sh print            NOSTROMO_BUILD_COMMIT=... lines (for tests and the build phase)
#   build-identity.sh apply <Info.plist>   write NostromoBuildCommit / NostromoBuildDate / NostromoBuildDirty
#
# Run from an Xcode "Run Script" build phase after the Info.plist is processed. It never fails the
# build: without git (a tarball, a checkout with no history) every value is `unknown`.
#
# Tests inject values with NOSTROMO_BUILD_COMMIT / NOSTROMO_BUILD_DATE / NOSTROMO_BUILD_DIRTY (0 or 1)
# so they depend neither on git nor on the wall clock. Injected values pass the same validation.

set -u

valid_commit() { [[ "$1" =~ ^[0-9a-f]{7,40}$ ]]; }
valid_date() { [[ "$1" =~ ^[0-9]{4}-(0[1-9]|1[0-2])-(0[1-9]|[12][0-9]|3[01])$ ]]; }

identity() {
  local commit date dirty
  commit="${NOSTROMO_BUILD_COMMIT:-}"
  date="${NOSTROMO_BUILD_DATE:-}"
  dirty="${NOSTROMO_BUILD_DIRTY:-}"
  if [ -z "$commit" ]; then
    commit="$(git -C "${SRCROOT:-.}" rev-parse --short=12 HEAD 2>/dev/null || true)"
  fi
  if [ -z "$date" ]; then
    date="$(TZ=UTC git -C "${SRCROOT:-.}" log -1 --format=%cd --date=format-local:%Y-%m-%d 2>/dev/null || true)"
  fi
  if [ -z "$dirty" ]; then
    if [ -n "$(git -C "${SRCROOT:-.}" status --porcelain --untracked-files=no 2>/dev/null || true)" ]; then
      dirty=1
    else
      dirty=0
    fi
  fi
  valid_commit "$commit" || commit=unknown
  valid_date "$date" || date=unknown
  [ "$dirty" = 1 ] || dirty=0
  # No commit, nothing to call dirty.
  [ "$commit" = unknown ] && dirty=0
  echo "NOSTROMO_BUILD_COMMIT=$commit"
  echo "NOSTROMO_BUILD_DATE=$date"
  echo "NOSTROMO_BUILD_DIRTY=$dirty"
}

case "${1:-}" in
  print)
    identity
    ;;
  apply)
    plist="${2:-}"
    [ -f "$plist" ] || { echo "build-identity: no Info.plist at the given path; skipped" >&2; exit 0; }
    eval "$(identity)"
    pb=/usr/libexec/PlistBuddy
    for kv in "NostromoBuildCommit:$NOSTROMO_BUILD_COMMIT" "NostromoBuildDate:$NOSTROMO_BUILD_DATE" "NostromoBuildDirty:$NOSTROMO_BUILD_DIRTY"; do
      key="${kv%%:*}"
      val="${kv#*:}"
      "$pb" -c "Delete :$key" "$plist" >/dev/null 2>&1 || true
      "$pb" -c "Add :$key string $val" "$plist" >/dev/null 2>&1 || echo "build-identity: could not write $key" >&2
    done
    ;;
  *)
    echo "usage: build-identity.sh print | apply <Info.plist>" >&2
    exit 0
    ;;
esac
exit 0
