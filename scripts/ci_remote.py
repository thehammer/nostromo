#!/usr/bin/env python3
"""Run Nostromo's GitHub PR checks on a pushed branch and report what failed.

    make ci-remote [BRANCH=<branch>] [ONLY=all|rust|python|swift|mac|kit|ios|tv]
    make ci-remote RUN=<run id>       # attach to an existing run, no dispatch
    make ci-remote DISPATCH=1         # force a fresh workflow_dispatch run

By default the script does not start a run when one already exists for the
pushed head. In order:

1. Superseded `workflow_dispatch` runs of the same branch (queued or running,
   different head) are cancelled. Never `main`, never another branch, never a
   `pull_request` or `push` run, never a run of the current head.
2. A `pull_request` run of `.github/workflows/ci.yml` for the pushed head is
   attached to (newest wins). It is never cancelled or re-run. If it was
   cancelled and the head is unchanged, exit 3 with a `gh run rerun` hint;
   if the branch moved on, exit 3 saying so.
3. With an open PR into `main` and no run yet, wait up to `--pr-run-wait-s`
   for it to appear (exit 3 if it does not; exit 2 if the PR conflicts with
   main, because GitHub then runs no pull_request checks). Never dispatch.
4. With no such PR, attach to an in-flight dispatch run of the same head, or
   dispatch a new one (`only` input) on the pushed branch.

`DISPATCH=1` (`--dispatch`) skips 2-4 and dispatches. `RUN=<id>` (`--run-id`)
attaches to that run and makes no run-list, PR or cancel calls.

`ONLY=` filters the verdict of whatever run was waited on: only the jobs of
that group (plus `Detect changed paths`) are counted, the rest are reported
on one line. In a pull_request run a selected job that was skipped counts as
failed. A completed run with none of the selected jobs exits 3.

With `ONLY=` other than `all` the script stops waiting as soon as every
selected job has finished (`group_settled`), even while unrelated jobs are
still queued or running, and prints `Stopped waiting: every ONLY=<x> job has
finished; <n> other jobs still queued or running (not counted): <names>`.
`ONLY=all` waits for the whole run. A job counts as expected only once it
appears in the run (jobs behind `needs` are created late), so a missing
aggregate or iOS job keeps the wait going; `Detect changed paths` finishing
without success also settles the group, since every gated job then skips.

`RUN=<id>` reads the run's `event` from the same `run view` call and judges a
skipped selected job as failed on a `pull_request` run and as fine on a
`workflow_dispatch` run (falling back to `workflow_dispatch` if it is missing).

A `pull_request` run without the `run-macos` label does no macOS work (the checks run on `main`
after merge), yet its jobs report success. When `Detect changed paths` ran the step
`macOS checks deferred to main`, `ONLY=swift|mac|kit|ios|tv` exits 3 instead of 0 and prints the
`DISPATCH=1` command that runs them now (never dispatched automatically); `all`, `rust` and
`python` keep their verdict and say the macOS parts were deferred. A real failure still exits 1.

Prints one `FAILED <job>: <test or error>` line per failure, so a background
job can iterate against the PR checks instead of running xcodebuild locally.
See docs/ci.md.

Exit codes: 0 every selected job succeeded or was skipped; 1 a selected job
failed, was cancelled or timed out; 2 could not start (gh missing or
unauthenticated, branch not pushed, branch predates the dispatch trigger,
PR conflicts with main, bad arguments); 3 gave up waiting, could not find
the run, the PR run was cancelled or is missing, the run did not include the
selected jobs or deferred the selected macOS jobs to `main`, or the run was
cancelled because the branch moved on (superseded; nothing failed). A run of the current head is never cancelled
by this script; on a timeout or Ctrl-C it prints how to reattach.

Standard library only; Python 3.9+.
"""

import argparse
import datetime
import json
import re
import shutil
import subprocess
import sys
import time

