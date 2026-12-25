#!/bin/bash
# Provisions a self-hosted pool image. Runs INSIDE the VM, as root, during `runnerctl image build`
# (never on the host, never in a job): sudo -n /bin/bash "/Volumes/My Shared Files/prov/provision.sh"
#   [--xcode-xip "/Volumes/My Shared Files/xcode/Xcode_26.4.1.xip"]
#
# The `prov` share holds this directory's files plus trust.py, runner-version.env and build.env
# (REPO, SCRIPTS_COMMIT), copied by runnerctl from the host's checkout of `main`.
# Produces everything verify-image.sh asserts (docs/self-hosted-runners.md, "The image"):
#   * /Applications/Xcode_26.4.1.app selected, licence accepted, first launch done, the iOS, tvOS
#     and watchOS platforms, and an `iPhone 17` simulator for admin;
#   * swift, git, Homebrew, a brew python3 (>= 3.11) and rustup first on the runner's PATH;
#   * passwordless sudo and auto-login for admin; sleep, screensaver, Spotlight and automatic
#     software update off; a generic host name (nostromo-ci-vm) so job logs name nothing real;
#   * the pinned Actions runner in ~admin/actions-runner (sha256-checked) with the job-started hook;
#   * /usr/local/nostromo-ci: trust.py, job-started.sh, runner-agent.sh, verify-image.sh, repo,
#     image.json (root-owned); the runner LaunchAgent in /Library/LaunchAgents.
# Never `set -x`: nothing secret passes through here, but the rule is the same for every VM script.
set -euo pipefail

XCODE_VERSION=26.4.1
XCODE_APP="/Applications/Xcode_${XCODE_VERSION}.app"
VM_USER="admin"
VM_NAME=nostromo-ci-vm
CI_DIR=/usr/local/nostromo-ci
PROV="$(cd "$(dirname "$0")" && pwd)"
XIP=""

die() { echo "provision: $*" >&2; exit 1; }
step() { echo "== $*"; }
as_user() { sudo -u "$VM_USER" -H "$@"; }

while [ "$#" -gt 0 ]; do
  case "$1" in
    --xcode-xip) XIP="${2:-}"; shift 2 ;;
    *) die "unknown argument: $1" ;;
  esac
done

[ "$(id -u)" -eq 0 ] || die "run as root (sudo)"
id "$VM_USER" >/dev/null 2>&1 || die "no user $VM_USER in the base image"

