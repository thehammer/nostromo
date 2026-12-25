#!/bin/bash
# The runner's job-started hook inside a self-hosted pool VM (ACTIONS_RUNNER_HOOK_JOB_STARTED in
# ~admin/actions-runner/.env; the runner only runs hooks named *.sh, with bash). Installed root-owned
# and read-only at image-prep time with a copy of trust.py from `main`, so a pull request can change
# neither. Absolute paths only, and the CLT python, so a job cannot shadow them through PATH.
#
# Refusal must not merely fail the job: the job's own workflow file decides which steps run after a
# failure, and a fork's workflow could add `if: always()` steps. So on refusal this hook never returns
# control to the runner: it powers the VM off, kills the job's worker as a fallback, and blocks until
# the VM is gone. The host then deletes the VM and its registration. docs/self-hosted-runners.md,
# "The security model".
set -eu

status=0
/usr/bin/python3 -I /usr/local/nostromo-ci/trust.py hook \
  --expected-repo "$(cat /usr/local/nostromo-ci/repo 2>/dev/null || true)" || status=$?
if [ "$status" -eq 0 ]; then
  exit 0
fi

echo "nostromo-ci: job refused; powering this VM off before any step runs" >&2
sudo -n /sbin/shutdown -h now >/dev/null 2>&1 || true
kill -KILL "$PPID" >/dev/null 2>&1 || true
while :; do
  sleep 60
done