WORKFLOW = "ci.yml"
ONLY_CHOICES = ("all", "rust", "python", "swift", "mac", "kit", "ios", "tv")
UNPARSED_TAG = "[unparsed] "
UNPARSED_TAIL_LINES = 30
GOOD_CONCLUSIONS = ("success", "skipped")
BAD_RUN_CONCLUSIONS = ("failure", "cancelled", "timed_out", "startup_failure")
SELECT_SLACK = datetime.timedelta(seconds=10)
OPEN_STATUSES = ("queued", "in_progress", "waiting", "pending", "requested")
CHANGES_JOB = "Detect changed paths"
# The `changes` step that runs only when a pull request's macOS work was deferred (ci.yml).
DEFERRED_STEP = "macOS checks deferred to main"
# The `ONLY=` groups made of macOS jobs: a deferred run verifies nothing in them.
MACOS_ONLY_CHOICES = ("swift", "mac", "kit", "ios", "tv")
_DISPATCH_SUFFIX = " (dispatch)"
_GROUP_JOBS = {
    "rust": ("Rust format", "Rust clippy", "Rust tests", "Rust macOS (platform code)", "Build & Lint"),
    "python": ("Python tooling tests", "Python tooling tests (Linux)", "Python tooling tests (macOS-only set)"),
    "mac": ("Swift tests (Mac app)",),
    "kit": ("Swift tests (NostromoKit)",),
    "ios": ("iOS simulator build",),
    "tv": ("tvOS simulator build",),
}
# Keep equal to SHARD_COUNT in scripts/ci_mac_aggregate.py and scripts/ci_rust_shards.py (tests assert it).
MAC_SHARD_COUNT = 3
RUST_SHARD_COUNT = 4
# Group -> (name prefix of its matrix jobs, how many, the check they feed).
_SHARDS = {
    "mac": ("Mac tests shard", MAC_SHARD_COUNT, "Swift tests (Mac app)"),
    "rust": ("Rust tests shard", RUST_SHARD_COUNT, "Rust tests"),
}

# `gh run view --log-failed` renders ESC as the two characters `^[`; real ESC
# bytes are handled too.
_ANSI = re.compile(r"(?:\x1b|\^\[)\[[0-9;]*[A-Za-z]")
_TIMESTAMP = re.compile(r"^\d{4}-\d\d-\d\dT[\d:.]+Z ?")
_CHECKOUT_PREFIX = re.compile(r"^/(?:Users|home)/runner/work/[^/]+/[^/]+/")

_XCTEST = re.compile(r"Test Case '-\[(\S+) (\S+)\]' failed")
_SWIFT_TESTING = re.compile(
    r'^\s*✘ Test (?:"([^"]+)"|(\S+)) (?:failed|recorded an issue)'
)
_CARGO_TEST = re.compile(r"^test (\S+) \.\.\. FAILED")
# A final status of cargo-nextest, printed as `FAIL [   0.002s] (4/6) <binary> <test>`.
_NEXTEST = re.compile(
    r"^ *(?:FAIL(?: \+ LEAK)?|TIMEOUT|LEAK-FAIL|XFAIL|ABORT|(?:ABORT )?SIG[A-Z0-9 ]+?) +\[[^\]]*\] +(?:\([^)]*\) +)?(\S+ \S+)\s*$"
)
_RUSTC_ERROR = re.compile(r"^error(?:\[\w+\])?: (.+)$")
_RUSTC_ARROW = re.compile(r"^\s*--> (\S+?):(\d+):\d+")
_SWIFT_COMPILE = re.compile(r"^(\S.*?\.swift):(\d+):\d+: error: (.*)$")
_UNITTEST = re.compile(r"^(?:FAIL|ERROR): (\w+) \(([\w.]+)\)")
_ARROW_LOOKAHEAD = 3
_SHARD_JOB = re.compile(r"^(.+ shard) (\d+)/\d+( \(dispatch\))?$")


# ---------------------------------------------------------------------------
# Pure functions
# ---------------------------------------------------------------------------

def parse_failed_log(text):
    """Map job name -> failed items found in `gh run view --log-failed` text."""
    result = {}
    for job, lines in _lines_by_job(text).items():
        items = _failures_in(lines)
        if not items:
            items = [UNPARSED_TAG + line for line in lines[-UNPARSED_TAIL_LINES:]]
        result[job] = items
    return result


