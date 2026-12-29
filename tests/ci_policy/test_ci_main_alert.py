"""The red-`main` issue (`scripts/ci_main_alert.py`, `.github/workflows/ci-main-alert.yml`).

`main()` runs against a fake API that records every write: which finished runs open, comment on or
close an issue, and what the issue says. The workflow holds `issues: write` and runs on
`workflow_run`, so it is checked as text with a "bites" mutation per property, on a synthetic good
workflow and on the real file.

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_main_alert.py' -v
"""

import contextlib
import copy
import io
import os
import re
import unittest
import urllib.error
from unittest import mock
from urllib.parse import parse_qs, urlsplit

import test_ci_main_runs as mrt
import test_ci_scheduled_full as wf
from test_ci_main_runs import BOT, REPO, ROOT, RunsApi, full, run, sha

WORKFLOW = ROOT / ".github" / "workflows" / "ci-main-alert.yml"
PUSH_TITLE = "PR checks failing on main (push runs)"
FULL_TITLE = "PR checks failing on main (scheduled full run)"

MAC = ["macos-26"]
LIN = ["ubuntu-24.04"]
NOT_ACQUIRED = "The job was not acquired by Runner of type hosted even after multiple attempts"
EXIT2 = "Process completed with exit code 2."
# GitHub's own shape for a macOS job that hit its job-level limit: the job and often the run say `cancelled`.
JOB_LIMIT = "The job has exceeded the maximum execution time of 1h0m0s"
STEP_LIMIT = "The action 'make mac-test (shard)' has timed out after 35 minutes."
NEWER_PUSH = "Canceling since a higher priority waiting request for ci-refs/heads/main exists"
BY_PERSON = "The run was canceled by @someone."
BUNDLE = "Distributed app bundle"


def job(name, conclusion="success", labels=LIN, failed_step=None, notes=(), steps=True):
    recorded = [{"name": "Set up job", "conclusion": "success"}] if steps else []
    if failed_step:
        recorded.append({"name": failed_step, "conclusion": "failure"})
    return {"name": name, "conclusion": conclusion, "labels": list(labels), "steps": recorded,
            "notes": list(notes)}


def real_linux(name="Rust tests shard 1/4"):
    return job(name, "failure", failed_step="Test", notes=[EXIT2])


def real_mac(name="Mac tests shard 2/3"):
    return job(name, "failure", MAC, "make mac-test", [EXIT2])


def lost(name="Mac tests shard 1/3"):
    return job(name, "cancelled", MAC, notes=[NOT_ACQUIRED], steps=False)


def aggregate(name="Swift tests (Mac app)"):
    return job(name, "failure", failed_step="Verify shard results")


def failed_push(run_id=50, **kw):
    return run(run_id, conclusion=kw.pop("conclusion", "failure"), **kw)


def failed_full(run_id=60, **kw):
    return full(run_id, conclusion=kw.pop("conclusion", "failure"), **kw)


def timed_out(name=BUNDLE + " (dispatch)", labels=MAC):
    return job(name, "timed_out", labels)


def over_limit(name=BUNDLE + " (dispatch)", note=JOB_LIMIT, labels=MAC):
    return job(name, "cancelled", labels, notes=[note])


def commit(n, message=None):
    return {"sha": sha(1000 + n), "commit": {"message": message or "change number %03d\n\nlong body %03d" % (n, n)}}


class FakeApi(RunsApi):
    def __init__(self, target, jobs=(), runs=(), issues=(), commits=None, total=None, late_issues=()):
        super().__init__([target] + list(runs))
        self.target = target
        self.jobs, self.annotations = [], {}
        for i, spec in enumerate(jobs):
            spec = copy.deepcopy(spec)
            job_id = 9001 + i
            notes = spec.pop("notes")
            spec.update(id=job_id, html_url="%s/job/%d" % (target["html_url"], job_id))
            self.jobs.append(spec)
            self.annotations[job_id] = [{"message": m, "annotation_level": "failure"} for m in notes]
        self.issues = list(issues)
        # Issues another alert run opened between this run's first listing and its create.
        self.late_issues = list(late_issues)
        self.commits = [commit(1), commit(2)] if commits is None else commits
        self.total = len(self.commits) if total is None else total

    def read(self, path):
        parts = urlsplit(path)
        base = "/repos/%s" % REPO
        query = parse_qs(parts.query)
        if parts.path == "%s/actions/runs/%d" % (base, self.target["id"]):
            return copy.deepcopy(self.target)
        if parts.path == "%s/actions/runs/%d/jobs" % (base, self.target["id"]):
            return {"jobs": copy.deepcopy(self.jobs)}
        m = re.fullmatch(re.escape(base) + r"/check-runs/(\d+)/annotations", parts.path)
        if m:
            return copy.deepcopy(self.annotations.get(int(m.group(1)), []))
        if parts.path.startswith(base + "/compare/"):
            return {"commits": copy.deepcopy(self.commits), "total_commits": self.total, "ahead_by": self.total}
        if parts.path == base + "/issues":
            assert query.get("state") == ["open"], path
            per_page = int(query["per_page"][0])
            page = int(query.get("page", ["1"])[0])
            return copy.deepcopy(self.issues[(page - 1) * per_page: page * per_page])
        return super().read(path)

    def write(self, method, path, body):
        if (method, path) == ("POST", "/repos/%s/issues" % REPO):
            self.issues += [issue(77, body["title"])] + self.late_issues
        return {"number": 77}

    def compares(self):
        return [p for _m, p, _b in self.calls if "/compare/" in p]


def issue(number, title, **extra):
    extra.setdefault("user", {"login": BOT})
    return dict(number=number, title=title, state="open", **extra)


def alert(api, dry=False, env=None, flags=(), run_id=None, err=None):
    """(exit code, stdout). `ALERT_*` variables are only those in `env`; stderr goes to `err`."""
    argv = ["--repo", REPO, "--run-id", str(api.target["id"]) if run_id is None else run_id]
    argv += (["--dry-run"] if dry else []) + list(flags)
    out, err = io.StringIO(), io.StringIO() if err is None else err
    mod = mrt.load("ci_main_alert")
    with mock.patch.dict(os.environ), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        os.environ.pop("ALERT_DRY_RUN", None)
        os.environ.pop("ALERT_REPLAY", None)
        os.environ.update(env or {})
        try:
            code = mod.main(argv, api=api)
        except SystemExit as stop:
            code = stop.code if isinstance(stop.code, int) else 1
    return code, out.getvalue()


def created(api):
    return [b for m, p, b in api.writes() if (m, p) == ("POST", "/repos/o/r/issues")]


def comments(api):
    out = []
    for m, p, b in api.writes():
        found = re.fullmatch(r"/repos/o/r/issues/(\d+)/comments", p)
        if m == "POST" and found:
            out.append((int(found.group(1)), b["body"]))
    return out


def closed(api):
    return [int(p.rsplit("/", 1)[1]) for m, p, b in api.writes() if m == "PATCH" and b["state"] == "closed"]


