"""The unverified-`main` issue (`scripts/ci_main_unverified.py`, `.github/workflows/ci-main-unverified.yml`).

A `main` whose runs never start or never finish fails nothing, so the red-main issue stays silent. This
check reads the run history: once the oldest merge that no green run includes is 8 hours old, one issue
is open; once nothing is that old, it is closed. `main()` runs against a fake API that records every
write, with `now` passed in. The workflow holds `issues: write`, so it is checked as text with a "bites"
mutation per property, on a synthetic good workflow and on the real file.

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_main_unverified.py' -v
"""

import contextlib
import io
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import urllib.error
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest import mock
from urllib.parse import parse_qs, urlsplit

import test_ci_main_runs as mrt
import test_ci_scheduled_full as wf
from test_ci_main_alert import closed, comments, created, issue, under
from test_ci_main_runs import REPO, ROOT, RunsApi, full, run, sha

WORKFLOW = ROOT / ".github" / "workflows" / "ci-main-unverified.yml"
TITLE = "main has had no green run for 8 hours (macOS checks unverified)"
RED_MAIN_TITLE = "PR checks failing on main (push runs)"
NOW = datetime(2026, 12, 27, 20, 0, tzinfo=timezone.utc)
COMMAND = "gh workflow run ci-scheduled-full.yml -f force=true"
SCRIPTS = [
    "scripts/ci_main_unverified.py",
    "scripts/ci_main_alert.py",
    "scripts/ci_main_runs.py",
    "scripts/ci_rerun_lost_runners.py",
]


def commit_sha(n):
    """A head whose short form is distinct too (`sha(n)` starts with zeros)."""
    return sha(n)[::-1]


def iso(hours_ago, now=NOW):
    return (now - timedelta(hours=hours_ago)).strftime("%Y-%m-%dT%H:%M:%SZ")


def push(run_id, hours_ago, conclusion="success", now=NOW, **kw):
    kw.setdefault("head_sha", commit_sha(run_id))
    return run(run_id, conclusion=conclusion, created_at=iso(hours_ago, now), **kw)


def cancelled(run_id, hours_ago, **kw):
    return push(run_id, hours_ago, "cancelled", **kw)


def full_run(run_id, hours_ago, conclusion="success", **kw):
    kw.setdefault("head_sha", commit_sha(run_id))
    return full(run_id, conclusion=conclusion, created_at=iso(hours_ago), **kw)


class FakeApi(RunsApi):
    """The runs list, the head of `main`, the open issues, and a record of the writes.

    The head is that of the newest push run unless given (`head`, committed `committed` hours ago)."""

    def __init__(self, runs=(), head=None, committed=None, issues=(), fail=None, refuse=()):
        super().__init__(runs)
        if head is None:
            newest = max((r for r in self.runs if r["event"] == "push"), key=lambda r: r["id"])
            self.head, self.date = newest["head_sha"], newest["created_at"]
        else:
            self.head, self.date = head, iso(committed)
        self.issues = list(issues)
        self.fail = fail
        self.refuse = list(refuse)

    def read(self, path):
        if self.fail and self.fail in path:
            raise urllib.error.HTTPError(path, 500, "server error", {}, io.BytesIO())
        parts = urlsplit(path)
        if parts.path == "/repos/%s/commits/main" % REPO:
            # The author date is old on purpose: only the committer date says when `main` got the commit.
            return {"sha": self.head, "commit": {"author": {"date": "2000-01-01T00:00:00Z"},
                                                 "committer": {"date": self.date}}}
        if parts.path == "/repos/%s/issues" % REPO:
            query = parse_qs(parts.query)
            per_page = int(query["per_page"][0])
            page = int(query.get("page", ["1"])[0])
            return list(self.issues[(page - 1) * per_page: page * per_page])
        return super().read(path)

    def write(self, method, path, body):
        if (method, path) == ("POST", "/repos/%s/issues" % REPO):
            if self.refuse:
                raise urllib.error.HTTPError(path, self.refuse.pop(0), "refused", {}, io.BytesIO())
            self.issues.append(issue(77, body["title"]))
        return {"number": 77}