def display_job_name(job):
    """`Mac tests shard 2/3 (dispatch)` -> `Swift tests (Mac app) (dispatch) / shard 2`, so a
    shard failure reads as a failure of the check it belongs to."""
    m = _SHARD_JOB.match(job)
    for prefix, _, check in _SHARDS.values():
        if m and m.group(1) == prefix:
            return "%s%s / shard %s" % (check, m.group(3) or "", m.group(2))
    return job


def select_run(runs, head_sha, not_before):
    """Newest workflow_dispatch run of `head_sha` created at/after not_before - 10 s."""
    earliest = not_before - SELECT_SLACK
    candidates = [
        run for run in runs
        if run.get("event") == "workflow_dispatch"
        and run.get("headSha") == head_sha
        and _parse_time(run["createdAt"]) >= earliest
    ]
    if not candidates:
        return None
    return max(candidates, key=lambda run: _parse_time(run["createdAt"]))


def summarize(run_json):
    """Return ({job name: conclusion or status}, exit code) for a run."""
    jobs = {
        job["name"]: job.get("conclusion") or job.get("status")
        for job in run_json.get("jobs", [])
    }
    ok = (
        all(state in GOOD_CONCLUSIONS for state in jobs.values())
        and run_json.get("conclusion") not in BAD_RUN_CONCLUSIONS
    )
    return jobs, 0 if ok else 1


def _strip_dispatch(job_name):
    if job_name.endswith(_DISPATCH_SUFFIX):
        return job_name[:-len(_DISPATCH_SUFFIX)]
    return job_name


def job_in_group(job_name, only):
    """Is `job_name` counted by `ONLY=<only>`? `Detect changed paths` is in every group."""
    name = _strip_dispatch(job_name)
    if only == "all" or name == CHANGES_JOB:
        return True
    groups = ("mac", "kit", "ios", "tv") if only == "swift" else (only,)
    for group in groups:
        if name in _GROUP_JOBS.get(group, ()):
            return True
        if group in _SHARDS and re.match(re.escape(_SHARDS[group][0]) + r" \d+/\d+$", name):
            return True
    return False


def expected_group_jobs(only):
    """Base names of the jobs `ONLY=<only>` waits for (always `Detect changed paths`)."""
    names = [CHANGES_JOB]
    groups = ("mac", "kit", "ios", "tv") if only == "swift" else (only,)
    for group in groups:
        if group in _SHARDS:
            prefix, count, _ = _SHARDS[group]
            names += ["%s %d/%d" % (prefix, i, count) for i in range(1, count + 1)]
        names += _GROUP_JOBS.get(group, ())
    return names


def group_settled(run_json, only):
    """Has everything `ONLY=<only>` judges finished? True when the run completed, when every
    expected job is listed and completed, or when `Detect changed paths` finished unsuccessfully
    (every gated job then skips; a skipped one keeps the wait going, to fail closed). A job behind `needs` is listed only once created, so presence
    of every expected name is required."""
    if run_json.get("status") == "completed":
        return True
    jobs = {_strip_dispatch(j["name"]): j for j in run_json.get("jobs", [])}
    changes = jobs.get(CHANGES_JOB)
    if changes and changes.get("status") == "completed" and changes.get("conclusion") not in GOOD_CONCLUSIONS:
        return True
    return all(
        name in jobs and jobs[name].get("status") == "completed"
        for name in expected_group_jobs(only)
    )


def macos_deferred(run_json, event):
    """Did this pull_request run leave its macOS work to `main`? True only when `Detect changed paths`
    ran the marker step (a skipped step means it did not defer)."""
    return event == "pull_request" and any(
        _strip_dispatch(job["name"]) == CHANGES_JOB
        and any(
            step.get("name") == DEFERRED_STEP and step.get("conclusion") == "success"
            for step in job.get("steps") or ()
        )
        for job in run_json.get("jobs", [])
    )


def select_pr_run(runs, head_sha):
    """Newest pull_request run of `head_sha` (ties: larger databaseId), or None."""
    candidates = [
        run for run in runs
        if run.get("event") == "pull_request" and run.get("headSha") == head_sha
    ]
    if not candidates:
        return None
    return max(candidates, key=lambda run: (_parse_time(run["createdAt"]), run["databaseId"]))