class AlertCase(unittest.TestCase):
    def quiet(self, api, phrase=None):
        code, out = alert(api)
        self.assertEqual((code, api.writes()), (0, []), out)
        if phrase:
            self.assertIn(phrase, out)

    def opens(self, api, title):
        """The run opens exactly one issue with `title` and writes nothing else; returns its body."""
        code, out = alert(api)
        self.assertEqual(code, 0, out)
        self.assertEqual(len(api.writes()), 1, api.writes())
        (body,) = created(api)
        self.assertEqual(body["title"], title)
        return body["body"]


class WhichRunsCountTests(AlertCase):
    def test_runs_that_are_not_main_runs_do_nothing(self):
        rows = {
            "a pull request run": failed_push(event="pull_request"),
            "a person's dispatch": failed_full(actor="thehammer"),
            "another branch": failed_push(head_branch="ci/x"),
            "a fork": failed_push(head_repository={"full_name": "someone/r"}),
            "another workflow": failed_push(path=".github/workflows/deep-fuzz.yml"),
        }
        for name, target in rows.items():
            with self.subTest(name):
                self.quiet(FakeApi(target, [real_linux()]), "not a main run")

    def test_a_run_that_did_not_fail_or_succeed_does_nothing(self):
        for conclusion in ("skipped", "neutral", "action_required"):
            for target in (failed_push(conclusion=conclusion), failed_full(conclusion=conclusion)):
                with self.subTest(conclusion, event=target["event"]):
                    self.quiet(FakeApi(target, [real_linux()], issues=[issue(3, PUSH_TITLE), issue(4, FULL_TITLE)]))

    def test_a_cancelled_run_in_which_nothing_really_failed_does_nothing(self):
        jobs = [job("Rust tests shard 1/4", "cancelled", steps=False), aggregate("Rust tests")]
        for target in (failed_push(conclusion="cancelled"), failed_full(conclusion="cancelled")):
            with self.subTest(event=target["event"]):
                self.quiet(FakeApi(target, jobs, issues=[issue(3, PUSH_TITLE), issue(4, FULL_TITLE)]),
                           "concluded cancelled")

    def test_a_stale_run_does_nothing_whether_red_or_green(self):
        for newer in ("success", "failure"):
            for conclusion in ("success", "failure"):
                with self.subTest(this=conclusion, newer=newer):
                    api = FakeApi(failed_push(50, conclusion=conclusion), [real_linux()],
                                  runs=[run(51, conclusion=newer)], issues=[issue(3, PUSH_TITLE)])
                    self.quiet(api, "stale")

    def test_newer_cancelled_unfinished_or_other_kind_runs_do_not_make_it_stale(self):
        newer = [run(51, conclusion="cancelled"), run(52, status="in_progress"), full(53),
                 run(54, event="pull_request")]
        self.opens(FakeApi(failed_push(50), [real_linux()], runs=newer), PUSH_TITLE)


class FailureKindTests(AlertCase):
    def test_a_real_failure_opens_the_issue_of_its_kind(self):
        with self.subTest("push, Linux"):
            self.opens(FakeApi(failed_push(), [real_linux()]), PUSH_TITLE)
        with self.subTest("push, macOS"):
            self.opens(FakeApi(failed_push(), [real_mac(), aggregate()]), PUSH_TITLE)
        with self.subTest("full run"):
            jobs = [real_mac("Distributed app bundle (dispatch)")]
            self.opens(FakeApi(failed_full(), jobs), FULL_TITLE)

    def test_a_linux_timeout_is_a_real_failure(self):
        self.opens(FakeApi(failed_push(), [job("Rust tests shard 1/4", "timed_out")]), PUSH_TITLE)

    def test_a_real_failure_beside_a_lost_runner_still_opens(self):
        body = self.opens(FakeApi(failed_push(), [real_linux(), lost()]), PUSH_TITLE)
        self.assertIn("Rust tests shard 1/4", body)

    def test_a_push_run_the_lost_runner_rerun_will_handle_does_nothing(self):
        api = FakeApi(failed_push(), [job("Rust tests shard 1/4"), lost(), aggregate()])
        self.quiet(api, "re-run")

    def test_infrastructure_only_failures_the_rerun_will_handle_open_nothing(self):
        rows = {
            "full run": (failed_full(), [lost("Mac tests shard 1/3 (dispatch)")]),
            "full run, mac aggregate": (
                failed_full(),
                [lost("Mac tests shard 1/3 (dispatch)"), aggregate("Swift tests (Mac app) (dispatch)")],
            ),
            "full run, advisory smoke too": (
                failed_full(),
                [lost("Mac tests shard 1/3 (dispatch)"),
                 job("Launch smoke (advisory) (dispatch)", "failure", MAC, "Smoke", [EXIT2])],
            ),
        }
        for name, (target, jobs) in rows.items():
            with self.subTest(name):
                self.quiet(FakeApi(target, jobs))

    def test_in_a_dispatch_run_every_suffixed_aggregate_follows_its_parts(self):
        for name in ("Build & Lint", "Rust tests", "Swift tests (Mac app)", "Python tooling tests"):
            with self.subTest(name):
                jobs = [lost("Mac tests shard 1/3 (dispatch)"), aggregate(name + " (dispatch)")]
                self.quiet(FakeApi(failed_full(), jobs))

    def test_an_aggregate_that_failed_although_every_part_passed_is_a_real_failure(self):
        for suffix, target, title in (("", failed_push(), PUSH_TITLE), (" (dispatch)", failed_full(), FULL_TITLE)):
            with self.subTest(title):
                name = "Swift tests (Mac app)" + suffix
                jobs = [job("Mac tests shard %d/3%s" % (n, suffix), labels=MAC) for n in (1, 2, 3)]
                body = self.opens(FakeApi(target, jobs + [aggregate(name)]), title)
                self.assertIn(name, body)