def check(api, now=NOW, argv=(), env=None, repo=REPO):
    """(exit code, stdout). `ALERT_DRY_RUN` is only what `env` sets. An API error is a non-zero exit."""
    mod = mrt.load("ci_main_unverified")
    out = io.StringIO()
    with mock.patch.dict(os.environ), contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
        os.environ.pop("ALERT_DRY_RUN", None)
        os.environ.update(env or {})
        try:
            code = mod.main(["--repo", repo, *argv], api=api, now=now)
        except SystemExit as stop:
            code = stop.code if isinstance(stop.code, int) else 1
        except OSError:  # HTTPError and URLError: an uncaught one ends the process with status 1
            code = 1
    return code, out.getvalue()


def stamp(hours_ago):
    """A pattern for that moment as a UTC time."""
    t = NOW - timedelta(hours=hours_ago)
    return r"%s[T ]%s(:00)?\s?(Z|UTC|\+00:00)" % (t.strftime("%Y-%m-%d"), t.strftime("%H:%M"))


def tally(body, kind):
    """(failed, cancelled, unfinished) from the body's line about the runs of `kind`."""
    lines = [
        ln for ln in body.splitlines()
        if re.search(r"(?i)\b%s\b" % kind, ln) and re.search(r"(?i)\bcancelled\b", ln) and re.search(r"\d", ln)
    ]
    assert len(lines) == 1, "one line counts the %s runs:\n%s" % (kind, body)
    out = []
    for word in ("failed", "cancelled", "unfinished"):
        m = re.search(r"(?i)(\d+) %s\b|\b%s:? (\d+)" % (word, word), lines[0])
        out.append(int(m.group(1) or m.group(2)) if m else None)
    return tuple(out)


class Case(unittest.TestCase):
    def quiet(self, api, **kw):
        code, out = check(api, **kw)
        self.assertEqual((code, api.writes()), (0, []), out)
        self.assertTrue(out.strip(), "the state is printed")

    def opens(self, api, **kw):
        """Exactly one write, the new issue; returns its body."""
        code, out = check(api, **kw)
        self.assertEqual(code, 0, out)
        self.assertEqual(len(api.writes()), 1, api.writes())
        (new,) = created(api)
        self.assertEqual(new["title"], TITLE)
        self.assertEqual(new["assignees"], [REPO.split("/")[0]])
        return new["body"]

    def assert_since(self, body, hours_ago, phrase="since"):
        lines = [ln for ln in body.splitlines() if phrase in ln.lower()]
        self.assertTrue(any(re.search(stamp(hours_ago), ln) for ln in lines),
                        "no %r line with %s:\n%s" % (phrase, iso(hours_ago), body))

    def assert_verified_at(self, body, green_sha, head_sha):
        self.assertIn("https://github.com/o/r/compare/%s...%s" % (green_sha, head_sha), body)


class StarvedMainTests(Case):
    def outage(self):
        """A green run, then merges whose runs were all cancelled on attempt 1; the oldest is 8 hours old."""
        return FakeApi([push(100, 12), cancelled(101, 8), cancelled(102, 7), cancelled(103, 1)])

    def test_mas1_one_issue_opens_once_the_oldest_unverified_merge_is_8_hours_old(self):
        body = self.opens(self.outage())
        self.assert_since(body, 8)

    def test_mas1_nothing_is_written_one_minute_earlier(self):
        self.quiet(self.outage(), now=NOW - timedelta(minutes=1))

    def test_mas2_newer_push_runs_do_not_reset_the_clock(self):
        runs = [push(100, 30)] + [cancelled(101 + i, 20 - i) for i in range(20)]
        self.assert_since(self.opens(FakeApi(runs)), 20)

    def test_mas2_only_a_green_run_resets_the_clock(self):
        runs = [push(100, 30), cancelled(101, 20), push(102, 3), cancelled(103, 2), cancelled(104, 1)]
        self.quiet(FakeApi(runs))

    def test_mas2_a_green_run_more_than_100_runs_back_is_still_the_last_verified_one(self):
        runs = [push(100, 20)] + [cancelled(101 + i, 19 - i * 0.125) for i in range(120)]
        api = FakeApi(runs)
        body = self.opens(api)
        self.assert_verified_at(body, commit_sha(100), api.head)
        self.assert_since(body, 19)

    def test_it_uses_the_current_time_when_none_is_given(self):
        now = datetime.now(timezone.utc)
        for hours_ago, issues in ((10, 1), (1, 0)):
            with self.subTest(hours_ago=hours_ago):
                api = FakeApi([push(100, 30, now=now), cancelled(101, hours_ago, now=now)])
                code, out = check(api, now=None)
                self.assertEqual((code, len(created(api))), (0, issues), out)