def stale_dispatch_runs(runs, branch, head_sha):
    """Open dispatch runs of `branch` whose head is no longer `head_sha`."""
    if branch == "main":
        return []
    return [
        run for run in runs
        if run.get("event") == "workflow_dispatch"
        and run.get("headBranch") == branch
        and run.get("headSha") != head_sha
        and run.get("status") in OPEN_STATUSES
    ]


def summarize_group(run_json, only, event):
    """Return (selected {job: state}, other {job: state}, exit code) for `ONLY=<only>`.

    `all` is exactly `summarize`. A narrower group is judged by its own jobs
    only (the run-level conclusion is ignored); in a pull_request run one of
    them concluding `skipped` is bad, since a `needs` failed. Exit 3 when a
    completed run holds none of the group's jobs.
    """
    jobs, code = summarize(run_json)
    if only == "all":
        return jobs, {}, code
    selected = {n: s for n, s in jobs.items() if job_in_group(n, only)}
    other = {n: s for n, s in jobs.items() if n not in selected}
    if run_json.get("status") == "completed" and all(
        _strip_dispatch(n) == CHANGES_JOB for n in selected
    ):
        return selected, other, 3
    ok = all(
        state == "success"
        or (state == "skipped" and (event != "pull_request" or _strip_dispatch(n) == CHANGES_JOB))
        for n, state in selected.items()
    )
    return selected, other, 0 if ok else 1


def _lines_by_job(text):
    jobs = {}
    for raw in text.splitlines():
        parts = raw.lstrip("﻿").split("\t", 2)
        if len(parts) < 3:
            continue
        body = _TIMESTAMP.sub("", _ANSI.sub("", parts[2]), count=1)
        jobs.setdefault(parts[0], []).append(body.replace("﻿", ""))
    return jobs


def _failures_in(lines):
    items = []

    def add(item):
        if item not in items:
            items.append(item)

    for i, line in enumerate(lines):
        if m := _XCTEST.search(line):
            add("%s/%s" % (m.group(1), m.group(2)))
        elif m := _SWIFT_TESTING.match(line):
            add(m.group(1) or m.group(2))
        elif m := _CARGO_TEST.match(line):
            add(m.group(1))
        elif m := _NEXTEST.match(line):
            add(m.group(1))
        elif m := _UNITTEST.match(line):
            name, where = m.groups()
            add(where if where.endswith("." + name) else "%s.%s" % (where, name))
        elif m := _SWIFT_COMPILE.match(line):
            add("%s:%s %s" % (_CHECKOUT_PREFIX.sub("", m.group(1)), m.group(2), m.group(3)))
        elif m := _RUSTC_ERROR.match(line):
            arrow = _rustc_location(lines[i + 1:i + 1 + _ARROW_LOOKAHEAD])
            if arrow:
                add("%s %s" % (arrow, m.group(1)))
    return items


def _rustc_location(following):
    for line in following:
        if m := _RUSTC_ARROW.match(line):
            return "%s:%s" % (m.group(1), m.group(2))
    return None


def _parse_time(stamp):
    return datetime.datetime.fromisoformat(stamp.replace("Z", "+00:00"))


# ---------------------------------------------------------------------------
# gh / git plumbing
# ---------------------------------------------------------------------------

def _run(cmd):
    return subprocess.run(cmd, capture_output=True, text=True)


def _say(message, stream=sys.stdout):
    print(message, file=stream, flush=True)


def _gh_json(args):
    proc = _run(["gh"] + args)
    if proc.returncode != 0:
        return None
    try:
        return json.loads(proc.stdout)
    except ValueError:
        return None


def _git_out(args):
    proc = _run(["git"] + args)
    return proc.stdout.strip() if proc.returncode == 0 else ""


def _check_gh():
    if shutil.which("gh") is None:
        _say("gh is not installed (https://cli.github.com).", sys.stderr)
        return False
    if _run(["gh", "auth", "status"]).returncode != 0:
        _say("gh is not authenticated: run `gh auth login` (scopes: repo, workflow).", sys.stderr)
        return False
    return True