class InfraAfterRerunTests(AlertCase):
    """A lost or timed-out macOS job that the re-run will not (or no longer) handle is a failure of main."""

    def assert_line(self, body, name, *phrases):
        lines = [ln for ln in body.splitlines() if name in ln]
        self.assertTrue(any(all(p in ln for p in phrases) for ln in lines), "%r %r\n%s" % (name, phrases, body))

    def test_f1_1_a_full_run_still_timed_out_on_attempt_2_opens_the_full_run_issue(self):
        api = FakeApi(failed_full(run_attempt=2), [timed_out()])
        body = self.opens(api, FULL_TITLE)
        self.assert_line(body, BUNDLE, "timed out on a macOS runner", "not re-run")
        self.assertIn(api.jobs[0]["html_url"], body)

    def test_f1_1_a_push_run_still_timed_out_on_attempt_2_opens_the_push_issue(self):
        jobs = [job("Rust tests shard 1/4"), timed_out("Mac tests shard 3/3")]
        body = self.opens(FakeApi(failed_push(run_attempt=2), jobs), PUSH_TITLE)
        self.assert_line(body, "Mac tests shard 3/3", "timed out on a macOS runner", "not re-run")

    def test_f1_1_a_runner_lost_again_on_attempt_2_opens(self):
        body = self.opens(FakeApi(failed_push(run_attempt=2), [lost(), aggregate()]), PUSH_TITLE)
        self.assert_line(body, "Mac tests shard 1/3", "not re-run")

    def test_f1_2_a_push_run_on_attempt_1_with_only_a_lost_runner_stays_quiet(self):
        self.quiet(FakeApi(failed_push(), [lost()]), "re-run")

    def test_f1_2_a_job_cancelled_by_a_newer_push_beside_only_infra_failures_stays_quiet(self):
        rows = {
            "a macOS job": over_limit("Mac tests shard 2/3", NEWER_PUSH),
            "a Linux job": job("Rust tests shard 1/4", "cancelled", notes=[NEWER_PUSH], steps=False),
        }
        for name, superseded in rows.items():
            for attempt in (1, 2):
                with self.subTest(name, attempt=attempt):
                    jobs = [timed_out("Mac tests shard 3/3"), superseded, aggregate()]
                    self.quiet(FakeApi(failed_push(run_attempt=attempt), jobs), "newer push")

    def test_a_real_failure_beside_a_job_cancelled_by_a_newer_push_still_opens(self):
        jobs = [real_linux(), job("Rust format", "cancelled", notes=[NEWER_PUSH], steps=False)]
        self.opens(FakeApi(failed_push(), jobs), PUSH_TITLE)

    def test_f2_2_a_full_run_with_only_a_lost_runner_is_quiet_on_attempt_1_and_opens_on_attempt_2(self):
        jobs = [
            lost("Mac tests shard 1/3 (dispatch)"),
            job("Rust tests shard 1/4 (dispatch)"),
            aggregate("Swift tests (Mac app) (dispatch)"),
        ]
        with self.subTest(attempt=1):
            self.quiet(FakeApi(failed_full(), jobs), "re-run")
        with self.subTest(attempt=2):
            body = self.opens(FakeApi(failed_full(run_attempt=2), jobs), FULL_TITLE)
            self.assert_line(body, "Mac tests shard 1/3", "not re-run")


class CancelledTimeLimitTests(AlertCase):
    """A macOS job over its job-level limit reports `cancelled`, and so can the whole run."""

    KINDS = (
        ("push", failed_push, "Distributed app bundle", PUSH_TITLE),
        ("full", failed_full, BUNDLE + " (dispatch)", FULL_TITLE),
    )

    def test_a_cancelled_run_with_a_macos_job_over_its_limit_opens_on_attempt_2(self):
        for kind, make, name, title in self.KINDS:
            shapes = {
                "job limit annotation": over_limit(name),
                "step limit annotation": over_limit(name, STEP_LIMIT),
                "timed_out conclusion": timed_out(name),
            }
            for shape, spec in shapes.items():
                with self.subTest(kind, shape=shape):
                    target = make(conclusion="cancelled", run_attempt=2)
                    body = self.opens(FakeApi(target, [spec]), title)
                    self.assertTrue(
                        any(BUNDLE in ln and "not re-run" in ln for ln in body.splitlines()), body)

    def test_on_attempt_1_the_rerun_handles_it(self):
        for kind, make, name, _title in self.KINDS:
            with self.subTest(kind):
                self.quiet(FakeApi(make(conclusion="cancelled"), [over_limit(name)]), "re-run")

    def test_pmm8_a_cancelled_run_with_a_not_acquired_job_is_quiet_on_attempt_1(self):
        for target in (failed_push(conclusion="cancelled"), failed_full(conclusion="cancelled")):
            with self.subTest(event=target["event"]):
                self.quiet(FakeApi(target, [lost()]), "re-run")

    def test_pmm8_a_cancelled_run_with_a_not_acquired_job_opens_on_attempt_2(self):
        for kind, make, _name, title in self.KINDS:
            with self.subTest(kind):
                spec = lost("Mac tests shard 1/3" + (" (dispatch)" if kind == "full" else ""))
                body = self.opens(FakeApi(make(conclusion="cancelled", run_attempt=2), [spec]), title)
                self.assertTrue(
                    any("Mac tests shard 1/3" in ln and "not re-run" in ln for ln in body.splitlines()), body)

    def test_pmm8_every_infrastructure_evidence_phrase_counts_on_a_macos_job(self):
        for phrase in mrt.load("ci_rerun_lost_runners").INFRA_EVIDENCE:
            with self.subTest(phrase):
                spec = over_limit("Mac tests shard 2/3", "The runner: %s." % phrase)
                target = failed_push(conclusion="cancelled", run_attempt=2)
                self.opens(FakeApi(target, [spec]), PUSH_TITLE)

    def test_a_cancelled_macos_job_with_no_infrastructure_evidence_stays_quiet(self):
        target = failed_push(conclusion="cancelled", run_attempt=2)
        self.quiet(FakeApi(target, [over_limit("Mac tests shard 2/3", "The operation was canceled.")]), "cancelled")

    def test_a_not_acquired_linux_job_in_a_cancelled_run_stays_quiet(self):
        target = failed_push(conclusion="cancelled", run_attempt=2)
        self.quiet(FakeApi(target, [over_limit("Rust tests shard 1/4", NOT_ACQUIRED, labels=LIN)]), "cancelled")

    def test_a_not_acquired_rust_shard_stays_quiet_although_the_rust_tests_aggregate_failed(self):
        shard = over_limit("Rust tests shard 1/4", NOT_ACQUIRED, labels=LIN)
        jobs = [shard, aggregate("Rust tests"), aggregate("Build & Lint")]
        for conclusion in ("cancelled", "failure"):
            with self.subTest(conclusion):
                self.quiet(FakeApi(failed_push(conclusion=conclusion, run_attempt=2), jobs), "cancelled")

    def test_a_person_cancel_or_a_newer_push_beside_a_lost_runner_keeps_it_quiet(self):
        for name, note in (("person", BY_PERSON), ("newer push", NEWER_PUSH)):
            with self.subTest(name):
                jobs = [lost(), job("Rust tests shard 1/4", "cancelled", notes=[note], steps=False)]
                self.quiet(FakeApi(failed_push(conclusion="cancelled", run_attempt=2), jobs))

    def test_a_person_cancel_or_a_newer_push_on_any_job_keeps_it_quiet(self):
        rows = {
            "person, macOS": over_limit("Mac tests shard 2/3", BY_PERSON),
            "person, Linux": job("Rust tests shard 1/4", "cancelled", notes=[BY_PERSON], steps=False),
            "newer push, macOS": over_limit("Mac tests shard 2/3", NEWER_PUSH),
            "newer push, Linux": job("Rust tests shard 1/4", "cancelled", notes=[NEWER_PUSH], steps=False),
        }
        for name, other in rows.items():
            with self.subTest(name):
                target = failed_push(conclusion="cancelled", run_attempt=2)
                self.quiet(FakeApi(target, [over_limit("Distributed app bundle"), other]))

    def test_a_linux_job_over_its_limit_in_a_cancelled_run_stays_quiet(self):
        target = failed_push(conclusion="cancelled", run_attempt=2)
        self.quiet(FakeApi(target, [over_limit("Rust tests shard 1/4", labels=LIN)]), "cancelled")


