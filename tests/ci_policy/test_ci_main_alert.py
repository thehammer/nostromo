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
import re
import unittest
from urllib.parse import parse_qs, urlsplit

import test_ci_main_runs as mrt
import test_ci_scheduled_full as wf
from test_ci_main_runs import REPO, ROOT, RunsApi, full, run, sha

WORKFLOW = ROOT / ".github" / "workflows" / "ci-main-alert.yml"
PUSH_TITLE = "PR checks failing on main (push runs)"
FULL_TITLE = "PR checks failing on main (scheduled full run)"

MAC = ["macos-26"]
LIN = ["ubuntu-24.04"]
NOT_ACQUIRED = "The job was not acquired by Runner of type hosted even after multiple attempts"
EXIT2 = "Process completed with exit code 2."


def job(name, conclusion="success", labels=LIN, failed_step=None, notes=(), steps=True):
    recorded = [{"name": "Set up job", "conclusion": "success"}] if steps else []
    if failed_step:
        recorded.append({"name": failed_step, "conclusion": "failure"})
    return {"name": name, "conclusion": conclusion, "labels": list(labels), "steps": recorded,
            "notes": list(notes)}


def real_linux(name="Rust tests"):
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


def commit(n, message=None):
    return {"sha": sha(1000 + n), "commit": {"message": message or "change number %03d\n\nlong body %03d" % (n, n)}}


class FakeApi(RunsApi):
    def __init__(self, target, jobs=(), runs=(), issues=(), commits=None, total=None):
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
        return {"number": 77}

    def compares(self):
        return [p for _m, p, _b in self.calls if "/compare/" in p]


def issue(number, title, **extra):
    return dict(number=number, title=title, state="open", **extra)


def alert(api, dry=False):
    """(exit code, stdout)."""
    argv = ["--repo", REPO, "--run-id", str(api.target["id"])] + (["--dry-run"] if dry else [])
    out, err = io.StringIO(), io.StringIO()
    mod = mrt.load("ci_main_alert")
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = mod.main(argv, api=api)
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
        for conclusion in ("cancelled", "skipped", "neutral", "action_required"):
            for target in (failed_push(conclusion=conclusion), failed_full(conclusion=conclusion)):
                with self.subTest(conclusion, event=target["event"]):
                    self.quiet(FakeApi(target, [real_linux()], issues=[issue(3, PUSH_TITLE), issue(4, FULL_TITLE)]))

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
        self.opens(FakeApi(failed_push(), [job("Rust tests", "timed_out")]), PUSH_TITLE)

    def test_a_real_failure_beside_a_lost_runner_still_opens(self):
        body = self.opens(FakeApi(failed_push(), [real_linux(), lost()]), PUSH_TITLE)
        self.assertIn("Rust tests", body)

    def test_a_push_run_the_lost_runner_rerun_will_handle_does_nothing(self):
        api = FakeApi(failed_push(), [job("Rust tests"), lost(), aggregate()])
        self.quiet(api, "re-run")

    def test_infrastructure_only_failures_open_nothing(self):
        rows = {
            "push, second attempt": (failed_push(run_attempt=2), [lost(), aggregate()]),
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
        for name in ("Build & Lint", "Swift tests (Mac app)", "Python tooling tests"):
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


class DedupTests(AlertCase):
    def test_a_later_failure_comments_on_the_open_issue(self):
        api = FakeApi(failed_push(), [real_linux()], issues=[issue(3, PUSH_TITLE)])
        alert(api)
        self.assertEqual(created(api), [])
        ((number, body),) = comments(api)
        self.assertEqual(number, 3)
        self.assertIn("Rust tests", body)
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
        api = FakeApi(failed_full(60), [real_linux("Rust tests (dispatch)")], runs=[full(40), run(55)])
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


class DryRunAndArgumentTests(AlertCase):
    def test_a_dry_run_prints_the_title_and_body_and_writes_nothing(self):
        api = FakeApi(failed_push(), [real_linux()])
        code, out = alert(api, dry=True)
        self.assertEqual((code, api.writes()), (0, []))
        for expected in (PUSH_TITLE, "Rust tests", api.target["html_url"]):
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

GROUP = (
    "${{ github.event.workflow_run.head_branch == 'main' && format('ci-main-alert-{0}', "
    "github.event.workflow_run.event) || format('ci-main-alert-other-{0}', github.run_id) }}"
)
JOB_IF = (
    "github.event.workflow_run.head_branch == 'main' && (github.event.workflow_run.event == 'push' || "
    "github.event.workflow_run.event == 'workflow_dispatch')"
)


def violations(text):
    text = wf.code_of(text)
    out = wf.common_violations(
        text,
        ["issues: write", "actions: read", "checks: read", "contents: read"],
        ["scripts/ci_main_alert.py", "scripts/ci_main_runs.py", "scripts/ci_rerun_lost_runners.py"],
        'python3 -I scripts/ci_main_alert.py --repo "$GITHUB_REPOSITORY" --run-id "$RUN_ID"',
    )
    on = wf.top_block(text, "on") or ""
    if wf.keys_at(on, 2) != ["workflow_run"]:
        out.append("the only trigger is workflow_run")
    if sorted(wf.keys_at(on, 4)) != ["types", "workflows"]:
        out.append("workflow_run takes only workflows and types")
    if wf.scalar(on, "workflows", 4) != "[CI]":
        out.append("it must follow `[CI]` only")
    if wf.scalar(on, "types", 4) != "[completed]":
        out.append("types must be `[completed]`")
    concurrency = wf.top_block(text, "concurrency") or ""
    if wf.scalar(concurrency, "group", 2) != GROUP:
        out.append("the concurrency group must keep non-main events out of the main groups")
    if wf.scalar(concurrency, "cancel-in-progress", 2) != "false":
        out.append("cancel-in-progress must be false")
    if wf.scalar(text, "if", 4) != JOB_IF:
        out.append("the job `if:` must admit only push and dispatch runs of main")
    expressions = set(re.findall(r"\$\{\{\s*(.*?)\s*\}\}", wf.top_block(text, "jobs") or ""))
    if expressions - {"github.token", "github.event.workflow_run.id"}:
        out.append("only the token and the numeric run id may pass into the job: %r" % sorted(expressions))
    for line in ("RUN_ID: ${{ github.event.workflow_run.id }}", "GITHUB_TOKEN: ${{ github.token }}"):
        if not re.search(r"(?m)^ +%s$" % re.escape(line), text):
            out.append("the step env must have `%s`" % line)
    return out


GOOD = """name: CI main alert
# comment
on:
  workflow_run:
    workflows: [CI]
    types: [completed]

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
      github.event.workflow_run.head_branch == 'main' &&
      (github.event.workflow_run.event == 'push' || github.event.workflow_run.event == 'workflow_dispatch')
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
          RUN_ID: ${{ github.event.workflow_run.id }}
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
    ("PR events share the main groups", "head_branch == 'main' && format", "head_branch != '' && format"),
    ("alerts cancel each other", "cancel-in-progress: false", "cancel-in-progress: true"),
    ("the job runs for pull requests", "event == 'workflow_dispatch')\n", "event == 'pull_request')\n"),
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
