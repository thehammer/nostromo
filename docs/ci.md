# CI

## PR checks

"PR checks" are the GitHub jobs that run on every pull request against `main`
and on pushes to `main`, one push run at a time (see "main: push runs, the scheduled full
run and the red-main issue"). They are defined in `.github/workflows/ci.yml`
(workflow name `CI`) plus the advisory launch smoke workflow below. `ci.yml`
has no workflow-level `paths:` filter, on purpose: a workflow that a path filter
stops from starting never reports its checks, so a required check from it stays
"Expected" and blocks the PR. The Swift jobs are skipped by a *step-level* gate
instead; see "Skipping jobs by path" below.

**Where the macOS work runs:** on `main` after merge, not on the pull request, unless the PR is labelled
`run-macos` (see "macOS checks run after merge"). The "Runner" column is where a job does its work when its
gate is on; otherwise it takes `ubuntu-24.04` and skips its steps.

| Check name | Runner | What it runs | Local equivalent | Typical runtime |
|---|---|---|---|---|
| `Build & Lint` | ubuntu-24.04 | **the aggregate of the four Rust jobs below**: succeeds only if all four did (a `Rust macOS (platform code)` that skipped its steps counts as success). This is the required status check. | fmt, clippy and test together | the slowest of the four |
| `Rust format` | ubuntu-24.04 | `cargo fmt --check` | same | ~15 s |
| `Rust clippy` | ubuntu-24.04 | `cargo clippy --all-targets -- -D warnings`, then `systemd-analyze verify` on the rendered `dist/systemd/nostromd.service` (the Linux primary's unit) | same; the verify step needs a Linux host with systemd | ~2.5 min |
| `Rust tests` | ubuntu-24.04 | **the aggregate of the four Rust shards below** (`scripts/ci_rust_shards.py`): green only if every shard ran, passed and sliced the same list of tests. Its log and job summary name each failed or hung test and list the tests of 10 s or more. | n/a | seconds after the last shard |
| `Rust tests shard 1/4` … `4/4` | ubuntu-24.04 (x4, parallel) | `cargo nextest run --no-fail-fast --partition slice:N/4` (each shard compiles and links the lib, the bins and every test binary, then runs a quarter of the tests; cargo-nextest pinned, no retries). **On a pull request that only changes test files under `tests/`, only the test binaries it can affect**, usually whole in shard 1 with the other three idle; see "How the Rust tests are sharded" and "Selecting Rust test binaries on a pull request". Shard 1 also runs `cargo test --doc`, because nextest skips doc tests. | the same without `--partition` (see `docs/rwx-sandbox.md` for the install) | ~13-19 min |
| `Rust macOS (platform code)` | macos-26 (ubuntu-24.04 when `rsmac` is `false`, where every step is skipped) | `cargo clippy --all-targets -- -D warnings` on macOS (every target, every macOS cfg), then `python3 scripts/ci_rust_macos.py run`: only the tests of the files that hold a `target_os` cfg (four `cargo test` commands, never the full suite; the count of code-identity tests that could not be exercised is reported, see below). Feeds `Build & Lint`. | none: the operator does not run cargo on the Mac; `Rust tests` stays on Linux | see "Where the time goes" |
| `Detect changed paths` | ubuntu-24.04 | `scripts/ci_changes.py` over the PR's changed paths, or on a push to `main` over everything since the last green run; publishes `mac`, `kit`, `ios`, `code`, `pymac`, `rsmac`, `bundle` and `archive` | n/a | ~10 s |
| `Python tooling tests` | ubuntu-24.04 | **the aggregate of the two Python parts below**: succeeds only if both did. This is the required check name, unchanged. | n/a | seconds after the slower part |
| `Python tooling tests (Linux)` | ubuntu-24.04 | `make python-test-linux`: every Python suite minus the registered macOS-only tests, per test file, in parallel (`PY_JOBS`), then `scripts/ci_python_skips.py` (fails on any unallowed skip). Pinned shellcheck 0.11.0 (sha256-checked). | `make python-test-linux` | ~2.5-3 min |
| `Python tooling tests (macOS-only set)` | macos-26 (ubuntu-24.04 when `pymac` is `false`, where every step is skipped) | `make python-test-macos-only`: only the tests registered in `tests/python_platforms.py` (about 64 of about 3,000), then the same skip check | `make python-test-macos-only` | ~1 min of tests |
| `Mac tests shard 1/3`, `2/3`, `3/3` | macos-26 (x3, parallel) | `make mac-test SHARD=<n>`: one third of the `NostromoTests` classes (~10,450 tests in all, serial inside a shard); shard 1 also runs the compile gate | `make mac-test` (all classes) or `make mac-test SHARD=<n>` | see "Where the time goes" |
| `Swift tests (Mac app)` | ubuntu-24.04 | **the aggregate of the three Mac shards** (`scripts/ci_mac_aggregate.py`): green only if every shard ran, passed and reported tests, and the total reaches the floor in `macOS/ci/mac-shards.json`. Takes no macOS slot. | n/a | seconds after the last shard |
| `Swift tests (NostromoKit)` | macos-26 | `make kit-test` — `swift test` over `Shared/NostromoKit`, ~570 tests | `make kit-test` | ~2.5 min |
| `iOS simulator build` | macos-26 | two steps: the generic-simulator compile (`xcodebuild -scheme Nostromo -destination 'generic/platform=iOS Simulator' CODE_SIGNING_ALLOWED=NO build`), then `make ios-test`, the hosted `NostromoTests` bundle (L5, `docs/ios-verification.md`) on the `iPhone 17` simulator, signed ad hoc (`CODE_SIGN_IDENTITY=-`, no team). The name is a required check, so it keeps "build". | `make ios-test` (needs an installed Simulator runtime); `make ios-build` is the device build | compile ~1.7 min; the test step's time is in "iOS L5 timing" below |
| `Launch smoke (advisory)` | macos-26 | see below (path-filtered, advisory; on a PR only with `run-macos`) | `make mac-smoke` | ~5 min |

Every runner is pinned to an explicit image (`ubuntu-24.04`, `macos-26`), never `*-latest`; see
"Runner and action pins" below.

The macOS jobs wait for `Rust format` and, when it failed, fail on Linux without taking a macOS runner
(see "macOS jobs wait for `Rust format`"). A run whose only failures are lost or timed-out macOS runners is
re-run once automatically by `.github/workflows/ci-rerun-lost-runners.yml`, which is not a PR check (see
"Automatic re-run of a lost macOS runner"; "When a Mac check is red" tells infrastructure from a test).

The Linux Rust jobs are also the primary-host smoke: `tests/linux_startup.rs` starts the
real `nostromd` with a tempdir `HOME`, an empty `PATH` and the documented primary
`config.toml`, and asserts a clean startup (see README "Install (Linux)"). The unit check
lives in `Rust clippy`, so the required `Build & Lint` check needs no change.

Every job except the advisory launch smoke can also be dispatched by hand on a
branch, alone or in groups; see "Running CI on a branch (dispatch)" below.

`Test selection (advisory)` (its own workflow, Linux, never required, never fails) reports on every
pull request which Mac test classes a coverage map says the change touches; see "Test selection
(advisory)" below.

`make mac-test` and `make kit-test` remain the local commands; the Swift jobs
run exactly those Makefile targets (the shards add `SHARD=<n>`), so a local
failure and a PR-checks failure are the same failure.

### macOS checks run after merge

GitHub-hosted macOS runners are scarce (1 to 3 run at a time, and GitHub cancels a job that has queued about
3 hours), so **a pull request takes no macOS runner unless it is labelled `run-macos`**. It merges on the Linux
checks alone and the macOS work runs on `main` afterwards. The macOS jobs still start and report **success**
in seconds under their real names, so no required check changes. A green Swift check on such a PR does
**not** mean Swift was compiled.

| Event | `mac` `kit` `ios` `pymac` `rsmac` `bundle` `archive` | `code` (Rust, Linux Python) |
|---|---|---|
| pull request, no `run-macos` label | all `false`, even if the classifier failed | by path |
| pull request with `run-macos` | by path, `true` on any doubt | by path |
| push to `main` | by path since the last green run, `true` on any doubt | the same |
| dispatch, including the scheduled full run | all `true` | `true` |

`Detect changed paths` does this (its `Classify changed paths` step), and when it defers something it also runs a
step named `macOS checks deferred to main`, which writes a job summary. `make ci-remote` reads that step (below).
`Launch smoke (advisory)` runs on `main` pushes as before and on a PR only with the label.

**Opting a pull request in.**

- **The label `run-macos`** applies to runs that start after it is added: add it, then push, or close and reopen
  the PR. "Re-run jobs" reuses the old event and does not see it. The macOS jobs then run by path under the real
  required names, so they gate the merge again. There is no `labeled` trigger, on purpose: any label would start
  a new run and cancel the running one.
- **At once, without a push:** `make ci-remote ONLY=swift DISPATCH=1` (needs write access). Its check names end in
  ` (dispatch)`, so it informs but does not gate.
- **Forks:** only people with triage access can label. A labelled fork PR runs as fork PRs do today
  (`pull_request` event, read-only token, no secrets, hosted runners only). Nothing gains a permission.

**When `main` goes red.** The push run (or scheduled full run) opens the red-`main` issue with the failing checks
and the commits since the last green run. To undo a change, run `gh pr revert <PR number>` (the number ends each
commit subject in the issue) and merge that PR; it needs no macOS runner, and the next green run closes the issue.

**Accepted risks.**

- A Swift PR that does not compile can merge. Its push run on `main` fails and the issue opens; until it is
  reverted, branches cut from `main` are broken too.
- The alert is late: the red-main issue fires when the whole run ends. A starved run can wait about 3 hours, be
  re-run once and wait again, and one stuck push run also holds back later ones. When a newer push run exists there
  is no re-run at all. The [unverified-main issue](#the-unverified-main-issue) is the backstop: it opens once a
  merge has gone 8 hours without a green run. Until a run is green, all the deferred work is unchecked: Swift, and
  also the macOS-only Rust, the macOS Python tests and the app bundle.
- Not every merge gets its own verdict (pushes are classified by path and a pending run is replaced), so an issue
  names a range. The full suite runs every 4 hours if `main` moved, and nightly.
- `Launch smoke (advisory)` failures on `main` still open no issue: the alert watches only the `CI` workflow.

### How the Mac tests are sharded

`Swift tests (Mac app)` is an aggregate (the same pattern as `Build & Lint`) over
three parallel jobs, `Mac tests shard N/3`, each on its own `macos-26` runner
(each builds the bundle itself, ~200 s). The assignment is
`macOS/ci/mac-shards.json`:

- Shards 1 and 2 list classes and run exactly those (`-only-testing:NostromoTests/<Class>`).
- Shard 3 is the **catch-all**: it runs everything *not* listed in 1 and 2
  (`-skip-testing:NostromoTests/<Class>` for each of their classes). A new test
  class therefore always runs, in shard 3, with no config change.
- Classes are never split, so any ordering or shared-state assumption inside a
  class (`MouseQueueTestCase` subclasses, the defaults guard, display tests) is
  unchanged. A cross-class assumption (state one class leaves for another) would
  show as a failure once shard membership changes; fix the test, do not pin it.

Guards (each is a failing check, not a log line):

| Guard | Where |
|---|---|
| a class listed in the config that does not exist (a typo would run zero tests) | `scripts/mac_shards.py` (`make mac-test SHARD=n` and the report step fail) |
| a shard that executed no tests | `scripts/ci_mac_aggregate.py` |
| total executed across shards < `expected_min_executed` | aggregate |
| a skipped, cancelled, failed or missing shard job | aggregate (`needs.<shard>.result` must be `success`; "skipped" fails when Swift paths changed, because a skipped required check counts as passing on GitHub) |
| no shard reported a passing `MotherDetailWidthConstraintTests` case | aggregate (the per-shard step rejects skips) |
| a test run changed the operator's real `~/.nostromo` | `ZRealNostromoGuardShard<n>Tests` (one per shard: a shard runs only its own classes, and `mac-shards.json` lists a class once, so shards 1 and 2 list theirs and shard 3 picks its up as catch-all). Do not rename or move them. |

**Tests never touch the real `~/.nostromo`.** Under XCTest `NostromoHome` (`macOS/Nostromo/Data/NostromoHome.swift`)
resolves every app-state path (`~/.nostromo`, `~/.mother`, `~/.claude`, `~/Library/Application Support`) into a
per-process temporary home that is removed when the test bundle finishes. New code builds such paths from
`NostromoHome` only; `tests/state_path_policy` (in `make python-test`) fails on a direct
`homeDirectoryForCurrentUser` / `NSHomeDirectory()` / `.nostromo` path elsewhere, with a tiny explicit allow-list
for display-only uses. `NostromoStateIsolationTests` pins each store's default path to the test home, and the
`ZRealNostromoGuard*` classes compare the real files tests are known to have touched before and after the run
(sizes and times too when the real app is not running; existence only when it is).

`swift == 'false'` (the path classifier) makes the aggregate green without any
shard, exactly as the single job behaved with its steps skipped. A shard that ran
on Linux with every step skipped reports `success` exactly like one on macOS, and
the aggregate reads no artifact in that case (its download step is gated on
`swift == 'true'` too).

**Rebalancing.** Each shard uploads `shard-<n>.json` (report) for 14 days, and on
`main` pushes also `mac-test-log-shard-<n>` (the full log). Rebalance when shard 3's `make mac-test (shard)`
step passes about 28 minutes or the shards drift more than 20% apart (the rule and the last rebalance are in
"Mac shard assignment rule" below). Download the three logs of one or more green `main` runs, concatenate
each run's three into one file and run

```
gh run download <run id> -p 'mac-test-log-shard-*' -D /tmp/<run id>
cat /tmp/<run id>/mac-test-log-shard-*/mac-test-full.log > /tmp/<run id>.log
python3 scripts/mac_shards.py rebalance --log /tmp/<run id>.log [--log /tmp/<other run id>.log] \
  --balanced-from "<run ids>" --shard1-handicap 100 --write
```

`rebalance` keeps every listed class where it is and moves catch-all classes into shards 1 and 2 (per-class
durations averaged across the logs given); the floor (`expected_min_executed`) is unchanged.
`regenerate` (same flags plus `--floor`) is the full greedy reshuffle, for a new shard layout only: it
moves every class, and a concatenated log has three grand totals, so it needs
`--floor <97% of the sum of the three shards' executed counts>`. `--from-source` estimates from
test-method counts (how the first assignment was made, before any timing log
existed). The floor only guards against an accidental large drop; raise it when
you add many tests.

**macOS slots.** GitHub Free allows 5 concurrent macOS jobs for the account. One
run that does macOS work uses 3 shards + one Kit-then-iOS chain (`iOS simulator build` `needs`
`Swift tests (NostromoKit)`, so they share a slot) + `Python tooling tests`
(`macos-26`, ~5.5 min) = 5, plus `Launch smoke (advisory)` on the PRs it
runs for, which queues briefly. A second overlapping run (or a `make ci-remote`
dispatch) queues behind. Five shards are deliberately not used: they would starve
everything else for ~2 min of gain.

**iOS L5 timing.** First measured run of the `iOS simulator build` job with the hosted
tests (dispatch run 45630865581 on the `feat/ios-test-target` branch, `make ci-remote ONLY=ios`,
2026-11-25): job 6 min 41 s; the unchanged generic-simulator compile step 71 s; the
`make ios-test` step 320 s, of which the 5 tests (2 smoke, 3 harness) executed in 0.04 s, so
the cost is the arm64 simulator build, simulator boot and app install, not the tests. Before
L5 the job was 90-289 s (`docs/test-time-audit.md`). A second dispatch run (45640886579, same
day, while another full Swift dispatch was queued behind the same macOS slots) took 12 min 21 s with the `make ios-test` step at 592 s and
the compile step at 127 s, again with 5 tests in 0.02 s: the step is dominated by runner
speed and contention, 5-10 min. Two runs: treat it as an order of magnitude. The job still
runs after `Swift tests (NostromoKit)` in one macOS slot, so the Kit-then-iOS chain is roughly
9-15 min against the Mac shards' ~22 min, which stay the critical path unless the runner is
contended, as in the second run.
If it needs trimming later, the first lever is dropping the generic compile step, since
`make ios-test` already compiles the app for a simulator; it is kept for now because it also
covers every simulator architecture.

### How the Rust tests are sharded

`Rust tests` is an aggregate (like `Swift tests (Mac app)`) over four parallel jobs, `Rust tests shard N/4`,
each on its own `ubuntu-24.04` runner. Each builds for itself and runs `--partition slice:N/4`. nextest lists
every test of every selected binary and deals them out one by one, so the slices are disjoint and together are
the whole list, and a big binary (the lib's unit tests) is split like the rest. `scripts/ci_rust_shards.py`
holds the rules; each shard asks it what to do in `Plan this shard`:

| Selection (`Select Rust tests`) | Mode | What runs |
|---|---|---|
| the full suite, anything with `--lib`, or more than 40 test binaries | `partitioned` | every shard, `slice:N/4` |
| 40 test binaries or fewer (a pull request that only changes tests) | `single` / `idle` | shard 1 runs all of it unpartitioned; shards 2-4 install and build nothing |

**The aggregate fails closed.** A skipped required check counts as passing on GitHub, and a slice that nobody ran
looks like nothing at all, so each shard uploads a small report (`rust-shard-report-N`, 14 days) and the check is
green only when all of this holds:

- the shard jobs' result is `success`, and all four reports are there;
- the reports agree on the selection, the modes are one of the two plans above, and shard N ran `slice:N/4`;
- in every shard that ran tests, `Test` succeeded, nextest printed its summary, at least one test ran, none failed
  and none was still running;
- partitioned shards listed the same number of tests. Slices cut from different lists would leave gaps.

"Re-run failed jobs" re-runs the failed shards and the aggregate, which reads the other shards' reports from the
earlier attempt. Once those have expired (14 days), use "Re-run all jobs".

With `code` = `false` (docs only) the shards skip their steps and the aggregate passes without reports.
`--partition` is otherwise forbidden: `tests/ci_policy/test_nextest_pin.py` allows this one form and no other.

**Measured.** "Before" is the last 10 green pull request runs of the full suite up to 2026-12-28 (the build and test
rows come from two single runs); "after" is two dispatches of the full suite, 52443566182 (green) and 52443580238 (the proof that a failing test
turns the check red: one deliberately failing test in shard 1, whose doc tests were therefore skipped; cancelled
once `Build & Lint` had reported):

| | Before | After |
|---|---|---|
| `Rust tests` | 26.2 min median (23.8-32.0), one job | 19.7 and 18.3 min from the start of the run |
| Build, per shard | 9.5-13.5 min | 9.0-13.9 min, mean 11.0 |
| Test execution | 13-17 min | 3.2-4.7 min per shard |

The build is now most of the time, and one runner can take half as long again as another for the same build. The
check waits for the slowest of the four, which costs about 2.7 min over an average build.

**Why four.** The build repeats in every shard, so it is a floor that more shards do not lower. Going from 4 to 8
would save about 2 min for four more full builds, and 10 long jobs per run instead of 6. A personal Free account
runs 20 jobs at once, so with three pull requests in flight the queue would eat the gain.

**Why every shard builds.** The alternative is one build job that hands a `cargo nextest archive` to the shards.
It was estimated at about 2.5 min slower (packing, uploading, a second wait for runners, downloading), for a build
output of about 70 GB. With the build spread measured above the two are closer than that estimate: the archive
would wait for one average build, not for the slowest of four. It has not been measured. It is the change to try if
runners become scarce; the slices and the aggregate stay as they are.

`docs/test-time-audit.md` §4.2 decided against splitting while the Mac shards were the critical path. Pull requests
no longer wait for them ("macOS checks run after merge"), so `Rust tests` is the critical path now. The repeated
build costs nothing on a public repo.

### macOS runner starvation: measured 2026-12-16

Hosted `macos-26` runners are the scarce resource (5 concurrent macOS jobs on this account). The last 60
completed `CI` runs on pull requests and `main` (50 PR, 10 push; 2026-12-15 00:46 to 2026-12-16 18:02 UTC;
every attempt counted, from `gh api .../actions/runs/<id>/jobs?filter=all` and each non-green job's
annotations) measured, per job that took a macOS runner:

| Job | macOS jobs | Queue wait p50 / p90 (min) | Run time p50 / p90, green (min) | Runner minutes | Green | Test or build failure | Step timeout | Lost, no test failed | Cancelled by a newer push |
|---|---|---|---|---|---|---|---|---|---|
| `Mac tests shard 3/3` | 73 | 0.6 / 26.6 | 32.5 / 34.4 | 1,927 | 45 | 6 | 5 | 9 | 8 |
| `Mac tests shard 2/3` | 73 | 0.9 / 17.7 | 24.1 / 26.0 | 1,512 | 62 | 0 | 0 | 5 | 6 |
| `Mac tests shard 1/3` | 73 | 0.2 / 19.8 | 23.6 / 25.0 | 1,432 | 60 | 0 | 0 | 5 | 8 |
| `iOS simulator build` | 56 | 4.7 / 17.0 | 17.1 / 20.1 | 861 | 48 | 0 | 0 | 7 | 1 |
| `Rust macOS (platform code)` | 52 | 3.9 / 13.5 | 18.9 / 22.7 | 676 | 35 | 3 | 0 | 10 | 4 |
| `Swift tests (NostromoKit)` | 76 | 0.1 / 13.1 | 9.3 / 10.6 | 561 | 60 | 2 | 0 | 10 | 4 |
| `Python tooling tests (macOS-only set)` | 37 | 0.1 / 24.9 | 0.6 / 0.8 | 22 | 34 | 0 | 0 | 1 | 2 |
| `Launch smoke (advisory)` (its own workflow, its last 60 runs) | 60 | 4.4 / 15.9 | 4.7 / 5.8 | 232 | 49 | 0 | 0 | 11 (cancelled) | n/a |

"Lost, no test failed": all 47 in `CI` carried `The job was not acquired by Runner of type hosted even
after multiple attempts`. The job never got a runner, waited 15-62 minutes, ended `cancelled` with no step,
and the aggregate then failed ("shard N uploaded no report"). Such jobs use no runner minutes, and their
wait is not in the queue column. "Step timeout": `make mac-test (shard)` hit its 35-minute step limit,
always on shard 3 (the catch-all), whose green p90 was 34.4 minutes.

How often each gate was `true` on the 50 pull-request runs (at the time all were `true` on a push to `main`): `mac` 36,
`kit` 36, `ios` 23 of the 46 runs that reached it, `rsmac` 23, `pymac` 14. In the other 4 runs Kit had been
cancelled, so `iOS simulator build` was skipped at job level and posted its check under the raw `name:`
expression, as "Skipping jobs by path" describes.

The optional self-hosted pool ([docs/self-hosted-runners.md](self-hosted-runners.md)) adds macOS capacity
for exactly this; `scripts/ci_runner_report.py` repeats the table below split by pool.

What dominates:

- **Minutes:** the three Mac shards are 70% of the 6,991 macOS runner minutes (4,871), shard 3 alone 28%.
  iOS, Rust macOS and Kit are the other 30%.
- **Failures:** 20 of the 60 runs were re-run by hand at least once (10 of them two or more times, one
  four times). Of the 96 non-green macOS jobs, 47 never got a runner, 33 were superseded by a newer push
  (correct, not a failure), 5 were shard-3 step timeouts and 11 were test or build failures. Linux jobs
  failed on their own less often: `Rust tests` 29 times, `Rust clippy` 4, `Python tooling tests (Linux)` 2,
  `Rust format` once in 95 attempts.
- **Replaying the re-run rule** below over attempt 1 of the 60 runs: 12 would have been re-run
  automatically (a lost runner in 9, a shard-3 timeout in 3). Eight of those 12 were re-run by hand, and
  in 7 of the 8 the second attempt lost a runner again.

### Mac shard assignment rule

The catch-all (shard 3) runs every class that shards 1 and 2 do not list, so every new test class makes it
longer until someone rebalances; it is the shard that hit the 35-minute step limit. The rule:

- Rebalance by **moving whole classes out of the catch-all** into the listed shards, longest first, each
  into the lighter listed shard, only while the move leaves that shard no heavier than the catch-all
  (`scripts/mac_shards.py rebalance`). Listed classes stay where they are, so the set of classes each
  shard runs together changes as little as possible. `regenerate` (a full reshuffle) is for a new layout.
- Weigh classes by their per-class durations from the `mac-test-log-shard-<n>` artifacts of green `main`
  runs (averaged across the runs given). Shard 1 carries the compile gate (`--shard1-handicap 100`: the
  step took 1.7 minutes p50).
- `ZRealNostromoGuardShard<n>Tests` never move (`tests/ci_policy/test_mac_shard_coverage.py` holds each
  in its shard), the `Review*` pins stay, and classes are never split.
- Target: the three `make mac-test (shard)` steps within about 20% of each other, each at least 5 minutes
  under the 35-minute step limit. Do not add a fourth shard: more runners per run is more starvation.
- `expected_min_executed` does not change: a rebalance runs the same tests.

The rebalance of 2026-12-16 (weights: the mean of green `main` runs 49780342373 and 49692563902). Test
seconds per shard; shard 1 also runs the 100 s compile gate:

| | Shard 1 | Shard 2 | Shard 3 (catch-all) |
|---|---|---|---|
| Before, test seconds | 916 | 1,014 | 1,604 (75% over shard 1) |
| After, test seconds | 1,122 | 1,206 | 1,206 (within 8%) |
| Job time p50, measured before / predicted after (min) | 23.6 / about 26.4 | 24.1 / about 27.3 | 32.5 / about 26.3 |

Moved out of the catch-all: `TrackerStructureEditingTests` (79 s), `GitHubSignedOut404HintTests` (66 s)
and `RunCommandSheetTests` (61 s) to shard 1; `MotherDetailScrollTests` (158 s), `SidebarKeyboardFlowTests`
(34 s) and `FollowModelTests` (under 1 s) to shard 2. The longest shard of a run drops from about 32.5 to
about 27.3 minutes and shard 3's step from 32 to about 26, 9 minutes under its limit. macOS minutes per
run are unchanged.

### Automatic re-run of a lost macOS runner

`.github/workflows/ci-rerun-lost-runners.yml` (`CI rerun lost macOS runners`) runs when a `CI` run
completes (`workflow_run`) and calls `scripts/ci_rerun_lost_runners.py`, which calls
`POST /actions/runs/{id}/rerun-failed-jobs` **at most once**. Its log prints the decision and the reasons.

It re-runs only when all of these hold:

- the run is attempt 1 of a `pull_request` run, a `push` run or the scheduled full run, concluded `failure`
  or `cancelled`, and is not from a fork. The scheduled full run is a `workflow_dispatch` on `main` triggered
  by `github-actions[bot]`; a person's dispatch is never re-run;
- and no newer run of `CI` exists for a different head commit of the same pull request or, for a push run,
  of `main` (a re-run of an older `main` push run would wait in the push group and replace the newer push run
  pending there). For the scheduled full run, any newer scheduled full run supersedes it, at any commit;
- every job that did not pass ran on a macOS runner and shows infrastructure, not a test: it timed
  out; or it was cancelled and carries a lost-runner or timeout annotation (`not acquired by Runner`,
  `has timed out`, `exceeded the maximum execution time`, `received a shutdown signal`, `lost
  communication with the server`); or it failed with no failed step (a lost runner); or a step failed and
  the job carries one of those annotations. The Linux aggregates `Build & Lint`, `Rust tests`,
  `Swift tests (Mac app)` and `Python tooling tests` are ignored: their verdict follows their parts, and the
  re-run re-runs them.
  The ` (dispatch)` suffix that a full run puts on every job name is ignored when matching.

It never re-runs:

- when any Linux job failed (`Rust format`, `Rust clippy`, a `Rust tests` shard, `Python tooling tests (Linux)`,
  `Detect changed paths`, or a macOS job that ran on Linux), so a real failure stays red and visible;
- a macOS job that failed a test or build step without such an annotation (the "Due to capacity
  constraints" warning appears on healthy jobs too and is not evidence);
- a job cancelled by a newer push (`Canceling since a higher priority waiting request`), by a person or
  the self-hosted pool's watchdog (`The run was canceled by @...`, which GitHub also puts on jobs that were
  still queued; the watchdog re-runs its runs itself), or with no lost-runner or timeout annotation at all;
- the advisory `Launch smoke (advisory)` (it is a separate workflow anyway);
- attempt 2 or later, including a run someone has already re-run by hand;
- a job that failed on the self-hosted pool (label `nostromo-macos-vm`), whatever its annotations: the
  reason reads "self-hosted job: re-run all jobs after checking the pool, so routing is decided again".
  "Re-run failed jobs" would reuse the run's routing and could queue on a dead host; a person checks the
  pool and uses **Re-run all jobs**, so `Detect changed paths` routes again.

A re-run started with the workflow token keeps `github-actions[bot]` as its triggering actor, so attempt 2 of
a full run still counts as a full run. While it runs, the dispatcher starts no other.

Why only once: each attempt takes macOS runners from every other PR, and in the measured window 7 of the 8
hand re-runs after a lost runner lost a runner again. A second infrastructure failure is left for a person.
A shard-3 timeout is re-run once too; a hang that repeats is red on the second attempt. Accepted: a
shard that failed a test and then also hit the step timeout counts as a timeout and is re-run once; the
failing test is red again on attempt 2.

Security: the workflow runs from `main` with `actions: write`, `checks: read` (for the annotations) and
`contents: read`. It checks out only `scripts/ci_rerun_lost_runners.py` of `main`, by explicit ref,
without persisting credentials, passes only the numeric run id from the event, and never runs pull request
code; the script reads the rest from the API, and decides which dispatches are the scheduled full run (the
workflow's `if:` admits every dispatch). `tests/ci_policy/test_ci_rerun_lost_runners.py` fails if the
workflow gains `pull_request_target` or another trigger, a checkout of any other ref, an expression inside
`run:` or another permission. GitHub runs a `workflow_run` workflow only from the default branch, so it
starts working once merged.

### Self-hosted macOS pool (optional)

An opt-in pool of throwaway macOS VMs (Tart) on an operator's Mac can take macOS jobs from the hosted
`macos-26` runners. It is off unless the repo variable `SELF_HOSTED_MACOS` names a tier (`pilot`: the
macOS-only Python set; `shards`: plus the three Mac shards; `all`: every macOS job in `ci.yml`). The
`changes` job's "Choose macOS runner pool" step routes a run to the label `nostromo-macos-vm` only for a
trusted trigger (push to `main`, dispatch, a PR from a branch of this repo not by Dependabot), a fresh pool
heartbeat and a pool that is not saturated; anything else, an error included, is hosted, so with the
variable unset every job runs where it did before. Check names do not change. The in-VM job-started hook
is the security boundary, not the routing. A run left queued on a pool that is off or dead is cancelled and
re-run from the start by `ci-pool-watchdog.yml` after 20 minutes
([rollback](self-hosted-runners.md#8-rollout-stages-and-how-success-is-judged)). Design, security model, rollout and the operator's setup steps:
[docs/self-hosted-runners.md](self-hosted-runners.md). Turn it off with
`gh variable set SELF_HOSTED_MACOS --body off`.

### macOS jobs wait for `Rust format`

`Mac tests shard N/3`, `Swift tests (NostromoKit)`, `iOS simulator build`, `Python tooling tests
(macOS-only set)` and `Rust macOS (platform code)` `need` `rust-fmt` as well as `changes`. When `Rust
format` failed they take no macOS runner: `runs-on` falls back to `ubuntu-24.04` and their first step,
`Stop when Rust format failed`, fails the job ("Rust format failed on this commit"). They fail; they are
never skipped, because a skipped required check counts as passing and a job skipped at job level posts
its check under the raw `name:` expression. Every check keeps its name and the aggregates see `failure`.
The four jobs' job-level `if:` is `!cancelled() && needs.changes.result == 'success' && <dispatch
selector>`: a dispatch with `only=swift` (where `Rust format` is skipped) still runs them on macOS, and a
failed `Detect changed paths` still skips them as before. `iOS simulator build` keeps its `if:` (it already
uses `!cancelled()`). No job-level `if:` may read `needs.rust-fmt` (`tests/ci_policy/test_ci_dispatch.py`).
On the Linux fallback the `failure()` upload steps still run and warn that they found no files.

Measured cost and benefit: `Rust format` ends 27 s (p50; 32 s p90) after it is queued, which is now the
delay before the macOS jobs ask for a runner. In the window it failed once in 95 attempts, and that attempt
spent 109 macOS minutes on a head that was already red. `Rust clippy` (about 2.5 minutes) and `Rust tests`
(about 17) are not waited for: they would delay every run far more than they would save.

### When a Mac check is red

1. **No steps at all**, annotation `The job was not acquired by Runner of type hosted even after multiple
   attempts`: a lost runner. Infrastructure.
2. **`Canceling since a higher priority waiting request`**: superseded by a newer push. Read the newer run.
3. `make mac-test (shard)` failed with **`The action ... has timed out after 35 minutes`**: a step timeout.
   Infrastructure when the shard was just slow (compare with the table above); a hang when `Last tests
   started (diagnosis)` names the same test on a second attempt.
4. A test or build step failed with **`Process completed with exit code N`** and no timeout: a test or
   build failure. Read the step log and the xcresult artifact. Never re-run it to green.
5. **`Stop when Rust format failed`**: run `cargo fmt` (in the RWX sandbox) and push.
6. `Swift tests (Mac app)` says **"shard N uploaded no report"**: look at shard N; it is one of the above.

Cases 1 and 3 on attempt 1 are re-run once automatically (see the `CI rerun lost macOS runners` run for the
reasons). If attempt 2 fails the same way with no test failure it is still capacity: re-run by hand once
more at most (`gh run rerun <id> --failed`), and if that fails too, report it instead of spending more
macOS runners.

### Known flakes in `Rust tests`

`Rust tests` has no retries (`.config/nextest.toml`), and that stays: a retried pass hides the race.
When a test passes on a re-run, find the race. Panics at `tests/support/ws_rig.rs` (`timed out
waiting for …` in `Conn::pull`) come from the 5 s per-frame `READ_TIMEOUT`. The wait is usually for
a frame that was never going to come, not for a slow one. Read the `unread so far` list first.

**The 2026-12-17 cluster (fixed).** Three races, all in the tests, none in the daemon. Measured in
the RWX sandbox (4 vCPU, like the runner), with the binaries looped while the whole suite ran
alongside as load:

- `act_images::switching_device_messages_off_or_ending_the_session_deletes_a_queued_picture`:
  `Refused(FocusClosed)` where `Queued` was expected. The cause was the rig's `App::set_gate`, copied
  in `act_world.rs`, `act_images_world.rs` and `act_questions.rs`. The daemon re-sends the operator app
  the current gates on every switch, as they stood *before* the switch. The helper left that frame
  unread, and the next `set_gate(true)` matched it at once and returned before the satellite had
  reopened. The device message sent next raced the reopen. The helpers now drop old gate frames
  before switching. Under load (12 nextest threads plus 4 busy loops) this failed in 4 of 6
  iterations before the fix and 0 of 15 after.
  `act_images::the_rigs_switch_returns_only_once_the_satellite_has_switched` is the guard. It fails
  every time against the old helper.
- `approval_cards_privacy` (any test that runs `scenario`): `timed out waiting for an approval card`,
  with only two `ApprovalPending` frames unread. (Their `devices_may_answer: false` means nothing:
  every device copy has its push facts stripped.) The cause was the test's `attach()`. It sent
  `FocusList` and `SessionAttach` back to back, but the primary routes an attach only for a focus
  the host has already published to it. It learns that from the host's published registry and from
  the `FocusList` answer. When the attach got there first, the primary refused it (`stays_on_host`). `phone_record()` swallowed the
  refusal, so the phone had no attach, no transcript and no card. Sending the attach first
  reproduces the CI failure exactly (fails at ~6 s with the same unread list). `attach()` now waits
  for the list's answer, and `scenario` checks that every paired device's attach took, so a refused
  attach can't pass the "was sent no canary" tests by default.
- `session_sharing_privacy::a_session_kept_on_the_mac_between_two_requests…` and
  `…_marked_restricted_between_two_requests…`: a `focus_registry_updated` that still named the kept
  session reached the phone after the keep. This is privacy-shaped, and it is not a leak. A
  satellite's published frames leave in order but paced, 40 a second (`PUBLISH_SPACING`), and its
  routed replies are not paced. So a registry filtered *before* the keep can reach the phone after
  the second reply. With the pacing slowed to 300 ms, the frames that named the session were all
  filtered before the keep started, and the one filtered after it listed the session under an opaque
  id. Load turned this up 1 time in 25 iterations. The test counted every frame read after the keep
  as sent after it. It now starts its "after" window at the satellite's first registry that no
  longer names the session but still lists the rest (filtered after the keep: every frame
  published before it has arrived by then). Before that frame, routed replies are still held to the
  rule, and no frame may name a kind that is never shared. Two mutations prove it still catches a
  leak: with a daemon that replays the registry as it was filtered before the keep, it fails 6 of 6
  runs, and with the old window and slowed pacing it fails every run.

Neither a longer `READ_TIMEOUT` nor a nextest `test-group` would have fixed any of these: each wait
was for a frame that was never sent, or the frame was in the window by design. The guards are the
self-test above, the attach check in `scenario` and the publish barrier in
`a_change_between_two_requests`. When writing a test against the rig, wait for the frame that
proves the step happened (the reply to *this* request, the snapshot of *this* attach, a frame
published after the change), never for one that only looks like it.

### The Swift jobs

- **Three gates.** `mac` gates the shards and the `Swift tests (Mac app)` aggregate, `kit` gates NostromoKit,
  `ios` gates the iOS build (see "Skipping jobs by path"). On a push to `main`, or a PR labelled `run-macos`, a
  Mac-only change leaves Kit and iOS on Linux runners with their steps skipped; an iOS-only change leaves the
  three shards and Kit on Linux. A PR without the label leaves all of them on Linux.
- **Superseded jobs are cancelled, not run.** `Python tooling tests (Linux)` and `(macOS-only set)` have
  concurrency groups (`python-tooling-linux-<event>-<ref>`, `python-tooling-macos-<event>-<ref>`,
  `cancel-in-progress` only for `pull_request`), and so does
  `Launch smoke (advisory)` in `macos-launch-smoke.yml` (`launch-smoke-<event>-<ref>`); before
  this a superseded push's job still ran to completion. `iOS simulator build` does not start
  when `Swift tests (NostromoKit)` was *cancelled* (`needs.swift-tests-kit.result != 'cancelled'`),
  so a newer push does not leave a stale iOS job in the macOS queue. A failed or
  dispatch-skipped Kit job still lets iOS run. Accepted consequence: if Kit hits its 30-minute
  timeout and GitHub reports that as `cancelled`, iOS does not run on that head and the
  required `iOS simulator build` check stays "Expected" until the failed jobs are re-run. That
  blocks the merge (fails closed); it never passes silently. Runs on `main` are never cancelled.
- Same pins as the launch smoke: `macos-26` and
  `sudo xcode-select -s /Applications/Xcode_26.4.1.app`. A toolchain bump is a
  diff in `ci.yml`, not an unexplained change.
- `Swift tests (Mac app)` installs **Fira Code Nerd Font** (v3.4.0, verified
  against a pinned SHA-256) before testing. The app's mono font is that font
  (`Theme.firaCode`), a developer has it installed, a hosted runner does not,
  and without it AppKit falls back to SF Mono, whose line metrics differ —
  `ChatTurnViewLayoutTests`' rendered-height goldens (recorded with Fira Code)
  then come out several to ~120 pt short. If you regenerate those goldens or
  bump the font, update the version and checksum in `ci.yml` together.
  `ChatTurnViewLayoutTests` and `MarkdownCodeBlockTests` now check for the font in
  `setUpWithError` and FAIL with "Fira Code Nerd Font is not installed" instead of
  eight height mismatches. On a laptop without the font, `NOSTROMO_ALLOW_MISSING_FIRA=1`
  turns that failure into a skip (CI never sets it). Run Mac tests with
  `-scheme NostromoTests` (the `Nostromo` scheme builds the app and runs no tests).
- Concurrency is per job, event and ref; a newer push to a PR cancels the older
  run. A running push run of `main` or dispatch is never cancelled; a push run that is
  still pending is replaced by a newer one (see "Concurrency").
- **There is no dependency cache.** The Mac app has one remote package, SwiftTerm,
  pinned exactly to 1.18.0 in the project and in
  `macOS/Nostromo.xcodeproj/project.xcworkspace/xcshareddata/swiftpm/Package.resolved`
  (plus swift-argument-parser); NostromoKit fetches Hudson and, through the
  vendored `Shared/A2UI` package, swift-collections (pinned exactly to 1.2.1). A2UI
  is vendored (`Shared/A2UI`, see its README) rather than a package dependency: its
  package runs a build-tool plugin, which would need `-skipPackagePluginValidation`,
  and is a ~620 MB monorepo clone. A cache of the SwiftPM source checkouts was built and measured and did
  not help (33 s with a hit, 19-45 s without: the time is `xcodebuild` resolving
  the package graph, not the download), so it was removed. See "Measured and not
  shipped" below.
- **There is deliberately no DerivedData cache.** Restoring stale DerivedData
  could let a stale build product mask a failure, which is the failure class
  that let #345 through.
  SwiftTerm 1.19+ has a build-tool plugin that command-line
  `xcodebuild` rejects without `-skipPackagePluginValidation`: do not upgrade
  it without deciding that flag's place in `make mac`, CI and the smoke.
- On failure the jobs upload the `.xcresult` bundle (`swift-tests-mac-xcresult`),
  the NostromoKit log (`swift-tests-kit-log`) or the iOS build and test logs
  (`ios-simulator-build-log`: the compile log and `iOS/build/ios-test-full.log`) for 14 days. The Makefile filters
  `xcodebuild` output down to a few lines, so the xcresult is where per-test
  detail lives.
- Reproduce a failure locally with `make mac-test` / `make kit-test`.
  Runner-only differences to keep in mind: one virtual display, a hosted
  (shared, sometimes loaded) machine, and no user-installed fonts. Tests must
  not depend on a particular display setup, on wall-clock run-loop pump
  durations, or on fonts that are not installed by the workflow.

#### watchOS

Both `Swift tests (NostromoKit)` and `iOS simulator build` have a step `Require the watchOS SDKs`
(gated on their own output, `kit` / `ios`) that runs `scripts/ci_watchos_sdk.sh --check`. It prints
`xcodebuild -version` and `xcodebuild -showsdks` in full and requires a `watchos` and a `watchsimulator`
SDK (matched by the `-sdk` identifier at the end of a line, not by the word in a path). When one is
missing it tries `xcodebuild -downloadPlatform watchOS` once (printing how long it took) and re-checks;
if the SDKs are still missing the step fails with one line naming the Xcode path and version and saying
the watchOS platform is not installed on this runner image. The job fails, not warns, so a required
check never dies with an obscure "platform not found" from inside a build.

`Swift tests (NostromoKit)` then runs `Build NostromoKit for watchOS` after `make kit-test`.
`scripts/ci_watchos_sdk.sh --kit-decision Makefile Shared/NostromoKit/Package.swift` decides:

- The Makefile has a `kit-build-watchos` rule: run `make kit-build-watchos` with `pipefail`, the output in
  full in the job log and in `$RUNNER_TEMP/kit-build-watchos.log`. A build failure fails the required check.
- No such rule and `Package.swift` has no `.watchOS(` platform (comments do not count): one plain line,
  `NostromoKit does not declare watchOS yet (no .watchOS in Package.swift); watchOS build not run`, and
  success. That is "nothing to build yet", not a skipped test.
- No such rule but `Package.swift` declares `.watchOS(`: the step fails, so a renamed or deleted target
  cannot silently stop the build.

The watchOS Makefile target and the `.watchOS(` platform arrive together in PR #689, so nothing in
`ci.yml` has to change when it merges, in either order: the step starts building by itself.

When the watchOS build fails, read the compiler errors with `gh run view <run-id> --log-failed`; the same
log is the `swift-tests-kit-log` artifact (`kit-build-watchos.log`) for 14 days. The tests for the script
and the wiring are `tests/ci_policy/test_watchos_ci.py`.

#### tvOS

`tvos-simulator-build` (`tvOS simulator build`) builds the read-only Apple TV app for the tvOS Simulator. Build
only: Kit's tests stay on macOS, and `TvOSSurfaceTests` (a source scan that runs there) pins what tvOS must not
compile. The job is gated on the same Swift-change output as the iOS job (`ios`; `iOS/NostromoTV/**` and
`Shared/**` both count), uses the same runner choice and `Rust format` fallback, and `needs` `ios-simulator-build`
so the Swift jobs keep sharing one macOS slot at a time. Steps: `scripts/ci_watchos_sdk.sh --check --platform tvOS`
(the same check and one `-downloadPlatform tvOS` attempt as the watchOS one, for the `appletvos` and
`appletvsimulator` SDKs), `make kit-build-tvos`, then `make tv-build` (`xcodebuild -scheme NostromoTV
-destination 'generic/platform=tvOS Simulator'`, no signing). Both logs are the `tvos-simulator-build-log`
artifact on failure, for 14 days. Marking the job required in GitHub settings is a human step. See
[tv-app.md](tv-app.md).

### Where the time goes (measured 2026-10-28)

From main run 40720495299 (`40f95ba4`) and the same source after the Rust split
(dispatch run 40741191261):

| Job | Before | After | What dominates |
|---|---|---|---|
| `Build & Lint` | 848 s | ~650 s (aggregate) | Before: cargo cache restore 59-295 s of a 7.6 GB target dir, build 218 s, clippy 76 s, tests 483 s. After: `Rust format` 14 s, clippy 112 s and tests 643 s run as parallel jobs; `Build & Lint` is now an aggregate job that depends on them. |
| `Swift tests (Mac app)` | 1,322 s | 1,322 s (unchanged) | `make mac-test` 1,245 s = about 197 s build + 1,048 s executing 5,836 tests; the compile gate is 59 s. |

**Mac tests, sharded.** Baseline before sharding (green PR run 41621628581):
`Swift tests (Mac app)` 1,710 s, `Swift tests (NostromoKit)` 149 s, `iOS simulator
build` 122 s, `Rust tests` 666 s, `Python tooling tests` 273 s, `Rust clippy` 130 s;
`make mac-test` executed 7,704 tests (the unsharded count the sharded total must
match). With three shards the expected Mac wall-clock is setup ~90 s + build ~200 s +
execution / 3 + the compile gate (about 11-13 min). The first assignment was balanced
by test-method count and ran 356 s / 589 s / 580 s of test time; it was regenerated
several times since. The current assignment comes from main run 46044726091's logs
(10,614 tests, floor 10,295 = 97% of them). That run's measured test seconds were 901 / 917 / 1,107 for
shards 1 / 2 / 3 (W15's new classes had all landed in the catch-all); after the regeneration the
PREDICTED test seconds are 915 / 1,005 / 1,005 (shard 1 plus the ~90 s compile gate is about 1,005 too). A
prediction from per-class times, not a measurement: read the next green main run's `shard-<n>.json`.
Shard 1 gets about 90 s less test time on purpose: it also runs the compile gate (~73-125 s
outside the `make mac-test` step), so the target is equal job WALL, not equal test seconds.
`regenerate --shard1-handicap 90` does that, and keeps the pinned slow Review classes in the listed shards
(`PINNED_TO_LISTED_SHARDS`), so the catch-all (which also takes every new class) is not
the overloaded one. Measured per-shard times and the 5-slot cap result are recorded in the sharding PR description.

The required check name `Build & Lint` is unchanged (it is the aggregate job), so
branch protection needs no change.

**`Rust macOS (platform code)`: times and the no-cache decision.** No workflow built Rust on macOS before this job
(`macos-launch-smoke.yml` builds the Swift app only). Expected before the first run, on `macos-26`: clippy over all
targets 2-4 min, building the lib/bin test harnesses and the integration test binaries 4-7 min, the tests under 2 min
plus the C and codesign work of `peer_code_identity_macos`; about 10-15 min in all. MEASURED (the PR's own run):
see the PR that introduced the job (its "Proof on the real runner" section) and replace this sentence with the
figures from the next green `main` run. There is no cargo cache, for the Linux reason (restoring a 7.6 GB `target/`
took 250-295 s while compiling every dependency from scratch took about 45 s) and two more that are worse on macOS:
a gated job runs rarely, so a cache would mostly miss or be evicted (7 days idle, 10 GB per repo), and a restore costs
network time on the scarce runner. Revisit with the measured times.

**`Rust macOS (platform code)`: the code-identity count.** `tests/peer_code_identity_macos.rs` checks the
operator-app trust boundary against real signed processes. GitHub's hosted macOS runners do not enforce the
hardened runtime, so there the verifier refuses every peer `RuntimeNotEnforced` early, by design, and 13 of the 19
tests assert only that early refusal. Each of those writes one line to stderr:
`NOT EXERCISED on this host (hardened runtime not enforced): <test name>`. The line goes past libtest's capture, so
`scripts/ci_rust_macos.py` runs that binary on its own command (`-- --show-output`, `--no-fail-fast`), keeps its
combined stdout and stderr, and counts the lines that match in full (any trailing text means no match). The job
prints `code identity: N of 19 NOT EXERCISED on this host (hardened runtime not enforced)` (or `all 19 exercised
(this host enforces the hardened runtime)` when N is 0; 19 is the `test result:` total) and, on a runner, writes the
sentence, the N names and what it means to the job summary. The job fails if N is above
`CODE_IDENTITY_NOT_EXERCISED_MAX` (13; which tests may print the line is owned by `PASSES_ON_BOTH` in
`tests/ci_policy/test_code_identity_host_modes.py`), if any test of the binary fails, or if its `test result:` line
is missing. These properties are asserted not to be bypassed on the runner but are not exercised there: the real
verification is `make test-code-identity` on a Mac with System Integrity Protection on, which sets
`NOSTROMO_REQUIRE_RUNTIME_ENFORCED=1` (demand mode: the tests fail on a host that does not enforce the runtime).
This job never sets that variable and removes it from the environment of its commands; if its output ever says
"this host does not enforce the hardened runtime", the job fails and names the leak. Do not move this job to
nextest without `--success-output` for that binary: nextest captures at the descriptor level and the lines would vanish.

Three more rules keep the count from reading "all exercised" by accident. (1) On a GitHub-hosted runner
(`RUNNER_ENVIRONMENT` is `github-hosted`, which GitHub sets on every runner) a count of 0 is a failure: those
runners do not enforce the runtime, so no lines means the message was reworded or its output lost. On any other
host (a developer's Mac, a self-hosted runner) 0 stays legitimate. The failure names the constant to change,
`GITHUB_HOSTED_RUNNERS_ENFORCE_RUNTIME` in `scripts/ci_rust_macos.py`, for the day GitHub starts enforcing; there is
no environment switch. (2) A `test result:` total of 0 fails on every host. (3) Policy tests in
`tests/ci_policy/test_ci_rust_macos.py` tie the pattern to the helper's `format!` string in
`tests/support/runtime_enforcement.rs`, and tie 13 to the source: the `#[test]` functions of
`tests/peer_code_identity_macos.rs` (19) minus `PASSES_ON_BOTH` (5) minus
`on_a_host_that_does_not_enforce_the_runtime_no_helper_is_ever_accepted_as_the_app`, which calls `expected_on`
directly and prints nothing.

### Local quick set and parallel Python suites

`make python-test` is unchanged (every suite, serially). The PR checks run `make python-test-linux`
and `make python-test-macos-only` instead (next section). Extra
targets for local and gate use, over the same suites:

| Target | What it runs | Time |
|---|---|---|
| `make gates-fast` | fast Python suites in parallel, shellcheck over the shell files the branch changed, actionlint (advisory) | ~25-35 s |
| `make python-test-fast` / `-fast-par` | the ten fast suites, serial / parallel | ~34 s / ~23 s |
| `make python-test-slow` / `-slow-par` | the ten slow suites, serial / parallel (a directory with several `test*.py` files is split per file) | about the longest single file (the QA smoke scripts) |
| `make python-test-par` | all of them in parallel (`PY_JOBS`, default 4) | |

`PY_FAST_SUITES` and `PY_SLOW_SUITES` in the Makefile hold the split;
`tests/gates/test_python_test_split.py` fails if they and the `python-test` recipe ever
name different suites. The slow suites are dominated by process spawns (a fake app CLI per
call in `scripts/qa/tests`, `codesign` in `tests/operator_pin`), so on a host with a load
average far above its core count they can hit the QA harness's 120 s per-script timeout;
raise it with `QA_HARNESS_TIMEOUT=<seconds>`.

### Python tooling on Linux and the macOS-only set

`Python tooling tests` used to be one job on `macos-26` for every PR that was not docs-only, which
held a scarce macOS runner for Rust-only PRs. It is now two parts and an aggregate:

- `Python tooling tests (Linux)` (`python-tooling-linux`, ubuntu-24.04, gated by `code`) runs
  `make python-test-linux`: every suite in `PY_FAST_SUITES` and `PY_SLOW_SUITES`, minus the tests
  registered as macOS-only.
- `Python tooling tests (macOS-only set)` (`python-tooling-macos`, macos-26, gated by `pymac`) runs
  `make python-test-macos-only`: only those tests.
- `Python tooling tests` (`python-tooling`, ubuntu-24.04) is the aggregate and the required check.
  Like `Build & Lint` it runs under `always()` and passes only when both parts report `success`, so
  a skipped or cancelled part fails it. **Branch protection needs no change.**

**The registry.** `tests/python_platforms.py` holds `MACOS_ONLY`: `"<suite dir>::<unittest id prefix>"`
(or `"<suite dir>::*"` for a whole suite) to a required reason. About 64 tests, in three suites:
all of `tests/operator_pin` (Mach-O, `codesign`, `lipo`, `csrutil`, the mac install recipes), four
tests of the darwin `install-daemon` / `uninstall-daemon` recipes in `tests/restart_guard`, and `ShellScriptCpuGuardDeadPidTests` and
`PsTimeSecondsAwkTests` in `tests/transcript_load` (BSD `ps` and macOS awk). A registered test is
**excluded** from the Linux run, never run-and-skipped: a skipped test is a vacuously passing test.

**The runner.** `scripts/python_test_select.py run --platform linux|macos --suite <dir>` discovers the
suite exactly as `python3 -m unittest discover -s <dir>` does, filters it by the registry, prints
`selection: suite=... platform=... selected=N excluded=M` and runs it with the usual verbose output.
Import failures are always kept, so a broken import is loud on both platforms. A registry key that
matches no test fails the run on both platforms (a stale entry), and so does a `macos` run of a suite
with keys that selects nothing.

**A suite that discovers no tests fails, on both platforms.** The decision is made on what was
*discovered* in the suite, before the platform filter (`python3 -m unittest discover` exits 5, "NO
TESTS RAN", on Python 3.12+; a broken `-p` pattern, a renamed directory or an import-layout change
must not turn a whole suite into a green nothing). The runner prints `<suite>: no tests discovered`
and exits 1. When tests were discovered but none is selected the run still passes, because the
filter explains it: on Linux when every discovered test is registered macOS-only (`tests/operator_pin`),
on macOS when the suite has no registered test. A second line,
`selection: suite=... discovered=N selected=M left-to-the-other-platform=K`, shows it in the log.
An import error counts as a discovered test (the `_FailedTest` entry runs and fails). `python3 scripts/python_test_select.py list
--platform macos` prints the selected ids.

**Linux runs one process per test file, in parallel.** `make python-test-linux` calls
`scripts/python_test_select.py run-all --platform linux --jobs $(PY_JOBS) <every suite>`. It first runs
`plan` on each suite, which keeps the suite-level checks (no tests, a stale key, an import layout that a
per-file run would miss) and counts the selected tests of each file. If a plan fails, nothing runs. Then
each file runs as its own `run --suite <dir> --pattern <file>` process, `PY_JOBS` at once. A file fails
the job when its tests fail, when it takes more than 10 minutes, or when it selects a different number
of tests than the plan counted, so a per-file run can never quietly run fewer tests. Logs are printed whole, in suite
order, followed by a `=== summary` with the seconds of each file. The macOS-only set still runs one
process per suite, serially.

`ci.yml` passes `PY_JOBS=4`, one per vCPU of the ubuntu-24.04 runner (`nproc` is 4). Measured there on
2026-12-28 with 132 files and 5,448 tests: 159-163 s at 4, 170 s at 6 and 180 s at 8, against 369-497 s for
the serial loop. More workers than cores only slows the timing-sensitive QA scripts down. Five repeats at 4 were all green
(143-159 s, median 149 s), which makes the job about 2.5-3 minutes. The total work divided by four cores is the limit, not
one file: the longest is about 65-75 s (`tests/ci_policy/test_testflight_script.py`).

**If a file fails only in the parallel run,** find what it shares with the others (a fixed port or path,
or a wall-clock budget) and fix that in the test: a temp directory, or port 0. To compare, run
it alone with `python3 scripts/python_test_select.py run --platform linux --suite <dir> --pattern <file>`,
or everything serially with `make python-test-linux PY_JOBS=1`. If the cause is CPU contention on a time budget, make that file
serial: add a tuple of such files to `scripts/python_test_select.py`, each with its reason, that `run-all` runs one at a time
after the parallel phase, with a test that they still run and count. No file needs this today. Never skip the
test or raise its timeout.

**The skip check.** `scripts/ci_python_skips.py --log <file>` replaces the inline step: it matches how
unittest reports a skip (`... skipped` per test, `(skipped=N)` in the summary), not the bare word, and
allows exactly the three Mother-checkout skips. Both parts run it on their own log. The allowlist is
strict on both runners; nothing is widened to make Linux pass.

**Why nothing is skipped.** `tests/ci_policy/test_python_platforms.py` fails when (a) a registry key
matches no test, (b) a test class names a macOS tool (`codesign`, `lipo`, `plutil`, ...), a BSD flag or
a platform check and is neither registered nor listed in `NAMES_A_MACOS_TOOL_BUT_PORTABLE` with the
reason the real tool never runs, (c) a registered test reads a path the `pymac` gate skips, or (d) a test runs `make` on a target whose
recipe differs by platform (an `ifeq ($(shell uname -s),...)` block: today `install-daemon` and
`uninstall-daemon`, which the Makefile aliases to the `-linux` recipes on Linux) and is neither
registered macOS-only nor listed in `ASSERTS_THE_LINUX_RECIPE` with a reason: on the Linux job it would
assert only the Linux recipe and the darwin one would be asserted nowhere. Separately,
`tests/gates/test_python_test_split.py` fails when a directory under `tests/` or `scripts/` (the
top-level directories of the suite lists) holds `test*.py` files and is in neither `PY_FAST_SUITES`
nor `PY_SLOW_SUITES` (or `NOT_A_SUITE`, empty today, with a reason): a suite nobody lists runs on no runner.

**Add a macOS-only test.** Add a key and a reason to `MACOS_ONLY`. If it is the first key in its suite,
add the suite to `_PYMAC_SUITES` in `scripts/ci_changes.py` too (a policy test checks they agree).

**`pymac` truth table** (changed paths to `pymac`; `pymac` implies `code` on every row):

| Changed paths | `pymac` |
|---|---|
| `docs/ci.md`; `src/lib.rs`, `tests/foo.rs`; `tests/fixtures/**` | false |
| `macOS/Nostromo/**`, `macOS/NostromoTests/**`, the Xcode project; `iOS/**`; `Shared/**` | false |
| `tests/ios_policy/**`, `tests/ci_policy/**`, any Python suite with no macOS-only test | false |
| `tests/operator_pin/**`, `tests/restart_guard/**`, `tests/transcript_load/**`, `tests/python_platforms.py` | true |
| `scripts/**`, `bin/**`, `Makefile`, `.github/**`, `macOS/scripts/**`, `macOS/ci/**`, `README.md`, any unknown path, an empty list | true |

A push to `main` runs the macOS-only set when something since the last green run can affect it; dispatches,
including the scheduled full run, set every output `true` and always run it. The bulk runs on Linux. The
macOS job does not re-run the bulk.

Macs per PR shape (macOS jobs today to after; "Swift" is the Mac shards, Kit and iOS):

| PR shape | Swift | Python today to after | Total today to after |
|---|---|---|---|
| Rust-only (`src/`, `tests/*.rs`) | 0 | 1 to 0 | 1 to 0 |
| Daemon PR with fixtures | 3 | 1 to 0 | 4 to 3 |
| Mac app, Mac tests only | 3 | 1 to 0 | 4 to 3 (launch smoke unchanged) |
| iOS-only (+ `tests/ios_policy`) | 1 | 1 to 0 | 2 to 1 |
| `Shared/` | 5 | 1 to 0 | 6 to 5 (launch smoke unchanged) |
| Python policy suite only | 0 | 1 to 0 | 1 to 0 |
| `scripts/**`, `bin/**`, `Makefile`, `.github/**` | 5 | 1 to 1 (about 1 min of tests instead of 2.5-7) | unchanged count |
| docs-only | 0 | 0 | 0 |
| scheduled full run, or any dispatch of everything | 5 | 1 to 1 (macOS-only set only) | unchanged count, shorter job |
| push to `main` | what changed since the last green run | the same | from 0 to the full set |

The Linux part adds one `ubuntu-24.04` job per non-docs PR. Linux runners are not the bottleneck.

### Mother gate timeouts (`.mother/crew.yml`)

The `python-test` gate runs `make python-test` (~20 min serially on a loaded host) with
`timeout_s: 1800` (was 900); it stays `where: any` because the suites need macOS tools
(`codesign`/`lipo` in `tests/operator_pin`). The `swift-ci` gate runs
`make ci-remote ONLY=swift` (~24 min) with `timeout_s: 2400` (was 1800). Both previously
timed out and ended `unavailable`. The `swift-ci` gate waits on the PR's own run (it attaches
instead of dispatching a duplicate), so a gate timeout leaves nothing extra running. To reproduce one area by hand use
`make ci-remote ONLY=kit|ios|mac`. Mother snapshots `.mother/crew.yml` from a job's base
ref, so changes apply only to jobs added after they merge.

### Measured and not shipped

- **Cheaper linking for the Rust test shards.** Cold builds of what a shard compiles (`cargo nextest run --no-run`,
  `CARGO_PROFILE_DEV_DEBUG=line-tables-only`, no incremental) in the RWX sandbox (4 vCPU), 2026-12-28. A lever had
  to save at least 10% of the baseline (36 s) and win in both runs:

  | Variant | Run 1 | Run 2 | Mean | `target/` | Kept |
  |---|---|---|---|---|---|
  | baseline | 356 s | 358 s | 357 s | 71 GB | |
  | `CARGO_PROFILE_DEV_SPLIT_DEBUGINFO=unpacked` | 344 s | 344 s | 344 s (-13 s) | 53 GB | no |
  | mold 3.0.0 through `RUSTFLAGS` | 327 s | 340 s | 333.5 s (-23.5 s) | 78 GB | no |

  The baseline already links with `rust-lld` (the default for this target; `readelf -p .comment` says so), and
  line tables only already applies to the test profile: `graph_client` is 164 MB, against 608 MB with full
  debuginfo. Both levers keep `file:line` in panics. The sandbox builds about twice as fast as the GitHub runner,
  so a lever that saves disk writes could do better there; that was not measured. A full build needs more than the
  sandbox's default 50 GB disk (`runner: disk: 150gb` was set for the measurement only).
- **Checking only the platform files' targets in `Rust macOS (platform code)`** (`cargo clippy --all-targets` is
  7.6 of that job's 20 minutes) is not sound, so it stays `--all-targets`. The job type-checks every integration
  test against the macOS build of the library. A test with no platform cfg can call an item that has one
  version per OS (`#[cfg(target_os = ...)]` twins). If a change gives the macOS twin a different signature,
  that test stops compiling on macOS only: Linux clippy and the Linux tests pass, and a target list limited
  to platform files never compiles it. Finding such tests by reading the text is not sound either (glob
  imports, trait methods, and nearly every module reaches every other). The saving is small anyway: `rsmac` is
  already `false` on most pull requests, and pushes to `main` are classified too.
- **SwiftPM source cache:** no faster (33 s hit, 19-45 s miss), removed.
- **Parallel Mac testing** (3 workers, layout goldens kept serial) cut the Mac job
  to 675-1,014 s but failed the five-consecutive-green bar: 8 of 10 runs green,
  both reds were `MotherDetailScrollTests.testDataBelowTheReaderOrInsideTheLogLeavesTheScrollPositionAlone`
  (once in the parallel phase, once in the serial phase). Not shipped; the
  implementation is in branch history at `c44722a1` (`macOS/scripts/mac-test-ci.sh`).
  Revisit after that test is made deterministic. The race behind it is fixed in the
  test harness (a late peek delivery for the previous job, and the 5 s startup action
  error clearing mid-test; PR #425). `.github/workflows/mac-scroll-loop.yml`
  (`workflow_dispatch`) loops a test class N times, plain and CPU-loaded, to prove it.
  Two corrections to what #425 shipped, found by the first 50-iteration run (41967116944,
  plain: 800 test cases started, 799 passed, 0 failed):
  - **#425's fix for the sideways-scrolling Overview introduced a constraint conflict.**
    The production bug was real (a legacy scroller took its width out of the clip and the
    document kept the old width), but the width constraint it added
    (`DetailDocumentView.width == <clip width>`) was **required priority** and was created
    before the first layout, with the clip's width of 0. It conflicted with the content's own
    required constraints (`H:|-16-[section]`, `section.trailing == document.trailing - 16`,
    the stacks and `WrapLabel.width == NSStackView.width`): 10,800 "Unable to simultaneously
    satisfy constraints" reports, from the first iteration, and AppKit "recovering by
    breaking" a required constraint every time a job detail was built. It is now priority
    999 (above the content's 750 compression resistance, below required), and
    `syncContentWidth` asks the clip for layout at most 3 times per mismatch. Note that
    AppKit keeps a constraint it breaks `isActive`: the conflict is visible only in its
    report, which `MotherDetailWidthConstraintTests` reads from stderr (xcodebuild sets
    `OS_ACTIVITY_DT_MODE`). Under CI (`CI` or `GITHUB_ACTIONS` set) an unreadable report is
    a test failure, not a skip; locally the test skips with a reason, after its other
    assertions have run; and a `ci.yml` step fails the Mac job on any skipped
    `MotherDetailWidthConstraintTests` case.
  - **Narrow widths are a known, pre-existing gap.** The "no conflict" assertions run at 320 pt
    and wider. 320 pt is the divider's clamp (`MotherListWidth.maximum = max(220, viewWidth - 320)`),
    not a floor on the pane: with a Mother view narrower than 540 pt the detail can be narrower than
    320 pt, and there the detail's own required constraints (the 16 + 16 insets around the log scroll
    view, whose legacy scroller is 17 pt) conflict on `main` too (seen at 40 pt). Below 320 pt the
    tests only check that layout terminates and that the Overview width constraint is not the one
    AppKit reports. Fixing the narrow case is a follow-up.
  - **The iteration-50 "hang" is not explained.** On main the job was cancelled at its 110
    minute limit with the last test case of iteration 50 running (that test takes about 9 s;
    an iteration takes about 2.9 minutes, so 50 take about 2.4 hours, longer than 110
    minutes). After this fix a single 50-iteration job (run 42068608537) ran past its 240 minute
    limit and was cancelled with no log and no artifact (the runner never ran its later steps),
    so that run shows nothing about the code. The same 50 iterations split into five parallel
    10-iteration jobs (run 42108808133, `-f iterations=10 -f 'chunks=[1,2,3,4,5]'`) all finished
    in about 28-29 minutes: 230 test cases per chunk, 0 failures, 0 "Unable to simultaneously
    satisfy". What was **not** shown is why one long job outlived its limit: a slow or lost
    runner, or something that degrades only after ~40+ iterations in one process, are both
    possible. No test reproduced an infinite layout loop in `syncContentWidth` (an unbounded
    `clip.needsLayout = true` was possible when the document cannot be as narrow as the clip,
    and is now bounded). Prefer chunks of about 10 iterations; the workflow's `chunks` input
    does this.
- **DerivedData cache:** deliberately not done. A restored DerivedData can let a
  stale build product pass a test the current source would fail, which is how
  #345 got through. (Test sharding was first deferred for the same parallel-safety
  reasons; it shipped as separate jobs, one process each, so none of the
  in-process parallel-testing risk applies: see "How the Mac tests are sharded".)
- **Rust tests run under cargo-nextest** (`docs/test-time-audit.md` §4.1): tests run in
  parallel across binaries, one process per test. The tool is pinned in `ci.yml`
  (`taiki-e/install-action` by commit SHA, `cargo-nextest@X.Y.Z`; bump both on purpose;
  `tests/ci_policy/test_nextest_pin.py` enforces it) and `.config/nextest.toml` sets
  `retries = 0`. Doc tests are the separate `Doc tests` step. Measured on this change's own
  CI run: `Test` step 11 min 50 s, whole job 12 min 12 s.
- **Path gate:** see "Skipping jobs by path". First shipped for docs, `.claude`, `tests/*.rs` and
  Cargo-file-only changes (verified on throwaway PRs #370-#372, closed); `src/**` joined the Swift
  skip list once the Mac and Kit tests that read Rust sources moved to a Rust test, and a docs-only
  gate for the Rust and Python jobs was added.
- **Compile-gate proof:** a throwaway commit that breaks an app-only file
  (`TerminalPaneHostView.swift`) made the compile gate fail while all 5,836
  `NostromoTests` passed (run 40745683225). The revert is in the history; the
  final head compiles.

### The app-build compile gate

`Swift tests (Mac app)` also runs a `Build Mac app (compile gate)` step:
`xcodebuild -scheme Nostromo -configuration Debug CODE_SIGN_IDENTITY=- CODE_SIGNING_REQUIRED=NO build`,
failing on a non-zero exit or any `error:` line. `make mac-test` builds only the
`NostromoTests` bundle, which excludes app-only sources (e.g.
`TerminalPaneHostView`, which links SwiftTerm), so without this step a
non-compiling app passed every required check (PR #345). It shares the test
step's DerivedData (`macOS/build`), so it only compiles what the tests did not.
On a PR without `run-macos` it does not run; it runs on `main` after merge ("macOS checks run after merge").
It lives inside the already-required job, so no branch-protection change is
needed. **`Launch smoke (advisory)` green does not mean the app built**: the
smoke is path-filtered and advisory, and its INCONCLUSIVE verdict (including a
failed build) stays green. The app-build step is the compile gate.

### Bumping the Rust toolchain

The Rust toolchain is **pinned to 1.100.0** so a new stable cannot turn main red.
It is set in three places, kept in agreement by
`tests/ci_policy/test_rust_toolchain_pin.py` (part of `make python-test`):
`rust-toolchain.toml` (`channel`), the `toolchain:` input of every
`dtolnay/rust-toolchain` step in `.github/workflows/*.yml` (the action is pinned by commit SHA,
so it cannot infer the version from `@X`), and `RUST_VERSION` in `.rwx/sandbox.yml`.

A bump is a deliberate PR:

1. Change all three to the new version in one PR (every workflow's `toolchain:` input).
2. Run `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` and the full
   `cargo nextest run` and `cargo test --doc` (in the RWX sandbox, see `docs/rwx-sandbox.md`), and fix new lints.
3. Merge once CI is green; the toolchain install step in the PR's CI log must report
   the new version.

Follow-up idea (not built): a nightly, non-blocking job on the newest stable that
reports new lint failures before a deliberate bump.

### Runner and action pins

Nothing in CI floats.

- **Runners.** Every `runs-on` is an explicit image: `ubuntu-24.04`, `macos-26`. `ubuntu-latest`
  rolled to 26.04 on 2026-11-16 and broke three PTY tests (`open_terminal_*` in
  `tests/mcp_terminal_guards.rs`: the 26.04 shell integration prints systemd OSC 3008 markers in
  front of command output). Those tests now strip OSC sequences from what they read, and their
  private `$HOME` has rc files that make the login shell print the markers on every run, so they
  pass whatever the image's own shell setup is. The pin stays regardless, on purpose: an image
  also changes the compiler environment, the preinstalled tools and the Python the policy suites
  run under, and a rollover should arrive as a reviewed diff, not as an unexplained red on an
  unrelated PR. (`ubuntu-latest` was not tried on a throwaway dispatch: the pin is the policy.)
  `Python tooling tests` was the last `macos-latest`; it is `macos-26` now, like the Swift jobs.
  `tests/ci_policy/test_linux_runner_pin.py` fails on any `*-latest`, any unversioned image and any
  `runs-on` expression that yields no literal (`${{ matrix.os }}`), over every `*.yml` and
  `*.yaml` workflow. The one allowed custom label is `nostromo-macos-vm` (the optional self-hosted pool,
  [docs/self-hosted-runners.md](self-hosted-runners.md)), only in `ci.yml` and only inside the `runs-on`
  expressions of its seven macOS jobs, in front of `macos-26` (`tests/ci_policy/test_self_hosted_runners.py`).
  A custom label can only match a self-hosted runner, so it never falls to a hosted image by accident.
  *To bump an image deliberately:* change the literal everywhere the policy test lists, dispatch
  the changed workflows on the branch (`gh workflow run ci.yml --ref <branch>`), merge when green.
- **Actions.** Every `uses:` (checkout, upload/download-artifact, `taiki-e/install-action`,
  `dtolnay/rust-toolchain`) is a full commit SHA with a trailing `# vX.Y.Z` comment; first-party
  `actions/*` are pinned too (no allow-list). A tag can be moved by whoever controls or
  compromises the action's repository; a SHA cannot. `dtolnay/rust-toolchain` has no release
  tags: the SHA is its `master` commit and the version is the `toolchain:` input.
  `tests/ci_policy/test_action_pins.py` fails on any unpinned action (including job-level
  reusable workflows and `docker://` without a digest).
  *To bump one:* resolve the release tag to its commit
  (`gh api repos/<owner>/<repo>/git/ref/tags/<tag> --jq .object`; if `type` is `tag`, one more hop
  through `git/tags/<sha>`), confirm with `git ls-remote --tags https://github.com/<owner>/<repo>.git`
  that the SHA is that tag's, then write `@<sha> # <tag>`.

### Making a check required

Required status checks are a repo setting (Settings → Branches → branch
protection rule for `main`, or a ruleset → "Require status checks to pass"),
not something the workflow file controls. The check names to add are the job
names above: `Swift tests (Mac app)` (the aggregate; do **not** add the
`Mac tests shard N/3` names, a rename of a shard would then block every PR), `Swift tests (NostromoKit)` and
`iOS simulator build` (and `Build & Lint` / `Python tooling tests` if they
are not already required). Keep `Launch smoke (advisory)` out of the
required set; see its promotion criteria below.

**The required check did not change.** Today the only required context on
`main` is `Build & Lint`. After the Rust job was split into `Rust format`,
`Rust clippy` and `Rust tests`, `Build & Lint` is an aggregate job with the
same name that depends on all three and succeeds only if each result is
`success` (a failed, cancelled or skipped part fails it). So branch protection
needs **no change** and there is nothing for the owner to update. Do not add the
three part names as required: they add nothing the aggregate does not already
enforce, and a rename of a part would then block every PR. If the owner later
makes the Swift checks required, nothing changes for them either: the gated
Swift jobs always start and report success under their real names (next section).

### Skipping jobs by path

This section says which changes can affect which job. A pull request **without** the `run-macos` label skips
every output but `code` regardless ("macOS checks run after merge").

A `changes` job (`Detect changed paths`) runs `scripts/ci_changes.py` on the
paths a pull request changes (`git diff -z --no-renames --name-only HEAD^1 HEAD`
on the merge commit; both sides of a rename are listed), or on a push to `main` the paths changed since the
last green run on `main`, and publishes eight outputs (`mac`, `kit`, `ios`, `code`, `pymac`, `rsmac`, `bundle`,
`archive`; there is no `swift` output any more). Every step after
checkout of the gated jobs is conditioned on one of them, each Swift job on its own, so a change that
cannot affect a job does none of its work: the job starts, reports **success** in seconds under its
real name, and skips the rest.

| Output | Gates | `false` (skip) only when EVERY changed path is |
|---|---|---|
| `mac` | `Mac tests shard 1/3`, `2/3`, `3/3` and the `Swift tests (Mac app)` aggregate | in the base list below, or under `iOS/` except `iOS/Nostromo/Views/PerriView.swift`, or under `macOS/icon/` |
| `kit` | `Swift tests (NostromoKit)` | in the base list below, or under `macOS/` or `iOS/` except `macOS/Nostromo/UI/MotherJobGrouping.swift` |
| `ios` | `iOS simulator build` | in the base list below, or under `macOS/` |
| `code` | `Rust format`, `Rust clippy`, `Rust tests shard 1/4` … `4/4` and the `Rust tests` aggregate, `Python tooling tests (Linux)` | under `docs/` or `.claude/`, except `docs/terminal.md` and `docs/mcp/tools.md` |
| `pymac` | `Python tooling tests (macOS-only set)` | in the `pymac` list below (docs, Rust, the Swift app and test sources, fixtures, Python suites without a macOS-only test) |
| `rsmac` | `Rust macOS (platform code)` | skippable under the `rsmac` rules below |
| `bundle` | `Distributed app bundle` | skippable under the `bundle` and `archive` rules below |
| `archive` | the steps `Archive for TestFlight (unsigned) and check it` and `Archive without the watch app (unsigned), as TestFlight uploads it` of `iOS simulator build` (they need `ios` too) | skippable under the `bundle` and `archive` rules below |

The base list, skippable for all three Swift groups: `docs/**`, `.claude/**`, `src/**`, `build.rs`,
`Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `tests/**/*.rs` outside `tests/fixtures/`, and the
Python test suites (the suite rule below). Prefix matching is case-sensitive and needs the slash:
`ios/x`, `iOSX/y`, `macOSfoo` and a bare `iOS` are unknown paths, so every group runs. `tests/fixtures/**` is
decided per fixture directory (next section). The base list also holds the exact root file `.gitignore`
(no Swift build or test step reads it; `macOS/.gitignore` and `.gitignore.bak` are NOT carved out) and the scripts
below. Not skippable for any group: `Shared/**`, `.github/**`, `bin/**`, `Makefile`, `README.md`, every
`scripts/` path that is not on the explicit list below, and any unknown path.

`README.md` stays non-skippable on purpose. Its name appears as string data in
`TranscriptLinkPolicyTests` (`mismatch("README.md", ...)`), a file that uses `#filePath` (an XCTest `file:`
default). The drift scanner treats a root-hinting file's `README.md` literal as a repo read, the scanner is
deliberately not weakened and there is no per-file exemption, so the guard fails if `README.md` is carved out
(`SwiftScriptAndRootFileReadScannerTests.test_readme_is_not_carved_out_because_...`). Fixing it means changing
that Swift test to not look like it reads the repo root, not a change to the classifier.

**`macOS/icon/`** (`build-icon.sh`, `icon_tools.py`, `icon-manifest.json`, the two SVGs, `preview/`) is skippable
for `mac` only (`kit` and `ios` already skip all of `macOS/`). Only `make mac-icon` (a developer command) and the
Python test `tests/ios_policy/test_app_icon_assets.py` (covered by `code`) read it; neither Xcode project
references it, and the generated catalogs the apps build from live under `macOS/Nostromo/` and `iOS/`, which stay
non-skippable. The prefix needs the slash: a bare `macOS/icon` and `macOS/iconx/a` are unknown.

**Scripts.** A script is skippable for all three Swift groups only if it is on the EXPLICIT list
`_SCRIPTS_NOT_READ_BY_SWIFT` in `scripts/ci_changes.py`: exact files (`scripts/ci_remote.py`,
`scripts/testflight.sh`, `scripts/vendor-a2ui.sh`, ...) and `scripts/<dir>/` prefixes (`debug`, `gates`, `lib`,
`qa`, `tracker`; the slash is required). It is deliberately not "`scripts/**` minus a keep-list": **a new script,
a new directory under `scripts/`, `scripts/__pycache__/...`, a case or suffix lookalike and a bare `scripts/qa`
run every Swift job** until someone adds the script to the list. `_SWIFT_JOB_SCRIPTS` documents the scripts the
Swift jobs run or read, which must never be on the list: `scripts/ci_changes.py` (the gate itself),
`scripts/mac_shards.py` (`make mac-test SHARD=n`, the shard report), `scripts/ci_mac_aggregate.py` (the
`Swift tests (Mac app)` aggregate, which runs even when `mac` is `false`), `scripts/build-identity.sh` (the run-script
phase of both Xcode projects), `scripts/ci_watchos_sdk.sh` (Kit and iOS), `scripts/ios_archive_check.py` and `scripts/ios_without_watch.py` (iOS), and, for the `changes` job,
`scripts/ci_mac_runner.py`, `scripts/selfhosted/trust.py`, `scripts/ci_push_base.py` and `scripts/ci_main_runs.py`.
`code`, `pymac` and `rsmac` do not change: a script still runs the Python jobs, and the Rust macOS job where it
already did.

`tests/ci_policy/test_ci_changes.py` keeps both lists honest. `SwiftJobScriptDerivationTests` derives, from the
files, every `scripts/` path a Swift job runs or reads (the `run:` text of `changes`, `swift-tests-mac-shard`,
`swift-tests-mac`, `swift-tests-kit` and `ios-simulator-build`; the recipes of `mac-test`, `kit-test`,
`kit-build-watchos`, `ios-test` and of every make target they depend on or call; both Xcode projects and schemes,
`.xcconfig` files and both `Package.swift`, plus the Makefile's `$(shell ...)` / `!=` lines that run on every
invocation; and, transitively, any script-looking file name in those scripts' code or strings that matches a
tracked script, however the path is spelled, plus their sibling imports; comments and docstrings do not count) and
**fails if that set differs from `_SWIFT_JOB_SCRIPTS` or if any of it is skippable**; the message names the script
and the fix (remove it from `_SCRIPTS_NOT_READ_BY_SWIFT`). It refuses, loudly, what it cannot see inside: a local
`uses: ./` action in one of those jobs and a Makefile `include`. The name match over-approximates on purpose (a
false alarm asks for an entry in `_SWIFT_JOB_SCRIPTS`; a miss would be a silent skip), and
`scripts/ci_changes.py` is not followed (it holds paths as data and opens nothing under `scripts/`). `ScriptAllowListTests` fails on an entry that matches no
tracked file (so the list cannot rot into covering a future file of the same name) and on an entry that is a
prefix of a Swift job script. The Swift read scanner counts a `scripts/...`, `.gitignore` or `README.md` literal as
a repo read, like `src/...`, so a Swift test that starts reading a listed script fails
`test_no_swift_source_reads_a_path_the_classifier_would_skip`. Each guard has a bites test on a snippet.

**The `rsmac` gate (`Rust macOS (platform code)`).** The Linux jobs cannot compile or run a `target_os = "macos"`
branch, and the daemon's hosts are Macs. `rsmac` is `true` when ANY changed path is relevant:

1. it is in `_RUST_PLATFORM_FILES` or `_RUST_MACOS_RUN_EXTRA` (`scripts/ci_changes.py`);
2. it is a `.rs` file under `src/` or `tests/` that exists in the checkout and whose text matches `has_platform_cfg`
   (`target_os = "` or `target_vendor = "` in any cfg form: `#[cfg]`, `#![cfg]`, `cfg_attr`, `cfg!`). So a new,
   not-yet-listed platform file runs the job. A read error other than "no such file" counts as relevant;
3. it is `Cargo.toml`, `Cargo.lock`, `build.rs`, `rust-toolchain.toml` or under `.cargo/`;
4. it is the job's own wiring or unknown: `.github/**`, `scripts/ci_changes.py`, `scripts/ci_rust_macos.py`, `.config/**`,
   other root files (`README.md`, `Makefile`), any top-level directory not named below.

Skippable: `docs/**`, `.claude/**`, `macOS/**`, `iOS/**`, `Shared/**`, `tests/fixtures/**`, `bin/**`, `dist/**`, other
`scripts/**`, Python suite paths, and any other file under `src/` or `tests/` (a deleted file that is not listed was not
a platform file). `cfg(unix)` is NOT a platform cfg here: it is true on Linux and macOS. On `workflow_dispatch`
it is always `true`; a push to `main` is classified like a pull request labelled `run-macos` (without the
label a pull request's `rsmac` is `false`).

| Changed paths | `rsmac` | `code` |
|---|---|---|
| `docs/ci.md` | F | F |
| `src/lib.rs`, `tests/foo.rs` (no platform cfg) | F | T |
| `src/ipc/orphans.rs`, `src/data/keep_awake/macos.rs`, `tests/peer_code_identity_macos.rs`, `tests/run_orphan_sweep.rs` | T | T |
| a new `src/x.rs` containing `#[cfg(target_os = "macos")]` | T | T |
| a deleted, unlisted `src/gone.rs` | F | T |
| `Cargo.toml`, `Cargo.lock`, `build.rs`, `rust-toolchain.toml`, `.cargo/config.toml` | T | T |
| `.github/workflows/ci.yml`, `scripts/ci_changes.py`, `scripts/ci_rust_macos.py` | T | T |
| `scripts/ci_remote.py`, `tests/ci_policy/test_x.py`, `macOS/**`, `iOS/**`, `Shared/**`, `tests/fixtures/**` | F | T |
| `README.md`, an unknown root file or directory, an empty or malformed list | T | T |

`tests/ci_policy/test_ci_changes.py` (`RsmacGateTableTests`, `RustPlatformFileTests`) holds the table (with the real path
lists of PRs #664, #690 and #662) and a guard: it derives every platform file from the tree (including children of a
cfg-gated `mod`, honouring `#[path]`) and FAILS when one is missing from `_RUST_PLATFORM_FILES`, with the one-line fix.
The failure can only appear on the PR that adds the cfg (its own gate has already run the job, by rule 2). A listed file
that lost its cfg is only printed. `scripts/ci_rust_macos.py` derives the test commands from the same constants.

What it does NOT catch on a pull request: (a) a change to an unlisted file that breaks a listed macOS branch (renaming a
function that `#[cfg(target_os = "macos")]` code calls); the scheduled full run on `main`, where `rsmac` is always
`true`, is the net for that; (b) behavioural differences in code without a platform cfg (POSIX `libc` code that behaves differently
on macOS), beyond `tests/run_orphan_sweep.rs`. Compile-only on macOS: `src/terminal/session.rs` (no tests),
`tests/ws_heartbeat.rs` (timing test of Linux ACK behaviour), `tests/act_perri.rs` (its silent-uplink test uses the
same ACK trick) and `tests/linux_startup.rs` (Linux-only).

**The `bundle` and `archive` gates.** `Distributed app bundle` (52.6 minutes: a 34-minute link-time-optimised Rust
release build of five binaries and a 10-minute Release app build) and the TestFlight archive steps (the committed
project's is 6.2 of the iOS job's 18 minutes; a second one archives without the watch app, and the job's limit is 40
minutes) check packaging. Most source changes cannot break packaging, so each has its own gate. Both run by
default: a gate is `false` only when every changed path is on its explicit skippable list and is not a trigger.

| Changed paths | `bundle` | `archive` |
|---|---|---|
| `macOS/Nostromo/**` (except `Info.plist`), other `iOS/**` and `Shared/**` sources, `src/**` outside `src/bin/`, `tests/**`, `docs/**` | F | F |
| `build.rs`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `src/bin/**` | T | F |
| `macOS/Nostromo.xcodeproj/**`, `macOS/Nostromo/Info.plist`, `macOS/LaunchAgents/**`, `macOS/signing/**`, `macOS/scripts/bundle-daemon.sh`, `macOS/scripts/verify-bundle.sh`, `Makefile` | T | F |
| `iOS/Nostromo.xcodeproj/**`, `iOS/Version.xcconfig`, any `Info.plist`, `*.entitlements` or `PrivacyInfo.xcprivacy` under `iOS/` | F | T |
| `Package.swift` or `PrivacyInfo.xcprivacy` under `Shared/`; `scripts/ios_archive_check.py`, `scripts/ios_without_watch.py`, `scripts/testflight.sh`, `scripts/ExportOptions.plist` | F | T |
| `scripts/build-identity.sh`; `.cargo/**`; `.github/**`; the scripts that decide what runs (`_GATE_WIRING_SCRIPTS`) | T | T |
| `README.md`, an unknown path, an empty or malformed list | T | T |

`src/**` is deliberately not a bundle trigger: it would put a 52-minute macOS job on every Rust pull request, which
never ran it before. What that can miss is narrow: release-only code (4 `debug_assertions` sites), a link failure (it
comes from a dependency change, and `Cargo.lock` is a trigger) and a renamed binary (`src/bin/**` and `Cargo.toml` are
triggers). A Swift change that breaks only the Release build (`#if DEBUG`) also passes a labelled pull request,
because the compile gate builds Debug. The scheduled full run finds all of these; it starts at most 4 hours after `main` moves, unless one is still running. To add
`src/**` back, put `"src/"` in `_BUNDLE_TRIGGER_PREFIXES`. `Distributed app bundle` is not a required check.
`tests/ci_policy/test_ci_changes.py` derives the files the bundle recipe, its scripts and the archive step read, and
fails when one is not a trigger.

**Fixtures by reader.** A fixture path is keyed by its first segment under `tests/fixtures/`
(`tests/fixtures/standup/copy/x.txt` is `standup`; a file directly in `tests/fixtures/` is its own key,
`work_query_cases.json`). Only Swift files read fixtures that matter to the Swift jobs (Rust and Python
readers are covered by `code`, which any `tests/` path keeps on), so `scripts/ci_changes.py` has two constants:

- `_FIXTURE_READERS = {key: frozenset of groups}`: the key is skippable for every group not in its set.
  The groups come from the Swift files that read the key: under `macOS/` is `mac`, under `iOS/` is `ios`,
  under `Shared/NostromoKit/Tests/` is `kit`, any other `Shared/` file is all three.
- `_FIXTURES_NOT_READ_BY_SWIFT`: keys no Swift file reads; skippable for all three groups.

A key in neither constant, the bare `tests/fixtures` and malformed paths run all three groups, as before.
**Adding a new fixture directory needs no change anywhere**: it runs every Swift job. To get the saving, add
one line to `_FIXTURE_READERS` with the groups that read it, for example
`"keep_awake": frozenset(("mac",)),`, or add the key to `_FIXTURES_NOT_READ_BY_SWIFT`.

| key | groups | read by (examples) |
|---|---|---|
| `a2ui` | mac, kit | `DescribedInterfaceDecodeTests`, `DescribedInterfaceFixtureTests` |
| `act` | mac | `DeviceActivityViewModelTests`, `DeviceActWireDecodingTests` |
| `approvals` | kit | `ApprovalQuestionsTests` |
| `authored_prs` | kit | `AuthoredPrsWireTests`, `AuthoredPrsMerge*Tests` |
| `background-activity` | kit | `TurnOriginTaskWakeWireTests` |
| `command_offers` | mac | `CommandOffersWireTests` |
| `device-admin` | mac | `DeviceAdminClientTests` |
| `focus_activity` | kit | `FocusActivityWireTests` |
| `hosts` | mac, kit | `Hosted*Tests` (kit), `DeviceActWireDecodingTests` (mac) |
| `mother-contract` | mac, kit | `MotherQuotaStripTests`; `MotherCrew*Tests` |
| `mother-v2` | mac, kit | `MotherBrokerClientTests`; `MotherJob*Tests` |
| `push-detail`, `push-vocab` | kit | `NotificationContentComposerTests`, `ReasonPhrasesTests` |
| `run_command`, `session_queue` | mac | `RunCommandWireTests`, `SessionQueueWireTests` |
| `standup` | mac | `StandupCopyTextTests`, `TeriStandupHistoryTests` |
| `terminal_staging` | mac, kit | `StagingInsertControllerTests`; `TerminalDeliveryTextTests` |
| `tracker` | mac, kit | `TrackerPaneViewTests`; `Tracker*Tests` in the kit |
| `work_query_cases.json` | mac | `WorkQueryTests` |

No iOS Swift file reads a fixture (the iOS hosted tests run inside the simulator), and no Xcode project or
`Package.swift` copies fixtures as resources. `make mac-test`, `make kit-test`, `make ios-test`,
`scripts/mac_shards.py` and `scripts/ci_mac_aggregate.py` read no fixture. `focus_layout_split.json` is also
read by `bin/nostromo-launch-smoke`, which belongs to the separate `macOS launch smoke` workflow with its own
`paths:` filter, unchanged.

**Python suites.** Every path with at least three segments under `tests/` whose second segment is not
`fixtures` (`tests/ios_policy/test_x.py`, `tests/ci_remote/fixtures/run.json`, `tests/launch_smoke/x.sh`) and
every `tests/<name>.py` is skippable for all three Swift groups: no Swift file and no script a Swift job runs
reads a `tests/<suite>/` path. Other files directly in `tests/` (`tests/cases.json`, `tests/README.md`) and the
bare `tests` stay non-skippable. `.github/**`, `Makefile`, `bin/**` and every script not on the list above still
run everything.

**Drift guard for both rules** (`tests/ci_policy/test_ci_changes.py`, `FixtureReadMapTests`,
`FixtureReadScannerBitesTests`): the guard derives `{key: reading groups}` from the Swift sources (read shapes
`appendingPathComponent(`, `appendPathComponent(`, `URL(fileURLWithPath:`, root-deriving files' literals,
interpolated tails and `../` prefixes; relative names such as `golden("act/x.json")` in a fixture-reading file
resolve through the real `tests/fixtures/` listing, bare wire tags such as `"presence"` do not count). It fails
only when a Swift file reads a key that is classified WITHOUT that file's group (its message names the line to
change in `_FIXTURE_READERS`), when a Swift file reads a key listed in `_FIXTURES_NOT_READ_BY_SWIFT`, when a file
reads the `tests/fixtures` root but names no fixture directory (a helper that takes the directory as a parameter
and is called from another file is the one case it cannot see through), or when Swift reads a `tests/<suite>/`
path. A Swift read of an unclassified key is not a failure (it keeps every group on) and neither is a map entry
wider than what Swift reads; both are printed as information. Blind spots that remain: path pieces built from
non-literals (`"i" + "OS"`) and a literal in a file with no repo-root hint.

Why the app areas can be skipped by the other groups: neither Xcode project references anything outside its
own directory except `../Shared/NostromoKit`, `Shared/NostromoKit/Package.swift` depends only on `../A2UI`
and a remote package, and the iOS hosted tests read no repo files. The exceptions are the cross-area reads
in Swift today, kept as exact-path carve-outs in `scripts/ci_changes.py` (`_MAC_READS_FROM_IOS`,
`_KIT_READS_FROM_APPS`, `_IOS_READS_FROM_MAC`):

- `PaneContentViewForEachIdentityTests` (Mac) reads `iOS/Nostromo/Views/PerriView.swift`;
- `QueueStateGroupsTests` (Kit) reads `macOS/Nostromo/UI/MotherJobGrouping.swift`;
- `MotherQuotaGateControlTests.testTheWireVerbQuotaGateAppearsOnlyInTheBrokerClient` used to walk every
  `iOS/**/*.swift` for the literal `"quota-gate"`. A carve-out for that would make every iOS Swift change run
  the Mac shards, so the iOS half was ported to `tests/ios_policy/test_ios_no_quota_gate_wire_verb.py`
  (Python, runs for every iOS change).

**Truth table** (`GroupGateTableTests` in `tests/ci_policy/test_ci_changes.py` asserts mac, kit, ios and code).
"Swift macOS jobs" counts the shards, Kit and iOS; "All macOS jobs" adds `Python tooling tests` (on whenever
`code` is true) and `Launch smoke (advisory)` (its own `paths:` filter, unchanged); the number in brackets is
what the same change ran before this split.

| # | Changed paths | mac | kit | ios | code | Swift macOS jobs | All macOS jobs (before) |
|---|---|---|---|---|---|---|---|
| 1 | `macOS/Nostromo/UI/X.swift`, `docs/a.md` | T | F | F | T | 3 | 5 (7) |
| 2 | `macOS/NostromoTests/XTests.swift`, `macOS/ci/mac-shards.json` | T | F | F | T | 3 | 4 (6) |
| 3 | `iOS/Nostromo/Views/ActGrantSheet.swift`, `iOS/Nostromo.xcodeproj/project.pbxproj` | F | F | T | T | 1 | 2 (6) |
| 4 | `macOS/Nostromo/A.swift`, `iOS/Nostromo/B.swift` | T | F | T | T | 4 | 6 (7) |
| 5 | `Shared/NostromoKit/Sources/NostromoKit/Wire.swift` | T | T | T | T | 5 | 7 (7) |
| 6 | `src/lib.rs`, `tests/foo.rs` (Rust only) | F | F | F | T | 0 | 1 (1) |
| 7 | `docs/ci.md` (docs only) | F | F | F | F | 0 | 0 (0) |
| 8 | `macOS/Nostromo/A.swift`, `src/lib.rs` | T | F | F | T | 3 | 5 (7) |
| 9 | `iOS/Nostromo/Views/PerriView.swift` | T | F | T | T | 4 | 5 (6) |
| 10 | `macOS/Nostromo/UI/MotherJobGrouping.swift` | T | T | F | T | 4 | 6 (7) |
| 11 | `iOS/Nostromo/X.swift`, `tests/fixtures/a.json` | T | T | T | T | 5 | 6 (6) |
| 12 | `iOS/Nostromo/X.swift`, `tests/ios_policy/test_y.py` | T | T | T | T | 5 | 6 (6) |
| 13 | `macOS/X.swift` plus `.github/**`, an unlisted or Swift-job `scripts/` path, `Makefile`, `README.md` or `bin/**` | T | T | T | T | 5 | 6-7 |
| 14 | rename `macOS/A.swift` to `iOS/A.swift` (both sides listed) | T | F | T | T | 4 | n/a |
| 15 | empty list | T | T | T | T | 5 | n/a |
| 16 | malformed or look-alike paths (`macOS/../src/x`, `/abs`, `./macOS/x`, `macOS//x`, `ios/x`, `iOSX/y`) | T | T | T | T | 5 | n/a |
| 17 | `Shared/A2UI/Package.swift` | T | T | T | T | 5 | 7 |
| 18 | `iOS/NostromoNotificationService/X.swift` | F | F | T | T | 1 | 2 (6) |

Row 12 changed with the suite rule: `tests/ios_policy/test_y.py` no longer keeps the Mac shards and Kit on
(it is `F F T T`, was `T T T T`). Row 11 is unchanged: `tests/fixtures/a.json` is an unknown root file.

Fixture and suite rows (`GroupGateTableTests` rows 19-36 are N1-N18). "Swift" counts shards, Kit and iOS; "All macOS" adds
`Python tooling tests` and `Launch smoke (advisory)`. Brackets: what the same change ran before.

| # | Changed paths | mac | kit | ios | code | Swift | All macOS |
|---|---|---|---|---|---|---|---|
| N1 | PR #662: 13 files under `macOS/`, `tests/fixtures/standup/copy/{report-f01,section-carefeed,section-reviews}.txt` | T | F | F | T | 3 (5) | 5 (7) |
| N2 | `iOS/Nostromo/Views/X.swift`, `iOS/Nostromo.xcodeproj/project.pbxproj`, `tests/ios_policy/test_x.py` | F | F | T | T | 1 (5) | 2 (6) |
| N3 | `tests/ci_policy/test_ci_changes.py` only | F | F | F | T | 0 (5) | 1 (6) |
| N4 | `tests/ci_remote/fixtures/run.json` | F | F | F | T | 0 (5) | 1 (6) |
| N5 | `tests/fixtures/a2ui/x.json` | T | T | F | T | 4 (5) | 5 (6) |
| N6 | `tests/fixtures/standup/wire/x.json` | T | F | F | T | 3 (5) | 4 (6) |
| N7 | `tests/fixtures/approvals/x.json` | F | T | F | T | 1 (5) | 2 (6) |
| N8 | `tests/fixtures/hosts/chat/x.json` | T | T | F | T | 4 (5) | 5 (6) |
| N9 | `tests/fixtures/huey/x.json` (no Swift reader) | F | F | F | T | 0 (5) | 1 (6) |
| N10 | `tests/fixtures/keep_awake/x.json` (new, unclassified key) | T | T | T | T | 5 | 6 |
| N11 | `tests/fixtures/work_query_cases.json` | T | F | F | T | 3 | 4 |
| N12 | `tests/fixtures/new_file.json` (unknown root file) | T | T | T | T | 5 | 6 |
| N13 | `tests/fixtures` (bare), `tests/fixtures/../x` | T | T | T | T | 5 | n/a |
| N14 | `src/standup/x.rs`, `tests/standup_wire_golden.rs`, `tests/fixtures/standup/wire/frame.json` | T | F | F | T | 3 (5) | 4 (6) |
| N15 | `tests/fixtures/act/x.json`, `src/x.rs` | T | F | F | T | 3 (5) | 4 (6) |
| N16 | `tests/cases.json`, `tests/README.md`, `tests` | T | T | T | T | 5 | n/a |
| N17 | `tests/foo.py` | F | F | F | T | 0 | 1 |
| N18 | `tests/ios_policy/test_x.py`, `scripts/x.py` | T | T | T | T | 5 | 6 |

Script, icon and root-file rows (`GroupGateTableTests` rows 37-41; `SwiftGateCarveOutTests` also pins the `pymac` and
`rsmac` columns, which did not change):

| # | Changed paths | mac | kit | ios | code |
|---|---|---|---|---|---|
| 37 | `scripts/ci_remote.py`; `scripts/qa/lib/x.sh`; `scripts/tracker/tests/test_x.py` (each alone) | F | F | F | T |
| 38 | any script a Swift job runs (`scripts/mac_shards.py`, `scripts/ci_changes.py`, ...); a new `scripts/brand_new_script.py`; `scripts/newdir/x.sh`; bare `scripts`; `scripts/qa`; `Scripts/ci_remote.py` | T | T | T | T |
| 39 | `macOS/icon/nostromo-icon.svg` | F | F | F | T |
| 39 | bare `macOS/icon`; `macOS/iconx/a` | T | F | F | T |
| 40 | `.gitignore` | F | F | F | T |
| 40 | `macOS/.gitignore` | T | F | F | T |
| 40 | `README.md`; `README.md.bak`; `readme.md` | T | T | T | T |
| 41 | `scripts/ci_remote.py`, `macOS/Nostromo/X.swift` | T | F | F | T |
| 41 | `README.md`, `Shared/NostromoKit/Sources/X.swift` | T | T | T | T |
| 41 | `macOS/icon/x.svg`, `iOS/Nostromo/X.swift` | F | F | T | T |

`Python tooling tests` and the Python policy suites that scan Swift (`tests/ios_policy`,
`tests/hit_test_policy`, `tests/state_path_policy`, `tests/mac_shards`, `tests/ci_policy`) are gated by `code`,
not by the Swift gates. They run on macos-26 whenever any non-docs path changes, so this split does not
affect them.

What each PR shape runs when it is labelled `run-macos` (a push to `main` runs the same; without the label a PR's
Swift jobs, macOS Python set and macOS Rust job skip their work whatever changed):

| PR changes only | Swift jobs | Rust jobs (`Build & Lint`) | `Python tooling tests` | Long pole |
|---|---|---|---|---|
| `docs/**`, `.claude/**` (not the two docs below) | skipped | skipped | skipped | seconds |
| `docs/terminal.md` or `docs/mcp/tools.md` | skipped | runs (Rust tests read them) | runs | Rust |
| only `macOS/**` (plus docs) | Mac shards only (Kit and iOS on Linux, steps skipped) | runs | runs | Mac shards (~22 min) |
| only `iOS/**` (plus docs, `tests/<suite>/**` Python tests; no `Shared/`) | iOS only (shards and Kit on Linux) | runs | runs | iOS (~9 min) |
| `src/**`, `tests/*.rs`, `Cargo.*`, `rust-toolchain.toml`, `build.rs` (with or without docs) | skipped | runs | runs | Rust (~17 min) |
| the same plus `tests/fixtures/<key>/**` | only the groups that read `<key>` (a new, unclassified key: all three) | runs | runs | Mac shards (~22 min) |
| only `tests/<suite>/**` Python tests | skipped | runs | runs | Python (~6 min) |
| only scripts no Swift job reads (`scripts/ci_remote.py`, `scripts/qa/**`, ...), `macOS/icon/**`, `.gitignore` (with or without docs and Rust) | skipped | runs | runs | Rust (~17 min) |
| anything under `Shared/`, `.github/`, `bin/`, `Makefile`, `README.md`, a script a Swift job runs or one not on the list, an unknown path, or a mix of Rust and any of those | runs | runs | runs | Mac shards (~22 min) |
| a push to `main` | as the rows above, for everything changed since the last green run on `main`; everything when there is no such run, on a force push or on any error | same | same | n/a |
| a dispatch, including the scheduled full run | runs | runs | runs | n/a |

`Distributed app bundle` and the TestFlight archive step are not in this table: they follow `bundle` and `archive`.

Not skipped by anything, ever: `Detect changed paths` itself, the `Build & Lint` and
`Swift tests (Mac app)` aggregates (they always run, on Linux, and fail if a part failed), and
`macos-launch-smoke` (its own path filter, advisory).

**Measurement behind it** (last 60 merged PRs, by files touched): 32% touched only Rust (`src/`,
Rust tests, Cargo files) and yet ran every Swift job (three Mac shards of about 22 minutes each on
macOS, NostromoKit, iOS about 12 minutes); 10% were docs-only and yet ran the Rust jobs (about 17
minutes) and the Python tooling tests (macOS, about 6 minutes).

**Rust was the long pole for a Rust-only PR** when this was measured: `Rust tests` took about 17 minutes and
the Mac shards about 22, so a PR that skipped the Swift jobs finished about 5 minutes sooner. Since then the
macOS checks run after merge and `Rust tests` is split in four; "How the Rust tests are sharded" has the current
times.

**Runner choice.** `Mac tests shard N/3`, `Swift tests (NostromoKit)` and `iOS simulator build` pick their
runner from their own output (`mac`, `kit`, `ios`): `runs-on: ${{ needs.changes.outputs.<own> == 'true' && 'macos-26' || 'ubuntu-24.04' }}`.
`Python tooling tests` (macOS: it needs BSD `ps`, `codesign`/`lipo` and the Swift-tree scanning tests) uses
the same switch on `code`. A skipped job therefore runs on Linux and never waits for a macOS slot to do
nothing. Measured 2026-11-23, during a GitHub macOS capacity shortage: docs-only PRs #521 and #522 queued 40-49
minutes on those jobs ("The job was not acquired by Runner of type hosted even after multiple attempts") and
failed. Dispatches, and any labelled PR or push to `main` with a path that is not on the lists, still get `macos-26`.
The Rust parts were already on `ubuntu-24.04`. There is no job-level `if:` (the PR #370 problem below).
Since 2026-12-16 each of these expressions also requires `needs.rust-fmt.result != 'failure'` (see
"macOS jobs wait for `Rust format`"), so a format failure keeps them on Linux too.

It is default-run, not default-skip. A gate skips its jobs **only if every changed path** is on its allow-list.
Everything else runs them: any unknown or new path, an empty or unreadable diff, a path with `..`, an empty
segment, a leading `/` or `./`, or a backslash, every dispatch, and a push to `main` with no usable green run to
compare with. Any classifier error prints all eight outputs as `true` (exactly eight lines, in a fixed order), and
the workflow step takes a gate as `false` only from its own exact `<name>=false` line, so a missing, garbled or
old-format (`swift=false`) line also means "run". A dispatch keeps every output `true`, so the scheduled full run
on `main` is the safety net for a wrong skip (it starts at most 4 hours after `main` moves, unless one is still running).

**Why `src/**` is skippable for Swift.** Six Swift tests used to read Rust sources, which is why
`src/**` was not skippable: `ActivityStreamModelDriftGuardTests` (`src/activity/store.rs`),
`StatusBarPostureWindowsTests.testNoSourceReferencesTheTmuxRateLimitsFile` (every `.rs` under `src/`),
two `FocusActivityWiringTests` (`src/mcp`, `src/`), `MotherQuotaGateFitnessTests` (the `src/mcp`,
`src/bin/nostromo_mcp_bridge.rs` and `src/ipc` surfaces) and `SeqWireTests.testTheTopicTableMatchesTheDaemons`
(`src/ipc/protocol.rs`). They moved to `tests/swift_rust_source_guards.rs`, which also reads the Swift
side it compares with (`ActivityStreamModel.swift`, `FocusSeenStore.swift`, `SeqWire.swift`,
`macOS/Nostromo`) and has "bites" tests that break each invariant in a temp copy of the tree. A Swift-only
change still runs them, because the Rust jobs run on every PR except a docs-only one. The mutation proof
for each (same break the Swift test caught, run against the real files in the RWX sandbox) is in the PR
that moved them. `tests/fixtures/**` is skippable only per key (above): Swift tests read it, and `tests/mother_origin.rs`
regenerates a golden under `mother-v2` that the Mac and Kit tests read.

The Rust ports read Swift *text*; the Swift tests ran compiled code. They are equivalent only where the
text is unambiguous, so the two that compare Swift values fail loudly instead of guessing: the activity-cap
check accepts only a plain integer literal (`2000`, optionally followed by a `//` comment; `2000 + 1` is an
error), and the topic-table check errors when a frame type appears in more than one `case`, or when
`SeqWire.topic(ofFrameType:)` holds anything but the table. The `src` drift guard in
`tests/ci_policy/test_ci_changes.py` likewise catches repo paths built with `"\(root.path)/src/..."` or
`root.path + "/src/..."`.

**Why two docs are carved out of `code`.** `tests/terminal_agent_guide_docs.rs` and
`tests/terminal_staging_tools.rs` read `docs/terminal.md` and `docs/mcp/tools.md` and assert on them, so a
docs-only edit to either one can break a Rust test. The carve-out is the exact two paths. No Python test
reads `docs/` or `.claude/`.

Why steps and not the job: a job skipped by a job-level `if:` posts its check
under the unevaluated `name:` expression text (measured on a throwaway PR), so
a required check would stay "Expected" and block the PR.
Merge tooling (`merge-when-green.sh`) treats SUCCESS, SKIPPED and NEUTRAL as
green, so either would pass it; the step gate is the one that is also correct
for branch protection. The cost is a runner started for a few seconds.
`Build & Lint` needs the three Rust parts to be exactly `success`, and a gated part concludes
`success`, so the aggregate is green on a docs-only PR and still red if any part failed or was
cancelled. If `Detect changed paths` itself fails, every gated job is skipped at job level (they `need` it),
`Build & Lint` fails (a part is not `success`) and `Detect changed paths` is red: if the Swift checks are ever
required they stay "Expected" and block the PR, which is the safe direction.

Drift guards, all in `tests/ci_policy/test_ci_changes.py`: the Swift sources are scanned for repo-relative
reads (`appendingPathComponent("src/...")`, `tests/...`, `docs/...`, a `"src"` in a directory walk, a
`sources(under: "src/mcp")` helper) and the test fails if one falls under the Swift skip list; each read is
also judged by the reading file's own group (`macOS/**` is `mac`, `iOS/**` is `ios`,
`Shared/NostromoKit/Tests/**` is `kit`, other `Shared/**` all three), including reads of another app area
(`"macOS/..."`, `"iOS/..."`, a bare `"iOS"` in a directory walk, or any such literal in a file whose root comes from
`#filePath`): such a read fails unless the exact path is a carve-out, and a vacuity test proves the scan sees both
known cross-area reads and that removing either carve-out makes the real-tree check fail; the Rust
tests and `src/` are scanned for reads of `docs/` and `.claude/` (`include_str!`, `CARGO_MANIFEST_DIR`
joins, relative reads) and the test fails if one falls under the `code` skip list. If a test starts
reading a new file, that test fails until the file is carved out in `scripts/ci_changes.py`.

### Selecting Rust test binaries on a pull request

On `pull_request` only, the `Select Rust tests` step of each `Rust tests shard N/4` runs `scripts/ci_rust_test_filter.py` over
the same `HEAD^1..HEAD` diff as the `changes` job and hands `cargo nextest run` cargo target flags
(`--test <name>`). Binaries left out are neither built nor run. Flags, never a filter expression: nextest would
still build everything before filtering, and `tests/ci_policy/test_nextest_pin.py` forbids filter flags. Dispatches,
and pushes to `main` whose `code` output is `true`, run the full suite. `Doc tests` always runs.

This gates the pull request, so it has to be right on its own. Two rules:

1. **Any change under `src/` runs the full suite.** An earlier version picked the tests that name the changed
   module or its `pub` items. That was not sound: it looked one hop deep, and a test that reaches the changed
   code through another module was skipped (`tracker_injection` depends on `src/sensitive_text.rs` through
   `src/tracker/sensitive.rs`). Narrowing `src/` changes needs a real dependency or coverage map.
2. **A change confined to test files under `tests/` is narrowed**, and always keeps the tests that can read other
   files under `tests/` at run time ("tests-tree readers"). For example `claude_login` and `huey_eval_guard` scan
   every `.rs` file there for forbidden text, so a change to any test can fail them.

A test's "include closure" is its file plus everything it pulls in, transitively, through `#[path]`, `include!`,
`mod name;`, and `include_str!` or `include_bytes!` of a `.rs` file under `tests/`.

| Changed path | Selects |
|---|---|
| `tests/<name>.rs` | that binary, every test whose closure holds the file, and the readers |
| `tests/<dir>/**/*.rs` (not `fixtures`) | every test whose closure holds the file, and the readers |
| `docs/**`, `.claude/**` that no test reads | nothing (ignored) |
| anything else | the full suite |

The readers are found in the test sources on every run, not kept in a list: a test whose closure has a literal
path to `tests` or into it (other than `tests/fixtures` and non-`.rs` files, whose changes run everything), or
that holds the bare repo root (`CARGO_MANIFEST_DIR` not completed on the spot by a literal path, `current_dir()`,
`file!()`, `Path::new(".")`). This takes in some tests that only read `src/`; running them is the price of not
missing one. `tests/ci_policy/test_rust_test_filter.py` fails when a file under `tests/` lists directories and is
neither a reader nor in `READS_ONLY_OTHER_PATHS` with a reason, and when a file under `src/` (whose unit tests do
not run on a `tests/`-only change) names a non-fixture path under `tests/` or holds the bare `CARGO_MANIFEST_DIR`.
This is text matching: when writing a test that reads other test files in an unusual way (a `git` or `grep` run in
the default directory, a `path` inside `cfg_attr`), check that the selector sees it.

The full suite runs (the step publishes empty `args`) when: the change holds any other path (`src/**`, Cargo and
toolchain files, `build.rs`, `.config/**`, `.cargo/**`, `.github/**`, `scripts/**`, `tests/fixtures/**`, Swift
sources, Python tests, any other non-`.rs` file, code-read docs); a support file was deleted or has no includer; a
test name is not `[A-Za-z0-9_]+`; the change selects nothing; at least 75% of the test binaries would be selected;
the checkout is not a merge commit; or the script fails or prints anything but the accepted flags.

What to expect: a pull request that touches `src/` saves nothing. One that only touches `tests/` is narrowed: when
this was written, 18 of 338 test binaries were readers, so changing one test runs about 19. The most widely shared
support file (`tests/support/ws_rig.rs`, 55 tests) selects about 70. A selection of up to 40 binaries runs in shard 1
alone; a larger one is sliced over all four ("How the Rust tests are sharded").

The job summary lists what was selected. To force a full run on a branch, dispatch it: `make ci-remote`.

## Running CI on a branch (dispatch)

`ci.yml` has a `workflow_dispatch` trigger, so CI can run on any **pushed**
branch without a PR, and `make ci-remote` wraps it. Use it instead of running
`xcodebuild` locally (gigabytes of DerivedData, and the Mac suite changes the
display state of the machine you are working on).

```
make ci-remote                          # current branch, every job
make ci-remote ONLY=kit                 # only Swift tests (NostromoKit)
make ci-remote BRANCH=feature/x ONLY=mac
make ci-remote RUN=<run id>             # attach to an existing run (e.g. a PR's own run); no dispatch
make ci-remote DISPATCH=1               # force a fresh dispatch run even if the PR has one
```

**Attach first, dispatch only when there is no PR.** A pushed head that belongs to a PR
already has a `pull_request` run, and every duplicate dispatch holds up to five macOS
slots. So by default `ci_remote.py`:

1. cancels *superseded dispatch runs*: queued or in-progress `workflow_dispatch` runs of
   the same branch whose head is no longer the pushed head. It never touches `main`,
   another branch, a `pull_request` or `push` run, or a run of the current head, and a
   failed cancel only warns. (The same rule GitHub applies to PR runs through
   `cancel-in-progress`: a run for a commit that is no longer the branch head cannot gate a
   merge.)
2. attaches to the newest `pull_request` run for the pushed head (no dispatch). It never
   cancels or re-runs that run. If it was cancelled and the head is unchanged it exits 3
   with `gh run rerun <id>`; if the branch moved on it says so and exits 3.
3. with an open PR into `main` but no run yet, waits up to `--pr-run-wait-s` (default 180)
   for the run to appear. If it does not, exit 3 (never a duplicate dispatch), or exit 2 when
   the PR is `CONFLICTING` (GitHub runs no `pull_request` checks until it is rebased).
4. with no open PR into `main`, attaches to an in-flight dispatch run of the same head,
   else dispatches as before.

**Rule: a branch with an open pull request gets no dispatch run of its own,** except to run macOS work its PR
run deferred (see below). A second run of the same set only holds hosted macOS capacity, so dispatch only for a
branch with no PR yet, or with `ONLY=<group>` for one targeted job. Measured: about a quarter of recent workflow runs
were manual dispatches, many duplicating a PR's checks. `make ci-remote` already enforces this by default (steps 2-3
attach to the PR's run and never dispatch); `DISPATCH=1` is the override, so do not set it on a branch that
has a PR. Because the default already attaches, no extra warning was added to the Makefile.

**Deferred macOS work.** A `pull_request` run without the `run-macos` label reports its macOS jobs green without
doing any of their work. The script sees it in the `macOS checks deferred to main` step of `Detect changed paths`:

- `ONLY=swift`, `mac`, `kit`, `ios` or `tv`: instead of exit 0 it exits **3**, says nothing was verified and prints
  `make ci-remote ONLY=<x> DISPATCH=1`, which runs those jobs now. A real failure still exits 1.
- `ONLY=all`, `rust` or `python`: the verdict stands and one line says the macOS parts were deferred.

It never dispatches on its own.

`DISPATCH=1` skips 2-4. `RUN=<id>` makes no run-list, PR or cancel calls. It reads the run's `event`
from the same `run view` call (`status,conclusion,jobs,url,event`), so a selected job that concluded
`skipped` is a failure on a `pull_request` run and fine on a `workflow_dispatch` run (a payload without an
event is judged as a dispatch run).

**`ONLY=` filters the verdict.** Whatever run it waited on, only the jobs of the selected
group count (plus `Detect changed paths`: if that fails every gated job is skipped, and that
must not read as green). The rest print one line, e.g.
`Outside ONLY=swift: 1 failed (Rust tests) - not counted`. On a `pull_request` run a
selected job that concluded `skipped` counts as failed (the Swift and Python jobs are never
job-level skipped there, so a skip means a `needs` failed). A completed run holding none of
the selected jobs exits 3. If the run was cancelled because the branch moved on, the exit
is 3 with `<branch> moved on to <sha>; run <id> was cancelled as superseded - nothing failed`. That
check fires when the run, or any selected job, concluded `cancelled` and `git ls-remote` shows the branch moved.

**Early stop.** With `ONLY` other than `all` the script does not wait for the whole run: it stops once every
selected job has finished (`group_settled`), so an unrelated queued job (`Python tooling tests` on macOS,
`Rust tests`) cannot push a Mother `swift-ci` gate past its timeout. A job counts as expected only once it
appears in the run (jobs behind `needs` are created late), so a missing aggregate or iOS job keeps the wait
going; `Detect changed paths` finishing unsuccessfully also settles the group (every gated job then skips).
The output:

```
Stopped waiting: every ONLY=swift job has finished; 1 other jobs still queued or running (not counted): Python tooling tests
PR checks run 777: in progress
Outside ONLY=swift: 1 failed (Rust tests) - not counted
```

Unfinished jobs go on the `Stopped waiting` line; the `Outside` line lists only jobs that already finished.
`ONLY=all` waits for the run to complete.

It waits for the run (default timeout 50 min), prints one line per job
state change, and on failure prints `FAILED <job>: <test or error>` lines parsed
from the failed-step logs (XCTest, Swift Testing, cargo test, rustc/clippy,
Swift compiler, Python unittest; a failed job with no recognised line gets its
last 30 log lines tagged `[unparsed]`). Exit codes: 0 green, 1 a job failed,
2 could not start, 3 timed out, run not found, PR run cancelled or missing, selected jobs
absent or deferred to `main`, or superseded. It never cancels a run of the current head; on a
timeout or Ctrl-C it prints `make ci-remote RUN=<id>` to reattach. The Mac tests run
as three shard jobs; their failures are attributed as
`FAILED Swift tests (Mac app) / shard 2: <test>` (`... (dispatch) / shard 2` on a dispatch).
The aggregate `Swift tests (Mac app)` job may add an `[unparsed]` line saying which
shard guard tripped.

`scripts/ci_remote.py` needs `gh` logged in with the `repo` and `workflow`
scopes (those include `actions: write`, which dispatching needs; the workflow's
own `permissions:` stay `contents: read`).

### The `only` selector

| `ONLY` | Jobs that run |
|---|---|
| `all` (default) | every job |
| `rust` | `Build & Lint` and its four parts (`Rust format`, `Rust clippy`, `Rust tests` with its four shards, `Rust macOS (platform code)`) |
| `python` | `Python tooling tests`, `Python tooling tests (Linux)`, `Python tooling tests (macOS-only set)` |
| `swift` | `Swift tests (Mac app)` (and its three shards), `Swift tests (NostromoKit)`, `iOS simulator build`, `tvOS simulator build` (a dispatch never path-gates them: `ONLY` alone selects) |
| `mac` | `Swift tests (Mac app)` (and its three shards) |
| `kit` | `Swift tests (NostromoKit)` |
| `ios` | `iOS simulator build` (compile and the hosted L5 tests) |
| `tv` | `tvOS simulator build` (Kit and the `NostromoTV` app for the tvOS Simulator) |

Push and pull-request events always start every job (the gated jobs skip their work when `Detect changed paths` says so; a dispatch never skips it).

### Check names carry a `(dispatch)` suffix

On a dispatch every job's name is its normal name plus ` (dispatch)`, for
example `Build & Lint (dispatch)`; on push and PR the names are unchanged.
Why: a skipped job still posts a check run under its name on the head commit,
and a skipped required check counts as passing. If the names were identical, a
dispatch with `ONLY=swift` on a PR's head commit would post a *skipped*
`Build & Lint` and silently satisfy the required check. With the suffix,
dispatch results never count as PR checks. (A PR still needs its own PR-event
run to merge; a green dispatch is feedback, not a merge gate.)

### Concurrency

Two levels:

- **The workflow.** All pushes to `main` share one group with `cancel-in-progress: false`. GitHub keeps one
  running and one *pending* run per group and drops the older pending one, so a newer push replaces the
  pending push run (which concludes `cancelled`) and never the running one. The section "main: push runs, the
  scheduled full run and the red-main issue" says why. Every other event gets a group per run
  (`github.run_id`), so this level never touches a pull request or a dispatch.
- **The jobs.** Each group is per job, event and ref, and `cancel-in-progress` is true only for `pull_request`.
  Without the event name a dispatch on `main` would share a group with `main` pushes and could displace a
  push run's job. A dispatch on a feature branch (`refs/heads/x`) never shares a group with that branch's PR
  runs (`refs/pull/N/merge`). Two dispatches on one branch queue; a third replaces the pending second.

### Requirements and limits

- The branch must be **pushed**: CI only sees what is on `origin`.
  `make ci-remote` refuses (exit 2, "push first") when local `HEAD` differs from
  the remote branch, and never dispatches then.
- The branch must contain this change. An older branch has no dispatch trigger
  and GitHub rejects the dispatch; `make ci-remote` says so ("rebase onto
  main").
- GitHub only offers `workflow_dispatch` once the trigger exists on the default
  branch, so dispatch works after this change is on `main`.
- `push` stays `main`-only, so pushing a feature branch triggers nothing until a
  PR is opened or someone dispatches.

### Cost

The repo is public, so standard GitHub-hosted runners (including `macos-26`)
cost **$0**. The real limit is concurrency: a personal Free account runs at most
5 macOS jobs at once (an assumption from GitHub's published limits; check
Settings > Billing). A full dispatch uses up to 5 macOS slots at once (python-tooling, 3 Mac shards, and
the Kit-then-iOS chain one at a time), so two simultaneous full dispatches or a
dispatch plus a PR run will queue. Prefer
`ONLY=swift`, `mac` or `kit`. Typical wall time (measured 2026-11-23): about 25 min for everything
(the slowest Mac shard, 20-25 min, dominates; the Rust tests take 18-20 min), about 4 min for `kit`.
Step limits: Rust `Test` 25 min in a 35 min shard, Mac shard 35 min in a 45 min job.

If the repo ever goes private (rates assumed; check current pricing): a full
run bills about 79 macOS minutes (the jobs of run 45931615860, a full `main` push on
2026-11-27, rounded up per job: Python tooling 6, Mac shards 21 + 20 + 21, NostromoKit 4, iOS 7)
at about $0.06-0.08/min, plus about 68 Linux minutes at about $0.006-0.008/min (Rust shards 4 x 15,
clippy 3, and one each for format, `changes`, `Build & Lint` and the two shard aggregates). That is about
$5.1-6.9 per full run, and about $3.7-5.0 for `ONLY=mac` (62 macOS minutes plus the Linux jobs
that always run). Re-measure from a recent run before relying on it: the shards grow with the test count.

## main: push runs, the scheduled full run and the red-main issue

Measured 2026-12-27: none of the last 40 pushes to `main` had a green run, up to 19 push runs were queued at once, and
pull requests waited 55 minutes (p50) to over 5 hours (p90) for a macOS runner. Three things changed.

### Push runs

Pushes to `main` run **one at a time**. A newer push replaces the push run that is still pending; the running one
finishes. So at most two push runs exist, the newest commit is always verified next, and the verdict lags by at most
about two run lengths. A run's length includes its wait for macOS runners: a push run with one macOS job stuck in the
queue holds back every later push run until that job starts or GitHub gives up on it (a person can cancel the run).
`cancel-in-progress: true` was not chosen: with merges every few minutes and runs of 25-55
minutes, no push run would finish on a busy day. To flip it, change that one word at the top of `ci.yml` (and the
policy test that pins it).

A push run does only the work that the changes **since the last green run on `main`** need. The base is the head of
the newest successful push run or scheduled full run, whichever is closer, and it must be an ancestor
(`scripts/ci_push_base.py`). Not the previous push: a run that was replaced or failed verified nothing, and its changes
would never be looked at again. The run does **everything** on a force push, a first push, no green run within the last
200 push runs and 300 commits, or any error. `Detect changed paths` logs the base and the number of commits, or why it
fell back.

Accepted:

- Not every merge commit gets its own verdict. The red-main issue names a range, not a commit.
- While `main` is red, each push run re-tests every area touched since it was last green, so runs get bigger
  until it is fixed.
- "Re-run jobs" by hand on an old push run puts it back in the push group, where it can replace the pending newer
  run. Prefer a forced full run. The automatic lost-runner re-run checks for a newer push first.

### The scheduled full run

`.github/workflows/ci-scheduled-full.yml` dispatches `ci.yml` on `main` with `only=all`. It runs every job and step,
whatever changed, and is the net for everything that path classification skips, including `Distributed app bundle` and
the TestFlight archive check.

| When | UTC | Central time | Condition |
|---|---|---|---|
| every 4 hours | minute 23 of 0, 4, 8, 12, 16, 20 h | 6:23 pm, 10:23 pm, 2:23 am, 6:23 am, 10:23 am, 2:23 pm CST (an hour later in CDT) | `main` moved since the last finished full run |
| nightly | 10:13 | 4:13 am CST, 5:13 am CDT | always |

Neither starts while a full run is queued or running. By hand:

```bash
gh workflow run ci-scheduled-full.yml -f force=true   # always; without force, as every 4 hours
```

It is a dispatcher, not a `schedule:` trigger on `ci.yml`, because the self-hosted pool refuses `schedule` events
(`scripts/selfhosted/trust.py`, also built into the VM image) and `test_self_hosted_runners.py` keeps that trigger out of
`ci.yml`. Its check names end in ` (dispatch)`, like any dispatch. A full run is recognised by `is_scheduled_full_run` in
`scripts/ci_main_runs.py`: a dispatch on `main` triggered by `github-actions[bot]`. A person's dispatch on `main` is not one.

### The red-main issue

`.github/workflows/ci-main-alert.yml` runs when a `CI` run completes and keeps at most one open issue per kind of run
(`scripts/ci_main_alert.py`):

| Issue title | Opened or commented on by | Closed by |
|---|---|---|
| `PR checks failing on main (push runs)` | a real failure of a push run | the next green push run |
| `PR checks failing on main (scheduled full run)` | a real failure of a scheduled full run | the next green scheduled full run |

Two issues, because a green push run says nothing about what only the full run checks. The body names each failing check
with its job, and the range since the last green run of that kind (compare link and up to 30 commits), and how to
revert a change. A new issue is assigned to the repository owner, so the notification does not depend on watch
settings. If GitHub refuses the assignee, the issue opens unassigned.

It does nothing for a run with a newer finished run of its kind, a pull request, a fork or a person's
dispatch. The required-check aggregates are listed as "follows its parts"; an aggregate that failed although
every part passed counts as a failure of its own (not in a cancelled run that no lost runner explains, where the
aggregates fail because of the cancel).

**Lost and timed-out macOS jobs.** While the automatic re-run is about to retry a run (see "Automatic re-run of
a lost macOS runner"), the alert stays quiet. When no re-run follows (attempt 2 or later, or anything else in
the run that rules it out), a lost or timed-out macOS job is a failure like any other, and the body says why it
was not re-run. So a test that hangs every time, or a `Distributed app bundle` that keeps reaching its 60
minutes, opens the issue on attempt 2. One exception: if a newer push cancelled part of the run and nothing
else really failed, the newer run decides.

**Cancelled runs** (a replaced push run, or a person's cancel). A cancel is not a failure, but a check that had
already really failed in the run still opens the issue, whoever cancelled the rest; the body says the run was
cancelled, so other checks may not have finished. A job that a person cancelled is never counted, even if it
reports `failure`. GitHub also reports a job that reaches its own time limit, or that no runner ever acquired, as
`cancelled`, and often the whole run too. Such a lost macOS job counts when it carries a lost-runner or time-limit
annotation (`INFRA_EVIDENCE` in `scripts/ci_rerun_lost_runners.py`) and no job says a person cancelled the run.
Attempt 1 stays quiet for the automatic re-run, and attempt 2 opens the issue. Attempt 2 never comes when a newer
push run exists, because the re-run declines then; the [unverified-main issue](#the-unverified-main-issue) covers
that.

**One issue per kind.** An issue counts only if it has the exact title **and** was opened by
`github-actions[bot]` (the repo is public, so anyone can open one with the same title). Do not rename it.
Nothing is reverted automatically. Each run's alert has a concurrency group of its own, so a later run cannot
displace a red run's pending alert. If two alerts open an issue at once, each job closes its own as a duplicate
unless it is the oldest. A green run closes every matching issue.

**Trying it by hand** (on the default branch; a dry run unless you say otherwise):

```bash
gh workflow run ci-main-alert.yml -f run_id=<run id>                  # the log says what it would do
gh workflow run ci-main-alert.yml -f run_id=<run id> -f replay=true   # also for a run a newer one replaced
```

A hand dispatch goes through the same checks as the automatic one (a `main` push run or scheduled full run of
this repository, digits only). `dry_run=false` writes for real; `replay` is refused without a dry run.

Failures that open **no** red-main issue, so look at the run itself. The
[unverified-main issue](#the-unverified-main-issue) reports the first four after 8 hours, unless a later run is green:

- A Linux job that GitHub reports as `cancelled` because it hit the job's time limit.
- A macOS job that was cancelled with no lost-runner or timeout annotation (it may have been a person).
- A push run that was replaced while pending, or a starved run whose re-run was declined because a newer push run exists.
- If the re-run workflow itself fails to start the re-run, the alert has already stayed quiet for attempt 1.

One more is not a silent failure: a full run that a person re-ran counts as that person's dispatch. If the re-run is
green, the red-main issue stays open until the next scheduled full run is green.

Alerts of different runs can overlap, so an older red run's alert that is still running when a newer green one
finishes can leave the issue open until the next green run.

Security: like the lost-runner re-run, it runs from `main` with a write token (`issues: write` only), checks out only its
three scripts from `main` without persisting credentials, and passes only the run id and the two dispatch flags,
through `env:`. Commit subjects appear as code, so a `@name` in one notifies nobody.
`tests/ci_policy/test_ci_main_alert.py` guards all of it.

### The unverified-main issue

A red run is not the only way to lose a verdict. A run can be starved of macOS runners, replaced while pending or
cancelled, and none of those is a failure. So `.github/workflows/ci-main-unverified.yml`
(`scripts/ci_main_unverified.py`) does not ask why runs did not finish. It reads the run history and keeps one issue
open, titled `main has had no green run for 8 hours (macOS checks unverified)`, while the oldest merge that no green
run includes is 8 hours old.

**The rule.**

- **Verified** means a completed push run or scheduled full run of `main` that concluded `success`. A green push run
  covers everything since the previous green run (see "Push runs"), so it verifies every merge up to its head. A
  failed run does not count, because some of its macOS jobs may never have run.
- **Last verified** is the green run of either kind that was *created* last, not finished last: a merge made while a
  run was going is not in it.
- **Unverified since** is when the earliest later push run with another head was created. A head of `main` with no
  push run (`[skip ci]`) counts from its commit date, but never from before the green run. A head that equals the
  last verified head is never overdue.
- With no green run in the history read (200 runs of each kind), it counts from the oldest push run read and says
  "at least since"; with no push run either, from the head's commit date.

**Why 8 hours.** The five newest green push runs took 2.0 to 4.8 hours. A starved attempt takes about 3 hours and its
automatic re-run about 3 more, so 8 hours lets the normal recovery finish first. A merge that just misses one run
waits for two, so two very slow green runs in a row can exceed 8 hours; that issue is true when it opens, and it
closes itself. The number of replaced runs is not part of the rule, because ten merges in an hour replace most of
their runs on a healthy day. The issue body counts them.

**Lifecycle.** It checks when a `CI` run of `main` completes, and at minute 37 of every hour. When overdue, it opens
the issue, assigned to the repository owner, or updates the body of the open one without commenting, so an hourly
check does not notify every hour. The body names the last verified commit and run, the "unverified since" time, the
head, a compare link and the runs since then. When nothing is 8 hours old any more, it comments and closes the
issue. An API error fails the run and writes nothing. To get a verdict sooner:

```bash
gh workflow run ci-scheduled-full.yml -f force=true
```

Also check whether a run is stuck waiting for a macOS runner.

**Trying it by hand** (the workflow only on the default branch; a dry run unless you say otherwise):

```bash
gh workflow run ci-main-unverified.yml                      # the log says what it would do
GITHUB_TOKEN="$(gh auth token)" python3 -I scripts/ci_main_unverified.py --repo thehammer/nostromo --dry-run
```

**Limits.**

- The issue can come up to about an hour after the 8-hour mark, or later if GitHub delays the schedule.
- A `main` that stays red for 8 hours gets this issue as well as the red-main one.
- With no green run in the history read, an open issue is left open.
- If the check's own run fails, it opens no issue about itself.
- `Launch smoke (advisory)` is not covered.

Security: it runs from `main` with `issues: write`, `actions: read` and `contents: read`, checks out only its four
scripts from `main` without persisting credentials, and takes only the dry-run switch, through `env:`.
`tests/ci_policy/test_ci_main_unverified.py` guards it.

## `macos-launch-smoke` (advisory)

`.github/workflows/macos-launch-smoke.yml` runs `bin/nostromo-launch-smoke`
— the L4 launch smoke check described in `docs/ios-verification.md` — on a
stock GitHub-hosted `macos-26` runner. It builds the macOS app and launches
it against an in-process fixture daemon in the same job the app was built
in, watches the running app for a real multi-pane AppKit layout, and reports
one of three verdicts. It exists to catch what `ci.yml`'s Rust and Python
jobs structurally cannot: a live-AppKit regression, like the 2026-09-03
`RatioSplitView.layout()` reentrancy crash
(`.claude/bugs/resolved/2026-09-03-ratiosplitview-layout-infinite-recursion-crash-on-launch.md`
in the primary repo checkout), that only shows up once `NSApplication` is
actually running.

### When it runs

- A newer push to a PR cancels the superseded run's smoke job (concurrency group
  `launch-smoke-<event>-<ref>`, `cancel-in-progress` only for `pull_request`).
- On every push to `main`, and on a pull request against `main` **labelled `run-macos`**, whose
  diff touches a path the app's launch behavior could depend on:
  - `macOS/Nostromo/**`, `macOS/Nostromo.xcodeproj/**` — the app itself
  - `Shared/NostromoKit/**` — the app links it
  - `bin/nostromo-launch-smoke`, `tests/launch_smoke/**`,
    `tests/fixtures/focus_layout_split.json`,
    `macOS/scripts/ps-time-seconds.awk`,
    `macOS/scripts/launch-smoke-validate.sh` — the check itself
  - `src/ipc/protocol.rs` — the wire types the committed fixture frame must
    stay conformant with
  - `Makefile`, `.github/workflows/macos-launch-smoke.yml`
- It deliberately does **not** run on changes confined to `src/**` more
  broadly, `iOS/**`, `docs/**`, or `.claude/**` — a PR that cannot affect the
  macOS app's launch does not pay for this job. See the `paths:` list in the
  workflow file for the exact, current filter; keep this doc's copy above in
  sync if it changes.

### What a reader should do about each verdict

The verdict shows up as a job-summary block plus a `::error::`/`::warning::`
annotation, visible on the PR's Checks/Files tabs without opening the log.

| Verdict | Exit code | Annotation | What it means | What to do |
|---|---|---|---|---|
| PASS | 0 | none (summary only) | The app launched, reached a real multi-pane layout, and survived the observation window with no crash, no zero-size pane, and settled CPU. | Nothing — merge as usual. |
| FAIL | 1 | `::error::` | A live-AppKit defect was caught: process death, an attributed crash report, unsettled CPU, or a zero-size laid-out pane. | Read the job summary for which detector fired, reproduce locally with `make mac-smoke`, fix it. |
| INCONCLUSIVE | 2 | `::warning::` | The check could not reach a verdict — its own cause is named verbatim (build failed, a prerequisite was missing, multi-pane layout was never reached, another instance took the launch, or it timed out before the app came up). | Read the named cause. Usually an environment flake — re-run the job. If it recurs on the same PR, treat it as a real signal, not noise. |
| anything else | any other code | `::warning::`, "driver exited unexpectedly (code N)" | Never treated as success. | Investigate — this means the driver itself broke, not the app under test. |

The check is **advisory**: it is not in branch protection. A FAIL verdict
(exit 1) makes the check's conclusion `failure` so merge tooling that reads
check conclusions sees it; INCONCLUSIVE stays green with a warning. Branch
protection itself is unchanged (it does not require this check). See "Promotion to required" below.

### Reproducing a CI failure locally

```
make mac-smoke
```

This is the identical command CI runs — same driver, same fixture, same
verdict logic. `make mac-smoke RELEASE=1` uses a Release build instead of
Debug.

### Artifacts

The job uploads `launch-smoke-diagnostics` on every run (`if: always()`),
containing whatever `bin/nostromo-launch-smoke --keep-artifacts` collected
before its unconditional cleanup:

- `report.txt` — the full verdict report
- `app.log` — the launched app's captured stdout/stderr
- `diagnostics.jsonl` — the diagnostics NDJSON stream the app itself emitted
- a `sample`(1) capture, present only on FAIL

`--keep-artifacts` (or its equivalent `NOSTROMO_SMOKE_ARTIFACT_DIR` env var)
is additive only: it does not change the verdict, and it does not affect the
driver's unconditional teardown of everything it launched.

### Promotion to required

The check stays advisory until it has demonstrated **twenty consecutive
clean runs on a known-good build** and **correctly failed the known-bad
build** (`make mac-smoke-validate`) — both already required as W1
acceptance criteria. Meeting that bar is necessary but not sufficient:
promoting this to a required status check in branch protection is a
separate, later decision for a human to make deliberately, weighing the
accumulated false-positive rate against the cost of the regressions it has
actually caught. Do not flip it on just because the streak is met.

### Limitations — a green here is not "the GUI is fine"

- A GitHub-hosted runner is **one virtual display of unstable, unguaranteed
  size**, while the operator develops with three real ones. A layout defect
  that only manifests at particular window geometries, or only with
  multiple windows open, is not caught here.
- The check verifies exactly four failure modes: process death, an
  attributed crash report, unsettled CPU, and a zero-size laid-out pane. It
  does not verify constraint conflicts, layout warnings, wrong-but-alive
  layouts, drawing artifacts, or anything requiring a human to look at the
  result. **A green run means "the app launched and exercised a live
  multi-pane split for the observation window," not "the GUI is correct."**
- No retry logic exists anywhere in the workflow. A flaky INCONCLUSIVE is
  re-run by a human, on purpose, one job at a time — never automatically.

## Test selection (advisory)

The Mac shards are the CI bottleneck (three ~25-minute jobs on hosted `macos-26` runners for most
pull requests). A static type-reference map cannot select Mac tests safely (the app is
hub-connected), but a dynamic per-class coverage map can: record nightly on `main` which source files
each test class executes, and on a pull request select the classes whose files changed. This section
describes the **advisory** phase only: three workflows that record the map, report what selection
*would* have run on every pull request, and measure what it would have missed, and a fourth that
raises an issue when the map goes missing. They change no gate,
no required check and no job of `ci.yml`; every pull request still runs every shard.

| Workflow | When | Runner | What it does |
|---|---|---|---|
| `Test class map (nightly)` (`test-class-map-nightly.yml`) | 08:17 UTC daily, or dispatch; `main` only | macos-26 x3, then ubuntu-24.04 | records the map, publishes the `mac-test-class-map` artifact (30 days) |
| `Test selection (advisory)` (`test-selection-advisory.yml`) | every pull request to `main` | ubuntu-24.04 | writes the one-line report and uploads the advice (`test-selection-advice`, 30 days) |
| `Test selection outcomes` (`test-selection-outcomes.yml`) | 12:41 UTC daily, or dispatch; `main` only | ubuntu-24.04 | joins advice with Mac shard results, keeps the ledger (`test-selection-ledger`, 90 days) |
| `Test class map watchdog` (`test-class-map-watchdog.yml`) | 20:43 UTC daily, or dispatch; `main` only | ubuntu-24.04 | keeps the issue "Test class map missing or stale" open while the nightly is disabled or its newest map is over 72 hours old or gone |

### The map

Each nightly shard runs the normal `make mac-test SHARD=<n>` (the same split as the PR shards) with
`MAC_TEST_EXTRA_FLAGS="-enableCodeCoverage YES NOSTROMO_COVERAGE_RECORDER_CONDITION=NOSTROMO_COVERAGE_RECORDER"`
and `NOSTROMO_TEST_COVERAGE_DIR` set (also as `TEST_RUNNER_NOSTROMO_TEST_COVERAGE_DIR`, which xcodebuild
forwards to the test process without the prefix). `MAC_TEST_EXTRA_FLAGS` is empty everywhere else, so
`make mac-test` and every PR job run exactly the command they ran before; a policy test asserts that
`ci.yml` never sets it and never mentions `NOSTROMO_COVERAGE_RECORDER`.

`CoverageRecorder` (`macOS/NostromoTests/CoverageRecorder.swift`), installed by the bundle's principal
class only when the variable is set, resets the LLVM profile counters when a test class's suite starts
and saves `<dir>/<Class>.profraw` when it finishes. How it saves depends on the runtime's mode:

- **continuous** (what Xcode gives: it sets `LLVM_PROFILE_FILE` to `…-%p%c.profraw`, and `%c` turns this
  mode on). The counters are memory-mapped onto a live file, so that file always holds the current
  counts, and the recorder copies it. In this mode the runtime's write call saves nothing: it logs
  `LLVM Profile Note: Profile data not written to file: already written.` and returns 0, and setting the
  file name does nothing.
- **buffered** (no `%c`). The recorder points the runtime at the class's file and asks it to write.

The five profile-runtime functions (`__llvm_profile_reset_counters`, `__llvm_profile_set_filename`,
`__llvm_profile_write_file`, `__llvm_profile_is_continuous_mode_enabled`, `__llvm_profile_get_filename`) are
hidden-visibility symbols in compiler-rt: once linked they are local to the image, so `dlsym` cannot find
them. `CoverageRecorderProfileRuntime.swift` binds them at link time (`@_silgen_name`), and the whole
file is inside `#if NOSTROMO_COVERAGE_RECORDER`. That compilation condition is on only when the build
passes `NOSTROMO_COVERAGE_RECORDER_CONDITION=NOSTROMO_COVERAGE_RECORDER` (the NostromoTests target maps it
into `SWIFT_ACTIVE_COMPILATION_CONDITIONS`; no other target does), which only the nightly does, beside
`-enableCodeCoverage YES`: an uninstrumented build that referenced the symbols would not link. So there
are two switches: the compilation condition (is the binding compiled in) and the environment variable
(is the recorder installed). It prints
`coverage-recorder: active dir=<dir> mode=continuous|buffered profile_file=<path or none>` once, then one
`coverage-recorder: wrote class=<C> result=0 bytes=<n>` per class. A class whose profile could not be saved
gets `coverage-recorder: ERROR class=<C> write_result=<code or copy_failed> file_exists=<b> …` instead, also
appended to `<dir>/RECORDER-ERROR` (counts, paths and flags only, never file contents). With the variable set
in a build without the condition it prints `coverage-recorder: ERROR profile runtime not compiled in
(NOSTROMO_COVERAGE_RECORDER unset)` and writes `<dir>/RECORDER-ERROR`. The shard fails unless the log
has the active line and no `Profile data not written to file` note, at least one per-class profile exists
(`_tail.profraw` does not count) and there is no error marker. Granularity is the class, never finer; bundle setup is attributed
to no class.

`scripts/test_selection_map.py shard` turns each profile into the repo files that class covered
(`llvm-profdata merge -sparse`, `llvm-cov export -summary-only` against the test bundle's binary,
which links NostromoKit statically; files outside the repo or under `macOS/build` are dropped) plus its
test count and seconds from the log. `merge` joins the three shards into the published map:

```
{"schema": 1, "commit", "run_id", "generated_at", "full_suite_passed",
 "files": [sorted repo paths],
 "classes": {"<Class>": {"files": [indices into files], "tests", "seconds", "shard"}},
 "empty_classes": [...], "uncovered_files": [tracked app and package sources no class covers]}
```

`merge` publishes nothing when a shard map is missing or malformed, a class is in two shards, no
covered file is under `macOS/Nostromo/` or none under `Shared/NostromoKit/Sources/` (instrumentation or
package coverage missing), under 90% of the classes the logs ran have an entry, or the map is over
20 MB. Test failures do not stop it: the map is published with `"full_suite_passed": false` and the
workflow is red (it doubles as a full-suite run on `main`). The test step's limit is 55 minutes
(coverage costs an estimated 10-30% on top of the ~22-minute PR step), inside a 100-minute job.

**Cost.** About 135 hosted macOS runner-minutes a day (~4,000 a month): three shard jobs of about 45
minutes each. The estimate: a PR Mac shard job on `main` takes 23-34 minutes (median ~26; about 22 of
them in the test step); coverage adds 10-30% to the test step (~25-29 minutes); turning ~260 per-class
profiles per shard into a map (`llvm-profdata` and `llvm-cov export` per class, in parallel) is
estimated at ~10 minutes; checkout, Xcode selection and the font ~3 minutes. The first nightly's
timings replace this estimate. The repository is public, so the minutes are not billed, but they use
the same hosted macOS capacity as the PR shards; the 08:17 UTC schedule is night in US Central, when
few PRs run. **To turn it off:** `gh workflow disable test-class-map-nightly.yml` (or Actions, `Test
class map (nightly)`, "Disable workflow"); `gh workflow enable` turns it back on. While it is off the
newest map ages: the advisory reports `run all: map stale (<h>h)` after 48 hours and `run all: no map`
once the last map's artifact expires (30 days). Nothing else depends on it.

**Status of the nightly.** `Test class map (nightly)` failed on all six nights it ran, 18-23 Dec 2026, with the
tests green, `coverage-recorder: active` in the log and `the recorder wrote no per-class .profraw file`, so no
map was ever published. The cause: the recorder only knew the buffered path, and Xcode runs the profile runtime
in continuous mode, where that path saves nothing and reports success (the log had one `Profile data not written
to file: already written` note per class). The recorder now handles both modes, and the check step fails on that
note by name. The workflow has been **disabled** by hand since 23 Dec. To bring it back, enable it first: GitHub
refuses to dispatch a disabled workflow.

```
gh workflow enable test-class-map-nightly.yml
gh workflow run test-class-map-nightly.yml --ref main
```

### Full width sweep (`NOSTROMO_FULL_SWEEP`)

`FocusActivityRowSidebarTests` sweeps width x decoration x state (~149 s). A pull request runs one
representative width (the real sidebar width) of each sweep; the other widths (140 and 220 pt) run when
`NOSTROMO_FULL_SWEEP=1` is in the test process environment. The nightly sets it
(`TEST_RUNNER_NOSTROMO_FULL_SWEEP=1`, which xcodebuild forwards without the prefix); to run it by hand, pass
the same variable to the Mac test target.
`testTheFullWidthSweepRunsEveryWidthOnlyWhenTheFlagIsSet` pins the flag's behaviour. Nothing was deleted: every
decoration and state still runs on every PR.

### The report

On every pull request, `scripts/test_selection.py find-map` picks the newest map, `advise` compares
it with `git diff --no-renames --name-status HEAD^1 HEAD` of the merge commit, and the job summary
says, in this order:

```
Test selection (advisory): would run N of M classes (X% of tests); skipped K.
run all: <reasons>            or   selected by: <up to 10 changed paths>
map: <age>h old, commit <sha>, run <id>      or   map: none
```

`X%` is the share of the map's tests (not classes) that would run. The rules, in order:

1. no map, an unreadable map, an unknown schema, or a map older than 48 hours: run all;
2. no changed files: run all;
3. paths `ci_changes.py` already skips for the Mac shards are dropped; if nothing is left, `mac gate
   off` (the shards would not run at all; nothing is selected);
4. an added or deleted file (a rename is a delete plus an add): run all;
5. any path that is not a `.swift` file under `macOS/Nostromo/` or `macOS/NostromoTests/` (all of
   `Shared/**`, the Xcode project, package manifests, `macOS/ci/**`, `Makefile`, `scripts/**`,
   `.github/**`, assets, plists, entitlements, fixtures): run all;
6. a changed file no class covers: run all;
7. otherwise select the classes whose covered files changed, plus the always-run set: the three
   `ZRealNostromoGuardShard<n>Tests`, `mac_shards.PINNED_TO_LISTED_SHARDS`, and every class declared
   in a test file that reads repo files by path (coverage cannot see a file read as text; a policy
   test derives this list with the read scanner of `test_ci_changes.py` and fails when a name is
   missing from `_SOURCE_SCANNING_CLASSES`).

Any error answers `run all: selector error`. The check never fails: every script path exits 0 and the
job has `continue-on-error: true`. Until the first nightly after merge, every report says
`run all: no map`.

### The ledger

`Test selection outcomes` keeps one row per pull request head in `test-selection-ledger`
(`ledger.jsonl`). For each advisory run of the last 14 days it reads the advice, then every attempt of
the `CI` pull_request runs of that head: the failed `Mac tests shard n/3` jobs' logs give the failing
classes (`Test Case '-[NostromoTests.<Class> <test>]' failed`). A class that failed in one attempt and
whose shard passed in a later one is **flaky**. If the pull request merged with that head, the `CI`
push run of the merge commit is read the same way. Since pushes to `main` are classified and a pending push run
can be replaced, that second look sees less: many merge commits have no push run that ran the Mac shards. The
scheduled full run is not read. A pull request without `run-macos` runs no shards at all, so its row records no
failures because **nothing ran**; only rows with a real Mac run say anything about the selection. A **false negative** is a failing, non-flaky class
that the advice did not select (`select` or `mac gate off`; `run all` cannot have one), whether or not
the map knew the class. A class the map did not know (one added since the map's commit, the
new-class case of "Gating later" below, or one of the up to 10% the map may leave out) counts too and
is flagged `"unmapped": true` (summary column "in map": `no`). Each row keeps the advice's `selected` and
`skipped` classes to judge this (a `run all` row stores `selected: []`: everything ran). It is a `::warning::` and a row of the
summary table; the workflow still succeeds.

Rows whose CI is still running or missing are `pending` and recomputed on the next run; final rows
are kept as they are; rows are replaced by `(pr, head_sha)`, so re-runs are idempotent; rows older than
60 days are dropped. Advice produced by a fork's pull request is kept with `"trusted": false` and never
counted. `"trusted": true` means only that the advisory run's head repository is this repository (a
same-repository branch): it does **not** mean the advice came from `main`'s code. The advisory job runs
the pull request's merge commit, so a same-repository pull request's advice comes from that pull
request's own copy of `test_selection.py`; a reviewer of a change to the selector reads its rows with
that in mind.

The job's API calls share the `GITHUB_TOKEN` hourly limit (1,000 requests per repository) with every
other workflow, including `CI rerun lost macOS runners` and the advisory's `find-map`. So an advisory
run whose id is already in the previous ledger (final or pending) is never read again; at most 150
pending rows (`--max-evaluations`) are evaluated per run, oldest first, the rest noted as `backlog: <n>
rows not evaluated`; and before every advice read and row evaluation the script checks the last
`X-RateLimit-Remaining` it saw and stops below 300 (`--rate-floor`), noting `stopped early: API rate
limit ...` and writing the partial ledger (unread runs are read next time while they are inside the
14-day window). Read the summary as: rows (final, pending, untrusted), how many would have selected and the
median share of tests, failing Mac classes seen, false negatives (with PR, class and whether PR-time
or post-merge), flaky classes.

### Security model

- No secrets: only `GITHUB_TOKEN`, read-only in the nightly, the advisory and outcomes (`contents: read`;
  plus `actions: read` for the advisory and outcomes; plus `pull-requests: read` for outcomes). No
  `pull_request_target`, no `workflow_run`, no write permission of any kind in those three. The advisory's
  token cannot comment on a pull request.
- The watchdog is a separate workflow because it needs one write permission. Its `check` job runs `main`'s
  `test_selection.py map-health` with `actions: read` and `contents: read`; its `notify` and `recover` jobs hold
  `issues: write` and nothing else, and run no repository code (no checkout, no action). `map-health` reads only
  the API, never the artifact, and the text it passes to the issue is fixed words, integers and known workflow
  states. `tests/ci_policy/test_test_class_map_watchdog.py` pins this.
- The advisory runs the pull request's merge commit with a read-only token, exactly as `CI` does: the
  existing trust model for `pull_request`, nothing new for a fork.
- Maps are accepted only from `test-class-map-nightly.yml` runs on `main` of this repository triggered
  by `schedule` or `workflow_dispatch`, and the nightly's jobs refuse to run on any other ref. The
  nightly and outcomes workflows run only `main`'s code and check out nothing from a pull request.
- Everything downloaded (the map, advice artifacts, job logs, the previous ledger) is data: size-capped,
  schema-checked, never executed, never interpolated into a shell. Class names are validated as
  identifiers and paths escaped before they reach a job summary. Workflow expressions reach `run:`
  only through `env:`.
- Artifact and log downloads redirect to blob storage; the client drops the `Authorization` header on
  every redirect, so the token never leaves `api.github.com`.

`tests/ci_policy/test_test_selection_workflows.py` pins these properties of the nightly, advisory and
outcomes workflow files.

### Failure modes

- No map yet, map expired, download failed, map unreadable or older than 48 hours: the report says
  `run all: no map` (or `map unreadable`, `map stale (<h>h)`), the advice is uploaded, the job succeeds.
- Selector or API error in `find-map` or `advise`: `run all: selector error`, exit 0 (`find-map` writes
  `lookup=error`, which `advise --map-lookup` turns into that reason). A 404 from the runs listing (the
  nightly workflow is not on `main` yet) is `no map`. A runner or checkout failure is covered by the
  job's `continue-on-error`.
- Nightly: a shard that loses its runner or times out leaves no map that night (the report shows the
  older map's age, then `stale`); an inactive or broken recorder fails its shard and publishes no map,
  never a partial one; test failures publish the map with `full_suite_passed: false` and a red run.
- Nightly, a lost runner: hosted macOS jobs are often `cancelled` with no steps and the annotation `The job was
  not acquired by Runner of type hosted even after multiple attempts` (3 of the first 6 nights), and the merge
  needs all three shards. `CI rerun lost macOS runners` covers only `CI`, so rerun it by hand; the finished
  shards' maps are kept for the merge: `gh run rerun <run-id> --failed`.
- Watchdog: the issue "Test class map missing or stale" names the reason. `workflow not active (…)`: enable the
  nightly, then dispatch it (above). `no live map artifact` or `map stale: run <id>, <h>h old`: open the latest
  nightly runs, and rerun lost shards or fix what failed. `lookup error (HTTP <code>)`: the API call failed, look
  again the next day. Scheduled runs open the issue or comment on the open one; any run that finds a fresh map
  closes it. If the watchdog's own `check` job dies (a lost runner, a failed checkout) it opens no issue: that
  run is just red.
- Outcomes: a missing advice artifact, CI run or log leaves the row `pending`; an error on one row does
  not stop the others; failing to list the advisory runs or read the previous ledger fails only this
  scheduled workflow (and uploads no ledger, so the previous one stays the newest).

### Gating later (design notes, not implemented)

Gating is a separate decision, taken only on the ledger's evidence:

- **Shape: a dynamic shard count.** In `changes`, if the selected classes' test-seconds fit one shard's
  budget, shard 1 runs `-only-testing` the selected classes and shards 2 and 3 run on Linux and report
  success explicitly (the pattern of `mac == 'false'`); otherwise all three run as today. Check names
  do not change; `ci_mac_aggregate.py` still requires every scheduled shard and lowers its
  executed-tests floor to the selected count. Classes are never split, the always-run set always runs,
  and dispatches, including the scheduled full run, and the nightly always run everything.
- **New classes:** the map only knows classes that existed at its commit. The gate must also run every
  class the pull request's test files declare that the map does not list (a new class added to an
  existing file is otherwise in neither `selected` nor `skipped`). The ledger already counts such a
  class as an (`unmapped`) false negative when it fails, so the advisory evidence includes this case.
- **Kill switch:** the repository variable `TEST_SELECTION_GATE`; unset or anything but `on` means full
  runs. The advisory keeps running either way.
- **Auto-disable:** flipping a repository variable needs a write credential, which this design does not
  allow. Instead the gate reads the newest `test-selection-ledger` and falls back to full runs while
  any unreviewed false negative from the last N days is in it.
- **Entry criteria:** 4-6 weeks or ~100 pull requests of ledger with zero trusted false negatives, and
  a measured saving worth the complexity. Count only rows with a real Mac run: a PR that deferred the shards
  is not evidence.

## Local build scratch volume (`/Volumes/Scratch`, optional)

On the owner's Mac, build output is churn: several GB of Rust and Xcode output written and replaced
by every build, review and job. Time Machine's local snapshots are whole-volume, so they pin the old
blocks of everything deleted or replaced on the system volume, and free space reads low long after the
files are gone (exclusions only keep a folder out of the backup, not out of a snapshot).

The goal is a separate APFS volume that Time Machine does not snapshot. It only is one once the `sudo tmutil
addexclusion` step below has run; until then a local snapshot includes the volume. Find your container first
(`diskutil list` or `diskutil apfs list`; `disk3` below is the author's):

```
diskutil apfs addVolume disk3 APFS Scratch        # shares the container's free space, no size reserved
touch /Volumes/Scratch/.metadata_never_index      # no Spotlight indexing
sudo tmutil addexclusion -v Scratch               # needs root: keep the volume out of Time Machine
```

What uses it, with no environment variables to set and nothing for the daemon to restart:

- **`make`** (the `Makefile` top): when `/Volumes/Scratch` is mounted and `CARGO_TARGET_DIR` is not already
  set, it exports `CARGO_TARGET_DIR=/Volumes/Scratch/cargo-target/<checkout directory name>` (one directory
  per checkout name, so worktrees never share a target directory; two checkouts with the same directory name do), and `install-daemon` copies the binaries from
  there. Everywhere else (CI, other machines, a volume that is not mounted) it stays `target/`. An explicit
  `CARGO_TARGET_DIR` always wins. The first `make install-daemon` after the change is a full rebuild; the old
  `target/` can then be deleted.
- **`make ios-test`** (L5): when the volume is mounted, derived data goes to
  `/Volumes/Scratch/xcode-derived/ios-test/<checkout directory name>`; otherwise `iOS/build/ios-test-derived`
  (gitignored). `IOS_TEST_DERIVED=<path>` overrides it. The simulator itself keeps its devices under
  `~/Library/Developer/CoreSimulator`, which this does not move.
- Not covered here: the other Xcode derived data (`-derivedDataPath build`, inside each worktree), Mother's worktree
  location, and the `~/.claude` review scratch (those files live outside this repo; they use `/Volumes/Scratch/perri-shared`
  when the volume is mounted).