class CancelledRunWithRealFailureTests(AlertCase):
    """MAS-10: a cancel does not hide a check that had already failed."""

    KINDS = ((failed_push, PUSH_TITLE), (failed_full, FULL_TITLE))
    AGGREGATES = [aggregate("Build & Lint"), aggregate("Rust tests"), aggregate()]

    def assert_says_cancelled(self, body):
        self.assertTrue(
            any("may not have finished" in ln and re.search("(?i)cancel", ln) for ln in body.splitlines()), body)

    def test_mas10_a_real_failure_opens_the_issue_and_the_body_says_the_run_was_cancelled(self):
        by_person = job("Mac tests shard 3/3", "cancelled", MAC, notes=[BY_PERSON])
        linux_by_person = job("Python tests", "cancelled", notes=[BY_PERSON], steps=False)
        newer_push = job("Rust format", "cancelled", notes=[NEWER_PUSH], steps=False)
        rows = {
            "a Linux failure": (real_linux(), []),
            "a Linux failure, a person cancelled the macOS jobs": (real_linux(), [by_person] + self.AGGREGATES),
            "a macOS test failure": (real_mac(), [aggregate()]),
            "a macOS test failure, a person cancelled other jobs": (
                real_mac(), [by_person, linux_by_person] + self.AGGREGATES),
            "a Linux failure, a newer push cancelled other jobs": (real_linux(), [newer_push]),
        }
        for name, (failed, others) in rows.items():
            for make, title in self.KINDS:
                with self.subTest(name, title=title):
                    api = FakeApi(make(conclusion="cancelled"), [failed] + others)
                    body = self.opens(api, title)
                    self.assertIn(failed["name"], body)
                    self.assertIn(api.jobs[0]["html_url"], body)
                    for other in api.jobs[1:]:
                        if other["conclusion"] == "cancelled":
                            self.assertNotIn(other["html_url"], body)
                    self.assert_says_cancelled(body)

    def test_mas10_a_run_that_was_not_cancelled_does_not_say_it_was(self):
        body = self.opens(FakeApi(failed_push(), [real_linux()]), PUSH_TITLE)
        self.assertNotIn("may not have finished", body)

    def test_mas10_beside_a_persons_cancel_a_lost_runner_is_not_listed_as_a_failure(self):
        jobs = [real_linux(), lost(), job("Mac tests shard 3/3", "cancelled", MAC, notes=[BY_PERSON])]
        api = FakeApi(failed_push(conclusion="cancelled"), jobs)
        body = self.opens(api, PUSH_TITLE)
        self.assertIn(api.jobs[0]["html_url"], body)
        self.assertNotIn(api.jobs[1]["html_url"], body)

    def test_without_a_persons_cancel_a_lost_runner_beside_a_real_failure_is_listed(self):
        api = FakeApi(failed_push(conclusion="cancelled"), [real_linux(), lost()])
        body = self.opens(api, PUSH_TITLE)
        self.assertIn(api.jobs[1]["html_url"], body)

    def test_a_failed_job_a_person_cancelled_is_not_a_failure(self):
        for labels in (MAC, LIN):
            stopped = job("Mac tests shard 2/3", "failure", labels, "make mac-test", [BY_PERSON])
            for conclusion in ("failure", "cancelled"):
                with self.subTest("alone", labels=labels, conclusion=conclusion):
                    self.quiet(FakeApi(failed_push(conclusion=conclusion), [stopped]))
                with self.subTest("beside a real failure", labels=labels, conclusion=conclusion):
                    api = FakeApi(failed_push(conclusion=conclusion), [real_linux(), stopped])
                    body = self.opens(api, PUSH_TITLE)
                    self.assertIn(api.jobs[0]["html_url"], body)
                    self.assertNotIn(api.jobs[1]["html_url"], body)

    def test_a_stale_cancelled_run_with_a_real_failure_stays_quiet(self):
        api = FakeApi(failed_push(50, conclusion="cancelled"), [real_linux()], runs=[run(51)])
        self.quiet(api, "stale")


class PersonCancelledTests(AlertCase):
    """MAS-11: a person's cancel is not a failure of `main`."""

    LINE = "concluded cancelled, not by a lost macOS job: nothing to do"

    def test_mas11_linux_passed_the_person_cancelled_the_macos_jobs_and_the_aggregates_failed(self):
        # The shape of run 52441751729.
        jobs = [
            job("Rust format"),
            job("Rust tests shard 1/4"),
            job("Mac tests shard 1/3", "cancelled", MAC, notes=[BY_PERSON]),
            job("Mac tests shard 2/3", "cancelled", MAC, notes=[BY_PERSON]),
            job("Distributed app bundle", "cancelled", MAC, notes=[BY_PERSON], steps=False),
            aggregate("Build & Lint"),
            aggregate("Rust tests"),
            aggregate("Swift tests (Mac app)"),
        ]
        for make in (failed_push, failed_full):
            for attempt in (1, 2):
                target = make(conclusion="cancelled", run_attempt=attempt)
                with self.subTest(event=target["event"], attempt=attempt):
                    self.quiet(FakeApi(target, jobs), self.LINE)

    def test_mas11_failed_aggregates_alone_in_a_cancelled_run_stay_quiet(self):
        # Parts that never started report `skipped`, so no part is left to explain the aggregate.
        jobs = [job("Mac tests shard 1/3", "skipped", MAC, steps=False), aggregate(), aggregate("Build & Lint")]
        self.quiet(FakeApi(failed_push(conclusion="cancelled"), jobs), self.LINE)

    def test_mas11_only_lost_or_cancelled_jobs_stay_quiet(self):
        by_person = job("Mac tests shard 3/3", "cancelled", MAC, notes=[BY_PERSON])
        rows = {
            "a lost runner": lost(),
            "a job over its limit": over_limit(),
            "a timed-out job": timed_out("Mac tests shard 2/3"),
        }
        for name, spec in rows.items():
            with self.subTest(name):
                jobs = [spec, by_person, aggregate()]
                self.quiet(FakeApi(failed_push(conclusion="cancelled", run_attempt=2), jobs), self.LINE)


def refusal(status):
    return urllib.error.HTTPError("https://api.github.com/repos/o/r/issues", status, "refused", {}, io.BytesIO())


class RefusingApi(FakeApi):
    """Each new-issue request raises the next of `errors`, then succeeds."""

    def __init__(self, errors):
        super().__init__(failed_push(), [real_linux()])
        self.errors = list(errors)

    def write(self, method, path, body):
        if (method, path) == ("POST", "/repos/%s/issues" % REPO) and self.errors:
            raise self.errors.pop(0)
        return super().write(method, path, body)


