#!/usr/bin/env bash
# Fail unless two builds of Nostromo.app have the same designated requirement for the app and for each
# helper (every Mach-O under Contents/MacOS and Contents/Helpers). Keychain items and Login Items trust
# follow the creating binary's designated requirement; if it changes between releases, an update
# prompts again (distribution B5). Only reads signatures (`codesign -d -r-`); never signs anything.
#
#   scripts/release/check-signing-stability.sh <old/Nostromo.app> <new/Nostromo.app>
#
# Exit 0: equal everywhere. 1: a requirement differs, or a binary is missing from one side. 2: usage.
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: $0 <old.app> <new.app>" >&2; exit 2; }
old=$1
new=$2
for app in "$old" "$new"; do
  [ -d "$app/Contents" ] || { echo "not an app bundle: $app" >&2; exit 2; }
done

# Relative paths of the code to compare: the bundle itself (".") and every regular file under
# Contents/MacOS and Contents/Helpers.
code_paths() {
  local app=$1
  echo "."
  for d in Contents/MacOS Contents/Helpers; do
    [ -d "$app/$d" ] || continue
    (cd "$app" && find "$d" -type f | LC_ALL=C sort)
  done
}

# The designated requirement of one binary: the text after `# designated => `. Empty when codesign
# cannot read one (unsigned code), which counts as a failure below.
requirement_of() {
  local target=$1 out
  out=$(codesign -d -r- "$target" 2>&1) || return 0
  printf '%s\n' "$out" | sed -n 's/^# designated => //p'
}

status=0
# (no `mapfile`: the stock macOS bash is 3.2)
while IFS= read -r rel; do
  if [ ! -e "$old/$rel" ] || [ ! -e "$new/$rel" ]; then
    echo "MISSING $rel: present in only one build" >&2
    status=1
    continue
  fi
  a=$(requirement_of "$old/$rel")
  b=$(requirement_of "$new/$rel")
  if [ -z "$a" ] || [ -z "$b" ] || [ "$a" != "$b" ]; then
    echo "DIFFERS $rel"
    echo "  old: ${a:-<none>}"
    echo "  new: ${b:-<none>}"
    status=1
  else
    echo "same    $rel"
    echo "  $a"
  fi
done < <({ code_paths "$old"; code_paths "$new"; } | LC_ALL=C sort -u)
[ "$status" -eq 0 ] || echo "designated requirements are not stable across these builds: an update would re-prompt" >&2
exit "$status"