REPO="$(sed -n 's/^REPO=//p' "$PROV/build.env")"
SCRIPTS_COMMIT="$(sed -n 's/^SCRIPTS_COMMIT=//p' "$PROV/build.env")"
RUNNER_VERSION="$(sed -n 's/^RUNNER_VERSION=//p' "$PROV/runner-version.env")"
RUNNER_SHA256="$(sed -n 's/^RUNNER_SHA256=//p' "$PROV/runner-version.env")"
[[ "$REPO" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || die "build.env REPO is not OWNER/NAME"
[[ "$RUNNER_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "bad RUNNER_VERSION"
[[ "$RUNNER_SHA256" =~ ^[0-9a-f]{64}$ ]] || die "bad RUNNER_SHA256"

step "disk: grow the APFS container to the disk size tart set (best effort)"
diskutil apfs resizeContainer disk0s2 0 || echo "provision: resizeContainer failed; continuing with the current size"

step "identity: generic names"
scutil --set ComputerName "$VM_NAME"
scutil --set HostName "$VM_NAME"
scutil --set LocalHostName "$VM_NAME"

step "sudo: passwordless for $VM_USER (jobs run sudo xcode-select)"
printf '%s ALL=(ALL) NOPASSWD: ALL\n' "$VM_USER" > /etc/sudoers.d/nostromo-ci
chmod 0440 /etc/sudoers.d/nostromo-ci
visudo -cf /etc/sudoers.d/nostromo-ci

step "session: auto-login for $VM_USER"
if [ "$(defaults read /Library/Preferences/com.apple.loginwindow autoLoginUser 2>/dev/null || true)" != "$VM_USER" ]; then
  # The Cirrus base images log in `admin` automatically already; this is the fallback. kcpassword
  # holds the account password XOR-obfuscated (the base image's documented default, `admin`).
  defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser "$VM_USER"
  /usr/bin/perl -e '
    my @k = (0x7D,0x89,0x52,0x23,0xD2,0xBC,0xDD,0xEA,0xA3,0xB9,0x1F);
    my @p = map { ord } split //, "admin";
    push @p, 0; push @p, 0 while @p % 12;
    print map { chr($p[$_] ^ $k[$_ % @k]) } 0..$#p;' > /etc/kcpassword
  chmod 0600 /etc/kcpassword
fi

step "power: no sleep, no screensaver, no Spotlight, no automatic updates"
pmset -a sleep 0 displaysleep 0 disksleep 0
as_user defaults -currentHost write com.apple.screensaver idleTime -int 0
mdutil -a -i off || true
softwareupdate --schedule off || true
defaults write /Library/Preferences/com.apple.SoftwareUpdate AutomaticCheckEnabled -bool false
defaults write /Library/Preferences/com.apple.SoftwareUpdate AutomaticDownload -bool false
defaults write /Library/Preferences/com.apple.commerce AutoUpdate -bool false

step "Xcode $XCODE_VERSION"
if [ -n "$XIP" ]; then
  [ -f "$XIP" ] || die "no xip at $XIP"
  pkgutil --check-signature "$XIP" | grep -q "Apple" || die "$XIP is not signed by Apple"
  rm -rf /Applications/Xcode.app "$XCODE_APP"
  (cd /Applications && xip --expand "$XIP")
  mv /Applications/Xcode.app "$XCODE_APP"
elif [ ! -d "$XCODE_APP" ]; then
  # Path A (an image that already has Xcode): link the installed 26.4.1 to the path the jobs select.
  found=""
  for app in /Applications/Xcode*.app; do
    [ -d "$app" ] || continue
    v="$(defaults read "$app/Contents/Info" CFBundleShortVersionString 2>/dev/null || true)"
    if [ "$v" = "$XCODE_VERSION" ]; then found="$app"; break; fi
  done
  [ -n "$found" ] || die "no Xcode $XCODE_VERSION in /Applications and no --xcode-xip"
  ln -s "$found" "$XCODE_APP"
fi
xcode-select -s "$XCODE_APP"
xcodebuild -license accept
xcodebuild -runFirstLaunch
for platform in iOS tvOS watchOS; do
  step "platform $platform"
  xcodebuild -downloadPlatform "$platform"
done

step "simulator: iPhone 17 for $VM_USER"
if ! as_user xcrun simctl list devices available | grep -q "iPhone 17 ("; then
  runtime="$(as_user xcrun simctl list runtimes available | sed -n 's/^iOS .* - \(com\.apple\.CoreSimulator\.SimRuntime\.iOS-[0-9-]*\)$/\1/p' | tail -1)"
  [ -n "$runtime" ] || die "no iOS simulator runtime"
  as_user xcrun simctl create "iPhone 17" com.apple.CoreSimulator.SimDeviceType.iPhone-17 "$runtime"
fi

step "tools: Homebrew, python3, rustup"
[ -x /opt/homebrew/bin/brew ] || die "no Homebrew in the base image (/opt/homebrew/bin/brew)"
as_user /opt/homebrew/bin/brew update
as_user /opt/homebrew/bin/brew install python3
if [ ! -x "/Users/$VM_USER/.cargo/bin/rustup" ]; then
  as_user /bin/bash -c 'curl --proto =https --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none'
fi

step "Actions runner $RUNNER_VERSION"
RUNNER_DIR="/Users/$VM_USER/actions-runner"
tarball="/tmp/actions-runner-osx-arm64-${RUNNER_VERSION}.tar.gz"
curl -fsSL -o "$tarball" \
  "https://github.com/actions/runner/releases/download/v${RUNNER_VERSION}/actions-runner-osx-arm64-${RUNNER_VERSION}.tar.gz"
echo "${RUNNER_SHA256}  ${tarball}" | shasum -a 256 -c -
rm -rf "$RUNNER_DIR"
as_user mkdir -p "$RUNNER_DIR"
as_user tar -xzf "$tarball" -C "$RUNNER_DIR"
rm -f "$tarball"
# The runner reads .env (variables) and .path (PATH) at start. The hook is the trust boundary.
printf 'ACTIONS_RUNNER_HOOK_JOB_STARTED=%s/job-started.sh\nImageOS=nostromo-ci\n' "$CI_DIR" > "$RUNNER_DIR/.env"
printf '/opt/homebrew/bin:/opt/homebrew/sbin:/Users/%s/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin\n' \
  "$VM_USER" > "$RUNNER_DIR/.path"
chown "$VM_USER" "$RUNNER_DIR/.env" "$RUNNER_DIR/.path"

step "nostromo-ci files (root-owned)"
install -d -o root -g wheel -m 0755 "$CI_DIR"
install -o root -g wheel -m 0644 "$PROV/trust.py" "$CI_DIR/trust.py"
install -o root -g wheel -m 0755 "$PROV/job-started.sh" "$CI_DIR/job-started.sh"
install -o root -g wheel -m 0755 "$PROV/runner-agent.sh" "$CI_DIR/runner-agent.sh"
install -o root -g wheel -m 0755 "$PROV/verify-image.sh" "$CI_DIR/verify-image.sh"
printf '%s\n' "$REPO" > "$CI_DIR/repo"
chown root:wheel "$CI_DIR/repo"
chmod 0644 "$CI_DIR/repo"
install -o root -g wheel -m 0644 "$PROV/dev.nostromo.ci-vm-runner.plist" /Library/LaunchAgents/dev.nostromo.ci-vm-runner.plist

step "image.json"
XCODE_BUILD="$(DEVELOPER_DIR="$XCODE_APP/Contents/Developer" xcodebuild -version | tr '\n' ' ')" \
RUNTIMES="$(as_user xcrun simctl list runtimes available | grep -E '^(iOS|tvOS|watchOS) ' | tr '\n' ';')" \
RUNNER_VERSION="$RUNNER_VERSION" SCRIPTS_COMMIT="$SCRIPTS_COMMIT" REPO="$REPO" \
/usr/bin/python3 -I -c '
import json, os, time
print(json.dumps({
    "xcode": os.environ["XCODE_BUILD"].strip(),
    "runtimes": [r.strip() for r in os.environ["RUNTIMES"].split(";") if r.strip()],
    "runner_version": os.environ["RUNNER_VERSION"],
    "built": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    "scripts_commit": os.environ["SCRIPTS_COMMIT"],
    "repo": os.environ["REPO"],
}, indent=2, sort_keys=True))' > "$CI_DIR/image.json"
chmod 0644 "$CI_DIR/image.json"

step "clean up"
rm -rf /Library/Caches/com.apple.xbs /private/var/folders/*/*/*/com.apple.dt.Xcode* 2>/dev/null || true
echo "provision: done"