def _pushed_head(branch):
    """Remote head sha of `branch`, or None (after saying why) if it can't be dispatched."""
    remote = _git_out(["ls-remote", "origin", "refs/heads/%s" % branch]).split("\t")[0]
    if not remote:
        _say("Branch %s is not on origin: push first." % branch, sys.stderr)
        return None
    if branch == _git_out(["rev-parse", "--abbrev-ref", "HEAD"]):
        local = _git_out(["rev-parse", "HEAD"])
    else:
        local = _git_out(["rev-parse", "--verify", "--quiet", "refs/heads/%s" % branch]) or remote
    if local != remote:
        _say(
            "Local %s (%s) differs from origin (%s): push first, CI only sees what is on origin."
            % (branch, local[:10], remote[:10]),
            sys.stderr,
        )
        return None
    return remote


def _dispatch(branch, only, head_sha, args):
    """Start the run; return (run, exit code on failure)."""
    not_before = datetime.datetime.now(datetime.timezone.utc)
    proc = _run(["gh", "workflow", "run", WORKFLOW, "--ref", branch, "-f", "only=%s" % only])
    if proc.returncode != 0:
        output = (proc.stderr + proc.stdout).strip()
        _say(output, sys.stderr)
        if "workflow_dispatch" in output:
            _say(
                "Branch predates the dispatch trigger: rebase onto main "
                "(and the trigger must be on main for GitHub to offer it).",
                sys.stderr,
            )
        return None, 2
    deadline = time.monotonic() + args.discover_timeout_s
    while True:
        runs = _gh_json([
            "run", "list", "--workflow", WORKFLOW, "--branch", branch,
            "--event", "workflow_dispatch", "--limit", "10",
            "--json", "databaseId,headSha,createdAt,url,event",
        ]) or []
        run = select_run(runs, head_sha, not_before)
        if run:
            return run, 0
        if time.monotonic() >= deadline:
            _say(
                "Dispatched, but could not find the run. Look for it with "
                "`gh run list --workflow %s --event workflow_dispatch`, then "
                "`make ci-remote RUN=<id>`." % WORKFLOW,
                sys.stderr,
            )
            return None, 3
        time.sleep(args.discover_interval_s)


def _wait(run_id, args):
    """Poll until the run completes, or (for `ONLY` other than `all`) until the selected group has
    settled. Return (final run JSON or None on timeout, run url, stopped early)."""
    deadline = time.monotonic() + args.timeout_min * 60
    url = None
    last_state = {}
    while True:
        run = _gh_json(["run", "view", str(run_id), "--json", "status,conclusion,jobs,url,event"])
        if run is not None:
            if url is None:
                url = run.get("url", str(run_id))
                _say("Run: %s" % url)
            for job, state in summarize(run)[0].items():
                if last_state.get(job) != state:
                    last_state[job] = state
                    _say("  %s: %s" % (display_job_name(job), state))
            if run.get("status") == "completed":
                return run, url, False
            if args.only != "all" and group_settled(run, args.only):
                return run, url, True
        if time.monotonic() >= deadline:
            return None, url, False
        time.sleep(args.interval_s)


def _report_failures(run_id, jobs):
    """FAILED lines for the jobs in `jobs` (the selected set)."""
    proc = _run(["gh", "run", "view", str(run_id), "--log-failed"])
    parsed = parse_failed_log(proc.stdout) if proc.returncode == 0 else {}
    for job, items in parsed.items():
        if job not in jobs:
            continue
        for item in items:
            _say("FAILED %s: %s" % (display_job_name(job), item))
    for job, state in jobs.items():
        if state not in GOOD_CONCLUSIONS and job not in parsed:
            _say("FAILED %s: %s (no failed-step log available)" % (display_job_name(job), state))
        elif state == "skipped" and job not in parsed:
            _say("FAILED %s: skipped (a job it needs did not succeed)" % display_job_name(job))


def _reattach_hint(run_id, url):
    _say("Run %s is still going: %s" % (run_id, url or ""))
    _say("Reattach with: make ci-remote RUN=%s" % run_id)


def _remote_head(branch):
    return _git_out(["ls-remote", "origin", "refs/heads/%s" % branch]).split("\t")[0]


