#!/usr/bin/env bash
# CI check (DM2-1): a distributed build of Nostromo.app holds the six helpers and the agent plist,
# and the whole bundle verifies. Usage: verify-bundle.sh <path to Nostromo.app>
set -eu
app="${1:?usage: verify-bundle.sh <Nostromo.app>}"
fail=0
for b in nostromd nostromo-guard nostromo-mcp-bridge nostromo-activity-hook nostromo-visual-encode nostromo; do
  [ -x "$app/Contents/Helpers/$b" ] || { echo "missing helper: Contents/Helpers/$b" >&2; fail=1; continue; }
  codesign --verify --strict "$app/Contents/Helpers/$b" || { echo "bad signature: $b" >&2; fail=1; }
  id="$(codesign -dv "$app/Contents/Helpers/$b" 2>&1 | sed -n 's/^Identifier=//p')"
  [ "$id" = "$b" ] || { echo "$b has identifier '$id'" >&2; fail=1; }
done
plist="$app/Contents/Library/LaunchAgents/dev.nostromo.nostromd.app.plist"
[ -f "$plist" ] || { echo "missing $plist" >&2; fail=1; }
[ "$(/usr/libexec/PlistBuddy -c 'Print :NostromoBuildFlavor' "$app/Contents/Info.plist" 2>/dev/null)" = "distributed" ] \
  || { echo "Info.plist NostromoBuildFlavor is not distributed" >&2; fail=1; }
codesign --verify --deep --strict "$app" || { echo "codesign --verify --deep --strict failed" >&2; fail=1; }
[ "$fail" = 0 ] && echo "verify-bundle: ok"
exit "$fail"
