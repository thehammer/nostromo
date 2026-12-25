#!/bin/bash
# Starts the GitHub Actions runner once inside a self-hosted pool VM, then shuts the VM down.
# Run at the auto-login of `admin` by /Library/LaunchAgents/dev.nostromo.ci-vm-runner.plist, so the
# job runs in a real window-server (Aqua) session on the VM's virtual display.
#
# The host shares a directory holding one single-use just-in-time runner config at
# "/Volumes/My Shared Files/jit/jit" (tart run --dir=jit:<dir>:ro). It is never echoed: no `set -x`
# here, ever. With no config within 300 s (a selftest or verify boot, or a failed start) the VM
# shuts down anyway; the host deletes it either way.
set -euo pipefail

JIT_FILE="/Volumes/My Shared Files/jit/jit"
RUNNER_DIR="$HOME/actions-runner"
WAIT_S=300

shutdown_vm() {
  sudo -n /sbin/shutdown -h now || true
}

waited=0
while [ ! -s "$JIT_FILE" ] && [ "$waited" -lt "$WAIT_S" ]; do
  sleep 1
  waited=$((waited + 1))
done

if [ ! -s "$JIT_FILE" ]; then
  echo "nostromo-ci: no runner config after ${WAIT_S}s; shutting down"
  shutdown_vm
  exit 0
fi

cd "$RUNNER_DIR"
status=0
./run.sh --jitconfig "$(cat "$JIT_FILE")" || status=$?
echo "nostromo-ci: runner exited with status $status; shutting down"
shutdown_vm
