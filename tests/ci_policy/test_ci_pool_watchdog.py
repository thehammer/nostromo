"""Rescue `CI` runs stranded on a dead or switched-off self-hosted pool (`scripts/ci_pool_watchdog.py`).

A job routed to the pool waits for a runner on the label `nostromo-macos-vm`. If the pool dies or is
switched off afterwards, the job stays queued. The watchdog cancels such a run, waits for it to be
completed, and re-runs ALL of its jobs, so the routing step runs again and picks hosted runners.

Two halves, both stdlib only, no network, no real sleeps:

1. The script. `decide(runs_with_jobs, tier, capacity, now)` is pure and tested as a table. `main()` is
   tested against a fake GitHub (a fake clock that the fake sleep advances) that records every call and
   refuses, as GitHub would, to re-run a run that is not completed.

2. The workflow policy. `.github/workflows/ci-pool-watchdog.yml` holds `actions: write`, so it must stay
   a workflow that only runs code from `main`, on a timer or by hand. It is scanned as text; every check
   has a "bites" test that mutates the text and requires the check to fail, run on a synthetic good
   workflow and on the real file.

The suite never skips (`python-tooling-linux` fails on any reported skip).

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_pool_watchdog.py' -v
"""

import ast
import calendar
import contextlib
import copy
import importlib.util
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from workflow_steps import step_blocks

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "ci_pool_watchdog.py"
TRUST_PATH = ROOT / "scripts" / "selfhosted" / "trust.py"
WORKFLOW = ROOT / ".github" / "workflows" / "ci-pool-watchdog.yml"

LABEL = "nostromo-macos-vm"
BOT = "github-actions[bot]"
HB = "SELF_HOSTED_MACOS_HB_"
TOKEN = "ghs_SECRETSECRETSECRET"
NOW = calendar.timegm((2026, 12, 27, 20, 30, 0))
STRANDED_S = 20 * 60
BASE = "/repos/o/r"

_MODULE = []


def wd():
    """The script under test, loaded by path on first use so that a missing script fails each test."""
    if not _MODULE:
        if not SCRIPT.is_file():
            raise AssertionError("%s does not exist" % SCRIPT)
        spec = importlib.util.spec_from_file_location("redd_ci_pool_watchdog", str(SCRIPT))
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        _MODULE.append(module)
    return _MODULE[0]


# ---------------------------------------------------------------------------
# Fixtures
# ---------------------------------------------------------------------------

def iso(age_s, now=NOW):
    """The API's timestamp for `age_s` seconds before `now`."""
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now - age_s))


def run_dict(run_id=100, **over):
    base = {
        "id": run_id,
        "run_attempt": 1,
        "event": "pull_request",
        "status": "queued",
        "conclusion": None,
        "head_branch": "feature/%d" % run_id,
        "head_sha": "aaa111",
        "repository": {"full_name": "o/r"},
        "head_repository": {"full_name": "o/r"},
        "triggering_actor": {"login": "alice"},
        "run_started_at": iso(3600),
        "created_at": iso(3600),
        "html_url": "https://github.com/o/r/actions/runs/%d" % run_id,
        "path": ".github/workflows/ci.yml",
        "workflow_id": 7,
    }
    base.update(over)
    return base


def job(age=STRANDED_S + 600, status="queued", labels=(LABEL,), name="Mac tests shard 1/3"):
    return {"id": 1, "name": name, "status": status, "labels": list(labels), "created_at": iso(age)}


def stranded():
    return [job()]


# A host that was configured and then stopped: the watchdog still looks at the queue.
STOPPED_POOL = json.dumps({HB + "MACA": "0 0"})


def beat(slots=2, age=10, fields="", now=NOW):
    return json.dumps({HB + "MACA": "%d %d%s" % (now - age, slots, fields)})


# ---------------------------------------------------------------------------
# decide(): which runs are stranded
# ---------------------------------------------------------------------------

def act_on(jobs, tier="off", capacity=0, **run_over):
    (result,) = wd().decide([(run_dict(**run_over), jobs)], tier, capacity, NOW)
    return result[1]


class ConstantsTests(unittest.TestCase):
    def test_the_limits(self):
        mod = wd()
        for name, value in (("STRANDED_MIN", 20), ("MAX_CALLS", 40), ("MAX_RESCUES", 10), ("POLL_EVERY_S", 10),
                            ("COMPLETE_WITHIN_S", 240), ("MAX_ATTEMPT", 3), ("FORCE_AFTER_S", 90),
                            ("CANCEL_BY_S", 180)):
            with self.subTest(name):
                self.assertEqual(getattr(mod, name), value)


class DecideAgeAndJobTests(unittest.TestCase):
    def test_a_pool_job_is_stranded_from_twenty_minutes_of_waiting(self):
        for age, want in ((0, False), (19 * 60, False), (STRANDED_S - 1, False), (STRANDED_S, True),
                          (STRANDED_S + 1, True), (86400, True)):
            with self.subTest(age=age):
                self.assertIs(act_on([job(age)]), want)

    def test_it_is_the_jobs_wait_that_counts_not_the_runs_age(self):
        self.assertFalse(act_on([job(300)], run_started_at=iso(7200), created_at=iso(7200)))

    def test_only_a_queued_job_on_the_pool_label_strands_a_run(self):
        rows = {
            "hosted macOS": job(labels=["macos-26"]),
            "linux": job(labels=["ubuntu-24.04"]),
            "no labels": job(labels=[]),
            "a look-alike label": job(labels=["nostromo-macos-vm2"]),
            "in progress on the pool": job(status="in_progress"),
            "completed on the pool": job(status="completed"),
        }
        for name, one in rows.items():
            with self.subTest(name):
                self.assertFalse(act_on([one]))

    def test_the_pool_label_among_other_labels_counts(self):
        self.assertTrue(act_on([job(labels=["self-hosted", "macOS", "ARM64", LABEL])]))

    def test_one_stranded_job_among_others_is_enough(self):
        self.assertTrue(act_on([job(status="completed"), job(labels=["macos-26"]), job()]))

    def test_an_old_hosted_job_does_not_age_a_young_pool_job(self):
        self.assertFalse(act_on([job(labels=["macos-26"]), job(60)]))

    def test_a_run_with_no_jobs_is_not_stranded(self):
        self.assertFalse(act_on([]))


class DecidePoolTests(unittest.TestCase):
    def test_a_pool_that_is_on_and_has_capacity_can_take_the_job(self):
        for tier in ("pilot", "shards", "all"):
            for capacity in (1, 2, 8):
                with self.subTest(tier=tier, capacity=capacity):
                    self.assertFalse(act_on(stranded(), tier=tier, capacity=capacity))

    def test_a_pool_with_no_capacity_cannot_take_it(self):
        for tier in ("pilot", "shards", "all"):
            with self.subTest(tier=tier):
                self.assertTrue(act_on(stranded(), tier=tier, capacity=0))

    def test_a_switched_off_pool_cannot_take_it_whatever_its_heartbeats_say(self):
        for tier in ("off", "", "Pilot", "PILOT", "ALL", "all ", "true"):
            with self.subTest(tier=tier):
                self.assertTrue(act_on(stranded(), tier=tier, capacity=4))