class AssigneeRefusedTests(AlertCase):
    """MAS-12: an assignee GitHub refuses must not lose the alert."""

    def test_mas12_a_4xx_is_posted_once_more_without_assignees(self):
        for status in (403, 422):
            with self.subTest(status):
                api = RefusingApi([refusal(status)])
                err = io.StringIO()
                code, out = alert(api, err=err)
                self.assertEqual(code, 0, out)
                first, second = created(api)
                self.assertIn("assignees", first)
                self.assertEqual(second, {"title": first["title"], "body": first["body"]})
                self.assertTrue(err.getvalue().strip(), "the reason is printed")

    def test_mas12_a_5xx_or_a_timeout_is_not_retried(self):
        for error in (refusal(500), refusal(502), TimeoutError("timed out"), urllib.error.URLError("reset")):
            with self.subTest(error=str(error)):
                api = RefusingApi([error])
                with self.assertRaises(type(error)):
                    alert(api)
                self.assertEqual(len(created(api)), 1)

    def test_mas12_a_second_failure_propagates(self):
        for second in (422, 500):
            with self.subTest(second):
                api = RefusingApi([refusal(422), refusal(second)])
                with self.assertRaises(urllib.error.HTTPError):
                    alert(api)
                self.assertEqual(len(created(api)), 2)


class IssueAuthorTests(AlertCase):
    """F3-1: only the workflow's own issues are touched."""

    def others(self):
        return [
            issue(3, PUSH_TITLE, user={"login": "mallory"}),
            issue(4, PUSH_TITLE, user=None),
        ]

    def test_f3_1_a_red_run_never_comments_on_another_authors_issue_and_opens_its_own(self):
        self.opens(FakeApi(failed_push(), [real_linux()], issues=self.others()), PUSH_TITLE)

    def test_f3_1_a_green_run_closes_nothing_of_another_author(self):
        self.quiet(FakeApi(failed_push(conclusion="success"), issues=self.others()))

    def test_f3_1_open_issues_returns_the_bots_matching_issues_of_every_page_in_order(self):
        mod = mrt.load("ci_main_alert")
        self.assertEqual(mod.ISSUE_AUTHOR, BOT)
        issues = (
            [issue(9, PUSH_TITLE), issue(2, PUSH_TITLE, user={"login": "mallory"}),
             issue(1, PUSH_TITLE, pull_request={}), issue(5, FULL_TITLE)]
            + [issue(100 + i, "unrelated %d" % i) for i in range(96)]
            + [issue(3, PUSH_TITLE)]
        )
        api = FakeApi(failed_push(), issues=issues)
        self.assertEqual(mod.open_issues(api, "/repos/o/r", PUSH_TITLE), [3, 9])


class DuplicateIssueTests(AlertCase):
    """F4-1: two alert runs can each create an issue; the lowest number is kept."""

    def test_keep_and_close(self):
        keep_and_close = mrt.load("ci_main_alert").keep_and_close
        for own, numbers, expected in (
            (77, [77], (77, None)),
            (77, [], (77, None)),
            (77, [3, 77], (3, 77)),
            (77, [3, 5], (3, 77)),
            (7, [7, 90], (7, None)),
            (7, [90], (7, None)),
        ):
            with self.subTest(own=own, numbers=numbers):
                self.assertEqual(tuple(keep_and_close(own, numbers)), expected)

    def test_f4_1_a_red_run_comments_on_the_lowest_matching_issue_only(self):
        api = FakeApi(failed_push(), [real_linux()], issues=[issue(9, PUSH_TITLE), issue(3, PUSH_TITLE)])
        alert(api)
        self.assertEqual([n for n, _ in comments(api)], [3])
        self.assertEqual(len(api.writes()), 1)

    def test_f4_1_when_an_older_issue_appears_after_the_create_its_own_issue_is_closed_as_a_duplicate(self):
        api = FakeApi(failed_push(), [real_linux()], late_issues=[issue(3, PUSH_TITLE)])
        code, out = alert(api)
        self.assertEqual(code, 0, out)
        (new,) = created(api)
        posted = dict(comments(api))
        self.assertEqual(sorted(posted), [3, 77])
        self.assertEqual(posted[3], new["body"])
        self.assertIn("Duplicate of #3", posted[77])
        self.assertEqual(closed(api), [77])
        self.assertEqual(len(api.writes()), 4, api.writes())

    def test_f4_1_a_higher_issue_appearing_after_the_create_is_left_to_its_own_run(self):
        api = FakeApi(failed_push(), [real_linux()], late_issues=[issue(90, PUSH_TITLE)])
        self.opens(api, PUSH_TITLE)

    def test_f4_1_a_green_run_comments_on_and_closes_every_matching_bot_issue(self):
        issues = [issue(9, PUSH_TITLE), issue(3, PUSH_TITLE), issue(4, FULL_TITLE),
                  issue(5, PUSH_TITLE, user={"login": "mallory"})]
        api = FakeApi(failed_push(conclusion="success"), issues=issues)
        code, out = alert(api)
        self.assertEqual(code, 0, out)
        self.assertEqual(sorted(n for n, _ in comments(api)), [3, 9])
        self.assertEqual(sorted(closed(api)), [3, 9])
        self.assertEqual(len(api.writes()), 4)


