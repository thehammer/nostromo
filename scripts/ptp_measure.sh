#!/usr/bin/env bash
# TEMPORARY: measures the Linux Python run at several worker counts, on the GitHub runner only.
# Removed before the PR.
set -uo pipefail
bad=0
i=0
for n in "$@"; do
  i=$((i + 1))
  log="/tmp/measure-$i.txt"
  target=python-test-linux
  make "$target" PY_JOBS="$n" >"$log" 2>&1
  rc=$?
  python3 scripts/ci_python_skips.py --log "$log"
  skips=$?
  echo "MEASURE run=$i jobs=$n rc=$rc skips=$skips $(grep '^run-all: ' "$log" | tail -1)"
  sed -n '/^=== summary/,$p' "$log" | grep -E '^ *[0-9.]+s' | sort -rn | head -8 | sed 's/^/MEASURE   /'
  if [ "$rc" != 0 ] || [ "$skips" != 0 ]; then
    bad=1
    echo "::group::log $i"
    cat "$log"
    echo "::endgroup::"
  fi
done
exit "$bad"