class DecideNeverTests(unittest.TestCase):
    def test_a_run_is_rescued_on_attempts_one_and_two_only(self):
        for attempt, want in ((1, True), (2, True), (3, False), (4, False)):
            with self.subTest(attempt=attempt):
                self.assertIs(act_on(stranded(), run_attempt=attempt), want)

    def test_a_fork_is_never_touched(self):
        for name, head in (("another repository", {"full_name": "someone/r"}), ("a deleted fork", None)):
            with self.subTest(name):
                self.assertFalse(act_on(stranded(), head_repository=head))

    def test_a_dispatch_on_main_by_a_person_is_left_alone_and_every_other_dispatch_is_not(self):
        # A re-run by the workflow token would make a person's dispatch on main look like the
        # scheduled full run.
        rows = (
            ("a person on main", "main", "alice", False),
            ("the bot on main", "main", BOT, True),
            ("a person on a branch", "ci/x", "alice", True),
            ("the bot on a branch", "ci/x", BOT, True),
        )
        for name, branch, actor, want in rows:
            with self.subTest(name):
                got = act_on(stranded(), event="workflow_dispatch", head_branch=branch,
                             triggering_actor={"login": actor})
                self.assertIs(got, want)

    def test_a_push_to_main_by_a_person_is_rescued(self):
        self.assertTrue(act_on(stranded(), event="push", head_branch="main"))


class DecideShapeTests(unittest.TestCase):
    def test_every_run_gets_a_verdict_and_a_reason_in_input_order(self):
        inputs = [
            (run_dict(9), stranded()),
            (run_dict(5), [job(labels=["macos-26"])]),
            (run_dict(7), stranded()),
            (run_dict(3, run_attempt=3), stranded()),
        ]
        before = copy.deepcopy(inputs)
        got = wd().decide(inputs, "off", 0, NOW)
        self.assertEqual([r["id"] for r, _a, _why in got], [9, 5, 7, 3])
        self.assertEqual([a for _r, a, _why in got], [True, False, True, False])
        for (run, _act, why), (given, _jobs) in zip(got, inputs):
            self.assertEqual(run, given)
            self.assertTrue(isinstance(why, str) and why, why)
        self.assertEqual(inputs, before, "decide must not mutate its inputs")

    def test_no_runs_no_verdicts(self):
        self.assertEqual(list(wd().decide([], "off", 0, NOW)), [])


# ---------------------------------------------------------------------------
# A fake GitHub and a fake clock
# ---------------------------------------------------------------------------

class Runaway(BaseException):
    """Not an Exception, so the script's own error handling cannot swallow it."""


class Clock:
    def __init__(self):
        self.t = float(NOW)
        self.sleeps = []

    def __call__(self):
        return self.t

    def sleep(self, seconds):
        self.sleeps.append(seconds)
        if len(self.sleeps) > 300:
            raise Runaway("main() never stops waiting")
        self.t += seconds


def http_error(code=502):
    def make():
        return urllib.error.HTTPError("https://api.github.com/x", code, "nope", {}, io.BytesIO(b""))
    return make


def timeout_error():
    return TimeoutError("timed out")


ALWAYS = 10 ** 9


class FakeRun:
    def __init__(self, data, jobs, settles_after, conclusion, rerun_by_person_after):
        self.data, self.jobs = data, jobs
        self.settles_after, self.conclusion = settles_after, conclusion
        self.rerun_by_person_after = rerun_by_person_after
        self.cancelled_at = None
        self.needs_force = False


class FakeGitHub:
    """`api(method, path)`. A cancelled run turns `completed` `settles_after` seconds later (None: never).

    Failures are injected with `fail(kind, run_id, make_exception, times)`; kinds: list (run_id is the
    status), jobs, cancel, force, poll, query (run_id None), rerun. A run with `needs_force` ignores the
    plain cancel and ends 5 s after a force-cancel. Every call takes `call_s` seconds.
    """

    def __init__(self):
        self.clock = Clock()
        self.runs = {}
        self.other_runs = []  # seen only by the newer-run query
        self.calls = []  # (time, method, path, kind, run_id)
        self.unexpected = []
        self.premature_reruns = []
        self.rerun_ok = []
        self.failures = {}
        self.call_s = 0

    def add(self, run_id, jobs=None, settles_after=5, conclusion="cancelled", listed="queued",
            rerun_by_person_after=None, **run_over):
        data = run_dict(run_id, **dict({"status": "queued"}, **run_over))
        data["status"] = "queued" if listed == "both" else listed
        run = FakeRun(data, stranded() if jobs is None else jobs, settles_after, conclusion, rerun_by_person_after)
        run.listed = ("queued", "in_progress") if listed == "both" else (listed,)
        self.runs[run_id] = run
        return run

    def fail(self, kind, run_id, make, times=1):
        self.failures[(kind, run_id)] = [make, times]

    def _maybe_fail(self, kind, run_id):
        entry = self.failures.get((kind, run_id))
        if entry and entry[1] > 0:
            entry[1] -= 1
            raise entry[0]()

    def _current(self, run):
        data = copy.deepcopy(run.data)
        if run.cancelled_at is not None:
            waited = self.clock.t - run.cancelled_at
            if run.settles_after is not None and waited >= run.settles_after:
                data.update(status="completed", conclusion=run.conclusion)
            if run.rerun_by_person_after is not None and waited >= run.rerun_by_person_after:
                data.update(status="queued", conclusion=None, run_attempt=run.data["run_attempt"] + 1)
        return data

    def _record(self, method, path, kind, run_id):
        self.clock.t += self.call_s
        self.calls.append((self.clock.t, method, path, kind, run_id))
        if len(self.calls) > 1000:
            raise Runaway("main() never stops calling the API")

    def __call__(self, method, path):
        parts = urlsplit(path)
        query = parse_qs(parts.query)
        listing = BASE + "/actions/workflows/ci.yml/runs"
        if method == "GET" and parts.path == listing and "status" in query and query.get("per_page") == ["100"]:
            status = query["status"][0]
            self._record(method, path, "list", status)
            self._maybe_fail("list", status)
            found = [copy.deepcopy(r.data) for r in self.runs.values() if status in r.listed]
            for one in found:
                one["status"] = status
            found.sort(key=lambda r: -r["id"])  # GitHub lists newest first
            return {"total_count": len(found), "workflow_runs": found}
        if method == "GET" and parts.path == listing and "event" in query and query.get("per_page") == ["20"]:
            self._record(method, path, "query", None)
            self._maybe_fail("query", None)
            event, branch = query["event"][0], query.get("branch", [None])[0]
            everything = [r.data for r in self.runs.values()] + self.other_runs
            found = [copy.deepcopy(r) for r in everything if r["event"] == event and r["head_branch"] == branch]
            found.sort(key=lambda r: -r["id"])
            return {"total_count": len(found), "workflow_runs": found}
        m = re.fullmatch(re.escape(BASE) + r"/actions/runs/(\d+)(/jobs|/cancel|/force-cancel|/rerun)?", parts.path)
        if m and int(m.group(1)) in self.runs:
            run_id, tail = int(m.group(1)), m.group(2)
            run = self.runs[run_id]
            if method == "GET" and tail == "/jobs" and query == {"filter": ["latest"], "per_page": ["100"]}:
                self._record(method, path, "jobs", run_id)
                self._maybe_fail("jobs", run_id)
                return {"total_count": len(run.jobs), "jobs": copy.deepcopy(run.jobs)}
            if method == "GET" and tail is None:
                self._record(method, path, "poll", run_id)
                self._maybe_fail("poll", run_id)
                return self._current(run)
            if method == "POST" and tail == "/cancel":
                self._record(method, path, "cancel", run_id)
                self._maybe_fail("cancel", run_id)
                if not run.needs_force:
                    run.cancelled_at = self.clock.t
                return None
            if method == "POST" and tail == "/force-cancel":
                self._record(method, path, "force", run_id)
                self._maybe_fail("force", run_id)
                if run.needs_force:
                    run.cancelled_at = self.clock.t
                return None
            if method == "POST" and tail == "/rerun":
                self._record(method, path, "rerun", run_id)
                self._maybe_fail("rerun", run_id)
                if self._current(run)["status"] != "completed":
                    self.premature_reruns.append(run_id)
                    raise http_error(403)()
                self.rerun_ok.append(run_id)
                return None
        self.unexpected.append("%s %s" % (method, path))
        raise http_error(404)()

    # -- what happened --------------------------------------------------------------------------
    def ids(self, kind):
        return [c[4] for c in self.calls if c[3] == kind]

    def posts(self):
        return [c[2] for c in self.calls if c[1] == "POST"]

    def index(self, kind, run_id, last=False):
        found = [i for i, c in enumerate(self.calls) if c[3] == kind and c[4] == run_id]
        if not found:
            raise AssertionError("no %s call for run %s in %s" % (kind, run_id, [c[1:3] for c in self.calls]))
        return found[-1 if last else 0]


