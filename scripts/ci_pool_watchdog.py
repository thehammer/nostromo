#!/usr/bin/env python3
"""Rescue `CI` runs stranded on a self-hosted macOS pool that cannot take their jobs.

    scripts/ci_pool_watchdog.py --repo OWNER/NAME [--dry-run]

Called every 10 minutes by .github/workflows/ci-pool-watchdog.yml. Routing is decided once per run,
so when the pool dies or is switched off afterwards, the jobs already queued on its label wait for up
to GitHub's 24-hour limit. This script cancels such a run, waits until it has ended and requests
"Re-run all jobs", so `Detect changed paths` routes again (now hosted). Environment:

    GITHUB_TOKEN    the workflow's token (actions: write)
    TIER            vars.SELF_HOSTED_MACOS
    VARS_JSON       toJSON(vars): the pool's heartbeat variables

A run is stranded when one of its jobs has been queued on the label for STRANDED_MIN minutes while the
pool cannot take it: the tier is off, or no host has a fresh heartbeat that offers slots or shows a running
job. While the tier is on and some host does, nothing is read or done: a slow but alive pool is a person's
call. It never changes the tier (the token cannot write variables). While the tier is off and there is no
heartbeat variable at all, the pool was never configured and no API call is made.

Left alone: attempt MAX_ATTEMPT or later; runs from forks (routing never sends them to the pool); a
person's dispatch on `main` (re-run with the workflow token it would pass for the scheduled full run,
scripts/ci_main_runs.py). Cancelled but not re-run: a run that a newer push replaced, because the re-run
would cancel the newer run's jobs (pull requests) or replace it in the queue (`main`).

An API error does not fail the job; the next tick tries again. A run already cancelled is no longer
active, so no later tick would find it: from then on every step is retried until COMPLETE_WITHIN_S, and
a run still left is reported with `::error::` and exit code 1. Standard library only; Python 3.9+.
"""

import argparse
import calendar
import importlib.util
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
TRUST_PATH = os.path.join(HERE, "selfhosted", "trust.py")
API = "https://api.github.com"
WORKFLOW_FILE = "ci.yml"
DISPATCHER = "github-actions[bot]"
STRANDED_MIN = 20
# The first attempt that is never touched.
MAX_ATTEMPT = 3
# For finding stranded runs: 2 lists and one call per run. GitHub gives a repository's workflows 1,000
# calls an hour between them, so the rescue (polls included) is bounded too, by MAX_RESCUES.
MAX_CALLS = 40
MAX_RESCUES = 10
# The workflow kills the job after 600 s, and dying between a cancel and its re-run would strand the run
# for good. So: nothing is cancelled later than CANCEL_BY_S into the tick, and the wait is bounded.
CANCEL_BY_S = 180
POLL_EVERY_S = 10
COMPLETE_WITHIN_S = 240
# A plain cancel lets jobs run on for up to 5 minutes, which a dead host's job always takes.
FORCE_AFTER_S = 90
_REPO = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")


