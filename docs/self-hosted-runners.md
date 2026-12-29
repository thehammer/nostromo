# Self-hosted macOS runners (optional pool)

An opt-in pool of self-hosted macOS runners for the `CI` workflow's macOS jobs: each job runs in a fresh,
throwaway macOS VM (Tart) on a Mac the operator owns. GitHub-hosted `macos-26` stays the overflow and
the fallback. **Nothing changes until the operator finishes the [Human steps](#10-human-steps) and sets the
repo variable `SELF_HOSTED_MACOS`.** With the variable unset every macOS job runs exactly where it ran
before.

Placeholders used below: `<runner-host>` is the Mac that hosts the VMs, `<owner>/<repo>` is this repository,
`<HOST_ID>` is the host's id in runner names and heartbeat variables (the example is `MINI1`), and `<image>`
is a VM image name such as `nostromo-ci-xcode-26.4.1-<yyyymmdd>`.

Code: `scripts/ci_mac_runner.py` (routing), `scripts/selfhosted/` (trust rules, host supervisor,
`runnerctl`, VM image scripts), `scripts/ci_pool_watchdog.py` (re-runs a run stranded on a pool that is
off or dead), `scripts/ci_runner_report.py` (the report each rollout stage is judged by). Tests:
`tests/ci_policy/test_ci_mac_runner.py`, `tests/ci_policy/test_ci_pool_watchdog.py`,
`tests/ci_policy/test_self_hosted_runners.py`, `tests/selfhosted/`.

## 1. Why

GitHub's Free plan runs at most 5 macOS jobs at once per account, and one PR run of `CI` can take up to 7
(three Mac shards, `Distributed app bundle`, NostromoKit then iOS then tvOS, `Python tooling tests
(macOS-only set)` and `Rust macOS (platform code)`). PRs waited 40-180 minutes and jobs ended "not
acquired by Runner of type hosted". The numbers are in [docs/ci.md, "macOS runner starvation: measured
2026-12-16"](ci.md#macos-runner-starvation-measured-2026-12-16): 6,991 macOS runner-minutes over 60 runs,
47 jobs that never got a runner, shard queue p90 of 18-27 minutes. Two VM slots on one Mac raise the
concurrent macOS capacity from 5 to 7 and can take the shards (70% of the macOS minutes) when idle.

Five is the plan's limit, not what GitHub delivers. On 2026-12-27 only 1-3 hosted macOS jobs ran at once, and
queued `macos-26` jobs were cancelled after 3-4 hours with "The job was not acquired by Runner of type hosted
even after multiple attempts". On such a day the pool is most of the macOS capacity there is.

## 2. How it works

1. **Routing, once per run.** The `changes` job ("Detect changed paths") runs the step "Choose macOS runner
   pool" (`scripts/ci_mac_runner.py decide`). It sets three outputs, `sh_pymac`, `sh_mac` and `sh_rest`,
   to `true` only when every condition in [section 4](#4-tiers-routing-overflow-and-the-heartbeat) holds.
   Each macOS job's `runs-on` is

   ```
   needs.changes.outputs.<gate> == 'true' && needs.rust-fmt.result != 'failure'
     && (needs.changes.outputs.<sh_out> == 'true' && 'nostromo-macos-vm' || 'macos-26')
     || 'ubuntu-24.04'
   ```

   so the path gate and the `Rust format` guard still come first, and the pool only replaces `macos-26`.
2. **One VM per job.** On `<runner-host>`, a LaunchAgent runs `runnerctl supervise`. When GitHub shows a
   queued job on the label `nostromo-macos-vm` and a slot is free, it clones the image (APFS copy-on-write,
   so the clone costs only what the job writes), asks GitHub for a single-use **just-in-time (JIT) runner
   config** (`POST /repos/<owner>/<repo>/actions/runners/generate-jitconfig`, runner name
   `<HOST_ID>-s<slot>-<8 hex>`), writes it to a 0600 file in a 0700 directory, and boots the VM headless:
   `tart run --no-graphics --no-clipboard --net-softnet --dir=jit:<dir>:ro <vm>`.
   It starts only as many VMs as the queue needs: queued jobs, minus its own VMs that have not run a job
   yet, minus every idle online runner of the other hosts (runners named `<HOST_ID>-s<slot>-<8 hex>` in the
   repo's runner list). If that list cannot be read it starts nothing until the next pass.
3. **Inside the VM.** `admin` logs in automatically, and a LaunchAgent in that session
   (`vm/runner-agent.sh`) starts the runner once with the JIT config, so jobs (including the Mac app's GUI
   tests) run in a real window-server session on the VM's virtual display. Before any step, the runner's
   job-started hook (the trust check, [section 3](#3-the-security-model)) accepts or refuses the job.
   When the runner exits, the VM powers off.
4. **Teardown, always.** The supervisor deletes the JIT file as soon as the runner shows online (or after
   120 s). When the VM exits, or reaches `MAX_JOB_MINUTES` (90), or gets no job within `IDLE_TIMEOUT_MIN`
   (10), it stops and deletes the VM, deletes the runner registration if it still exists, and removes the
   temp directory.
5. **Heartbeat.** Every 60 s the supervisor writes the repo variable `SELF_HOSTED_MACOS_HB_<HOST_ID>` =
   `"<epoch seconds> <slots> <running> <queued>"`: the slots that may start now (0 while paused or guarded),
   this host's VMs that are running a job, and the jobs queued on the label across the whole pool. When its
   last good look at the queue is more than 120 s old, or GitHub listed only part of the active runs (over 50
   of a kind), the queue is unknown and it leaves only that one out (`"<epoch seconds> <slots> <running>"`).
   A stopped or draining host writes `0 0`. Routing ignores a heartbeat older than 600 s, so a dead host stops receiving
   new runs within 10 minutes.

On demand, not warm: a VM boots only for a queued job (about 30-90 s per job) and nothing idles in RAM.
`WARM=1` keeps idle VMs booted.

## 3. The security model

**The repo is public.** A self-hosted runner runs whatever the job's code says, and a pull request's code
is the PR author's. This design is acceptable only because of four layers together:

1. **A fresh, throwaway VM per job.** Nothing survives a job: the VM is a copy-on-write clone deleted
   afterwards. The VM is isolated from the host's LAN and from other VMs by softnet (internet only), shares
   no clipboard with the host and sees only one read-only directory holding its own single-use JIT config.
2. **Untrusted triggers route hosted.** Only a push to `main`, a `workflow_dispatch` (write access needed)
   and a `pull_request` from a branch of this repository, not opened or triggered by `dependabot[bot]`, can
   route to the pool. The scheduled full run of `main` reaches the pool because it is a `workflow_dispatch`
   made by `ci-scheduled-full.yml`; `ci.yml` has no `schedule` trigger. Fork PRs, Dependabot, `pull_request_target`, `merge_group`, `schedule`,
   `workflow_run`, `issue_comment` and anything else are hosted.
3. **The in-VM hook is the boundary, not the routing.** A fork PR's workflow file comes from the fork, so
   it can say `runs-on: nostromo-macos-vm` whatever the routing step decides: routing in the repo is a
   convenience. The real check is baked into the image, outside the repo: the runner's `.env` sets
   `ACTIONS_RUNNER_HOOK_JOB_STARTED` to the root-owned `/usr/local/nostromo-ci/job-started.sh`, which runs
   `trust.py hook` (the copy from `main` at image-prep time; a PR cannot change it). Before any step it
   refuses the job unless `GITHUB_REPOSITORY` is the repo baked into the image, `GITHUB_WORKFLOW_REF`
   starts with `<owner>/<repo>/.github/workflows/ci.yml@` (no other workflow may use the pool), and the
   event in `GITHUB_EVENT_PATH` passes the same trust rules as routing. A missing or unreadable event
   fails closed. The runner writes these values from GitHub's job message, so a PR cannot forge them.
   **On refusal the hook does not just fail the job** (the job's own workflow decides which steps run after
   a failure, and a fork could add `if: always()` steps): it powers the VM off and never returns to the
   runner.
4. **GitHub's "Require approval for all external contributors" stays on.** A person looks at a fork PR
   before any workflow of it runs (Human step 0).

What a trusted job can reach: the internet, its own VM, and the run's `GITHUB_TOKEN` (read-only:
workflow-level `permissions: contents: read`; checkouts in the pool jobs use `persist-credentials: false`;
`ci.yml` uses no `secrets.*`, a policy test keeps it so). Passwordless `sudo` inside the VM is needed by
the jobs (`sudo xcode-select`) and is harmless there: the hook runs before the first step and the VM is
deleted after the job. The VM's names are generic (`nostromo-ci-vm`, user `admin`), so public job logs
reveal nothing about the host.

What remains: a trusted collaborator's PR is still arbitrary code on a personal machine. A VM escape (a
Virtualization.framework bug) or a softnet misconfiguration would reach the host. Keep collaborators few.

**The token.** The supervisor uses a fine-grained personal access token limited to this repo with
**Administration: Read and write** (GitHub requires it for repo-level self-hosted runners; it also covers
repo settings, so it is powerful), **Variables: Read and write** (the heartbeat) and **Actions: Read**
(queued-job polling). It lives only in the host user's login Keychain (service `nostromo-ci-runner`,
account `github`) and goes only into HTTPS `Authorization` headers: never into a VM, a file, argv, the
environment or the log (the log also redacts anything shaped like a token or a JIT config). Use a 90-day
expiry and revoke it on retirement. The blast radius is this repo if the host user account is
compromised. A GitHub App would be no narrower for a repo on a personal account. Optional hardening: run
the supervisor as a separate macOS user that holds the Keychain item and nothing else (it needs its own
auto-login session for Tart, so it is not the default).

**JIT configs.** A JIT config is single-use and registers one ephemeral runner; it is the only
registration material that enters a VM. No long-lived registration token is ever created. The file is
deleted once the runner is online (or after 120 s), and the registration is deleted after the VM exits if
the runner did not remove itself.

**Repo variables in the routing log.** The routing step reads the heartbeats through `toJSON(vars)`, and
GitHub prints a step's `env:` in its log, so **every repository variable is visible in the public log of
`Detect changed paths`**. Variables are never for sensitive values (that is what secrets are for); keep it
that way in this repo.

## 4. Tiers, routing, overflow and the heartbeat

The repo variable `SELF_HOSTED_MACOS` picks the tier; unset, empty or any other value (`true`, `yes`,
`on`, `Pilot`) means `off`. Tiers are cumulative:

| Tier | Jobs routed to the pool |
|---|---|
| `off` | none |
| `pilot` | `Python tooling tests (macOS-only set)` |
| `shards` | pilot + the three `Mac tests shard N/3` |
| `all` | every macOS job in `ci.yml`: the shards, `Distributed app bundle`, `Swift tests (NostromoKit)`, `iOS simulator build`, `tvOS simulator build`, `Python tooling tests (macOS-only set)`, `Rust macOS (platform code)` |

A run goes self-hosted only if all of these hold, else every job is hosted (all or nothing per run):

- **trusted trigger** (section 3, layer 2);
- **the pool is alive:** at least one `SELF_HOSTED_MACOS_HB_<HOST_ID>` variable is
  `"<epoch> <slots> <running> <queued>"`, `"<epoch> <slots> <running>"` (queue unknown) or `"<epoch> <slots>"`,
  at most 600 s old, with 1-2 slots. Capacity
  is the sum over fresh hosts, so a second host adds up with no code change;
- **the pool is not saturated:** busy + planned ≤ 2 × capacity. "Busy" is the sum of `running` over the fresh
  hosts plus the largest `queued` among them (every host reports the same pool-wide queue, so it is not
  added up). That takes no API call, so a day with many active runs does not route hosted by itself. If
  any fresh heartbeat has no queue count (two or three fields), or counts written more than 180 s ago (its host may have
  just died), busy is counted through the API instead: the jobs on the label
  that are queued or in progress across active `CI` runs (read with the run's own token, `actions: read`;
  at most 16 calls in 15 s, and more active runs than that is an error). "Planned" is this run's tier jobs whose path gate is `true`. `Distributed app bundle` has its own
  gate, `bundle`, and is not counted on the shards' `mac`.

Any error (API failure, timeout, bad JSON, the call cap) means hosted, and the step cannot fail the job:
its outputs are written `false` before the script runs. The step logs one line per group, for example
`python-tooling-macos: self-hosted (pull request from a branch of <owner>/<repo>; 1 busy + 1 planned <= 2 x 2 slots)`.
A line before them says where busy came from: `busy pool jobs: 3 (from 2 heartbeats)` or `busy pool jobs: from
the API (a heartbeat has no recent counts)`.
Two runs deciding at the same moment can overshoot by one run's jobs; those jobs wait for a slot. With the
heartbeat's counts, "the same moment" is the time between two heartbeats, about a minute (3 minutes if its
last queue read failed): every run that decides in it sees the same count, so several runs can overshoot.
A pull request branch from before the four-field heartbeat reads it as invalid and stays hosted, and so does
one from before the three-field form while a host writes that.

## 5. Resource limits and controls

Defaults (all in `~/.config/nostromo-ci-runner/config.env`, written by `runnerctl init`):

| Setting | Default | Meaning |
|---|---|---|
| `SLOTS` | 2 | VMs at once. **More than 2 is rejected** (Apple's macOS licence allows two extra copies in VMs per Mac). |
| `VM_CPU` / `VM_MEMORY_MB` | 4 / 8192 | Per VM. Two VMs use 8 vCPU and 16 GB of a 12-core, 32 GB Mac. Hosted arm64 `macos-26` is 3 vCPU / 7 GB. |
| `VM_DISPLAY` | 1920x1080 | Keep the default. Hosted `macos-26` reports no display in the "Log toolchain, OS and display state" step (checked 2026-12-27), so there is nothing to copy; stage 2 judges parity by executed-test counts. |
| `NET` | softnet | `nat` is an explicit downgrade: the VM can then reach the host's LAN. |
| `WARM` | 0 | 1 keeps idle VMs booted. |
| `IDLE_TIMEOUT_MIN` / `MAX_JOB_MINUTES` | 10 / 90 | Idle VM teardown; hard VM lifetime. |
| `LOAD_MAX` / `MIN_FREE_GB` | 8 / 40 | Start guards (below). |
| `START_DELAY_S` | 0 | 0-600. Start a VM only once jobs have waited for one this long without a break. **Give every host but one a delay** (about 60), so the host without one takes the job first. Ignored with `WARM=1`. |

No new VM starts while the pause or stop flag exists, memory pressure is not normal
(`kern.memorystatus_vm_pressure_level`), the 5-minute load average is over `LOAD_MAX`, or free disk is
below `MIN_FREE_GB`. Running VMs continue. While any guard holds, the heartbeat's slots are 0, so new runs
route hosted within a minute. The LaunchAgent runs at `Nice 5`; the supervisor also tries `renice +5` on
the Virtualization process (best effort, unverified: launchd spawns it, not `tart`). The reliable levers
are `VM_CPU`, `SLOTS` and the guards.

**More than one host.** A host does not start a VM for a job that another host's idle runner will take, but
a VM needs 30-90 s to boot before its runner shows up. Two hosts with `START_DELAY_S=0` can therefore still
both start one for the same job; the loser idles for `IDLE_TIMEOUT_MIN` and holds its memory. With a delay on
every host but one, the others act only when the first did not (it is full, paused or down).

**Shared host.** On a Mac that also does other work:

- `runnerctl init ... --slots 1`: one VM (4 vCPU, 8 GB) at a time;
- `LOAD_MAX` below the core count, so no VM starts while the other work is busy;
- `START_DELAY_S=60`, so a dedicated host takes the job first;
- `MIN_FREE_GB` high enough for the other work plus 10-20 GB per job. Prune keeps the previous image (70-90
  GB) as well as the current one: on a small disk, delete it by hand (`tart delete <previous image>`) once the
  new one has proven itself.

Set them in `config.env`, then `runnerctl restart`.

**Automatic pause.** After 3 VM starts in a row have failed, the supervisor pauses itself: it writes the pause
flag with the reason, and its heartbeat drops to 0 slots at once, so new runs route hosted instead of waiting
for a runner that never comes. A failed start is a clone, registration or boot that raised an error, or a VM that
went away (exit, idle timeout, `MAX_JOB_MINUTES`) without its runner ever being online. Any runner that
comes online sets the count back to 0; stopping the host never counts. Only `runnerctl resume` ends the
pause ([section 9](#9-troubleshooting)).

Controls:

- `runnerctl pause` / `resume`: no new VMs (heartbeat slots 0); running jobs finish.
- `runnerctl stop`: no new VMs, heartbeat `0 0` at once (every new run hosted), running jobs finish, then
  the supervisor exits and launchd leaves it stopped. `runnerctl stop --now` also kills the VMs and deletes
  this host's runner registrations. `runnerctl start` brings it back, but a supervisor that is still
  running keeps the config it read when it started (`start` says so and does nothing).
- `runnerctl restart`: apply a changed `config.env` or image. It stops new VMs, waits (at most
  `MAX_JOB_MINUTES` + 10 min, saying how many are left) for running jobs to finish, then replaces the
  supervisor process (`launchctl kickstart -k`). If the wait runs out it fails and leaves the drain
  running; run it again later. `runnerctl restart --now` kills the VMs first (as `stop --now`).
- On GitHub: `gh variable set SELF_HOSTED_MACOS --body off --repo <owner>/<repo>` makes every new run hosted.
- `runnerctl status`: config, flags (with the reason of an automatic pause), guards, live VMs.
- API budget: the supervisor polls queued jobs every 15 s while a slot is free, else once a minute for the
  heartbeat (2 calls, plus one per active run). When that costs more than 3,000 calls an hour it spaces the polls out, so many active runs cannot
  approach GitHub's 5,000 an hour. A runner-status call that fails never ends a VM's idle timeout early: the
  idle timeout applies only when the status was read.

## 6. Disk hygiene

- Images are named `nostromo-ci-xcode-26.4.1-<yyyymmdd>`; per-job VMs `nostromo-ci-run-<HOST_ID>-s<slot>-<hex>`.
- No clone below `MIN_FREE_GB` free.
- Live means recorded in the supervisor's state (written before a VM is cloned) or a run VM with a running
  process, also while a stop drains. `selftest` and `image verify` clones are `nostromo-ci-verify-<HOST_ID>-<hex>`,
  which prune never deletes (delete a leftover with `tart delete`).
- At start, hourly and on `runnerctl prune`: delete every `nostromo-ci-run-*` VM that is not live
  (orphans of a crash) and its `$TMPDIR/nostromo-ci/<vm>/` folder, `tart prune --entries=caches --older-than=7`, and delete `nostromo-ci-xcode-*`
  images other than `IMAGE` and the newest previous one. `IMAGE`, the newest previous image and anything
  without the `nostromo-ci-` prefix are never deleted. Leftover registrations named `<HOST_ID>-s…` that
  are not busy are deleted too.
- Budget (unverified): an image is about 70-90 GB (Xcode plus the iOS, tvOS and watchOS runtimes), plus
  10-20 GB per running job; peak about 130 GB.

## 7. The image

One host-side command builds it: `runnerctl image build`. It clones the base, sizes it, boots it headless
with two read-only shares (the provisioning scripts, and a directory holding only the Xcode xip), runs
`vm/provision.sh` inside through `tart exec`, then `vm/verify-image.sh`, and shuts it down.

- **Path B (recommended, licence-clean, the operator's choice):** base `ghcr.io/cirruslabs/macos-tahoe-base:latest`
  plus the operator's own `Xcode_26.4.1.xip`, downloaded with his Apple account (always a human step).
- **Path A (faster, not used by default):** a Cirrus image that already contains Xcode 26.4.1
  (`macos-tahoe-xcode:26.4.1` if that tag exists). Leave out `--xcode-xip`; provisioning links
  `/Applications/Xcode_26.4.1.app` to the installed 26.4.1. Cirrus's templates are MIT; whether Xcode inside a
  public image is redistributable is Apple's licence question, left to the operator.

Provisioning produces, and verify asserts, one line per item: `/Applications/Xcode_26.4.1.app` selected,
`xcodebuild -version` 26.4.1, licence accepted, first launch done; the iOS, tvOS and watchOS platforms
(`ci_watchos_sdk.sh --check` needs the watchOS and tvOS SDKs) and an `iPhone 17` simulator; `swift`, `git`,
Homebrew, a `python3` ≥ 3.11 first on the runner's PATH (the policy tests use `tomllib`) and rustup;
passwordless `sudo` for `admin`, auto-login, no sleep, screensaver, Spotlight or automatic updates; the
pinned Actions runner (`scripts/selfhosted/runner-version.env`, sha256-checked) with the hook; the runner
LaunchAgent; `/usr/local/nostromo-ci/image.json` (Xcode, runtimes, runner version, build date, the commit of
the scripts).

**Monthly refresh** (and on every Xcode bump): `git -C ~/nostromo-ci-runner-src pull --ff-only`, build a new
`<image>` with today's date (bump `runner-version.env` first if a new runner is out), `runnerctl image verify
<image>`, `runnerctl use-image <image>`, `runnerctl restart`. `image build`, `image verify` and `selftest` each boot
a third macOS VM, so they refuse while the pool has live VMs or the supervisor is running unpaused: run
`runnerctl pause`, wait until `runnerctl status` shows no VMs, build and verify, then `runnerctl resume`. Prune keeps the previous image
for a quick switch back (`runnerctl use-image <previous>`). The runner self-updates, so a stale image still
works, only slower to start.

**A second host:** repeat Human steps 1-8 on it with a different `--host-id` and a `START_DELAY_S`
([section 5](#5-resource-limits-and-controls)). Capacity adds up automatically.

**Licences:** check the `LICENSE` of the Tart release you install (it was Fair Source with a free tier of
100 cores and an exemption for personal devices; newer releases are reported as FSL). One 12-core personal
Mac is well inside the free use, but read the licence in the repo you install from. Apple's macOS licence
allows two extra macOS copies in VMs per Mac, hence the 2-slot cap in code.

Alternatives considered and rejected: **Anka** (commercial licence); **UTM** (no supported headless
automation); **Lume** (younger, smaller ecosystem; a viable fallback, its CLI is Tart-like); **Cilicon** and
**Tartelet** (GUI-first runner managers that would put a third-party binary in the trust path instead of
code we review); **Orka**, **EC2 Mac**, **Cirrus Runners** (hosted, cost money); raw
**Virtualization.framework** (we would be rewriting Tart).

## 8. Rollout stages and how success is judged

Stages are values of `SELF_HOSTED_MACOS`. Each step forward or back is one `gh variable set`, with no PR.
The baseline is the 2026-12-16 measurement in docs/ci.md plus a fresh
`scripts/ci_runner_report.py --repo <owner>/<repo> --since 7`, taken on hosted only, before stage 1. The holds
are run counts, not days (operator decision, 2026-12-27).

| Stage | Value | Hold for | Promote when (self-hosted vs the same job on hosted in the same window) |
|---|---|---|---|
| 1 Pilot | `pilot` | 20 self-hosted runs of `Python tooling tests (macOS-only set)` | No legitimate run refused by the hook. 0 pool-caused failures. The same tests executed and the same allowed skips as hosted. Queue wait p90 ≤ 3 min (VM boot included). The satellite unaffected (operator's judgement; the supervisor never logged a memory-pressure or disk guard during a job). No windows on the host display. |
| 2 Shards | `shards` | 30 self-hosted runs of the shards | Shard green run time p50 within +20% of hosted. The `Executed N tests` total equals hosted's for the same commit. No `MotherDetailWidthConstraintTests` skip. Flake rate ≤ hosted's. 0 lost runners on the pool. `Swift tests (Mac app)` push-to-verdict p90 below the baseline. Hosted macOS minutes down ~40%+. |
| 3 All | `all` | ongoing | Kit, iOS, tvOS, bundle and Rust macOS green rate and run time within the same bounds; overall PR macOS end-to-end p90 below the baseline; "not acquired by Runner" near 0. |

`scripts/ci_runner_report.py` prints the starvation table split by pool (jobs, queue wait p50/p90, green
run time p50/p90, runner minutes, green, test or build failures, step timeouts, lost runners, cancelled by
a newer push) and the flake rate per pool (red on one attempt, green on a later attempt of the same
commit).

**Roll back** (`gh variable set SELF_HOSTED_MACOS --body off --repo <owner>/<repo>`) at once if:

- any merge is blocked by the pool;
- a job sits "Waiting for a runner" for more than 15 minutes with the heartbeat fresh;
- the hook refuses a legitimate run;
- the host's disk guard trips twice in a day.

**Runs already queued on the label are rescued automatically.** `.github/workflows/ci-pool-watchdog.yml` (every 10
minutes, `scripts/ci_pool_watchdog.py`) looks for `CI` runs with a job queued on the label for 20 minutes or
more while the pool cannot take it: the tier is off, or no host has a fresh heartbeat that offers slots or
shows a running job (all are down, stopped, or paused or guarded with nothing left running). While the tier
is off and no heartbeat variable exists at all, the pool was never configured and it makes no API call. It cancels such
a run (force-cancels it after 90 s, because GitHub otherwise gives a dead host's job 5 minutes), waits until it
has ended and requests **Re-run all jobs**, so `changes` routes again, now hosted. To save the wait, do the same by hand (never "Re-run failed jobs").

- It never changes `SELF_HOSTED_MACOS`, and it does nothing while the tier is on and the pool has slots or
  is running a job: **a slow but alive pool is still a person's call.**
- Cancelling a run also ends its jobs that are running. With the tier `off` that includes jobs still running
  on the pool, if another job of the same run has waited 20 minutes.
- It leaves alone: attempt 3 or later (so it acts on a run at most twice), runs from forks, and a person's
  dispatch on `main` (re-run by the workflow token it would pass for the scheduled full run).
- A run that a newer push to the same pull request or to `main` has replaced is cancelled but not re-run: the
  re-run would cancel the newer run, or take its place in the queue.
- It inspects with at most 40 API calls and rescues at most 10 runs a tick, oldest first; the rest wait for
  the next tick. GitHub may start scheduled workflows late.

The automatic re-run (docs/ci.md) never re-runs a failed self-hosted job for the
same reason: re-running failed jobs reuses the run's stale routing and could queue on a dead host.

## 9. Troubleshooting

- **A job is stuck "Waiting for a runner" on `nostromo-macos-vm`.** Check the heartbeat variable's age
  (Settings → Secrets and variables → Actions → Variables) and `runnerctl status` on `<runner-host>`. If
  the host is down or guarded, the watchdog cancels and re-runs the run within about 30 minutes
  ([section 8](#8-rollout-stages-and-how-success-is-judged)); set the tier `off` so no new run follows it. If the
  pool is alive but slow, nothing happens by itself: set the tier `off`, or cancel the run and **Re-run all
  jobs**. GitHub cancels a job that never gets a runner after 24 h.
- **The pool paused itself.** `runnerctl status` shows `auto: 3 VM starts failed in a row (<last reason>); ...`.
  Read `supervisor.log` and the last `vm-<name>.log`, fix the cause, run `runnerctl selftest` until it passes,
  then `runnerctl resume`. A short GitHub outage can cause it too (no runner could be registered): then
  the selftest passes at once.
- **A run was cancelled and re-run by the watchdog.** The run shows "canceled by github-actions[bot]" and a
  new attempt. The log and summary of the `CI self-hosted pool watchdog` run at that time have one line
  per run it looked at, with the reason. If the watchdog's own run is red with `cancelled but not re-run; use
  Re-run all jobs`, the run took more than 4 minutes to end or GitHub refused the re-run, and no later tick
  will find it: open the run and do that by hand.
- **The hook refused a job.** The job's "Set up job" log has one `nostromo-ci: refusing this job: <reason>`
  line, then the runner loses contact (the VM powered off). A legitimate run refused means the image's
  repo or the trust rules disagree with routing: roll back to `off` and compare `trust.py` in the image
  (`/usr/local/nostromo-ci/image.json` has its commit) with `main`.
- **A VM did not boot.** `~/Library/Logs/nostromo-ci-runner/` has `supervisor.log` and one `vm-<name>.log`
  per VM. `runnerctl selftest` boots a clone with no job and verifies it. `tart list` shows leftovers;
  `runnerctl prune` removes them.
- **Disk full.** `runnerctl prune`, then `tart list` and delete images you no longer need
  (`tart delete <image>`). Raise `MIN_FREE_GB` if the guard trips too late.

## 10. Human steps

The operator does these on `<runner-host>` and on github.com. No Mother job does any of them.

0. **GitHub settings.**
   - Settings → Actions → General → "Approval for running fork pull request workflows from contributors" →
     **Require approval for all external contributors**.
   - "Workflow permissions" → **Read repository contents and packages permissions**; leave "Allow GitHub
     Actions to create and approve pull requests" off.
   - Branch protection: **no change** (the required check names are unchanged).
   - *Verify:* `gh api repos/<owner>/<repo>/actions/permissions/fork-pr-contributor-approval` must print
     `all_external_contributors`. Check it again before each stage: on 2026-12-27 it was
     `first_time_contributors`. *Rollback:* none needed.
1. **Host power and session.**
   - `sudo pmset -a sleep 0 disksleep 0 autorestart 1 womp 1`.
   - System Settings → Users & Groups → automatic login for your user. **FileVault prevents automatic
     login; keeping FileVault on is accepted:** after a reboot the pool stays down (jobs go hosted) until you
     log in.
   - *Verify:* `pmset -g` shows `sleep 0`; reboot and confirm the session comes back (or that you log in).
   - *Rollback:* `sudo pmset -a restoredefaults`.
2. **Install Tart and softnet.**
   - `brew install cirruslabs/cli/tart cirruslabs/cli/softnet`.
   - Make softnet setuid as Tart's docs instruct (`sudo chown root "$(brew --prefix)/bin/softnet" && sudo
     chmod u+s "$(brew --prefix)/bin/softnet"`; confirm the current instruction in Tart's docs).
   - Read the Tart `LICENSE` you installed.
   - *Verify:* `tart --version`; `tart run --help | grep -i -e softnet -e clipboard`.
   - *Rollback:* `brew uninstall tart softnet`.
3. **A checkout of `main` for the scripts.**
   - `git clone https://github.com/<owner>/<repo>.git ~/nostromo-ci-runner-src`.
   - Update only by `git -C ~/nostromo-ci-runner-src pull --ff-only` on `main`, then `runnerctl restart`.
   - *Verify:* `git -C ~/nostromo-ci-runner-src log -1 --oneline` is a commit on `main`.
   - Below, `runnerctl` is `~/nostromo-ci-runner-src/scripts/selfhosted/runnerctl`.
4. **Xcode.** Download `Xcode_26.4.1.xip` with your Apple account (developer.apple.com → Downloads, or
   `xcodes download 26.4.1`) into `~/Downloads`.
   - *Verify:* `pkgutil --check-signature ~/Downloads/Xcode_26.4.1.xip` reports Apple.
   - Skip this for path A.
5. **Build the image** (about 1-2 h, 70-90 GB).
   - First write the config the build reads (step 7's `init`; `IMAGE` is the name you are about to build):
     `runnerctl init --repo <owner>/<repo> --host-id MINI1 --image nostromo-ci-xcode-26.4.1-<yyyymmdd>`. On a
     host shared with other work add `--slots 1`.
   - Keep `VM_DISPLAY=1920x1080`: hosted `macos-26` reports no display to copy (section 5).
   - `runnerctl image build --base ghcr.io/cirruslabs/macos-tahoe-base:latest --xcode-xip
     ~/Downloads/Xcode_26.4.1.xip --name nostromo-ci-xcode-26.4.1-<yyyymmdd>`.
   - *Verify:* the command ends with the verify report all OK; `tart list` shows the image.
   - *Rollback:* `tart delete <image>`.
6. **Token.** Create a fine-grained personal access token:
   - resource owner: you; repository access: **only this repo**;
   - permissions: **Administration: Read and write** (GitHub requires it for repo-level self-hosted
     runners; it is powerful, so it never leaves the host Keychain), **Variables: Read and write**
     (heartbeat), **Actions: Read** (queued-job polling); Metadata: Read is automatic;
   - expiry 90 days.
   - Store it with `security add-generic-password -U -s nostromo-ci-runner -a github -w`. It prompts; never
     paste the token on the command line.
   - *Verify:* `runnerctl doctor` prints `token: can list runners`.
   - *Rollback:* revoke the token on github.com, then `security delete-generic-password -s
     nostromo-ci-runner -a github`.
7. **Configure.**
   - `runnerctl init --repo <owner>/<repo> --host-id MINI1 --image nostromo-ci-xcode-26.4.1-<yyyymmdd>` (if
     not done in step 5; `--slots 1` on a shared host), then `runnerctl doctor`.
   - On a shared host, and on every host but one, set `START_DELAY_S` and the other limits in
     `~/.config/nostromo-ci-runner/config.env` ([section 5](#5-resource-limits-and-controls)).
   - Then `runnerctl selftest`: boots a clone with no JIT config, runs verify, checks that no window opened
     on the host, and deletes the clone.
   - *Verify:* all doctor lines OK; selftest OK; `tart list` shows no leftover `nostromo-ci-run-*`.
   - *Rollback:* `rm ~/.config/nostromo-ci-runner/config.env`.
8. **Start the supervisor.** `runnerctl install-agent && runnerctl start`.
   - *Verify:* `launchctl print gui/$(id -u)/dev.nostromo.ci-runner-supervisor` shows it running;
     `runnerctl status`; the repo's Settings → Secrets and variables → Actions → Variables shows
     `SELF_HOSTED_MACOS_HB_MINI1` updating every minute.
   - *Rollback:* `runnerctl stop && runnerctl uninstall-agent`.
9. **Stage 1.** `gh variable set SELF_HOSTED_MACOS --body pilot --repo <owner>/<repo>`.
   - *Verify:* on the next PR, the "Detect changed paths" log says `python-tooling-macos: self-hosted (…)`,
     and that job's "Set up job" shows runner name `MINI1-s<n>-…`. Settings → Actions → Runners shows the
     ephemeral runner appear and then disappear.
   - **One-step rollback:** `gh variable set SELF_HOSTED_MACOS --body off --repo <owner>/<repo>`.
10. **Stages 2 and 3.** `--body shards`, then `--body all`, each after its promotion criteria hold
    (`scripts/ci_runner_report.py --repo <owner>/<repo> --since 7`).
    - *Rollback:* `--body pilot` (or `off`).
11. **Retire.** `gh variable set SELF_HOSTED_MACOS --body off`, `runnerctl stop --now`, `runnerctl
    uninstall-agent`, `gh variable delete SELF_HOSTED_MACOS_HB_MINI1`, revoke the token, `tart delete` the
    images. Delete the heartbeat variable only after a watchdog run with the tier `off`, at least 20 minutes
    after the switch, shows nothing stranded: with no heartbeat variable left, deleting it turns the watchdog off.
12. **Second host.** Repeat steps 1-8 on it with a different `--host-id` and `START_DELAY_S=60`. Capacity adds
    up automatically; no code change.

## 11. Cost and benefit

The hardware is already owned. The marginal cost is electricity (tens of watts under load), about 90-130 GB
of disk and the operator's setup time. Two slots raise macOS capacity from 5 to 7 concurrent jobs, and the
pool can take the shards (70% of macOS minutes) when it is idle. A second Mac mini adds 2 more slots for a
one-time hardware cost. For comparison, an AWS EC2 Mac dedicated host is about $475-$1,438 per month per host
(24-hour minimum allocation), which also gives 2 VM slots, and Cirrus Runners is about $150 per month per
concurrent runner (secondary sources), so $300/month for the same 2 slots. A second mini pays for itself
against either in roughly one to a few months. The fixed costs are the image refresh with each Xcode bump and
the trust surface described above.

Follow-ups, deliberately not in the pool yet: the other macOS workflows (`macos-launch-smoke.yml`,
`mac-scroll-loop.yml`, `test-class-map-nightly.yml`) stay on hosted runners; moving them is a later change
after stage 3.

## 12. What was not verified without hardware

This was written and tested without a Mac running Tart; the tests use fake commands, a fake GitHub API and a
fake clock. Check each item during stage 1 (`runnerctl selftest`, the first pilot runs):

- **`toJSON(vars)` exposes every repo variable to the step.** If it does not, capacity reads 0 and every run
  stays hosted (safe, but the pool is unused). The routing log prints `heartbeat variables seen: N`.
- **softnet's default blocks the LAN** while allowing the internet.
- **`tart --dir` mounts at `/Volumes/My Shared Files/<name>`** in a macOS guest.
- **`tart run --no-clipboard`** exists in the installed Tart and covers macOS guests (`runnerctl doctor`
  checks the flag).
- **`tart exec`** (the guest agent in the Cirrus images) runs provisioning and verify, and runs with
  passwordless `sudo` available.
- **`tart list --source local --quiet`** prints one VM name per line.
- **A JIT runner's queued job lists `labels`**, so busy counting and the supervisor's queued-job poll see it.
- **A job on a label with no registered runner queues** (rather than failing) until a JIT runner appears.
- **The job-started hook sees the job's `GITHUB_*` variables** (`GITHUB_REPOSITORY`, `GITHUB_WORKFLOW_REF`,
  `GITHUB_EVENT_NAME`, `GITHUB_EVENT_PATH`, ...), and the runner only runs hook files named `*.sh`.
- **The hook's VM power-off wins the race** against the first step after a refusal (the hook never
  returns, so the runner should not reach a step at all).
- **`renice` on the Virtualization XPC process** has any effect.
- **Image and clone sizes** (70-90 GB per image, 10-20 GB per job).
- **GUI test parity with hosted `macos-26`:** display size and scale, Metal in the guest, TCC prompts, font
  rendering against the goldens in `ChatTurnViewLayoutTests`. This is why the shards are stage 2, judged by
  executed-test counts and flake rate against hosted.
- **Auto-login in the Cirrus base image** (provisioning falls back to writing it) and `diskutil apfs
  resizeContainer` after `tart set --disk-size`.
- **No host window** during `selftest` (checked with `lsappinfo visibleProcessList`, best effort).
- **The queue counts in the heartbeat** match what GitHub shows for the label at that time.
- **`START_DELAY_S`** lets the other host win in practice: its runner must be online before the delay ends, so
  a boot slower than the delay still gives two VMs (raise the delay then).
- **The watchdog's re-run starts jobs.** It uses the run's `GITHUB_TOKEN`; the only evidence is that
  `ci-rerun-lost-runners.yml` re-runs failed jobs with it. Also unverified: that `force-cancel` ends a run
  whose runner is dead within the 4 minutes the watchdog waits.