class RefusingGitHub(FakeGitHub):
    """Records every call it is given, of any shape, and refuses it."""

    def __init__(self):
        super().__init__()
        self.attempts = []

    def __call__(self, method, path):
        self.attempts.append((method, path))
        raise AssertionError("the API must not be called: %s %s" % (method, path))


class WatchdogCase(unittest.TestCase):
    def setUp(self):
        self.gh = FakeGitHub()
        handle, self.summary = tempfile.mkstemp(suffix=".md", prefix="redd-summary-")
        os.close(handle)
        self.addCleanup(os.unlink, self.summary)

    def invoke(self, argv, tier="off", vars_json=STOPPED_POOL, summary=True, env_over=None):
        env = {"GITHUB_TOKEN": TOKEN, "TIER": tier, "VARS_JSON": vars_json}
        if summary:
            env["GITHUB_STEP_SUMMARY"] = self.summary
        env.update(env_over or {})
        for key in [k for k, v in env.items() if v is None]:
            del env[key]
        stream = io.StringIO()
        with contextlib.redirect_stdout(stream), contextlib.redirect_stderr(stream):
            try:
                code = wd().main(argv, env=env, api=self.gh, clock=self.gh.clock, sleep=self.gh.clock.sleep)
            except SystemExit as exit_:
                code = exit_.code
        return code, stream.getvalue()

    def go(self, *extra, **kwargs):
        """One tick. It makes no call that is not specified and never shows the token. It exits 0, or
        1 exactly when it left a run cancelled without a re-run (nothing else would tell anyone)."""
        code, out = self.invoke(["--repo", "o/r"] + list(extra), **kwargs)
        self.assertEqual(code, 1 if "::error::" in out else 0, out)
        self.assertEqual(self.gh.unexpected, [], out)
        self.assertNotIn(TOKEN, out)
        self.assertNotIn(TOKEN, Path(self.summary).read_text())
        return out

    def lines_with(self, out, run_id):
        return [line for line in out.splitlines() if re.search(r"(?<!\d)%d(?!\d)" % run_id, line)]

    def assert_error_line(self, out, run_id):
        url = "https://github.com/o/r/actions/runs/%d" % run_id
        found = [line for line in out.splitlines() if line.startswith("::error::") and url in line]
        self.assertEqual(len(found), 1, out)
        self.assertIn("cancelled but not re-run; use Re-run all jobs", found[0])

    def assert_no_error_line(self, out):
        self.assertNotIn("::error::", out)


# ---------------------------------------------------------------------------
# main(): arguments, and when the pool can take its jobs
# ---------------------------------------------------------------------------

class ArgumentTests(WatchdogCase):
    def test_a_missing_or_malformed_repository_exits_2_without_touching_the_api(self):
        for argv in ([], ["--dry-run"], ["--repo"], ["--repo", ""], ["--repo", "no-slash"], ["--repo", "o/r/extra"],
                     ["--repo", "/r"], ["--repo", "o/"], ["--repo", "o/r;rm"], ["--repo", "o/r x"]):
            with self.subTest(argv=argv):
                self.gh = FakeGitHub()
                self.gh.add(5001)
                code, _ = self.invoke(argv)
                self.assertEqual(code, 2)
                self.assertEqual(self.gh.calls, [])


class PoolCanTakeItTests(WatchdogCase):
    def test_a_pool_that_is_on_with_capacity_means_no_api_call_at_all(self):
        for tier in ("pilot", "shards", "all"):
            for vars_json in (beat(1), beat(2, fields=" 1 3")):
                with self.subTest(tier=tier, vars_json=vars_json):
                    self.gh = FakeGitHub()
                    self.gh.add(5001)
                    out = self.go(tier=tier, vars_json=vars_json)
                    self.assertEqual(self.gh.calls, [])
                    self.assertRegex(out, r"(?i)pool can take")

    def test_a_dead_pool_is_inspected_and_its_stranded_run_rescued(self):
        rows = {
            "no heartbeat": ("all", "{}"),
            "stale": ("all", beat(2, age=601)),
            "stopped": ("pilot", json.dumps({HB + "MACA": "0 0"})),
            "no free slot": ("shards", beat(0)),
            "switched off": ("off", beat(2)),
            "tier unset": ("", beat(2)),
            "a misspelt tier": ("Pilot", beat(2)),
        }
        for name, (tier, vars_json) in rows.items():
            with self.subTest(name):
                self.gh = FakeGitHub()
                self.gh.add(5001)
                self.go(tier=tier, vars_json=vars_json)
                self.assertEqual(self.gh.rerun_ok, [5001])

    def test_a_host_that_is_running_jobs_is_alive_even_while_a_guard_or_a_pause_offers_no_slots(self):
        self.gh.add(5001, jobs=[job(), job(status="in_progress")])
        out = self.go(tier="shards", vars_json=beat(0, fields=" 2 1"))
        self.assertEqual(self.gh.calls, [])
        self.assertRegex(out, r"(?i)running")

    def test_a_three_field_heartbeat_with_a_running_job_means_the_host_is_alive(self):
        """The queue is unknown (three fields), but the running count still says the pool works."""
        self.gh.add(5001, jobs=[job(), job(status="in_progress")])
        out = self.go(tier="shards", vars_json=beat(0, fields=" 1"))
        self.assertEqual(self.gh.calls, [])
        self.assertRegex(out, r"(?i)running")

    def test_a_three_field_heartbeat_with_nothing_running_and_no_slots_is_rescued(self):
        self.gh.add(5001)
        self.go(tier="shards", vars_json=beat(0, fields=" 0"))
        self.assertEqual(self.gh.rerun_ok, [5001])

    def test_a_pool_that_is_off_and_was_never_configured_costs_no_api_call(self):
        """No tier and no heartbeat variable at all: nothing can be queued for the pool."""
        variables = {
            "nothing": "{}",
            "only the tier variable": json.dumps({"SELF_HOSTED_MACOS": "off"}),
            "unrelated variables": json.dumps({"OTHER": "x", "SELF_HOSTED_MACOS_HEARTBEAT": "0 0"}),
            "unreadable variables": "not json",
        }
        for tier in ("off", "", "Pilot"):
            for name, vars_json in variables.items():
                with self.subTest(name, tier=tier):
                    self.gh = RefusingGitHub()
                    self.gh.add(5001)
                    out = self.go(tier=tier, vars_json=vars_json)
                    # On the record, not on the outcome: main() swallows what the API raises.
                    self.assertEqual(self.gh.attempts, [], out)
                    lines = out.strip().splitlines()
                    self.assertEqual(len(lines), 1, out)
                    self.assertRegex(lines[0], r"(?i)heartbeat")

    def test_a_pool_that_is_off_but_has_any_heartbeat_variable_is_still_inspected(self):
        rows = {
            "fresh": beat(2),
            "stale": beat(2, age=86400),
            "stopped": json.dumps({HB + "MACA": "0 0"}),
            "malformed": json.dumps({HB + "MACA": "junk"}),
        }
        for name, vars_json in rows.items():
            with self.subTest(name):
                self.gh = FakeGitHub()
                self.gh.add(5001)
                self.go(tier="off", vars_json=vars_json)
                self.assertEqual(self.gh.rerun_ok, [5001])

    def test_a_host_with_no_slots_and_nothing_running_cannot_take_the_job(self):
        self.gh.add(5001)
        self.go(tier="shards", vars_json=beat(0, fields=" 0 1"))
        self.assertEqual(self.gh.rerun_ok, [5001])

    def test_a_switched_off_pool_is_not_kept_waiting_by_a_running_job(self):
        self.gh.add(5001)
        self.go(tier="off", vars_json=beat(2, fields=" 2 1"))
        self.assertEqual(self.gh.rerun_ok, [5001])

    def test_a_pool_that_is_on_with_unreadable_variables_does_nothing_and_says_so(self):
        for vars_json in ("not json", "[]", "null", "42", '"x"', "", None):
            with self.subTest(vars_json=vars_json):
                self.gh = FakeGitHub()
                self.gh.add(5001)
                out = self.go(tier="all", env_over={"VARS_JSON": vars_json})
                self.assertEqual(self.gh.calls, [])
                self.assertTrue(out.strip())

    def test_the_step_summary_is_appended_to_not_replaced(self):
        Path(self.summary).write_text("earlier step\n")
        self.gh.add(5001)
        self.go()
        text = Path(self.summary).read_text()
        self.assertTrue(text.startswith("earlier step\n"), text)
        self.assertIn("5001", text)

    def test_no_step_summary_file_is_fine(self):
        self.gh.add(5001)
        self.go(summary=False)
        self.assertEqual(self.gh.rerun_ok, [5001])