class WhatCountsAsVerifiedTests(Case):
    def test_mas3_a_green_push_run_or_a_green_scheduled_full_run_verifies(self):
        merged = commit_sha(101)
        for name, green in (("push", push(102, 2, head_sha=merged)), ("full", full_run(102, 2, head_sha=merged))):
            with self.subTest(name):
                self.quiet(FakeApi([push(100, 30), cancelled(101, 10), green], head=merged, committed=10))

    def test_mas3_the_newest_green_run_wins_whichever_kind_it_is(self):
        for name, older, newer in (("full is newer", push, full_run), ("push is newer", full_run, push)):
            with self.subTest(name):
                api = FakeApi([older(100, 40), cancelled(101, 30), newer(102, 20), cancelled(103, 9)])
                body = self.opens(api)
                self.assert_verified_at(body, commit_sha(102), commit_sha(103))
                self.assert_since(body, 9)

    def test_mas3_newest_means_created_last_not_finished_last(self):
        slow = full_run(100, 20, updated_at=iso(1))
        quick = push(101, 10, updated_at=iso(9.5))
        body = self.opens(FakeApi([slow, quick, cancelled(102, 9)]))
        self.assert_verified_at(body, commit_sha(101), commit_sha(102))

    def test_mas3_no_other_run_verifies(self):
        merged = commit_sha(101)
        rows = {
            "a failed push run": push(102, 2, "failure", head_sha=merged),
            "a failed full run": full_run(102, 2, "failure", head_sha=merged),
            "an unfinished full run": full_run(102, 2, head_sha=merged, status="in_progress"),
            "a person's dispatch": full_run(102, 2, head_sha=merged, actor="thehammer"),
            "a pull request run": push(102, 2, head_sha=merged, event="pull_request"),
        }
        for name, other in rows.items():
            with self.subTest(name):
                runs = [push(100, 30), cancelled(101, 10), other]
                body = self.opens(FakeApi(runs, head=merged, committed=10))
                self.assert_verified_at(body, commit_sha(100), merged)
                self.assert_since(body, 10)

    def test_mas4_a_merge_made_while_the_green_run_was_in_progress_counts_from_its_own_run(self):
        for make in (push, full_run):
            with self.subTest(make.__name__):
                green = make(100, 20, updated_at=iso(1))
                self.quiet(FakeApi([green, cancelled(101, 7)]))
                self.assert_since(self.opens(FakeApi([green, cancelled(101, 9)])), 9)


class HeadWithoutARunTests(Case):
    """A merge with `[skip ci]` in its message has no push run."""

    HEAD = commit_sha(500)

    def test_mas5_it_counts_from_its_commit_date(self):
        api = FakeApi([push(100, 30)], head=self.HEAD, committed=9)
        body = self.opens(api)
        self.assert_since(body, 9)
        self.assert_verified_at(body, commit_sha(100), self.HEAD)
        self.quiet(FakeApi([push(100, 30)], head=self.HEAD, committed=7))

    def test_mas5_never_from_before_the_green_run_was_created(self):
        self.quiet(FakeApi([push(100, 7)], head=self.HEAD, committed=40))
        self.assert_since(self.opens(FakeApi([push(100, 9)], head=self.HEAD, committed=40)), 9)

    def test_mas5_the_commit_date_is_not_used_for_a_head_that_has_a_push_run(self):
        runs = [push(100, 30), cancelled(101, 2)]
        self.quiet(FakeApi(runs, head=commit_sha(101), committed=20))

    def test_mas5_a_head_equal_to_the_last_verified_head_is_never_overdue(self):
        verified = commit_sha(100)
        for name, runs in (
            ("nothing since", [push(100, 100)]),
            ("main was reset to it", [push(100, 100), cancelled(101, 50)]),
        ):
            with self.subTest(name):
                self.quiet(FakeApi(runs, head=verified, committed=100))


