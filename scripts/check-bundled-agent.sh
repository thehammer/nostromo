#!/usr/bin/env bash
# Refuse (exit 1, with the message) when the bundled Homebrew/App daemon agent
# (launchd label dev.nostromo.nostromd.app) is in use on this Mac: loaded, or registered
# for an app that is installed but not yet approved in System Settings. Two daemons
# would fight over the socket, and a from-source install replaces files the app's
# daemon uses (distribution B10). Read only: it asks launchd and changes nothing.
#
# A listing in `launchctl print-disabled` alone does not count. launchd keeps a record
# after the app that made it is gone (the in-app Uninstall only unregisters), so a
# record is a conflict only while the distributed bundle and its agent plist are both
# present. A loaded agent is always a conflict.
#
#   scripts/check-bundled-agent.sh   # used by `make install-daemon` and scripts/install-operator-app.sh
#
# NOSTROMO_APPLICATIONS_DIR (default /Applications) exists for the tests; it can only
# make an unloaded, registered agent look absent, never hide a loaded one.
set -u

label=dev.nostromo.nostromd.app
domain="gui/$(id -u)"
agent_plist="${NOSTROMO_APPLICATIONS_DIR:-/Applications}/Nostromo.app/Contents/Library/LaunchAgents/$label.plist"

if launchctl print "$domain/$label" >/dev/null 2>&1; then
  echo "The Homebrew/App Nostromo daemon is running; uninstall it (Nostromo ▸ Uninstall Nostromo…) before installing from source." >&2
  exit 1
fi

if launchctl print-disabled "$domain" 2>/dev/null | grep -F "\"$label\"" >/dev/null; then
  if [ -f "$agent_plist" ]; then
    echo "The Homebrew/App Nostromo daemon is installed and registered (awaiting approval or not yet started); uninstall it (Nostromo ▸ Uninstall Nostromo…) before installing from source." >&2
    exit 1
  fi
  echo "note: ignoring a stale launchd registration record for $label (the Nostromo app is not installed)" >&2
fi