# ---------------------------------------------------------------------------
# main(): inspection
# ---------------------------------------------------------------------------

class InspectionTests(WatchdogCase):
    def test_it_lists_the_queued_and_the_in_progress_runs_of_ci(self):
        self.go()
        self.assertEqual(sorted(self.gh.ids("list")), ["in_progress", "queued"])
        self.assertEqual(len(self.gh.calls), 2)

    def test_a_run_in_progress_with_a_stranded_job_is_rescued_too(self):
        self.gh.add(5001, listed="in_progress", jobs=[job(status="in_progress"), job()])
        self.go()
        self.assertEqual(self.gh.rerun_ok, [5001])

    def test_runs_are_taken_oldest_first_and_once_each(self):
        self.gh.add(5030)
        self.gh.add(5020, listed="in_progress")
        self.gh.add(5010, listed="both")
        self.go()
        self.assertEqual(self.gh.ids("jobs"), [5010, 5020, 5030])
        self.assertEqual(self.gh.ids("cancel"), [5010, 5020, 5030])

    def test_runs_that_cannot_be_rescued_cost_no_jobs_call_but_still_get_a_line(self):
        self.gh.add(5001, run_attempt=3)
        self.gh.add(5002, head_repository={"full_name": "someone/r"})
        self.gh.add(5003, head_repository=None)
        self.gh.add(5004, run_started_at=iso(STRANDED_S - 60))
        out = self.go()
        self.assertEqual(self.gh.ids("jobs"), [])
        self.assertEqual(self.gh.posts(), [])
        for run_id in (5001, 5002, 5003, 5004):
            with self.subTest(run_id=run_id):
                self.assertTrue(self.lines_with(out, run_id), out)

    def test_a_run_started_exactly_twenty_minutes_ago_is_looked_into(self):
        self.gh.add(5001, run_started_at=iso(STRANDED_S), jobs=[job(STRANDED_S)])
        self.go()
        self.assertEqual(self.gh.rerun_ok, [5001])

    def test_a_run_with_nothing_stranded_is_reported_and_left_alone(self):
        self.gh.add(5001, jobs=[job(labels=["macos-26"])])
        self.gh.add(5002, jobs=[job(19 * 60)])
        self.gh.add(5003, jobs=[job(status="in_progress")], listed="in_progress")
        self.gh.add(5004, event="workflow_dispatch", head_branch="main")
        out = self.go()
        self.assertEqual(self.gh.posts(), [])
        self.assertEqual(self.gh.clock.sleeps, [], "nothing to wait for")
        for run_id in (5001, 5002, 5003, 5004):
            with self.subTest(run_id=run_id):
                self.assertTrue(self.lines_with(out, run_id), out)

    def test_the_inspection_stops_at_forty_calls_and_says_how_many_runs_it_skipped(self):
        for n in range(50):
            self.gh.add(5000 + n, jobs=[job(labels=["macos-26"])])
        out = self.go()
        self.assertEqual(len(self.gh.calls), 40)
        self.assertEqual(self.gh.ids("jobs"), [5000 + n for n in range(38)])
        self.assertTrue(any(re.search(r"(?<!\d)12(?!\d)", l) and "inspect" in l for l in out.splitlines()), out)

    def test_a_stranded_run_past_the_cap_waits_and_one_inside_it_is_still_rescued(self):
        for n in range(45):
            self.gh.add(5000 + n, jobs=None if n in (0, 44) else [job(labels=["macos-26"])])
        self.go()
        self.assertEqual(self.gh.ids("cancel"), [5000])
        self.assertEqual(self.gh.rerun_ok, [5000])

    def test_runs_that_need_no_jobs_call_do_not_use_up_the_cap(self):
        for n in range(5):
            self.gh.add(4000 + n, run_attempt=3)
        for n in range(38):
            self.gh.add(5000 + n, jobs=None if n == 37 else [job(labels=["macos-26"])])
        self.go()
        self.assertEqual(len(self.gh.ids("jobs")), 38)
        self.assertEqual(self.gh.rerun_ok, [5037])

    def test_a_failing_jobs_call_skips_only_that_run(self):
        for make in (http_error(500), timeout_error):
            with self.subTest(error=type(make()).__name__):
                self.gh = FakeGitHub()
                self.gh.add(5001)
                self.gh.add(5002)
                self.gh.fail("jobs", 5001, make, ALWAYS)
                out = self.go()
                self.assertEqual(self.gh.ids("cancel"), [5002])
                self.assertEqual(self.gh.rerun_ok, [5002])
                self.assertTrue(self.lines_with(out, 5001), out)

    def test_a_failing_list_posts_nothing_and_still_exits_zero(self):
        for status in ("queued", "in_progress"):
            for make in (http_error(503), timeout_error):
                with self.subTest(status=status, error=type(make()).__name__):
                    self.gh = FakeGitHub()
                    self.gh.add(5001)
                    self.gh.add(5002, listed="in_progress")
                    self.gh.fail("list", status, make, ALWAYS)
                    out = self.go()
                    self.assertEqual(self.gh.posts(), [])
                    self.assertTrue(out.strip())


# ---------------------------------------------------------------------------
# main(): rescue
# ---------------------------------------------------------------------------

