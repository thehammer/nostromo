#!/usr/bin/env bash
# Refuse (exit 1, with the message) when the bundled Homebrew/App daemon agent
# (launchd label dev.nostromo.nostromd.app) is running OR registered but not yet
# loaded (awaiting approval in System Settings). Two daemons would fight over
# the socket, and a from-source install replaces files the app's daemon uses
# (distribution B10). Read only: it asks launchd and changes nothing.
#
#   scripts/check-bundled-agent.sh   # used by `make install-daemon` and scripts/install-operator-app.sh
set -u

label=dev.nostromo.nostromd.app
domain="gui/$(id -u)"

conflict=false
if launchctl print "$domain/$label" >/dev/null 2>&1; then
  conflict=true
elif launchctl print-disabled "$domain" 2>/dev/null | grep -F "\"$label\"" >/dev/null; then
  # Registered with launchd (an SMAppService agent awaiting approval is listed
  # as disabled) though not loaded.
  conflict=true
fi

if $conflict; then
  echo "The Homebrew/App Nostromo daemon is running; uninstall it (Nostromo ▸ Uninstall Nostromo…) before installing from source." >&2
  exit 1
fi