class DispatchInputTests(AlertCase):
    """F5-1: the manual `workflow_dispatch` path, which reaches the script as environment variables."""

    LIVE = {"ALERT_DRY_RUN": "false", "ALERT_REPLAY": "false"}

    def test_f5_1_a_run_that_is_not_a_main_run_is_refused_without_a_write(self):
        rows = {
            "a pull request run": failed_push(event="pull_request"),
            "a person's dispatch on main": failed_full(actor="thehammer"),
            "another workflow path": failed_push(path=".github/workflows/deep-fuzz.yml"),
            "a fork": failed_push(head_repository={"full_name": "someone/r"}),
        }
        for name, target in rows.items():
            with self.subTest(name):
                api = FakeApi(target, [real_linux()], issues=[issue(3, PUSH_TITLE)])
                code, out = alert(api, env=self.LIVE)
                self.assertEqual((code, api.writes()), (0, []), out)
                self.assertIn("not a main run", out)

    def test_f5_1_a_run_id_that_is_not_a_number_is_refused_before_any_call(self):
        for run_id in ("abc", "5;ls", ""):
            with self.subTest(run_id=run_id):
                api = FakeApi(failed_push(), [real_linux()])
                code, _ = alert(api, env=self.LIVE, run_id=run_id)
                self.assertNotEqual(code, 0)
                self.assertEqual(api.calls, [])

    def test_f5_1_alert_dry_run_true_writes_nothing_on_a_red_run(self):
        api = FakeApi(failed_push(), [real_linux()])
        code, out = alert(api, env={"ALERT_DRY_RUN": "true", "ALERT_REPLAY": "false"})
        self.assertEqual((code, api.writes()), (0, []), out)
        self.assertIn("Rust tests shard 1/4", out)

    def test_an_empty_or_false_dry_run_variable_still_writes(self):
        # On a `workflow_run` event the inputs are empty.
        for value in ("", "false"):
            with self.subTest(value=value):
                api = FakeApi(failed_push(), [real_linux()])
                alert(api, env={"ALERT_DRY_RUN": value, "ALERT_REPLAY": value})
                self.assertEqual(len(created(api)), 1)

    def test_f5_1_replay_without_dry_run_exits_non_zero_before_any_call(self):
        rows = {
            "variables": dict(env={"ALERT_REPLAY": "true", "ALERT_DRY_RUN": "false"}),
            "flag": dict(flags=["--replay"]),
        }
        for name, how in rows.items():
            with self.subTest(name):
                api = FakeApi(failed_push(), [real_linux()])
                code, _ = alert(api, **how)
                self.assertNotEqual(code, 0)
                self.assertEqual(api.calls, [])

    def test_f5_1_replay_with_dry_run_evaluates_a_stale_run(self):
        rows = {
            "variables": dict(env={"ALERT_REPLAY": "true", "ALERT_DRY_RUN": "true"}),
            "flags": dict(dry=True, flags=["--replay"]),
        }
        for name, how in rows.items():
            with self.subTest(name):
                api = FakeApi(failed_push(50), [real_linux()], runs=[run(51)])
                code, out = alert(api, **how)
                self.assertEqual((code, api.writes()), (0, []), out)
                self.assertNotIn("stale", out)
                self.assertIn("Rust tests shard 1/4", out)

    def test_replay_skips_only_the_stale_check(self):
        api = FakeApi(failed_push(event="pull_request"), [real_linux()])
        code, out = alert(api, dry=True, flags=["--replay"])
        self.assertEqual((code, api.writes()), (0, []), out)
        self.assertIn("not a main run", out)


class DedupTests(AlertCase):
    def test_a_later_failure_comments_on_the_open_issue(self):
        api = FakeApi(failed_push(), [real_linux()], issues=[issue(3, PUSH_TITLE)])
        alert(api)
        self.assertEqual(created(api), [])
        ((number, body),) = comments(api)
        self.assertEqual(number, 3)
        self.assertIn("Rust tests shard 1/4", body)
        self.assertEqual(len(api.writes()), 1)

    def test_only_an_exact_title_of_an_issue_counts(self):
        others = [
            issue(3, PUSH_TITLE, pull_request={"url": "x"}),
            issue(4, PUSH_TITLE + " again"),
            issue(5, FULL_TITLE),
            issue(6, PUSH_TITLE.lower()),
        ]
        self.opens(FakeApi(failed_push(), [real_linux()], issues=others), PUSH_TITLE)

    def test_an_issue_on_the_second_page_is_found(self):
        issues = [issue(100 + i, "unrelated %d" % i) for i in range(100)] + [issue(3, PUSH_TITLE)]
        api = FakeApi(failed_push(), [real_linux()], issues=issues)
        alert(api)
        self.assertEqual(created(api), [])
        self.assertEqual([n for n, _ in comments(api)], [3])

    def test_a_green_run_comments_and_closes_only_the_issue_of_its_kind(self):
        both = [issue(3, PUSH_TITLE), issue(4, FULL_TITLE), issue(5, PUSH_TITLE, pull_request={})]
        for target, number in ((failed_push(conclusion="success"), 3), (failed_full(conclusion="success"), 4)):
            with self.subTest(number):
                api = FakeApi(target, issues=both)
                code, out = alert(api)
                self.assertEqual(code, 0, out)
                ((commented, body),) = comments(api)
                self.assertEqual((commented, closed(api)), (number, [number]))
                self.assertEqual(len(api.writes()), 2)
                self.assertIn("Green again at", body)
                self.assertIn(target["head_sha"][:7], body)
                self.assertIn(target["html_url"], body)

    def test_a_green_run_with_no_open_issue_writes_nothing(self):
        self.quiet(FakeApi(failed_push(conclusion="success"), issues=[issue(4, FULL_TITLE)]))


class BodyTests(AlertCase):
    GREEN = sha(40)

    def api(self, **kw):
        kw.setdefault("runs", [run(40), run(45, conclusion="failure"), run(46, conclusion="cancelled"), full(47)])
        jobs = [real_linux(), real_mac(), aggregate(), job("Rust format")]
        return FakeApi(failed_push(50), jobs, **kw)

    def test_the_body_names_each_failing_check_with_its_job_url(self):
        api = self.api()
        body = self.opens(api, PUSH_TITLE)
        for j in api.jobs[:3]:
            self.assertIn(j["name"], body)
            self.assertIn(j["html_url"], body)
        self.assertNotIn(api.jobs[3]["html_url"], body)
        self.assertIn("follows its parts", body)

    def test_the_body_gives_the_run_the_range_and_how_to_reproduce(self):
        api = self.api()
        body = self.opens(api, PUSH_TITLE)
        head = api.target["head_sha"]
        for expected in (
            api.target["html_url"],
            head,
            self.GREEN[:7],
            "https://github.com/o/r/actions/runs/40",
            "https://github.com/o/r/compare/%s...%s" % (self.GREEN, head),
            "change number 001",
            "change number 002",
            "gh run view 50 --log-failed",
            "make ci-remote",
        ):
            with self.subTest(expected):
                self.assertIn(expected, body)
        self.assertNotIn("long body", body, "only commit subjects are listed")
        (path,) = api.compares()
        self.assertEqual(urlsplit(path).path, "/repos/o/r/compare/%s...%s" % (self.GREEN, head))
        self.assertFalse(any(ord(c) >= 0x2600 for c in body), "plain text, no emoji")

    def test_the_full_run_range_starts_at_the_last_green_full_run(self):
        api = FakeApi(failed_full(60), [real_linux("Rust tests shard 1/4 (dispatch)")], runs=[full(40), run(55)])
        body = self.opens(api, FULL_TITLE)
        self.assertIn("compare/%s...%s" % (sha(40), sha(60)), body)

    def test_with_no_green_run_of_the_kind_the_body_says_so_and_compares_nothing(self):
        for target, other, title, phrase in (
            (failed_push(50), full(40), PUSH_TITLE, "no green push run in the last 100"),
            (failed_full(60), run(40), FULL_TITLE, "no green scheduled full run in the last 100"),
        ):
            with self.subTest(phrase):
                api = FakeApi(target, [real_linux()], runs=[other])
                body = self.opens(api, title)
                self.assertIn(phrase, body)
                self.assertEqual(api.compares(), [])

    def test_at_most_30_commit_subjects_then_a_count_of_the_rest(self):
        api = self.api(commits=[commit(n) for n in range(1, 36)])
        body = self.opens(api, PUSH_TITLE)
        self.assertEqual(len(set(re.findall(r"change number \d{3}", body))), 30)
        self.assertIn("and 5 more", body)

    def test_exactly_30_commits_are_all_listed_with_no_remainder(self):
        body = self.opens(self.api(commits=[commit(n) for n in range(1, 31)]), PUSH_TITLE)
        self.assertEqual(len(set(re.findall(r"change number \d{3}", body))), 30)
        self.assertNotRegex(body, r"and \d+ more")

    def test_the_remainder_counts_commits_the_api_did_not_send(self):
        body = self.opens(self.api(commits=[commit(n) for n in range(1, 251)], total=400), PUSH_TITLE)
        self.assertIn("and 370 more", body)

    def test_a_long_subject_is_cut_but_keeps_its_pull_request_number(self):
        long = "x" * 200
        body = self.opens(self.api(commits=[commit(1, long + " (#929)"), commit(2, long)]), PUSH_TITLE)
        subjects = re.findall(r"`(x[^`]*)`", body)
        self.assertEqual([len(s) for s in subjects], [120, 120])
        self.assertTrue(subjects[0].endswith(" (#929)"), subjects[0])
        self.assertEqual(subjects[1], "x" * 120)

    def test_commit_subjects_cannot_notify_anyone_or_link_issues(self):
        messages = [
            "fix for @octocat closes #1",
            "a` @evil-one `b",
            "``` @evil-two #2",
        ]
        body = self.opens(self.api(commits=[commit(n, m) for n, m in enumerate(messages)]), PUSH_TITLE)
        for needle in ("@octocat", "@evil-one", "@evil-two", "closes #1", "#2"):
            with self.subTest(needle):
                lines = [ln for ln in body.splitlines() if needle in ln]
                self.assertTrue(lines, "the subject is shown")
                for line in lines:
                    self.assertEqual(line.count("`") % 2, 0, line)
                    self.assertNotIn(needle, re.sub(r"`[^`]*`", "", line), line)