class RescueTests(WatchdogCase):
    def test_a_stranded_run_is_cancelled_waited_for_and_then_rerun_in_full(self):
        self.gh.add(5001, settles_after=35)
        self.go()
        self.assertEqual(self.gh.posts(), [BASE + "/actions/runs/5001/cancel", BASE + "/actions/runs/5001/rerun"])
        self.assertEqual(self.gh.premature_reruns, [], "re-run asked before the run was completed")
        self.assertLess(self.gh.index("cancel", 5001), self.gh.index("poll", 5001))
        self.assertLess(self.gh.index("poll", 5001, last=True), self.gh.index("rerun", 5001))
        times = [c[0] for c in self.gh.calls if c[3] == "poll"]
        self.assertGreaterEqual(len(times), 4)
        self.assertEqual({b - a for a, b in zip(times, times[1:])}, {10}, times)

    def test_every_stranded_run_is_cancelled_before_the_waiting_starts(self):
        self.gh.add(5001, settles_after=15)
        self.gh.add(5002, settles_after=45)
        self.go()
        first_poll = min(i for i, c in enumerate(self.gh.calls) if c[3] == "poll")
        for run_id in (5001, 5002):
            with self.subTest(run_id=run_id):
                self.assertLess(self.gh.index("cancel", run_id), first_poll)
                self.assertLess(self.gh.index("poll", run_id), self.gh.index("rerun", run_id))
        self.assertEqual(sorted(self.gh.rerun_ok), [5001, 5002])
        self.assertEqual(self.gh.premature_reruns, [])

    def test_at_most_ten_runs_are_rescued_in_one_tick_oldest_first(self):
        for n in range(12):
            self.gh.add(5000 + n)
        out = self.go()
        self.assertEqual(self.gh.ids("cancel"), [5000 + n for n in range(10)])
        self.assertEqual(sorted(self.gh.rerun_ok), [5000 + n for n in range(10)])
        self.assertTrue(self.lines_with(out, 5010), out)
        self.assertTrue(self.lines_with(out, 5011), out)
        self.assertRegex(out, r"(?i)\bnext\b")

    def test_a_run_whose_cancel_is_refused_is_left_alone(self):
        for code in (403, 409):
            with self.subTest(code=code):
                self.gh = FakeGitHub()
                self.gh.add(5001)
                self.gh.add(5002)
                self.gh.fail("cancel", 5001, http_error(code), ALWAYS)
                out = self.go()
                self.assertEqual(self.gh.rerun_ok, [5002])
                self.assertNotIn(5001, self.gh.ids("rerun"))
                self.assertNotIn(5001, self.gh.ids("poll"))
                self.assertTrue(self.lines_with(out, 5001), out)

    def test_a_cancel_with_no_clear_answer_that_took_effect_is_still_rerun(self):
        for name, error in (("timeout", timeout_error), ("bad gateway", http_error(502))):
            with self.subTest(name):
                self.gh = FakeGitHub()
                run = self.gh.add(5001)

                def lost_answer(run=run, error=error):
                    run.cancelled_at = self.gh.clock.t
                    return error()

                self.gh.fail("cancel", 5001, lost_answer, 1)
                out = self.go()
                self.assertEqual(self.gh.rerun_ok, [5001])
                self.assert_no_error_line(out)

    def test_a_cancel_with_no_clear_answer_that_did_nothing_is_reported_and_not_rerun(self):
        self.gh.add(5001)
        self.gh.fail("cancel", 5001, http_error(502), 1)
        out = self.go()
        self.assertEqual(self.gh.ids("rerun"), [])
        self.assertRegex(out, r"(?m)^::error::run 5001: maybe cancelled but not re-run")

    def test_a_run_that_succeeded_after_all_is_not_rerun(self):
        self.gh.add(5001, conclusion="success")
        out = self.go()
        self.assertEqual(self.gh.ids("rerun"), [])
        self.assert_no_error_line(out)
        self.assertLess(self.gh.clock.t - NOW, 30, "a completed run needs no more waiting")

    def test_any_other_conclusion_is_rerun(self):
        for conclusion in ("cancelled", "failure"):
            with self.subTest(conclusion=conclusion):
                self.gh = FakeGitHub()
                self.gh.add(5001, conclusion=conclusion)
                self.go()
                self.assertEqual(self.gh.rerun_ok, [5001])

    def test_the_rerun_is_of_all_jobs_and_is_asked_for_exactly_once(self):
        self.gh.add(5001)
        self.gh.add(5002, settles_after=60)  # keeps the polling going after 5001 is done
        self.go()
        self.assertEqual(self.gh.ids("rerun").count(5001), 1)
        self.assertFalse(any("rerun-failed-jobs" in p for p in self.gh.posts()))


class NewerRunTests(WatchdogCase):
    """Re-running an older push or pull request run would cancel or replace the newer run."""

    def newer(self, event, **over):
        data = run_dict(9000, event=event, head_branch="topic", head_sha="bbb222", status="completed")
        data.update(over)
        self.gh.other_runs.append(data)

    def add(self, event, **over):
        self.gh.add(5001, event=event, head_branch="topic", **over)

    def test_the_query_names_the_event_and_the_url_quoted_branch(self):
        branch = "ci/fix it&x=1"
        self.gh.add(5001, event="push", head_branch=branch)
        self.go()
        (path,) = [c[2] for c in self.gh.calls if c[3] == "query"]
        self.assertNotIn(" ", path)
        self.assertNotIn("&x=1", path)
        query = parse_qs(urlsplit(path).query)
        self.assertEqual((query["event"], query["branch"], query["per_page"]), (["push"], [branch], ["20"]))

    def test_a_run_with_a_newer_commit_behind_it_is_cancelled_only(self):
        for event in ("push", "pull_request"):
            with self.subTest(event=event):
                self.gh = FakeGitHub()
                self.add(event)
                self.newer(event)
                out = self.go()
                self.assertEqual(self.gh.ids("cancel"), [5001])
                self.assertEqual(self.gh.ids("rerun"), [])
                self.assert_no_error_line(out)
                self.assertTrue(self.lines_with(out, 5001), out)

    def test_runs_that_do_not_supersede(self):
        rows = {
            "a newer run of the same commit": {"head_sha": "aaa111"},
            "an older run of another commit": {"id": 4000},
            "a newer run of a fork with the same branch name": {"head_repository": {"full_name": "someone/r"}},
            "a newer run of a deleted fork": {"head_repository": None},
        }
        for event in ("push", "pull_request"):
            for name, over in rows.items():
                with self.subTest(name, event=event):
                    self.gh = FakeGitHub()
                    self.add(event)
                    self.newer(event, **over)
                    self.go()
                    self.assertEqual(self.gh.rerun_ok, [5001])

    def test_a_dispatched_run_is_rerun_without_asking_for_newer_runs(self):
        self.add("workflow_dispatch")
        self.newer("workflow_dispatch")
        self.go()
        self.assertEqual(self.gh.ids("query"), [])
        self.assertEqual(self.gh.rerun_ok, [5001])


class ForceCancelTests(WatchdogCase):
    """GitHub lets a cancelled job run on for 5 minutes, longer than the watchdog can wait: the job of a
    dead host never answers, and `always()` jobs still start."""

    def test_a_run_that_ignores_the_cancel_is_force_cancelled_once_and_then_rerun(self):
        self.gh.add(5001).needs_force = True
        out = self.go()
        self.assertEqual(self.gh.ids("force"), [5001])
        forced_at = [c[0] for c in self.gh.calls if c[3] == "force"][0]
        self.assertTrue(90 <= forced_at - NOW <= 100, forced_at - NOW)
        self.assertEqual(self.gh.rerun_ok, [5001])
        self.assert_no_error_line(out)

    def test_a_run_that_ends_by_itself_is_not_force_cancelled(self):
        self.gh.add(5001, settles_after=60)
        self.go()
        self.assertEqual(self.gh.ids("force"), [])

    def test_a_force_cancel_that_fails_is_tried_again(self):
        self.gh.add(5001).needs_force = True
        self.gh.fail("force", 5001, http_error(502), 1)
        self.go()
        self.assertEqual(self.gh.ids("force"), [5001, 5001])
        self.assertEqual(self.gh.rerun_ok, [5001])