class NoGreenRunTests(Case):
    def test_mas6_it_alerts_from_the_oldest_push_run_read_and_says_so(self):
        runs = [cancelled(101, 20), push(102, 12, "failure"), cancelled(103, 1), full_run(104, 30, "failure")]
        api = FakeApi(runs)
        body = self.opens(api)
        self.assert_since(body, 20, "at least since")
        self.assertRegex(body, r"(?i)no green .*200")
        self.assertNotIn("/compare/", body)
        self.assertIn(api.head, body)

    def test_mas6_with_no_run_at_all_the_head_commit_date_counts(self):
        self.quiet(FakeApi([], head=commit_sha(500), committed=7))
        self.assert_since(self.opens(FakeApi([], head=commit_sha(500), committed=9)), 9)


class OpenIssueTests(Case):
    ISSUES = [
        issue(1, TITLE, user={"login": "mallory"}),
        issue(2, RED_MAIN_TITLE),
        issue(9, TITLE),
        issue(3, TITLE),
    ]

    def test_mas7_still_overdue_updates_the_body_of_the_lowest_issue_and_writes_nothing_else(self):
        api = FakeApi([push(100, 30), cancelled(101, 10)], issues=self.ISSUES)
        code, out = check(api)
        self.assertEqual(code, 0, out)
        ((method, path, body),) = api.writes()
        self.assertEqual((method, path, sorted(body)), ("PATCH", "/repos/o/r/issues/3", ["body"]))
        self.assert_since(body["body"], 10)

    def test_mas7_no_longer_overdue_comments_on_and_closes_every_matching_issue(self):
        rows = {
            "a green run caught up": [push(100, 30), cancelled(101, 10), push(102, 1)],
            "what is left is younger than 8 hours": [push(100, 30), cancelled(101, 2)],
        }
        for name, runs in rows.items():
            with self.subTest(name):
                green = [r for r in runs if r["conclusion"] == "success"][-1]
                api = FakeApi(runs, issues=self.ISSUES)
                code, out = check(api)
                self.assertEqual(code, 0, out)
                self.assertEqual(sorted(n for n, _ in comments(api)), [3, 9])
                self.assertEqual(sorted(closed(api)), [3, 9])
                self.assertEqual(len(api.writes()), 4, api.writes())
                for _number, text in comments(api):
                    self.assertIn(green["head_sha"][:7], text)
                    self.assertIn(green["html_url"], text)
                for method, _path, body in api.writes():
                    if method == "PATCH":
                        self.assertEqual(body, {"state": "closed", "state_reason": "completed"})

    def test_an_open_issue_is_not_closed_when_no_green_run_can_be_named(self):
        # An empty run list (GitHub sometimes returns one) is not evidence that `main` was verified.
        self.quiet(FakeApi([], head=commit_sha(500), committed=1, issues=[issue(3, TITLE)]))

    def test_mas7_another_authors_issue_is_never_touched(self):
        others = self.ISSUES[:2]
        self.opens(FakeApi([push(100, 30), cancelled(101, 10)], issues=others))
        self.quiet(FakeApi([push(100, 30)], issues=others))


class BodyTests(Case):
    def api(self):
        runs = [
            push(99, 40, "failure"),  # before the green run: not counted
            push(100, 30),
            cancelled(101, 20), cancelled(102, 18), cancelled(103, 16),
            push(104, 14, "failure"), push(105, 12, "failure"),
            full_run(106, 11, "failure"),
            full_run(107, 10, "cancelled"), full_run(108, 9, "cancelled"),
            full_run(109, 8, "cancelled"), full_run(110, 7, "cancelled"),
            full_run(111, 6, status="queued"), full_run(112, 5, status="in_progress"),
            push(113, 1, status="in_progress"),
        ]
        return FakeApi(runs)

    def test_mas8_the_body_says_what_was_last_verified_and_what_is_not(self):
        body = self.opens(self.api())
        green, head = commit_sha(100), commit_sha(113)
        for expected in (green, "https://github.com/o/r/actions/runs/100", head, COMMAND):
            with self.subTest(expected):
                self.assertIn(expected, body)
        self.assertRegex(body, stamp(30))
        self.assert_since(body, 20)
        self.assert_verified_at(body, green, head)

    def test_mas8_the_runs_since_then_are_counted_by_kind(self):
        body = self.opens(self.api())
        self.assertEqual(tally(body, "push"), (2, 3, 1), body)
        self.assertEqual(tally(body, "full"), (1, 4, 2), body)

    def test_mas8_the_body_says_what_to_check_and_cannot_notify_anyone(self):
        body = self.opens(self.api())
        for pattern in (r"(?i)stuck", r"(?i)macos runner", r"red-main", r"(?i)closes"):
            with self.subTest(pattern):
                self.assertRegex(body, pattern)
        self.assertNotIn("@", body)