class AssigneeAndUndoTests(AlertCase):
    KINDS = (("push", failed_push, PUSH_TITLE), ("full", failed_full, FULL_TITLE))

    def test_pmm9_a_created_issue_is_assigned_to_the_repository_owner(self):
        for kind, make, _title in self.KINDS:
            with self.subTest(kind):
                api = FakeApi(make(), [real_linux()])
                alert(api)
                (body,) = created(api)
                self.assertEqual(body.get("assignees"), [REPO.split("/")[0]])

    def test_the_body_says_how_to_undo_the_change(self):
        for kind, make, title in self.KINDS:
            with self.subTest(kind):
                body = self.opens(FakeApi(make(), [real_linux()]), title)
                lines = [ln for ln in body.splitlines() if "gh pr revert <PR number>" in ln]
                self.assertEqual(len(lines), 1, body)
                for phrase in ("merge", "no macOS runner", "closes this issue"):
                    self.assertIn(phrase, lines[0])


class DryRunAndArgumentTests(AlertCase):
    def test_a_dry_run_prints_the_title_and_body_and_writes_nothing(self):
        api = FakeApi(failed_push(), [real_linux()])
        code, out = alert(api, dry=True)
        self.assertEqual((code, api.writes()), (0, []))
        for expected in (PUSH_TITLE, "Rust tests shard 1/4", api.target["html_url"]):
            self.assertIn(expected, out)

    def test_a_dry_run_neither_comments_nor_closes(self):
        for target, jobs in ((failed_push(), [real_linux()]), (failed_push(conclusion="success"), [])):
            with self.subTest(target["conclusion"]):
                api = FakeApi(target, jobs, issues=[issue(3, PUSH_TITLE)])
                code, _ = alert(api, dry=True)
                self.assertEqual((code, api.writes()), (0, []))

    def test_the_titles(self):
        self.assertEqual(mrt.load("ci_main_alert").TITLES, {"push": PUSH_TITLE, "full": FULL_TITLE})

    def test_a_run_id_or_repo_that_is_not_plain_is_refused_before_any_call(self):
        mod = mrt.load("ci_main_alert")
        for argv in (
            ["--repo", "o/r", "--run-id", "5;ls"],
            ["--repo", "o/r", "--run-id=-5"],
            ["--repo", "o/r/../x", "--run-id", "5"],
            ["--repo", "o r", "--run-id", "5"],
        ):
            with self.subTest(argv=argv):
                api = RunsApi()
                with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as caught:
                    mod.main(argv, api=api)
                self.assertNotEqual(caught.exception.code, 0)
                self.assertEqual(api.calls, [])


# ---------------------------------------------------------------------------
# ci-main-alert.yml
# ---------------------------------------------------------------------------

GROUP = "ci-main-alert-${{ github.event.workflow_run.id || inputs.run_id }}"
JOB_IF = (
    "github.event_name == 'workflow_dispatch' || (github.event.workflow_run.head_branch == 'main' && "
    "(github.event.workflow_run.event == 'push' || github.event.workflow_run.event == 'workflow_dispatch'))"
)
INPUTS = {
    "run_id": {"type": "string", "required": "true"},
    "dry_run": {"type": "boolean", "default": "true"},
    "replay": {"type": "boolean", "default": "false"},
}
STEP_ENV = (
    "GITHUB_TOKEN: ${{ github.token }}",
    "RUN_ID: ${{ github.event.workflow_run.id || inputs.run_id }}",
    "ALERT_DRY_RUN: ${{ inputs.dry_run }}",
    "ALERT_REPLAY: ${{ inputs.replay }}",
)
EXPRESSIONS = {"github.token", "github.event.workflow_run.id || inputs.run_id", "inputs.dry_run", "inputs.replay"}


def under(block, key, indent):
    """The lines nested under `key:` at `indent`."""
    m = re.search(r"(?m)^ {%d}%s:[ \t]*$\n?" % (indent, re.escape(key)), block)
    if m is None:
        return ""
    out = []
    for line in block[m.end():].splitlines():
        if len(line) - len(line.lstrip(" ")) <= indent:
            break
        out.append(line)
    return "\n".join(out)