class SlowApiTests(WatchdogCase):
    """The job is killed after 600 s; being killed between a cancel and its re-run strands a run for good."""

    def test_a_tick_with_a_slow_api_ends_in_time_and_accounts_for_every_run_it_cancelled(self):
        for call_s in (3, 5, 8, 15):
            with self.subTest(call_s=call_s):
                self.gh = FakeGitHub()
                self.gh.call_s = call_s
                for n in range(38):
                    self.gh.add(5000 + n, jobs=stranded() if n < 10 else [])
                out = self.go()
                self.assertLess(self.gh.clock.t - NOW, 570)
                for run_id in self.gh.ids("cancel"):
                    if run_id not in self.gh.rerun_ok:
                        self.assert_error_line(out, run_id)

    def test_a_slow_cancel_leaves_the_other_runs_for_the_next_tick(self):
        def slow_refusal():
            self.gh.clock.t += 200
            return http_error(409)()

        self.gh.add(5001)
        self.gh.add(5002)
        self.gh.fail("cancel", 5001, slow_refusal, 1)
        out = self.go()
        self.assertEqual(self.gh.ids("cancel"), [5001])
        self.assertTrue(any("next" in line for line in self.lines_with(out, 5002)), out)

    def test_nothing_is_inspected_or_cancelled_when_the_lists_alone_took_too_long(self):
        self.gh.call_s = 90  # two lists: 180 s gone
        self.gh.add(5001)
        out = self.go()
        self.assertEqual(self.gh.posts(), [])
        self.assertRegex(out, r"(?i)\bnext\b")


class WaitingAndRetryTests(WatchdogCase):
    def test_a_run_that_completes_just_inside_the_limit_is_rerun(self):
        self.gh.add(5001, settles_after=230)
        out = self.go()
        self.assertEqual(self.gh.rerun_ok, [5001])
        self.assert_no_error_line(out)

    def test_a_run_that_never_completes_is_reported_as_cancelled_and_not_rerun(self):
        self.gh.add(5001, settles_after=None)
        out = self.go()
        self.assertEqual(self.gh.ids("rerun"), [])
        self.assert_error_line(out, 5001)
        self.assertGreaterEqual(self.gh.clock.t - NOW, 230)
        self.assertLessEqual(self.gh.clock.t - NOW, 250)
        self.assertTrue(all(0 < s <= 10 for s in self.gh.clock.sleeps), self.gh.clock.sleeps)

    def test_the_240_seconds_are_shared_by_all_runs(self):
        self.gh.add(5001, settles_after=None)
        self.gh.add(5002, settles_after=None)
        self.gh.add(5003)
        out = self.go()
        self.assertLessEqual(self.gh.clock.t - NOW, 250)
        self.assertEqual(self.gh.rerun_ok, [5003])
        self.assert_error_line(out, 5001)
        self.assert_error_line(out, 5002)

    def test_one_failure_of_a_poll_query_or_rerun_is_retried(self):
        rows = (("poll", 5001, http_error(502)), ("poll", 5001, timeout_error), ("query", None, http_error(500)),
                ("query", None, timeout_error), ("rerun", 5001, http_error(403)), ("rerun", 5001, http_error(502)))
        for kind, key, make in rows:
            with self.subTest(kind=kind, error=type(make()).__name__):
                self.gh = FakeGitHub()
                self.gh.add(5001)
                self.gh.fail(kind, key, make, 1)
                out = self.go()
                self.assertEqual(self.gh.rerun_ok, [5001], out)
                self.assertEqual(len(self.gh.ids("rerun")), 2 if kind == "rerun" else 1)
                self.assert_no_error_line(out)

    def test_a_step_that_keeps_failing_ends_at_the_limit_with_an_error_line(self):
        for kind, key in (("poll", 5001), ("query", None), ("rerun", 5001)):
            with self.subTest(kind=kind):
                self.gh = FakeGitHub()
                self.gh.add(5001)
                self.gh.fail(kind, key, http_error(500), ALWAYS)
                out = self.go()
                self.assertEqual(self.gh.rerun_ok, [])
                self.assert_error_line(out, 5001)
                self.assertGreater(len(self.gh.ids(kind)), 1, "it must be retried")
                self.assertLessEqual(self.gh.clock.t - NOW, 250)
                if kind == "query":
                    self.assertEqual(self.gh.ids("rerun"), [], "never re-run without knowing about newer runs")

    def test_a_run_someone_else_reran_is_done(self):
        self.gh.add(5001, settles_after=None, rerun_by_person_after=5)
        out = self.go()
        self.assertEqual(self.gh.ids("rerun"), [])
        self.assert_no_error_line(out)
        self.assertLess(self.gh.clock.t - NOW, 30)

    def test_a_rerun_that_answered_with_an_error_but_took_effect_is_not_asked_again(self):
        run = self.gh.add(5001)

        def lost_answer():
            run.rerun_by_person_after = 0  # the next poll shows a higher run_attempt
            return TimeoutError("timed out")

        self.gh.fail("rerun", 5001, lost_answer, 1)
        out = self.go()
        self.assertEqual(len(self.gh.ids("rerun")), 1)
        self.assert_no_error_line(out)

    def test_an_attempt_two_run_is_rerun_when_nobody_else_did(self):
        self.gh.add(5001, run_attempt=2)
        self.go()
        self.assertEqual(self.gh.rerun_ok, [5001])


class DryRunTests(WatchdogCase):
    def test_a_dry_run_posts_nothing_and_says_what_it_would_do(self):
        self.gh.add(5001)
        self.gh.add(5002, listed="in_progress")
        out = self.go("--dry-run")
        self.assertEqual(self.gh.posts(), [])
        self.assertTrue(self.gh.ids("jobs"), "a dry run still looks")
        for run_id in (5001, 5002):
            with self.subTest(run_id=run_id):
                self.assertTrue(any("would" in l.lower() for l in self.lines_with(out, run_id)), out)


# ---------------------------------------------------------------------------
# The script file
# ---------------------------------------------------------------------------

def source():
    if not SCRIPT.is_file():
        raise AssertionError("%s does not exist" % SCRIPT)
    return SCRIPT.read_text(encoding="utf-8")


class ScriptFileTests(unittest.TestCase):
    def test_the_label_is_not_spelled_in_the_script(self):
        self.assertNotIn(LABEL, source(), "import trust.LABEL from %s by file path" % TRUST_PATH)

    def test_the_script_parses_as_python_3_9(self):
        ast.parse(source(), filename=str(SCRIPT), feature_version=(3, 9))

    def cli(self, argv, **env):
        source()
        base = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                # No network: any request would have to go through a proxy where nothing listens.
                "https_proxy": "http://127.0.0.1:1", "http_proxy": "http://127.0.0.1:1"}
        base.update(env)
        return subprocess.run(
            [sys.executable, "-I", str(SCRIPT)] + argv, cwd=str(TRUST_PATH.parent), env=base,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, universal_newlines=True, timeout=60,
        )

    def test_it_runs_under_isolated_mode_from_another_directory(self):
        stamp = int(time.time()) - 5
        done = self.cli(["--repo", "o/r"], GITHUB_TOKEN=TOKEN, TIER="all",
                        VARS_JSON=json.dumps({HB + "MACA": "%d 2 0 0" % stamp}))
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertRegex(done.stdout + done.stderr, r"(?i)pool can take")
        self.assertNotIn(TOKEN, done.stdout + done.stderr)

    def test_bad_arguments_exit_2(self):
        done = self.cli(["--repo", "no-slash"], GITHUB_TOKEN=TOKEN)
        self.assertEqual(done.returncode, 2, done.stderr)


# ---------------------------------------------------------------------------
# The workflow policy
# ---------------------------------------------------------------------------

RUN_LINE = 'python3 -I scripts/ci_pool_watchdog.py --repo "$GITHUB_REPOSITORY"'
STEP_ENV = {
    "GITHUB_TOKEN": "${{ github.token }}",
    "TIER": "${{ vars.SELF_HOSTED_MACOS }}",
    "VARS_JSON": "${{ toJSON(vars) }}",
}
SPARSE = ["scripts/ci_pool_watchdog.py", "scripts/selfhosted/trust.py"]