class DryRunAndErrorTests(Case):
    STATES = (
        ("would open", [push(100, 30), cancelled(101, 10)], []),
        ("would update", [push(100, 30), cancelled(101, 10)], [issue(3, TITLE)]),
        ("would close", [push(100, 30)], [issue(3, TITLE)]),
    )

    def test_mas9_a_dry_run_writes_nothing(self):
        for how in ({"argv": ["--dry-run"]}, {"env": {"ALERT_DRY_RUN": "true"}}):
            for name, runs, issues in self.STATES:
                with self.subTest(name, how=how):
                    api = FakeApi(runs, issues=issues)
                    code, out = check(api, **how)
                    self.assertEqual((code, api.writes()), (0, []), out)
                    if name == "would open":
                        self.assertIn(TITLE, out)
                        self.assertIn(COMMAND, out)

    def test_mas9_an_empty_or_false_dry_run_variable_still_writes(self):
        # On a schedule or `workflow_run` event the input is empty.
        for value in ("", "false"):
            with self.subTest(value=value):
                api = FakeApi([push(100, 30), cancelled(101, 10)])
                check(api, env={"ALERT_DRY_RUN": value})
                self.assertEqual(len(created(api)), 1)

    def test_mas9_an_api_error_exits_non_zero_and_writes_nothing(self):
        reads = ("event=push", "event=workflow_dispatch", "/commits/main", "/issues?")
        for failing in reads:
            for name, runs, issues in self.STATES:
                with self.subTest(failing, state=name):
                    api = FakeApi(runs, issues=issues, fail=failing)
                    code, out = check(api)
                    self.assertNotEqual(code, 0, out)
                    self.assertEqual(api.writes(), [])

    def test_a_repo_that_is_not_plain_is_refused_before_any_call(self):
        api = FakeApi([push(100, 30)])
        code, _ = check(api, repo="o/r/../x")
        self.assertNotEqual(code, 0)
        self.assertEqual(api.calls, [])

    def test_mas12_an_owner_who_cannot_be_assigned_does_not_lose_the_issue(self):
        api = FakeApi([push(100, 30), cancelled(101, 10)], refuse=[422])
        code, out = check(api)
        self.assertEqual(code, 0, out)
        first, second = created(api)
        self.assertIn("assignees", first)
        self.assertEqual(second, {"title": TITLE, "body": first["body"]})


class SparseCheckoutTests(unittest.TestCase):
    def test_the_script_runs_with_only_the_files_the_workflow_checks_out(self):
        for path in SCRIPTS:
            self.assertTrue((ROOT / path).is_file(), path)
        with tempfile.TemporaryDirectory() as tmp:
            for path in SCRIPTS:
                shutil.copy(ROOT / path, tmp)
            done = subprocess.run(
                [sys.executable, "-I", str(Path(tmp) / "ci_main_unverified.py"), "--help"],
                capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stderr)


# ---------------------------------------------------------------------------
# ci-main-unverified.yml
# ---------------------------------------------------------------------------

CRON = "37 * * * *"
JOB_IF = (
    "github.event_name == 'schedule' || github.event_name == 'workflow_dispatch' || "
    "(github.event.workflow_run.head_branch == 'main' && "
    "(github.event.workflow_run.event == 'push' || github.event.workflow_run.event == 'workflow_dispatch'))"
)
STEP_ENV = ("GITHUB_TOKEN: ${{ github.token }}", "ALERT_DRY_RUN: ${{ inputs.dry_run }}")