def load_trust():
    """scripts/selfhosted/trust.py, imported by path (`-I` keeps the script's directory off sys.path)."""
    spec = importlib.util.spec_from_file_location("nostromo_selfhosted_trust", TRUST_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


trust = load_trust()


# ---------------------------------------------------------------------------
# Pure decision
# ---------------------------------------------------------------------------

def pool_can_take_jobs(tier, capacity):
    return bool(trust.tier_groups(tier)) and capacity > 0


def _age_min(stamp, now):
    """Whole minutes since an API timestamp, or None when there is none."""
    try:
        return int(now - calendar.timegm(time.strptime(stamp, "%Y-%m-%dT%H:%M:%SZ"))) // 60
    except (TypeError, ValueError):
        return None


def _full_name(run, key):
    return (run.get(key) or {}).get("full_name")


def leave_alone(run):
    """Why this run is never touched, whatever its jobs do; None when it may be."""
    if (run.get("run_attempt") or 0) >= MAX_ATTEMPT:
        return "attempt %d: left for a person" % run["run_attempt"]
    if not _full_name(run, "repository") or _full_name(run, "head_repository") != _full_name(run, "repository"):
        return "from a fork: never re-run"
    if (run.get("event") == "workflow_dispatch" and run.get("head_branch") == "main"
            and (run.get("triggering_actor") or {}).get("login") != DISPATCHER):
        return "a person's dispatch on main: left for that person"
    return None


def _verdict(run, jobs, can_take, now):
    why = leave_alone(run)
    if why:
        return False, why
    ages = [_age_min(j.get("created_at"), now) for j in jobs
            if j.get("status") == "queued" and trust.LABEL in (j.get("labels") or ())]
    ages = [a for a in ages if a is not None]
    if not ages:
        return False, "no job queued on the pool label"
    what = "%d job(s) queued on the pool label, the oldest for %d min" % (len(ages), max(ages))
    if can_take:
        return False, what + "; the pool can take them"
    if max(ages) < STRANDED_MIN:
        return False, what + " (stranded after %d)" % STRANDED_MIN
    return True, "stranded: " + what


def decide(runs_with_jobs, tier, capacity, now):
    """[(run, act, reason)] for `[(run, jobs)]`, in the same order."""
    can_take = pool_can_take_jobs(tier, capacity)
    return [(run,) + _verdict(run, jobs, can_take, now) for run, jobs in runs_with_jobs]


def replaced_by_newer(run, recent):
    """Whether a newer push has its own run (`recent`: runs of the same event and branch)."""
    return any(
        r.get("id", 0) > run["id"]
        and _full_name(r, "head_repository") == _full_name(run, "head_repository")
        and r.get("head_sha") != run.get("head_sha")
        for r in recent
    )


# ---------------------------------------------------------------------------
# I/O
# ---------------------------------------------------------------------------

def urllib_api(token):
    def api(method, path):
        req = urllib.request.Request(API + path, method=method, data=b"" if method == "POST" else None)
        req.add_header("Accept", "application/vnd.github+json")
        req.add_header("Authorization", "Bearer " + token)
        req.add_header("X-GitHub-Api-Version", "2022-11-28")
        with urllib.request.urlopen(req, timeout=15) as resp:
            body = resp.read()
        return json.loads(body) if body else None
    return api


class Watchdog:
    def __init__(self, repo, api, clock, sleep, dry_run):
        self.repo = repo
        self.api = api
        self.clock = clock
        self.sleep = sleep
        self.dry_run = dry_run
        self.lines = []
        self.started = clock()
        self.left_cancelled = False

    def say(self, line):
        print(line, flush=True)
        self.lines.append(line)

    def _elapsed(self):
        return self.clock() - self.started

    def _run_path(self, run, suffix=""):
        return "/repos/%s/actions/runs/%d%s" % (self.repo, run["id"], suffix)

    def _list(self, **query):
        path = "/repos/%s/actions/workflows/%s/runs?%s" % (self.repo, WORKFLOW_FILE, urllib.parse.urlencode(query))
        return self.api("GET", path)["workflow_runs"]

    # -- finding -------------------------------------------------------------------------------
    def inspect(self, now):
        """[(run, jobs)] of the active runs that could hold a stranded job, oldest first."""
        active = {}
        for status in ("queued", "in_progress"):
            for run in self._list(status=status, per_page=100):
                active[run["id"]] = run
        calls = 2
        found = []
        skipped = 0
        for _id, run in sorted(active.items()):
            started = _age_min(run.get("run_started_at"), now)
            why = leave_alone(run)
            if why is None and started is not None and started < STRANDED_MIN:
                why = "started %d min ago: too young" % started
            if why:
                self.say("run %d: %s" % (run["id"], why))
                continue
            if calls >= MAX_CALLS or self._elapsed() >= CANCEL_BY_S / 2:
                skipped += 1
                continue
            calls += 1
            try:
                found.append((run, self.api("GET", self._run_path(run, "/jobs?filter=latest&per_page=100"))["jobs"]))
            except Exception as exc:  # noqa: BLE001 - the next tick reads it again
                self.say("run %d: could not read its jobs (%s)" % (run["id"], exc))
        if skipped:
            self.say("stopped after %d API calls: %d newer run(s) not inspected, left for the next tick" % (calls, skipped))
        return found

    # -- rescuing ------------------------------------------------------------------------------
    def rescue(self, runs):
        """Cancel every run, then re-run each one as soon as it has ended, with one deadline for all."""
        pending = []
        unconfirmed = set()
        for run in runs:
            if self._elapsed() >= CANCEL_BY_S:
                self.say("run %d: too little time left, the next tick takes it" % run["id"])
                continue
            try:
                self.api("POST", self._run_path(run, "/cancel"))
                self.say("run %d: cancelled" % run["id"])
            except Exception as exc:  # noqa: BLE001
                if isinstance(exc, urllib.error.HTTPError) and exc.code < 500:
                    self.say("run %d: not cancelled (%s)" % (run["id"], exc))
                    continue
                # A timeout or a 5xx may come after GitHub did cancel it: watch it like the others.
                self.say("run %d: the cancel got no clear answer (%s)" % (run["id"], exc))
                unconfirmed.add(run["id"])
            pending.append(run)
        cancelled_at = self.clock()
        forced = set()
        while pending and self.clock() - cancelled_at < COMPLETE_WITHIN_S:
            self.sleep(POLL_EVERY_S)
            for run in list(pending):
                waited = self.clock() - cancelled_at
                if waited > COMPLETE_WITHIN_S:
                    break
                if self._finish(run, waited >= FORCE_AFTER_S, forced):
                    pending.remove(run)
        for run in pending:
            self.left_cancelled = True
            what = "maybe cancelled" if run["id"] in unconfirmed else "cancelled"
            self.say("::error::run %d: %s but not re-run; use Re-run all jobs: %s" % (run["id"], what, run.get("html_url")))

    def _finish(self, run, force, forced):
        """True once nothing is left to do for a cancelled run. With `force`, a run that has not ended is
        force-cancelled, once (`forced` holds the ids)."""
        try:
            state = self.api("GET", self._run_path(run))
            if (state.get("run_attempt") or 0) > (run.get("run_attempt") or 0):
                self.say("run %d: attempt %d has started" % (run["id"], state["run_attempt"]))
                return True
            if state.get("status") != "completed":
                if force and run["id"] not in forced:
                    self.api("POST", self._run_path(run, "/force-cancel"))
                    forced.add(run["id"])
                    self.say("run %d: still not ended, force-cancelled" % run["id"])
                return False
            if state.get("conclusion") == "success":
                self.say("run %d: succeeded before the cancel took effect" % run["id"])
                return True
            if run.get("event") != "workflow_dispatch" and replaced_by_newer(
                    run, self._list(event=run["event"], branch=run["head_branch"], per_page=20)):
                self.say("run %d: not re-run, a newer push has its own run" % run["id"])
                return True
            self.api("POST", self._run_path(run, "/rerun"))
        except Exception as exc:  # noqa: BLE001 - tried again at the next poll
            self.say("run %d: %s; trying again" % (run["id"], exc))
            return False
        self.say("run %d: re-running all jobs" % run["id"])
        return True

    # -- one tick ------------------------------------------------------------------------------
    def tick(self, tier, vars_json):
        now = self.clock()
        if trust.tier_groups(tier):
            try:
                readable = isinstance(json.loads(vars_json), dict)
            except ValueError:
                readable = False
            if not readable:
                self.say("VARS_JSON is not a JSON object, so the pool's state is unknown: nothing done")
                return
        elif not trust.heartbeats(vars_json, now):
            self.say("tier %s and no heartbeat variable: the pool is not configured, nothing to rescue"
                     % (tier or "unset"))
            return
        capacity = trust.pool_capacity(vars_json, now)
        if pool_can_take_jobs(tier, capacity):
            self.say("tier %s with %d slot(s): the pool can take its jobs, nothing to rescue" % (tier, capacity))
            return
        if trust.tier_groups(tier) and trust.pool_working(vars_json, now):
            self.say("tier %s, no free slots, but a host is running jobs: the pool is alive, nothing to rescue" % tier)
            return
        self.say("the pool cannot take jobs (tier %s, %d slot(s))" % (tier or "unset", capacity))
        stranded = []
        for run, act, reason in decide(self.inspect(now), tier, capacity, now):
            self.say("run %d: %s" % (run["id"], reason))
            if act:
                stranded.append(run)
        if len(stranded) > MAX_RESCUES:
            self.say("%d more stranded run(s) left for the next tick" % (len(stranded) - MAX_RESCUES))
            stranded = stranded[:MAX_RESCUES]
        if self.dry_run:
            for run in stranded:
                self.say("run %d: would cancel it and re-run all jobs (dry run)" % run["id"])
        else:
            self.rescue(stranded)


def _repo(value):
    if not _REPO.match(value):
        raise argparse.ArgumentTypeError("repo must be OWNER/NAME")
    return value


def main(argv=None, env=None, api=None, clock=time.time, sleep=time.sleep):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--repo", required=True, type=_repo)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)
    env = os.environ if env is None else env
    dog = Watchdog(args.repo, api or urllib_api(env.get("GITHUB_TOKEN", "")), clock, sleep, args.dry_run)
    try:
        dog.tick(env.get("TIER", ""), env.get("VARS_JSON", ""))
    except Exception as exc:  # noqa: BLE001 - the next tick retries
        dog.say("gave up this tick: %s: %s" % (type(exc).__name__, exc))
    if env.get("GITHUB_STEP_SUMMARY"):
        with open(env["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
            f.write("### Self-hosted pool watchdog\n\n" + "".join("- %s\n" % line for line in dog.lines))
    return 1 if dog.left_cancelled else 0


if __name__ == "__main__":
    sys.exit(main())
