#!/usr/bin/env bash
# Sign the Nostromo app as the operator app: ad-hoc (or the NOSTROMO_SIGN_IDENTITY
# certificate), hardened runtime, and the
# empty entitlements in macOS/signing/Nostromo.installed.entitlements. Then
# verify the signature and assert the result (scripts/lib/operator-app-checks.sh).
#
#   scripts/sign-operator-app.sh <path/to/Nostromo.app>
#
# `make mac-install` runs this on the Release build product BEFORE copying it to
# /Applications: re-signing in place would rewrite a file that may be running.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source-path=SCRIPTDIR source=lib/operator-app-checks.sh
. "$here/lib/operator-app-checks.sh"

[ $# -eq 1 ] || { echo "usage: $0 <app>" >&2; exit 2; }
app=$1
entitlements="$here/../macOS/signing/Nostromo.installed.entitlements"

[ -d "$app" ] || operator_app_fail "$app is not an app bundle"
identity=${NOSTROMO_SIGN_IDENTITY:--}
timestamp=()
[ "$identity" = "-" ] || timestamp=(--timestamp=none)
# ${arr[@]+...}: an empty array is an unbound variable to bash 3.2 (macOS) under set -u
codesign --force --sign "$identity" ${timestamp[@]+"${timestamp[@]}"} --options runtime --entitlements "$entitlements" "$app"
assert_operator_app "$app"
if [ "$identity" = "-" ]; then kind="ad-hoc"; else kind="identity: $identity"; fi
echo "signed $app ($kind, hardened runtime, no entitlements)"