def _list_runs(branch, event, limit, fields):
    return _gh_json([
        "run", "list", "--workflow", WORKFLOW, "--branch", branch,
        "--event", event, "--limit", str(limit), "--json", fields,
    ]) or []


def _cancel_stale_dispatch_runs(branch, head_sha):
    runs = _list_runs(branch, "workflow_dispatch", 50, "databaseId,headSha,headBranch,status,event")
    for run in stale_dispatch_runs(runs, branch, head_sha):
        proc = _run(["gh", "run", "cancel", str(run["databaseId"])])
        if proc.returncode == 0:
            _say("Cancelled superseded dispatch run %s (%s) on %s"
                 % (run["databaseId"], run["headSha"][:10], branch))
        else:
            _say("Warning: could not cancel superseded dispatch run %s: %s"
                 % (run["databaseId"], (proc.stderr + proc.stdout).strip()), sys.stderr)


def _find_pr_run(branch, head_sha):
    runs = _list_runs(branch, "pull_request", 20,
                      "databaseId,headSha,createdAt,url,event,status,conclusion")
    return select_pr_run(runs, head_sha)


def _find_inflight_dispatch(branch, head_sha):
    runs = _list_runs(branch, "workflow_dispatch", 20,
                      "databaseId,headSha,createdAt,status,url,event")
    candidates = [r for r in runs if r.get("headSha") == head_sha and r.get("status") != "completed"]
    if not candidates:
        return None
    return max(candidates, key=lambda r: (_parse_time(r["createdAt"]), r["databaseId"]))


def _attach_or_dispatch(branch, head_sha, args):
    """Default path. Return (run or None, exit code, event of the run)."""
    short = head_sha[:10]
    pr_run = _find_pr_run(branch, head_sha)
    if pr_run is None:
        prs = _gh_json(["pr", "list", "--head", branch, "--state", "open",
                        "--json", "number,baseRefName,mergeable"]) or []
        pr = next((p for p in prs if p.get("baseRefName") == "main"), None)
        if pr is None:
            inflight = _find_inflight_dispatch(branch, head_sha)
            if inflight:
                _say("Attaching to in-flight dispatch run %s for %s (no new dispatch)"
                     % (inflight["databaseId"], short))
                return inflight, 0, "workflow_dispatch"
            run, code = _dispatch(branch, args.only, head_sha, args)
            return run, code, "workflow_dispatch"
        deadline = time.monotonic() + args.pr_run_wait_s
        while pr_run is None and time.monotonic() < deadline:
            time.sleep(args.discover_interval_s)
            pr_run = _find_pr_run(branch, head_sha)
        if pr_run is None:
            if pr.get("mergeable") == "CONFLICTING":
                _say("PR #%s conflicts with main, so GitHub runs no pull_request checks for it: "
                     "rebase onto main and push." % pr["number"], sys.stderr)
                return None, 2, None
            _say("PR #%s has no pull_request run for %s after %s s; not dispatching a duplicate. "
                 "Find it on the PR's checks page and attach with make ci-remote RUN=<id>, "
                 "or force a run with make ci-remote DISPATCH=1."
                 % (pr["number"], short, int(args.pr_run_wait_s)), sys.stderr)
            return None, 3, None
    if pr_run.get("status") == "completed" and pr_run.get("conclusion") == "cancelled":
        current = _remote_head(branch)
        if current and current != head_sha:
            _say("%s moved on to %s; nothing to report for %s" % (branch, current[:10], short))
        else:
            _say("The pull_request run %s for %s was cancelled. Re-run it with: gh run rerun %s"
                 "   then: make ci-remote RUN=%s" % (pr_run["databaseId"], short,
                                                     pr_run["databaseId"], pr_run["databaseId"]))
            _say("(or force a fresh run: make ci-remote DISPATCH=1)")
        return None, 3, None
    _say("Attaching to pull_request run %s for %s (no dispatch); reporting ONLY=%s jobs"
         % (pr_run["databaseId"], short, args.only))
    return pr_run, 0, "pull_request"


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def _parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--branch", help="pushed branch to run PR checks on (default: current branch)")
    parser.add_argument("--only", choices=ONLY_CHOICES, default="all", help="which jobs to run and report")
    parser.add_argument("--run-id", help="attach to this run instead of dispatching")
    parser.add_argument("--dispatch", action="store_true",
                        help="dispatch a fresh run even if the PR has one")
    parser.add_argument("--timeout-min", type=float, default=50,
                        help="give up waiting after this long (default 50, above the longest job's limit)")
    parser.add_argument("--interval-s", type=float, default=30, help="poll interval")
    parser.add_argument("--discover-interval-s", type=float, default=3)
    parser.add_argument("--discover-timeout-s", type=float, default=60)
    parser.add_argument("--pr-run-wait-s", type=float, default=180,
                        help="how long to wait for the PR's own run to appear (default 180)")
    return parser.parse_args(argv)