def violations(text):
    text = wf.code_of(text)
    out = wf.common_violations(
        text,
        ["issues: write", "actions: read", "contents: read"],
        SCRIPTS,
        'python3 -I scripts/ci_main_unverified.py --repo "$GITHUB_REPOSITORY"',
    )
    if wf.scalar(text, "name", 0) != "CI main unverified":
        out.append("the workflow is named `CI main unverified`")
    on = wf.top_block(text, "on") or ""
    if sorted(wf.keys_at(on, 2)) != ["schedule", "workflow_dispatch", "workflow_run"]:
        out.append("the only triggers are workflow_run, schedule and workflow_dispatch")
    followed = under(on, "workflow_run", 2)
    if sorted(wf.keys_at(followed, 4)) != ["types", "workflows"]:
        out.append("workflow_run takes only workflows and types")
    if wf.scalar(followed, "workflows", 4) != "[CI]":
        out.append("it must follow `[CI]` only")
    if wf.scalar(followed, "types", 4) != "[completed]":
        out.append("types must be `[completed]`")
    found = re.findall(r"""(?m)^\s*- cron:[ \t]*["']([^"']*)["'][ \t]*$""", on)
    if found != [CRON]:
        out.append("the only cron is %r, found %r" % (CRON, found))
    manual = under(on, "workflow_dispatch", 2)
    inputs = under(manual, "inputs", 4)
    if wf.keys_at(manual, 4) != ["inputs"] or wf.keys_at(inputs, 6) != ["dry_run"]:
        out.append("the only dispatch input is `dry_run`")
    if wf.scalar(inputs, "type", 8) != "boolean" or wf.scalar(inputs, "default", 8) != "true":
        out.append("`dry_run` must be a boolean defaulting to true")
    if wf.scalar(text, "if", 4) != JOB_IF:
        out.append("the job `if:` must admit a schedule, a manual run, and push and dispatch runs of main")
    if wf.scalar(text, "timeout-minutes", 4) != "5":
        out.append("timeout-minutes must be 5")
    # A group keeps one pending run: a skipped pull request event could replace a pending check of main.
    if re.search(r"(?m)^ *concurrency:", text):
        out.append("no concurrency group")
    envs = re.findall(r"(?m)^( *)env:[ \t]*$", text)
    passed = under(text, "env", len(envs[0])) if len(envs) == 1 else ""
    if sorted(ln.strip() for ln in passed.splitlines()) != sorted(STEP_ENV):
        out.append("the step env must be exactly %r" % (STEP_ENV,))
    expressions = set(re.findall(r"\$\{\{\s*(.*?)\s*\}\}", wf.top_block(text, "jobs") or ""))
    if expressions - {"github.token", "inputs.dry_run"}:
        out.append("only the token and the dry-run switch may pass into the job: %r" % sorted(expressions))
    return out


GOOD = """name: CI main unverified
# comment
on:
  workflow_run:
    workflows: [CI]
    types: [completed]
  schedule:
    - cron: "37 * * * *"
  workflow_dispatch:
    inputs:
      dry_run:
        description: Print what would happen and write nothing
        type: boolean
        default: true

permissions:
  issues: write
  actions: read
  contents: read

jobs:
  check:
    name: Check that main is verified
    if: >-
      github.event_name == 'schedule' ||
      github.event_name == 'workflow_dispatch' ||
      (github.event.workflow_run.head_branch == 'main' &&
      (github.event.workflow_run.event == 'push' || github.event.workflow_run.event == 'workflow_dispatch'))
    # Pinned, not ubuntu-latest.
    runs-on: ubuntu-24.04
    timeout-minutes: 5
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0
        with:
          ref: main
          persist-credentials: false
          sparse-checkout: |
            scripts/ci_main_unverified.py
            scripts/ci_main_alert.py
            scripts/ci_main_runs.py
            scripts/ci_rerun_lost_runners.py
          sparse-checkout-cone-mode: false

      - name: Open, update or close the unverified-main issue
        env:
          GITHUB_TOKEN: ${{ github.token }}
          ALERT_DRY_RUN: ${{ inputs.dry_run }}
        run: python3 -I scripts/ci_main_unverified.py --repo "$GITHUB_REPOSITORY"
"""

