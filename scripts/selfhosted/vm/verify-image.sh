#!/bin/bash
# Verifies a self-hosted pool image. Runs INSIDE a throwaway clone (runnerctl image build / image
# verify / selftest, through `tart exec`), as admin or root. Prints one `OK` or `MISSING` line per
# item and exits non-zero when anything is missing. docs/self-hosted-runners.md, "The image".
set -euo pipefail

XCODE_VERSION=26.4.1
XCODE_APP="/Applications/Xcode_${XCODE_VERSION}.app"
VM_USER="admin"
CI_DIR=/usr/local/nostromo-ci
RUNNER_DIR="/Users/$VM_USER/actions-runner"
RUNNER_PATH="/opt/homebrew/bin:/opt/homebrew/sbin:/Users/$VM_USER/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
missing=0

as_user() {
  if [ "$(id -u)" -eq 0 ]; then sudo -u "$VM_USER" -H "$@"; else "$@"; fi
}
check() { # description, command...
  local what="$1"
  shift
  if "$@" >/dev/null 2>&1; then
    echo "OK      $what"
  else
    echo "MISSING $what"
    missing=$((missing + 1))
  fi
}
xcode() { DEVELOPER_DIR="$XCODE_APP/Contents/Developer" "$@"; }
has_sdk() { xcode xcodebuild -showsdks | grep -Eq -- "-sdk[[:space:]]+$1[0-9.]*[[:space:]]*\$"; }
xcode_version_is() { xcode xcodebuild -version | head -1 | grep -qx "Xcode $XCODE_VERSION"; }
has_runtime() { as_user xcrun simctl list runtimes available | grep -q "^$1 "; }
has_iphone_17() { as_user xcrun simctl list devices available | grep -q "iPhone 17 ("; }
python_ok() { PATH="$RUNNER_PATH" python3 -c 'import sys, tomllib; sys.exit(sys.version_info < (3, 11))'; }
on_path() { PATH="$RUNNER_PATH" command -v "$1"; }
sudo_ok() { as_user sudo -n true; }
autologin_ok() { [ "$(defaults read /Library/Preferences/com.apple.loginwindow autoLoginUser)" = "$VM_USER" ]; }
no_sleep() { pmset -g | grep -Eq '^[[:space:]]*sleep[[:space:]]+0([[:space:]]|$)'; }
no_spotlight() { mdutil -s / | grep -qi "disabled"; }
no_autoupdate() { [ "$(defaults read /Library/Preferences/com.apple.SoftwareUpdate AutomaticCheckEnabled)" = "0" ]; }
generic_name() { [ "$(scutil --get ComputerName)" = "nostromo-ci-vm" ]; }
runner_ok() { [ -x "$RUNNER_DIR/run.sh" ] && [ -x "$RUNNER_DIR/config.sh" ]; }
hook_wired() { grep -qx "ACTIONS_RUNNER_HOOK_JOB_STARTED=$CI_DIR/job-started.sh" "$RUNNER_DIR/.env"; }
root_owned() { # path, mode
  [ "$(stat -f '%Su:%Lp' "$1")" = "root:$2" ]
}
repo_set() { grep -Eq '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$' "$CI_DIR/repo"; }

check "Xcode at $XCODE_APP" test -d "$XCODE_APP"
check "xcodebuild -version is $XCODE_VERSION" xcode_version_is
check "Xcode licence accepted and first launch done" xcode xcodebuild -checkFirstLaunchStatus
for sdk in iphonesimulator appletvos appletvsimulator watchos watchsimulator; do
  check "SDK $sdk" has_sdk "$sdk"
done
for runtime in iOS tvOS watchOS; do
  check "$runtime simulator runtime" has_runtime "$runtime"
done
check "simulator iPhone 17 for $VM_USER" has_iphone_17
check "swift" xcode swift --version
check "git" on_path git
check "Homebrew" on_path brew
check "python3 >= 3.11 first on the runner PATH" python_ok
check "rustup on the runner PATH" on_path rustup
check "passwordless sudo for $VM_USER" sudo_ok
check "auto-login as $VM_USER" autologin_ok
check "sleep disabled" no_sleep
check "Spotlight indexing off" no_spotlight
check "automatic software update off" no_autoupdate
check "generic computer name" generic_name
check "Actions runner in $RUNNER_DIR" runner_ok
check "job-started hook wired in the runner .env" hook_wired
check "hook $CI_DIR/job-started.sh root-owned 755" root_owned "$CI_DIR/job-started.sh" 755
check "trust.py root-owned 644" root_owned "$CI_DIR/trust.py" 644
check "runner agent root-owned 755" root_owned "$CI_DIR/runner-agent.sh" 755
check "expected repository recorded" repo_set
check "runner LaunchAgent installed" root_owned /Library/LaunchAgents/dev.nostromo.ci-vm-runner.plist 644
check "image.json present" test -s "$CI_DIR/image.json"

if [ "$missing" -gt 0 ]; then
  echo "verify: $missing item(s) missing"
  exit 1
fi
echo "verify: all OK"