def _code(text):
    """The text without full-line comments."""
    return "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))


def _indent(line):
    return len(line) - len(line.lstrip(" "))


def _scalar(value):
    """A one-line YAML scalar without its quotes or trailing comment."""
    value = value.strip()
    m = re.match(r"""^(["'])(.*?)\1\s*(?:#.*)?$""", value)
    if m:
        return m.group(2)
    return re.sub(r"\s+#.*$", "", value)


def _top_block(text, key):
    lines = _code(text).splitlines()
    for i, line in enumerate(lines):
        if re.match(r"^%s:\s*(?:#.*)?$" % re.escape(key), line):
            body = []
            for nxt in lines[i + 1:]:
                if not nxt.strip():
                    continue
                if _indent(nxt) == 0:
                    break
                body.append(nxt)
            return body
    return None


def _key_values(text, key):
    """[(key indent, value text)] for every `key:` / `- key:` line; block scalars are joined."""
    lines = _code(text).splitlines()
    out = []
    for i, line in enumerate(lines):
        m = re.match(r"^(\s*)(- )?%s:(?:[ \t]+(.*?))?[ \t]*$" % re.escape(key), line)
        if not m:
            continue
        indent = len(m.group(1)) + (2 if m.group(2) else 0)
        value = m.group(3) or ""
        if re.fullmatch(r"[|>][+-]?", value):
            body = []
            for nxt in lines[i + 1:]:
                if nxt.strip() and _indent(nxt) <= indent:
                    break
                body.append(nxt.strip())
            value = "\n".join(body).strip()
        out.append((indent, value))
    return out


def check_triggers(text):
    body = _top_block(text, "on")
    if body is None:
        return ["no `on:` block"]
    out = []
    keys = sorted(m.group(1) for l in body for m in [re.match(r"^  ([A-Za-z_]+):", l)] if m)
    if keys != ["schedule", "workflow_dispatch"]:
        out.append("the triggers must be exactly schedule and workflow_dispatch, found %s" % keys)
    crons = [_scalar(v) for _i, v in _key_values("\n".join(body), "cron")]
    if crons != ["*/10 * * * *"]:
        out.append("`schedule` must have the one cron */10 * * * *, found %s" % crons)
    for i, line in enumerate(body):
        m = re.match(r"^  workflow_dispatch:(.*)$", line)
        if not m:
            continue
        inline = _scalar(m.group(1))
        below = []
        for nxt in body[i + 1:]:
            if _indent(nxt) <= 2:
                break
            below.append(nxt)
        if inline not in ("", "{}") or below:
            out.append("`workflow_dispatch` must take no inputs")
    return out


def check_permissions(text):
    out = []
    body = _top_block(text, "permissions")
    if body is None:
        return ["no top-level `permissions:` block"]
    got = sorted(_scalar(l) for l in body)
    if got != ["actions: write", "contents: read"]:
        out.append("permissions must be exactly actions: write and contents: read, got %s" % got)
    if len(re.findall(r"(?m)^\s*permissions:", _code(text))) != 1:
        out.append("permissions must be set once, at the top level")
    return out


def check_concurrency(text):
    body = _top_block(text, "concurrency")
    if body is None:
        return ["no top-level `concurrency:` block"]
    got = dict(l.strip().split(":", 1) for l in body if ":" in l)
    got = {k: _scalar(v) for k, v in got.items()}
    out = []
    if got.get("group") != "ci-pool-watchdog":
        out.append("`concurrency.group` must be ci-pool-watchdog, got %r" % got.get("group"))
    if got.get("cancel-in-progress") != "false":
        out.append("`cancel-in-progress` must be false: a tick in progress has runs cancelled and not yet re-run")
    if len(re.findall(r"(?m)^\s*concurrency:", _code(text))) != 1:
        out.append("concurrency must be set once, at the top level")
    return out


def check_checkouts(text):
    out = []
    checkouts = [b for b in step_blocks(text) if re.search(r"(?m)^\s*(?:- )?uses:\s*actions/checkout@", b)]
    if not checkouts:
        out.append("the job never checks out the repository")
    for n, block in enumerate(checkouts, 1):
        inputs = {}
        for key in ("ref", "persist-credentials", "sparse-checkout-cone-mode"):
            values = [_scalar(v) for _i, v in _key_values(block, key)]
            inputs[key] = values[0] if len(values) == 1 else None
        if inputs["ref"] != "main":
            out.append("checkout %d must have the literal `ref: main`, has %r" % (n, inputs["ref"]))
        if inputs["persist-credentials"] != "false":
            out.append("checkout %d must set `persist-credentials: false`" % n)
        if inputs["sparse-checkout-cone-mode"] != "false":
            out.append("checkout %d must set `sparse-checkout-cone-mode: false`" % n)
        sparse = _key_values(block, "sparse-checkout")
        paths = sorted(_scalar(p) for p in sparse[0][1].splitlines() if p.strip()) if sparse else []
        if paths != SPARSE:
            out.append("checkout %d sparse-checkout must be exactly %s, got %s" % (n, SPARSE, paths))
    return out


def _jobs(text):
    """{job id: text of the job}."""
    out, current = {}, None
    for line in _top_block(text, "jobs") or []:
        m = re.match(r"^  ([A-Za-z0-9_-]+):\s*(?:#.*)?$", line)
        if m:
            current = m.group(1)
            out[current] = []
        elif current:
            out[current].append(line)
    return {k: "\n".join(v) for k, v in out.items()}


def check_job_limits(text):
    out = []
    jobs = _jobs(text)
    if not jobs:
        return ["no jobs"]
    for name, body in jobs.items():
        runners = [_scalar(v) for i, v in _key_values(body, "runs-on") if i == 4]
        if runners != ["ubuntu-24.04"]:
            out.append("job %s: `runs-on` must be ubuntu-24.04, got %s" % (name, runners))
        limits = [_scalar(v) for i, v in _key_values(body, "timeout-minutes") if i == 4]
        if limits != ["10"]:
            out.append("job %s: `timeout-minutes` must be 10, got %s" % (name, limits))
    return out


def check_action_pins(text):
    uses = [_scalar(v) for _i, v in _key_values(text, "uses")]
    if not uses:
        return ["no `uses:` line at all"]
    return ["%r is not pinned to a 40-hex commit SHA" % u for u in uses if not re.search(r"@[0-9a-f]{40}$", u)]


def check_no_expressions_in_run(text):
    return ["a `${{ }}` expression inside `run:`: pass it through `env:`"
            for _i, value in _key_values(text, "run") if "${{" in value]


def check_no_secrets(text):
    found = re.search(r"\bsecrets\s*(?:\.|\[|:\s*inherit)", _code(text))
    return ["the workflow uses secrets (%r)" % found.group(0)] if found else []


def check_no_label(text):
    # The raw text, comments included.
    return ["the pool label appears in the file"] if LABEL in text else []


def check_run_step(text):
    out = []
    runs = [v for _i, v in _key_values(text, "run")]
    if runs != [RUN_LINE]:
        out.append("there must be one `run:` step, exactly %r; got %s" % (RUN_LINE, runs))
    blocks = [b for b in step_blocks(text) if _key_values(b, "run")]
    env = {}
    for key, want in STEP_ENV.items():
        values = [_scalar(v) for b in blocks for _i, v in _key_values(b, key)]
        env[key] = values
        if values != [want]:
            out.append("the run step's env `%s` must be `%s`, got %s" % (key, want, values))
    return out