# (name, old, new)
MUTATIONS = [
    ("it takes the CI name", "name: CI main unverified", "name: CI"),
    ("a push trigger", "on:\n", "on:\n  push:\n"),
    ("pull_request_target", "on:\n", "on:\n  pull_request_target:\n"),
    ("another workflow is followed", "workflows: [CI]", "workflows: [CI, deep-fuzz]"),
    ("requested runs too", "types: [completed]", "types: [completed, requested]"),
    ("the cron drifts", '"37 * * * *"', '"37 */6 * * *"'),
    ("the schedule is dropped", '  schedule:\n    - cron: "37 * * * *"\n', ""),
    ("a second cron", '    - cron: "37 * * * *"\n', '    - cron: "37 * * * *"\n    - cron: "1 * * * *"\n'),
    ("no manual trigger", "  workflow_dispatch:\n", "  repository_dispatch:\n"),
    ("an extra input", "      dry_run:\n", "      ref:\n        type: string\n      dry_run:\n"),
    ("dry run is not boolean", "type: boolean", "type: string"),
    ("dry run is off by default", "default: true", "default: false"),
    ("a schedule is filtered out", "github.event_name == 'schedule' ||", ""),
    ("a manual run is filtered out", "github.event_name == 'workflow_dispatch' ||", ""),
    ("any branch is admitted", "head_branch == 'main' &&", "head_branch != '' &&"),
    ("pull request runs are admitted", "event == 'workflow_dispatch'))", "event == 'pull_request'))"),
    ("contents writable", "contents: read", "contents: write"),
    ("actions writable", "actions: read", "actions: write"),
    ("an extra permission", "  contents: read\n", "  contents: read\n  checks: read\n"),
    ("a permission dropped", "  actions: read\n", ""),
    ("a job widens permissions", "    timeout-minutes: 5\n",
     "    timeout-minutes: 5\n    permissions:\n      contents: write\n"),
    ("a workflow concurrency group", "jobs:\n", "concurrency:\n  group: main\n\njobs:\n"),
    ("a job concurrency group", "    timeout-minutes: 5\n", "    timeout-minutes: 5\n    concurrency: main\n"),
    ("the runner floats", "runs-on: ubuntu-24.04", "runs-on: ubuntu-latest"),
    ("a self-hosted label", "runs-on: ubuntu-24.04", "runs-on: nostromo-macos-vm"),
    ("the timeout is removed", "    timeout-minutes: 5\n", ""),
    ("the timeout grows", "timeout-minutes: 5", "timeout-minutes: 60"),
    ("the action is unpinned", "@11d5960a326750d5838078e36cf38b85af677262", "@v4"),
    ("another ref is checked out", "ref: main", "ref: ${{ github.event.workflow_run.head_sha }}"),
    ("credentials persist", "persist-credentials: false", "persist-credentials: true"),
    ("an extra file is checked out", "            scripts/ci_main_runs.py\n",
     "            scripts/ci_main_runs.py\n            Makefile\n"),
    ("the script is not checked out", "            scripts/ci_main_unverified.py\n", ""),
    ("the alert script is not checked out", "            scripts/ci_main_alert.py\n", ""),
    ("the runs library is not checked out", "            scripts/ci_main_runs.py\n", ""),
    ("the lost-runner script is not checked out", "            scripts/ci_rerun_lost_runners.py\n", ""),
    ("cone mode", "sparse-checkout-cone-mode: false", "sparse-checkout-cone-mode: true"),
    ("an expression in run", '--repo "$GITHUB_REPOSITORY"', '--repo "${{ github.repository }}"'),
    ("another flag", '--repo "$GITHUB_REPOSITORY"', '--repo "$GITHUB_REPOSITORY" --dry-run'),
    ("a second command", "        run: python3", "        run: echo hi\n      - name: x\n        run: python3"),
    ("a secret is read", "${{ github.token }}", "${{ secrets.PAT }}"),
    ("another variable is passed", "          ALERT_DRY_RUN:",
     "          BRANCH: ${{ github.event.workflow_run.head_branch }}\n          ALERT_DRY_RUN:"),
    ("the dry-run switch is not passed", "          ALERT_DRY_RUN: ${{ inputs.dry_run }}\n", ""),
    ("dry run is hard-wired off", "ALERT_DRY_RUN: ${{ inputs.dry_run }}", "ALERT_DRY_RUN: false"),
]


class WorkflowTests(wf.BitesMixin, unittest.TestCase):
    def test_mas13_the_checks_bite_on_a_synthetic_good_workflow(self):
        self.assert_bites(GOOD, violations, MUTATIONS)

    def test_mas13_the_real_workflow_passes(self):
        self.assertEqual(violations(WORKFLOW.read_text()), [])

    def test_mas13_the_checks_bite_on_the_real_workflow(self):
        self.assert_bites(wf.code_of(WORKFLOW.read_text()), violations, MUTATIONS)


if __name__ == "__main__":
    unittest.main()