def main(argv=None):
    args = _parse_args(argv)
    if not _check_gh():
        return 2

    run_id = args.run_id
    url = None
    branch = None
    event = None
    head_sha = None
    if not run_id:
        branch = args.branch or _git_out(["rev-parse", "--abbrev-ref", "HEAD"])
        if not branch or branch == "HEAD":
            _say("No branch to run PR checks on (detached HEAD?): pass BRANCH=<branch>.", sys.stderr)
            return 2
        head_sha = _pushed_head(branch)
        if head_sha is None:
            return 2
        _cancel_stale_dispatch_runs(branch, head_sha)
        if args.dispatch:
            run, code = _dispatch(branch, args.only, head_sha, args)
            event = "workflow_dispatch"
        else:
            run, code, event = _attach_or_dispatch(branch, head_sha, args)
        if run is None:
            return code
        run_id, url = run["databaseId"], run.get("url")

    try:
        final, url, early = _wait(run_id, args)
    except KeyboardInterrupt:
        _reattach_hint(run_id, url)
        return 3
    if final is None:
        _reattach_hint(run_id, url)
        return 3

    if event is None:  # RUN=<id>: the run says what it is
        event = final.get("event") or "workflow_dispatch"
    _say("PR checks run %s: %s" % (run_id, final.get("conclusion") or ("in progress" if early else None)))
    selected, other, code = summarize_group(final, args.only, event)
    superseded = final.get("conclusion") == "cancelled" or "cancelled" in selected.values()
    if branch and superseded:
        current = _remote_head(branch)
        if current and current != head_sha:
            _say("%s moved on to %s; run %s was cancelled as superseded - nothing failed in %s"
                 % (branch, current[:10], run_id, head_sha[:10]))
            return 3

    if args.only != "all":
        unfinished = [n for n, st in other.items() if st in OPEN_STATUSES]
        if early:
            _say("Stopped waiting: every ONLY=%s job has finished; %d other jobs still queued or running "
                 "(not counted): %s" % (args.only, len(unfinished),
                                        ", ".join(display_job_name(n) for n in unfinished) or "none listed yet"))
        other = {n: st for n, st in other.items() if st not in OPEN_STATUSES}
        bad = [n for n, st in other.items() if st not in GOOD_CONCLUSIONS]
        if bad:
            _say("Outside ONLY=%s: %d failed (%s) - not counted"
                 % (args.only, len(bad), ", ".join(display_job_name(n) for n in bad)))
        elif other:
            _say("Outside ONLY=%s: %d jobs, none failed - not counted" % (args.only, len(other)))
    if code == 3:
        _say("run %s did not include the ONLY=%s jobs; force one with "
             "make ci-remote DISPATCH=1 ONLY=%s" % (run_id, args.only, args.only), sys.stderr)
    elif code != 0:
        _report_failures(run_id, selected)
    if macos_deferred(final, event):
        if args.only not in MACOS_ONLY_CHOICES:
            _say("The macOS parts of this run were deferred to main (no run-macos label on the PR).")
        elif code == 0:
            _say("The macOS jobs of run %s were deferred to main: nothing was verified for ONLY=%s. "
                 "Run them now with: make ci-remote ONLY=%s DISPATCH=1" % (run_id, args.only, args.only))
            return 3
    return code


if __name__ == "__main__":
    sys.exit(main())