CHECKS = {
    "triggers": check_triggers,
    "permissions": check_permissions,
    "concurrency": check_concurrency,
    "checkouts": check_checkouts,
    "job limits": check_job_limits,
    "action pins": check_action_pins,
    "no expressions in run": check_no_expressions_in_run,
    "no secrets": check_no_secrets,
    "no label": check_no_label,
    "run step": check_run_step,
}


def all_violations(text):
    return {name: check(text) for name, check in CHECKS.items() if check(text)}


GOOD = """name: Pool watchdog

on:
  schedule:
    - cron: "*/10 * * * *"
  workflow_dispatch:

permissions:
  actions: write
  contents: read

concurrency:
  group: ci-pool-watchdog
  cancel-in-progress: false

jobs:
  rescue:
    name: Rescue runs stranded on the pool
    runs-on: ubuntu-24.04
    timeout-minutes: 10
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0
        with:
          ref: main
          persist-credentials: false
          sparse-checkout: |
            scripts/ci_pool_watchdog.py
            scripts/selfhosted/trust.py
          sparse-checkout-cone-mode: false

      - name: Cancel and re-run stranded runs
        env:
          GITHUB_TOKEN: ${{ github.token }}
          TIER: ${{ vars.SELF_HOSTED_MACOS }}
          VARS_JSON: ${{ toJSON(vars) }}
        run: python3 -I scripts/ci_pool_watchdog.py --repo "$GITHUB_REPOSITORY"
"""


def mutate(text, pattern, repl, count=1):
    """Regex-substitute and require that something changed, so a bites test is never vacuous."""
    new = re.sub(pattern, repl, text, count=count, flags=re.M)
    if new == text:
        raise AssertionError("mutation %r did not apply: the workflow's shape differs from what the policy expects" % pattern)
    return new


class WorkflowPolicyChecks:
    """Mixin: each concrete TestCase supplies `base()`, the text every test in it mutates."""

    def base(self):
        raise NotImplementedError

    def assertBites(self, check, pattern, repl, count=1):
        found = CHECKS[check](mutate(self.base(), pattern, repl, count))
        self.assertTrue(found, "%s check did not fail after %r -> %r" % (check, pattern, repl))

    def test_every_property_holds(self):
        self.assertEqual(all_violations(self.base()), {})

    def test_bites_on_another_trigger(self):
        for trigger in ("push", "pull_request", "pull_request_target", "workflow_run"):
            with self.subTest(trigger):
                self.assertBites("triggers", r"^on:[ \t]*\n", "on:\n  %s:\n" % trigger)

    def test_bites_without_one_of_the_two_triggers(self):
        self.assertBites("triggers", r"^  workflow_dispatch:.*\n", "")
        self.assertBites("triggers", r"^  schedule:.*\n", "  repository_dispatch:\n")

    def test_bites_on_another_or_a_second_cron(self):
        self.assertBites("triggers", r"^(\s*- cron:).*$", r'\1 "*/5 * * * *"')
        self.assertBites("triggers", r"^(\s*- cron:.*)$", '\\1\n    - cron: "0 3 * * *"')

    def test_bites_when_dispatch_takes_an_input(self):
        self.assertBites("triggers", r"^  workflow_dispatch:.*$",
                         "  workflow_dispatch:\n    inputs:\n      run_id:\n        type: string")

    def test_bites_on_any_other_permissions(self):
        self.assertBites("permissions", r"^permissions:[ \t]*\n", "permissions:\n  checks: read\n")
        self.assertBites("permissions", r"^(\s*)contents: read", r"\1contents: write")
        self.assertBites("permissions", r"^(\s*)actions: write", r"\1actions: read")
        self.assertBites("permissions", r"^(    runs-on:.*)$", "\\1\n    permissions:\n      actions: write")

    def test_bites_when_concurrency_changes(self):
        self.assertBites("concurrency", r"^(  group:).*$", r"\1 ci-${{ github.run_id }}")
        self.assertBites("concurrency", r"^(  cancel-in-progress:).*$", r"\1 true")
        self.assertBites("concurrency", r"^concurrency:[ \t]*$", "x-concurrency:")

    def test_bites_when_the_checkout_is_not_literally_main_without_credentials(self):
        self.assertBites("checkouts", r"^(\s*ref:).*$", r"\1 ${{ github.ref }}")
        self.assertBites("checkouts", r"^\s*ref:.*\n", "")
        self.assertBites("checkouts", r"^(\s*persist-credentials:).*$", r"\1 true")
        self.assertBites("checkouts", r"^\s*persist-credentials:.*\n", "")

    def test_bites_when_the_sparse_checkout_is_not_exactly_the_two_files(self):
        self.assertBites("checkouts", r"^\s+scripts/selfhosted/trust\.py[ \t]*\n", "")
        self.assertBites("checkouts", r"^(\s+)(scripts/selfhosted/trust\.py)[ \t]*$", r"\1\2\n\1macOS")
        self.assertBites("checkouts", r"^(\s+)scripts/selfhosted/trust\.py[ \t]*$", r"\1scripts")
        self.assertBites("checkouts", r"^(\s*sparse-checkout-cone-mode:).*$", r"\1 true")
        self.assertBites("checkouts", r"^\s*sparse-checkout-cone-mode:.*\n", "")

    def test_bites_on_another_runner_or_time_limit(self):
        self.assertBites("job limits", r"^(    runs-on:).*$", r"\1 ubuntu-latest")
        self.assertBites("job limits", r"^(    timeout-minutes:).*$", r"\1 30")
        self.assertBites("job limits", r"^    timeout-minutes:.*\n", "")

    def test_bites_on_an_unpinned_action(self):
        self.assertBites("action pins", r"actions/checkout@[0-9a-f]{40}", "actions/checkout@v4")

    def test_bites_on_an_expression_in_run(self):
        self.assertBites("no expressions in run", r'"\$GITHUB_REPOSITORY"', '"${{ github.repository }}"')

    def test_bites_on_a_secret(self):
        self.assertBites("no secrets", r"\$\{\{ github\.token \}\}", "${{ secrets.ADMIN_TOKEN }}")

    def test_bites_on_the_label_even_in_a_comment(self):
        self.assertBites("no label", r"\A", "# rescues jobs waiting on %s\n" % LABEL)

    def test_bites_when_the_run_line_changes(self):
        self.assertBites("run step", r"python3 -I ", "python3 ")
        self.assertBites("run step", r'(--repo "\$GITHUB_REPOSITORY")', r"\1 --dry-run")

    def test_bites_when_the_step_env_changes(self):
        for key in STEP_ENV:
            with self.subTest(key):
                self.assertBites("run step", r"^(\s*%s:).*$" % key, r"\1 x")
                self.assertBites("run step", r"^\s*%s:.*\n" % key, "")


class SyntheticWorkflowPolicyTests(WorkflowPolicyChecks, unittest.TestCase):
    def base(self):
        return GOOD


class RealWorkflowPolicyTests(WorkflowPolicyChecks, unittest.TestCase):
    def base(self):
        if not WORKFLOW.is_file():
            raise AssertionError("%s does not exist" % WORKFLOW)
        return WORKFLOW.read_text()


# ---------------------------------------------------------------------------
# Never skips
# ---------------------------------------------------------------------------

class SuiteNeverSkipsTests(unittest.TestCase):
    def test_this_module_defines_no_skip_decorator_or_skipTest_call(self):
        with open(__file__, "r", encoding="utf-8") as f:
            tree = ast.parse(f.read())
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                for dec in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(dec).lower(), "%s carries a skip-shaped decorator" % node.name)
            if isinstance(node, ast.Call):
                name = getattr(node.func, "attr", None) or getattr(node.func, "id", None)
                self.assertNotEqual(name, "skipTest", "a skipTest(...) call was found in this module")


if __name__ == "__main__":
    unittest.main()