def violations(text):
    text = wf.code_of(text)
    out = wf.common_violations(
        text,
        ["issues: write", "actions: read", "checks: read", "contents: read"],
        ["scripts/ci_main_alert.py", "scripts/ci_main_runs.py", "scripts/ci_rerun_lost_runners.py"],
        'python3 -I scripts/ci_main_alert.py --repo "$GITHUB_REPOSITORY" --run-id "$RUN_ID"',
    )
    on = wf.top_block(text, "on") or ""
    if sorted(wf.keys_at(on, 2)) != ["workflow_dispatch", "workflow_run"]:
        out.append("the only triggers are workflow_run and workflow_dispatch")
    followed = under(on, "workflow_run", 2)
    if sorted(wf.keys_at(followed, 4)) != ["types", "workflows"]:
        out.append("workflow_run takes only workflows and types")
    if wf.scalar(followed, "workflows", 4) != "[CI]":
        out.append("it must follow `[CI]` only")
    if wf.scalar(followed, "types", 4) != "[completed]":
        out.append("types must be `[completed]`")
    manual = under(on, "workflow_dispatch", 2)
    inputs = under(manual, "inputs", 4)
    if wf.keys_at(manual, 4) != ["inputs"] or sorted(wf.keys_at(inputs, 6)) != sorted(INPUTS):
        out.append("workflow_dispatch takes exactly the inputs %s" % sorted(INPUTS))
    for name, wanted in INPUTS.items():
        body = under(inputs, name, 6)
        for key, value in wanted.items():
            if wf.scalar(body, key, 8) != value:
                out.append("input %s must have `%s: %s`" % (name, key, value))
    concurrency = wf.top_block(text, "concurrency") or ""
    if wf.scalar(concurrency, "group", 2) != GROUP:
        out.append("the concurrency group must be one per followed run")
    if wf.scalar(concurrency, "cancel-in-progress", 2) != "false":
        out.append("cancel-in-progress must be false")
    if wf.scalar(text, "if", 4) != JOB_IF:
        out.append("the job `if:` must admit a manual run, and push and dispatch runs of main")
    expressions = set(re.findall(r"\$\{\{\s*(.*?)\s*\}\}", wf.top_block(text, "jobs") or ""))
    if expressions - EXPRESSIONS:
        out.append("only the token, run id and the two switches may pass into the job: %r" % sorted(expressions))
    for line in STEP_ENV:
        if not re.search(r"(?m)^ +%s$" % re.escape(line), text):
            out.append("the step env must have `%s`" % line)
    return out


GOOD = """name: CI main alert
# comment
on:
  workflow_run:
    workflows: [CI]
    types: [completed]
  workflow_dispatch:
    inputs:
      run_id:
        description: The CI run to evaluate
        type: string
        required: true
      dry_run:
        type: boolean
        default: true
      replay:
        type: boolean
        default: false

permissions:
  issues: write
  actions: read
  checks: read
  contents: read

concurrency:
  group: %s
  cancel-in-progress: false

jobs:
  alert:
    name: Alert on a red main
    if: >-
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
            scripts/ci_main_alert.py
            scripts/ci_main_runs.py
            scripts/ci_rerun_lost_runners.py
          sparse-checkout-cone-mode: false

      - name: Open, comment on or close the issue
        env:
          GITHUB_TOKEN: ${{ github.token }}
          RUN_ID: ${{ github.event.workflow_run.id || inputs.run_id }}
          ALERT_DRY_RUN: ${{ inputs.dry_run }}
          ALERT_REPLAY: ${{ inputs.replay }}
        run: python3 -I scripts/ci_main_alert.py --repo "$GITHUB_REPOSITORY" --run-id "$RUN_ID"
""" % GROUP

MUTATIONS = [
    ("another trigger", "on:\n", "on:\n  pull_request_target:\n"),
    ("another workflow is followed", "workflows: [CI]", "workflows: [CI, deep-fuzz]"),
    ("requested runs too", "types: [completed]", "types: [completed, requested]"),
    ("contents writable", "contents: read", "contents: write"),
    ("actions writable", "actions: read", "actions: write"),
    ("an extra permission", "  checks: read\n", "  checks: read\n  pull-requests: write\n"),
    ("a permission dropped", "  checks: read\n", ""),
    ("a job widens permissions", "    timeout-minutes: 5\n",
     "    timeout-minutes: 5\n    permissions:\n      contents: write\n"),
    ("another ref is checked out", "ref: main", "ref: ${{ github.event.workflow_run.head_sha }}"),
    ("credentials persist", "persist-credentials: false", "persist-credentials: true"),
    ("an extra file is checked out", "            scripts/ci_main_runs.py\n",
     "            scripts/ci_main_runs.py\n            Makefile\n"),
    ("cone mode", "sparse-checkout-cone-mode: false", "sparse-checkout-cone-mode: true"),
    ("the action is unpinned", "@11d5960a326750d5838078e36cf38b85af677262", "@v4"),
    ("the branch name passes in", "          RUN_ID:",
     "          BRANCH: ${{ github.event.workflow_run.head_branch }}\n          RUN_ID:"),
    ("an expression in run", '--run-id "$RUN_ID"', '--run-id "${{ github.event.workflow_run.id }}"'),
    ("a second command", "        run: python3", "        run: echo hi\n      - name: x\n        run: python3"),
    ("one group for every run", "group: ci-main-alert-${{ github.event.workflow_run.id || inputs.run_id }}",
     "group: ci-main-alert"),
    ("the group is per event", "group: ci-main-alert-${{ github.event.workflow_run.id || inputs.run_id }}",
     "group: ci-main-alert-${{ github.event.workflow_run.event }}"),
    ("manual runs share a group", "group: ci-main-alert-${{ github.event.workflow_run.id || inputs.run_id }}",
     "group: ci-main-alert-${{ github.event.workflow_run.id }}"),
    ("no manual trigger", "  workflow_dispatch:\n", "  repository_dispatch:\n"),
    ("an extra input", "      replay:\n", "      ref:\n        type: string\n      replay:\n"),
    ("the run id is optional", "required: true", "required: false"),
    ("the run id is not a string", "type: string", "type: number"),
    ("dry run is off by default", "default: true", "default: false"),
    ("replay is on by default", "default: false", "default: true"),
    ("the dry-run switch is not passed", "          ALERT_DRY_RUN: ${{ inputs.dry_run }}\n", ""),
    ("the replay switch is not passed", "          ALERT_REPLAY: ${{ inputs.replay }}\n", ""),
    ("dry run is hard-wired off", "ALERT_DRY_RUN: ${{ inputs.dry_run }}", "ALERT_DRY_RUN: false"),
    ("a manual run has no run id", "RUN_ID: ${{ github.event.workflow_run.id || inputs.run_id }}",
     "RUN_ID: ${{ github.event.workflow_run.id }}"),
    ("a manual run is filtered out", "github.event_name == 'workflow_dispatch' ||", ""),
    ("any branch is admitted", "head_branch == 'main' &&", "head_branch != '' &&"),
    ("alerts cancel each other", "cancel-in-progress: false", "cancel-in-progress: true"),
    ("the job runs for pull requests", "event == 'workflow_dispatch'))", "event == 'pull_request'))"),
    ("the runner floats", "runs-on: ubuntu-24.04", "runs-on: ubuntu-latest"),
    ("the timeout is removed", "    timeout-minutes: 5\n", ""),
    ("a secret is read", "${{ github.token }}", "${{ secrets.PAT }}"),
]


class WorkflowTests(wf.BitesMixin, unittest.TestCase):
    def test_the_checks_bite_on_a_synthetic_good_workflow(self):
        self.assert_bites(GOOD, violations, MUTATIONS)

    def test_the_real_workflow_passes(self):
        self.assertEqual(violations(WORKFLOW.read_text()), [])

    def test_the_checks_bite_on_the_real_workflow(self):
        self.assert_bites(wf.code_of(WORKFLOW.read_text()), violations, MUTATIONS)

    def test_the_followed_name_is_the_ci_workflows_name(self):
        ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text()
        self.assertRegex(ci, r"(?m)^name: CI$")


if __name__ == "__main__":
    unittest.main()
