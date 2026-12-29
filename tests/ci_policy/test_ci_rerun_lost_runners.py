"""Rerun a CI run once when a macOS runner was lost (`scripts/ci_rerun_lost_runners.py`).

Two halves, both stdlib only:

1. The classifier. `decide(run, jobs, annotations, recent_runs)` is a pure function, so it is
   tested as a table: one row per rule of the decision, plus the five rows the plan calls out. A
   rerun happens only when at least one macOS job was lost to infrastructure (cancelled or timed
   out by the platform, never acquired, runner shut down) and nothing in the run is a real failure
   or a deliberate cancel. `main()` is tested with a fake GitHub API that records every call.

2. The workflow policy. `.github/workflows/ci-rerun-lost-runners.yml` runs with `actions: write`
   from a `workflow_run` trigger, so it must stay a workflow that only ever executes code from
   `main`: no `pull_request_target`, no checkout of a PR ref, no attacker-controlled value
   interpolated into a shell, minimal permissions. The workflow is scanned as text (no YAML parser
   in this repo), and every check has a "bites" test that mutates the text in memory and requires
   the check to fail. The bites run on a synthetic good workflow (so the checks themselves are
   proven) and on the real file (so the real file has the shape the checks need: inline
   `workflows: [CI]` and `types: [completed]`, a `ref: main` checkout, an `if:` on the job).

The suite never skips (`python-tooling-linux` fails on any reported skip).

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_rerun_lost_runners.py' -v
"""

import contextlib
import copy
import importlib
import io
import re
import sys
import unittest
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from workflow_steps import step_blocks

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github" / "workflows" / "ci-rerun-lost-runners.yml"
SCRIPTS = str(ROOT / "scripts")


def rc():
    """The module under test, imported lazily so a missing implementation fails each test, not collection."""
    if SCRIPTS not in sys.path:
        sys.path.insert(0, SCRIPTS)
    return importlib.import_module("ci_rerun_lost_runners")


# ---------------------------------------------------------------------------
# Fixtures
# ---------------------------------------------------------------------------

MAC = ["macos-26"]
LIN = ["ubuntu-24.04"]

NOT_ACQUIRED = "The job was not acquired by Runner of type hosted even after multiple attempts"
STEP_TIMEOUT = "The action 'make mac-test (shard)' has timed out after 35 minutes."
EXIT2 = "Process completed with exit code 2."
CAPACITY = (
    "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times."
)
SUPERSEDED = (
    "Canceling since a higher priority waiting request for "
    "swift-tests-mac-shard-1-pull_request-refs/pull/754/merge exists"
)
HUMAN = "The run was canceled by @someone."
SHUTDOWN = (
    "The runner has received a shutdown signal. This can happen when the runner service is stopped, "
    "or a manually started runner is canceled."
)
LOST_COMM = (
    "The hosted runner lost communication with the server. Anything in your workflow that terminates "
    "the runner process, starves it for CPU/Memory, or blocks its network access can cause this error."
)
MAX_EXEC = "The job running on runner GitHub Actions 12 has exceeded the maximum execution time of 360 minutes."

SETUP = {"name": "Set up job", "conclusion": "success"}


def steps_ok():
    return [SETUP, {"name": "Run", "conclusion": "success"}]


def steps_failed(step):
    return [SETUP, {"name": step, "conclusion": "failure"}]


class J:
    """One job of the fixture: its annotations are given as messages (failure level) or (message, level)."""

    def __init__(self, name, conclusion, labels, steps=None, notes=()):
        self.name, self.conclusion, self.labels = name, conclusion, labels
        self.steps = steps_ok() if steps is None else steps
        self.notes = [(n, "failure") if isinstance(n, str) else n for n in notes]


def build(specs):
    """(jobs, annotations) in the shapes GitHub returns, with sequential job ids."""
    jobs, annotations = [], {}
    for i, j in enumerate(specs):
        job_id = 1001 + i
        jobs.append(
            {
                "id": job_id,
                "name": j.name,
                "conclusion": j.conclusion,
                "labels": list(j.labels),
                "steps": copy.deepcopy(j.steps),
            }
        )
        if j.notes:
            annotations[job_id] = [{"message": m, "annotation_level": lvl} for m, lvl in j.notes]
    return jobs, annotations


def run_dict(**overrides):
    base = {
        "id": 100,
        "run_attempt": 1,
        "event": "pull_request",
        "conclusion": "failure",
        "head_sha": "aaa111",
        "head_branch": "feature/x",
        "workflow_id": 7,
        "repository": {"full_name": "o/r"},
        "head_repository": {"full_name": "o/r"},
    }
    base.update(overrides)
    return base


def recent(run_id, head_sha="aaa111", workflow_id=7, event="pull_request"):
    return {"id": run_id, "head_sha": head_sha, "workflow_id": workflow_id, "event": event}


def healthy_linux():
    return [J("Rust tests shard 1/4", "success", LIN), J("Python tooling tests (Linux)", "success", LIN)]


def lost_shard(n, note=NOT_ACQUIRED):
    return J("Mac tests shard %d/3" % n, "cancelled", MAC, [], [note])


def failed_aggregate():
    return J("Swift tests (Mac app)", "failure", LIN, steps_failed("Verify shard results"))


def decide(run, specs, recent_runs=()):
    jobs, annotations = build(specs)
    return rc().decide(run, jobs, annotations, list(recent_runs))


# -- the scheduled full run: a `workflow_dispatch` of ci.yml on main made by the workflow token. Every job
# name of a dispatched run ends ` (dispatch)`, so the fixtures below use the suffixed names.
BOT = "github-actions[bot]"
CI_PATH = ".github/workflows/ci.yml"
FULL = {
    "event": "workflow_dispatch",
    "head_branch": "main",
    "path": CI_PATH,
    "triggering_actor": {"login": BOT},
}


def full_run(**overrides):
    return run_dict(**dict(FULL, **overrides))


def recent_full(run_id, head_sha="aaa111", actor=BOT, **overrides):
    return full_run(id=run_id, head_sha=head_sha, triggering_actor={"login": actor}, **overrides)


def dispatched(*specs):
    return [J(j.name + " (dispatch)", j.conclusion, j.labels, j.steps, j.notes) for j in specs]


def full_lost_specs():
    return dispatched(*(healthy_linux() + [lost_shard(1), failed_aggregate()]))


# (row name, expected rerun, run overrides, jobs, recent runs)
ROWS = [
    # -- the five rows the plan requires ---------------------------------------------------------
    (
        "REQUIRED: a real Rust failure on Linux plus a cancelled Mac shard stays red",
        False,
        {},
        [J("Rust tests shard 1/4", "failure", LIN, steps_failed("Test"), [EXIT2]), lost_shard(1), failed_aggregate()],
        (),
    ),
    (
        "REQUIRED: two lost Mac shards and the derived aggregate failure are rerun",
        True,
        {},
        healthy_linux() + [lost_shard(1), J("Mac tests shard 2/3", "success", MAC), lost_shard(3), failed_aggregate()],
        (),
    ),
    (
        "REQUIRED: the same lost shards on a second attempt are not rerun again",
        False,
        {"run_attempt": 2},
        healthy_linux() + [lost_shard(1), lost_shard(3), failed_aggregate()],
        (),
    ),
    (
        "REQUIRED: a Mac shard whose test step failed is a real failure",
        False,
        {},
        healthy_linux()
        + [J("Mac tests shard 2/3", "failure", MAC, steps_failed("make mac-test (shard)"), [EXIT2]), failed_aggregate()],
        (),
    ),
    (
        "REQUIRED: the advisory launch smoke alone never triggers a rerun",
        False,
        {},
        healthy_linux() + [J("Launch smoke (advisory)", "cancelled", MAC, [])],
        (),
    ),
    # -- the run itself (rule a) -----------------------------------------------------------------
    ("a second attempt is never rerun", False, {"run_attempt": 2}, [lost_shard(1)], ()),
    ("a later attempt is never rerun", False, {"run_attempt": 3}, [lost_shard(1)], ()),
    (
        "a workflow_dispatch run that is not the scheduled full run is not rerun",
        False,
        {"event": "workflow_dispatch"},
        [lost_shard(1)],
        (),
    ),
    # -- F2-1: the scheduled full run ------------------------------------------------------------
    ("F2-1: attempt 1 of a scheduled full run with a lost Mac runner is rerun", True, FULL, full_lost_specs(), ()),
    (
        "F2-1: a cancelled scheduled full run with a lost Mac runner is rerun",
        True,
        dict(FULL, conclusion="cancelled"),
        full_lost_specs(),
        (),
    ),
    (
        "F2-1: every suffixed aggregate and the suffixed advisory smoke are ignored",
        True,
        FULL,
        dispatched(
            J("Build & Lint", "failure", LIN, steps_failed("Check parts")),
            J("Python tooling tests", "failure", LIN, steps_failed("Check parts")),
            failed_aggregate(),
            J("Launch smoke (advisory)", "failure", MAC, steps_failed("Smoke"), [EXIT2]),
            lost_shard(2),
        ),
        (),
    ),
    ("F2-1: attempt 2 of a full run is not rerun", False, dict(FULL, run_attempt=2), full_lost_specs(), ()),
    (
        "F2-1: a person's workflow_dispatch on main is not rerun",
        False,
        dict(FULL, triggering_actor={"login": "thehammer"}),
        full_lost_specs(),
        (),
    ),
    (
        "F2-1: a bot dispatch on a branch is not rerun",
        False,
        dict(FULL, head_branch="ci/x"),
        full_lost_specs(),
        (),
    ),
    (
        "F2-1: a full run with a real test failure is not rerun",
        False,
        FULL,
        full_lost_specs()
        + dispatched(J("Mac tests shard 2/3", "failure", MAC, steps_failed("make mac-test (shard)"), [EXIT2])),
        (),
    ),
    (
        "F2-1: a newer full run at the same commit supersedes a full run",
        False,
        FULL,
        full_lost_specs(),
        [recent_full(101)],
    ),
    (
        "F2-1: a newer full run at another commit supersedes a full run",
        False,
        FULL,
        full_lost_specs(),
        [recent_full(101, head_sha="bbb222")],
    ),
    ("F2-1: an older full run does not supersede a full run", True, FULL, full_lost_specs(), [recent_full(99)]),
    (
        "F2-1: a full run listed among the recent runs does not supersede itself",
        True,
        FULL,
        full_lost_specs(),
        [recent_full(100)],
    ),
    (
        "F2-1: a newer person's dispatch does not supersede a full run",
        True,
        FULL,
        full_lost_specs(),
        [recent_full(101, head_sha="bbb222", actor="thehammer")],
    ),
    (
        "F2-1: a newer full run of another workflow does not supersede a full run",
        True,
        FULL,
        full_lost_specs(),
        [recent_full(101, workflow_id=8)],
    ),
    ("a scheduled run is not rerun", False, {"event": "schedule"}, [lost_shard(1)], ()),
    ("a successful run is not rerun", False, {"conclusion": "success"}, [lost_shard(1)], ()),
    ("a timed_out run conclusion is not rerun", False, {"conclusion": "timed_out"}, [lost_shard(1)], ()),
    (
        "a run from a fork is not rerun",
        False,
        {"head_repository": {"full_name": "someone/r"}},
        [lost_shard(1)],
        (),
    ),
    ("a cancelled run with a lost Mac shard is rerun", True, {"conclusion": "cancelled"}, [lost_shard(1)], ()),
    ("a push run with a lost Mac job is rerun", True, {"event": "push", "head_branch": "main"}, [lost_shard(1)], ()),
    # -- superseded by a newer push (rule b) -----------------------------------------------------
    (
        "a newer run of the same workflow on a different commit supersedes this one",
        False,
        {},
        [lost_shard(1)],
        [recent(101, head_sha="bbb222")],
    ),
    (
        "a newer run of the same commit does not supersede this one",
        True,
        {},
        [lost_shard(1)],
        [recent(101, head_sha="aaa111")],
    ),
    (
        "an older run on a different commit does not supersede this one",
        True,
        {},
        [lost_shard(1)],
        [recent(99, head_sha="bbb222")],
    ),
    (
        "a newer run of a different workflow does not supersede this one",
        True,
        {},
        [lost_shard(1)],
        [recent(101, head_sha="bbb222", workflow_id=8)],
    ),
    (
        "this run listed among the recent runs does not supersede itself",
        True,
        {},
        [lost_shard(1)],
        [recent(100, head_sha="aaa111")],
    ),
    (
        "a newer push run on a different commit supersedes a push run",
        False,
        {"event": "push", "head_branch": "main"},
        [lost_shard(1)],
        [recent(101, head_sha="bbb222", event="push")],
    ),
    (
        "a newer push run of the same commit does not supersede a push run",
        True,
        {"event": "push", "head_branch": "main"},
        [lost_shard(1)],
        [recent(101, head_sha="aaa111", event="push")],
    ),
    (
        "an older push run does not supersede a push run",
        True,
        {"event": "push", "head_branch": "main"},
        [lost_shard(1)],
        [recent(99, head_sha="bbb222", event="push")],
    ),
    # -- per-job rules (rule c) ------------------------------------------------------------------
    (
        "a failed advisory smoke beside a lost Mac shard is ignored, so the shard is rerun",
        True,
        {},
        healthy_linux()
        + [lost_shard(1), J("Launch smoke (advisory)", "failure", MAC, steps_failed("Smoke"), [EXIT2])],
        (),
    ),
    (
        "a failed Python aggregate and a failed Build & Lint aggregate are derived verdicts",
        True,
        {},
        [
            J("Build & Lint", "failure", LIN, steps_failed("Check parts")),
            J("Python tooling tests", "failure", LIN, steps_failed("Check parts")),
            lost_shard(2),
        ],
        (),
    ),
    (
        "only the Mac aggregate failed and every shard passed: nothing to rerun",
        False,
        {},
        healthy_linux()
        + [J("Mac tests shard %d/3" % n, "success", MAC) for n in (1, 2, 3)]
        + [failed_aggregate()],
        (),
    ),
    (
        "a run whose every job passed has no infra evidence",
        False,
        {},
        healthy_linux() + [J("Mac tests shard 1/3", "success", MAC)],
        (),
    ),
    (
        "skipped and neutral jobs are not failures",
        True,
        {},
        [J("Swift tests (NostromoKit)", "skipped", MAC), J("iOS simulator build", "neutral", MAC), lost_shard(1)],
        (),
    ),
    (
        "a failed path-detection job on Linux keeps the run red even with a lost Mac shard",
        False,
        {},
        [J("Detect changed paths", "failure", LIN, steps_failed("Classify")), lost_shard(1)],
        (),
    ),
    (
        "a Linux job that was cancelled is not an infra loss we recover",
        False,
        {},
        [J("Rust tests shard 1/4", "cancelled", LIN, []), lost_shard(1)],
        (),
    ),
    (
        "a Mac-named job that failed on a Linux runner is a Linux failure",
        False,
        {},
        [J("Swift tests (NostromoKit)", "failure", LIN, steps_failed("Test")), lost_shard(1)],
        (),
    ),
    (
        "a Mac job that timed_out is infra",
        True,
        {},
        [J("Mac tests shard 3/3", "timed_out", MAC, [])],
        (),
    ),
    (
        "any macos- label counts as a macOS runner",
        True,
        {},
        [J("Mac tests shard 1/3", "cancelled", ["macos-15"], [], [NOT_ACQUIRED])],
        (),
    ),
    (
        # Possibly a person's cancel without the "was canceled by" annotation: never re-run.
        "a Mac job that cancelled with no annotations at all is not re-run",
        False,
        {},
        [J("Mac tests shard 1/3", "cancelled", MAC, [])],
        (),
    ),
    (
        "a shard step timeout is infra",
        True,
        {},
        [J("Mac tests shard 3/3", "failure", MAC, steps_failed("make mac-test (shard)"), [STEP_TIMEOUT])],
        (),
    ),
    (
        "a step timeout that also reports the exit code is still infra",
        True,
        {},
        [J("Mac tests shard 3/3", "failure", MAC, steps_failed("make mac-test (shard)"), [EXIT2, STEP_TIMEOUT])],
        (),
    ),
    (
        "a runner shutdown signal is infra",
        True,
        {},
        [J("Mac tests shard 2/3", "failure", MAC, steps_failed("make mac-test (shard)"), [SHUTDOWN])],
        (),
    ),
    (
        "a runner that lost communication is infra",
        True,
        {},
        [J("Mac tests shard 2/3", "failure", MAC, steps_failed("make mac-test (shard)"), [LOST_COMM])],
        (),
    ),
    (
        "exceeding the maximum execution time is infra",
        True,
        {},
        [J("Mac tests shard 2/3", "failure", MAC, steps_failed("make mac-test (shard)"), [MAX_EXEC])],
        (),
    ),
    (
        "a Mac job that failed with no failed step (the runner died mid-job) is infra",
        True,
        {},
        [J("Mac tests shard 2/3", "failure", MAC, steps_ok())],
        (),
    ),
    (
        "a Mac job that failed with no step records at all is infra",
        True,
        {},
        [J("Mac tests shard 2/3", "failure", MAC, [])],
        (),
    ),
    (
        "a failed test step with no annotation is a real failure",
        False,
        {},
        [J("Mac tests shard 2/3", "failure", MAC, steps_failed("make mac-test (shard)"))],
        (),
    ),
    (
        "the capacity-constraints warning is not infra evidence on a failed test step",
        False,
        {},
        [
            J(
                "Mac tests shard 2/3",
                "failure",
                MAC,
                steps_failed("make mac-test (shard)"),
                [EXIT2, (CAPACITY, "warning")],
            )
        ],
        (),
    ),
    (
        "a cancelled Mac job that carries only the capacity warning is not re-run (the warning is no evidence)",
        False,
        {},
        [J("Mac tests shard 1/3", "cancelled", MAC, [], [(CAPACITY, "warning")])],
        (),
    ),
    (
        "a real Mac failure beside a lost Mac shard stays red",
        False,
        {},
        [
            lost_shard(1),
            J("Mac tests shard 2/3", "failure", MAC, steps_failed("make mac-test (shard)"), [EXIT2]),
        ],
        (),
    ),
    (
        "a job cancelled because concurrency superseded it is not rerun",
        False,
        {},
        [J("Mac tests shard 1/3", "cancelled", MAC, [], [SUPERSEDED])],
        (),
    ),
    (
        "a superseded job vetoes even beside a lost shard",
        False,
        {},
        [J("Mac tests shard 1/3", "cancelled", MAC, [], [SUPERSEDED]), lost_shard(3)],
        (),
    ),
    (
        "a failed-step Mac job whose annotations say it was superseded is not rerun",
        False,
        {},
        [J("Mac tests shard 1/3", "failure", MAC, steps_failed("make mac-test (shard)"), [SUPERSEDED, STEP_TIMEOUT])],
        (),
    ),
    (
        "a run a human cancelled is not rerun",
        False,
        {"conclusion": "cancelled"},
        [J("Mac tests shard 1/3", "cancelled", MAC, [], [HUMAN])],
        (),
    ),
    (
        "a human cancel vetoes even beside a not-acquired shard",
        False,
        {"conclusion": "cancelled"},
        [J("Mac tests shard 1/3", "cancelled", MAC, [], [HUMAN]), lost_shard(3)],
        (),
    ),
    (
        "a Mac startup_failure is not rerun",
        False,
        {},
        [J("Mac tests shard 1/3", "startup_failure", MAC, [])],
        (),
    ),
    (
        "a Mac action_required is not rerun",
        False,
        {},
        [J("Mac tests shard 1/3", "action_required", MAC, []), lost_shard(2)],
        (),
    ),
]


# ---------------------------------------------------------------------------
# The classifier
# ---------------------------------------------------------------------------

class DecideTableTests(unittest.TestCase):
    def test_every_row_of_the_decision_table(self):
        for name, expected, run_kw, specs, recent_runs in ROWS:
            with self.subTest(name):
                rerun, reasons = decide(run_dict(**run_kw), specs, recent_runs)
                self.assertIs(rerun, expected, "%s -> %r %r" % (name, rerun, reasons))
                self.assertIsInstance(reasons, list)
                self.assertTrue(all(isinstance(r, str) for r in reasons))

    def test_the_table_has_both_outcomes_so_it_cannot_pass_by_always_answering_one_way(self):
        self.assertTrue(any(e for _n, e, *_ in ROWS))
        self.assertTrue(any(not e for _n, e, *_ in ROWS))

    def test_a_linux_veto_names_the_job_that_kept_the_run_red(self):
        _, reasons = decide(
            run_dict(),
            [J("Rust tests shard 1/4", "failure", LIN, steps_failed("Test"), [EXIT2]), lost_shard(1)],
        )
        self.assertTrue(any("Rust tests" in r for r in reasons), reasons)

    def test_a_mac_test_failure_names_the_shard_that_vetoed(self):
        _, reasons = decide(
            run_dict(),
            [J("Mac tests shard 2/3", "failure", MAC, steps_failed("make mac-test (shard)"), [EXIT2]), lost_shard(1)],
        )
        self.assertTrue(any("Mac tests shard 2/3" in r for r in reasons), reasons)

    def test_a_superseded_veto_names_the_job(self):
        _, reasons = decide(run_dict(), [J("Mac tests shard 1/3", "cancelled", MAC, [], [SUPERSEDED])])
        self.assertTrue(any("Mac tests shard 1/3" in r for r in reasons), reasons)

    def test_a_rerun_decision_says_which_job_was_lost(self):
        rerun, reasons = decide(run_dict(), [lost_shard(3)])
        self.assertTrue(rerun)
        self.assertTrue(any("Mac tests shard 3/3" in r for r in reasons), reasons)

    def test_decide_does_not_mutate_its_inputs(self):
        specs = healthy_linux() + [lost_shard(1), failed_aggregate()]
        jobs, annotations = build(specs)
        run = run_dict()
        recent_runs = [recent(101, head_sha="aaa111")]
        before = copy.deepcopy((run, jobs, annotations, recent_runs))
        rc().decide(run, jobs, annotations, recent_runs)
        self.assertEqual((run, jobs, annotations, recent_runs), before)

    def test_recent_runs_is_optional(self):
        jobs, annotations = build([lost_shard(1)])
        rerun, _ = rc().decide(run_dict(), jobs, annotations)
        self.assertTrue(rerun)

    def test_a_job_with_no_annotation_entry_is_treated_as_having_none(self):
        jobs, _ = build([J("Mac tests shard 1/3", "failure", MAC, steps_failed("make mac-test (shard)"))])
        rerun, _ = rc().decide(run_dict(), jobs, {})
        self.assertFalse(rerun)

    def test_the_advisory_and_aggregate_sets_are_the_ones_the_workflow_relies_on(self):
        mod = rc()
        self.assertIn("Launch smoke (advisory)", mod.ADVISORY_JOBS)
        self.assertEqual(set(mod.AGGREGATE_JOBS), {"Build & Lint", "Rust tests", "Swift tests (Mac app)", "Python tooling tests"})


class ScheduledFullRunTests(unittest.TestCase):
    """F2-1: which dispatched run is the scheduled full run."""

    def test_a_bot_dispatch_of_ci_on_main_is_the_scheduled_full_run(self):
        self.assertTrue(rc().is_scheduled_full_run(full_run()))

    def test_anything_else_is_not_the_scheduled_full_run(self):
        rows = {
            "a push": full_run(event="push"),
            "a person": full_run(triggering_actor={"login": "thehammer"}),
            "no triggering actor": full_run(triggering_actor=None),
            "another branch": full_run(head_branch="ci/x"),
            "another workflow": full_run(path=".github/workflows/deep-fuzz.yml"),
            "a fork": full_run(head_repository={"full_name": "someone/r"}),
            "no repository names": full_run(repository={}, head_repository={}),
        }
        for name, run in rows.items():
            with self.subTest(name):
                self.assertFalse(rc().is_scheduled_full_run(run))


# ---------------------------------------------------------------------------
# Jobs on the self-hosted macOS pool (label `nostromo-macos-vm`)
#
# A lost hosted runner is a platform fault that a re-run fixes. A self-hosted job that did not pass is
# different: the pool may be down or the VM may be broken, and re-running only the failed jobs would pin
# them to the same label. The only safe move is a person (or a re-run of ALL jobs, which decides the
# routing again after checking the pool), so such a job is never recovered here.
# ---------------------------------------------------------------------------

POOL = ["nostromo-macos-vm"]
POOL_FULL = ["self-hosted", "macOS", "ARM64", "nostromo-macos-vm"]
POOL_VETO_REASON = "self-hosted job: re-run all jobs after checking the pool, so routing is decided again"


def pool_shard(n, conclusion, steps=None, notes=(), labels=POOL):
    return J("Mac tests shard %d/3" % n, conclusion, labels, steps, notes)


class SelfHostedPoolJobTests(unittest.TestCase):
    def test_a_job_on_the_pool_label_is_a_macos_job(self):
        for labels in (POOL, POOL_FULL, ["macos-26", "nostromo-macos-vm"]):
            with self.subTest(labels=labels):
                self.assertTrue(rc().is_macos({"labels": labels}))

    def test_only_the_exact_pool_label_counts(self):
        for labels in (["nostromo-macos-vm2"], ["nostromo-macos"], ["self-hosted"], ["my-mac"], ["ubuntu-24.04"], []):
            with self.subTest(labels=labels):
                self.assertFalse(rc().is_macos({"labels": labels}))

    def test_hosted_macos_labels_are_still_macos(self):
        self.assertTrue(rc().is_macos({"labels": ["macos-26"]}))
        self.assertTrue(rc().is_macos({"labels": ["macos-15"]}))

    def test_a_job_with_no_labels_key_is_not_macos(self):
        self.assertFalse(rc().is_macos({}))
        self.assertFalse(rc().is_macos({"labels": None}))

    def test_a_non_passing_pool_job_is_a_veto_whatever_its_conclusion_or_annotations(self):
        evidence = {
            "no annotations": [],
            "not acquired": [NOT_ACQUIRED],
            "step timeout": [STEP_TIMEOUT],
            "shutdown": [SHUTDOWN],
            "lost communication": [LOST_COMM],
            "max execution time": [MAX_EXEC],
        }
        shapes = {
            "failure, no step failed": ("failure", steps_ok()),
            "failure, no steps": ("failure", []),
            "failure, step failed": ("failure", steps_failed("make mac-test (shard)")),
            "cancelled": ("cancelled", []),
            "timed_out": ("timed_out", []),
        }
        for shape, (conclusion, steps) in shapes.items():
            for what, notes in evidence.items():
                with self.subTest(conclusion=shape, annotations=what):
                    rerun, reasons = decide(run_dict(), [pool_shard(1, conclusion, steps, notes)])
                    self.assertFalse(rerun, reasons)
                    self.assertTrue(any(POOL_VETO_REASON in r for r in reasons), reasons)

    def test_the_veto_names_the_pool_job_that_caused_it(self):
        _, reasons = decide(run_dict(), [pool_shard(2, "cancelled", [], [NOT_ACQUIRED])])
        self.assertTrue(any("Mac tests shard 2/3" in r and POOL_VETO_REASON in r for r in reasons), reasons)

    def test_the_full_runner_label_set_is_vetoed_too(self):
        rerun, reasons = decide(run_dict(), [pool_shard(1, "cancelled", [], [NOT_ACQUIRED], labels=POOL_FULL)])
        self.assertFalse(rerun)
        self.assertTrue(any(POOL_VETO_REASON in r for r in reasons), reasons)

    def test_a_pool_veto_stops_the_rerun_of_a_lost_hosted_macos_job_in_the_same_run(self):
        rerun, reasons = decide(
            run_dict(),
            healthy_linux() + [lost_shard(1), pool_shard(2, "cancelled", [], [NOT_ACQUIRED]), failed_aggregate()],
        )
        self.assertFalse(rerun)
        self.assertTrue(any(POOL_VETO_REASON in r for r in reasons), reasons)

    def test_a_pool_veto_also_applies_to_a_push_run(self):
        rerun, _ = decide(
            run_dict(event="push", head_branch="main"), [pool_shard(1, "failure", steps_ok(), [])]
        )
        self.assertFalse(rerun)

    def test_a_passing_pool_job_is_not_a_veto(self):
        rerun, reasons = decide(run_dict(), healthy_linux() + [pool_shard(1, "success"), lost_shard(2)])
        self.assertTrue(rerun, reasons)
        self.assertFalse(any(POOL_VETO_REASON in r for r in reasons), reasons)

    def test_skipped_and_neutral_pool_jobs_are_not_a_veto(self):
        for conclusion in ("skipped", "neutral"):
            with self.subTest(conclusion=conclusion):
                rerun, reasons = decide(run_dict(), [pool_shard(1, conclusion, []), lost_shard(2)])
                self.assertTrue(rerun, reasons)

    def test_a_run_with_one_lost_hosted_macos_job_and_a_passing_pool_job_is_still_rerun(self):
        rerun, reasons = decide(
            run_dict(),
            healthy_linux()
            + [pool_shard(1, "success"), pool_shard(2, "success"), lost_shard(3), failed_aggregate()],
        )
        self.assertTrue(rerun, reasons)
        self.assertTrue(any("Mac tests shard 3/3" in r for r in reasons), reasons)

    def test_passing_pool_jobs_alone_are_no_lost_runner_to_rerun(self):
        rerun, _ = decide(run_dict(), healthy_linux() + [pool_shard(n, "success") for n in (1, 2, 3)])
        self.assertFalse(rerun)


# ---------------------------------------------------------------------------
# A run cancelled by the workflow token, which is how scripts/ci_pool_watchdog.py cancels a stranded
# run before it re-runs ALL of its jobs. This script must not get in the way with a second re-run.
# ---------------------------------------------------------------------------

BOT_CANCEL = "The run was canceled by @github-actions[bot]."


class WatchdogCancelledRunTests(unittest.TestCase):
    SHAPES = {
        "a lost hosted macOS job": [J("Mac tests shard 1/3", "cancelled", MAC, [], [BOT_CANCEL])],
        "a lost hosted macOS job with runner evidence too": [
            J("Mac tests shard 1/3", "cancelled", MAC, [], [NOT_ACQUIRED, BOT_CANCEL])
        ],
        "a cancelled hosted job beside another lost shard": [
            J("Mac tests shard 1/3", "cancelled", MAC, [], [BOT_CANCEL]),
            lost_shard(3),
        ],
        "a pool job": [pool_shard(1, "cancelled", [], [BOT_CANCEL])],
        "a pool job beside a lost hosted shard": [pool_shard(1, "cancelled", [], [BOT_CANCEL]), lost_shard(3)],
    }

    def test_a_run_cancelled_by_the_workflow_token_is_not_rerun(self):
        for name, specs in self.SHAPES.items():
            for over in ({}, {"event": "push", "head_branch": "main"}, FULL):
                with self.subTest(name, event=over.get("event", "pull_request")):
                    rerun, reasons = decide(run_dict(**dict(over, conclusion="cancelled")), specs)
                    self.assertFalse(rerun, reasons)

    def test_main_posts_nothing_for_such_a_run(self):
        for name, specs in self.SHAPES.items():
            with self.subTest(name):
                api = FakeApi(run=run_dict(id=5, conclusion="cancelled"), specs=specs)
                code, _, _ = run_main(["--repo", "o/r", "--run-id", "5"], api)
                self.assertEqual(code, 0)
                self.assertEqual(api.posts(), [])


# ---------------------------------------------------------------------------
# main() with a fake API
# ---------------------------------------------------------------------------

class FakeApi:
    """Answers the paths `main` is specified to call; records every call, including unknown ones."""

    def __init__(self, repo="o/r", run=None, specs=(), workflow_runs=()):
        self.repo = repo
        self.run = run if run is not None else run_dict(id=5)
        self.jobs, self.annotations = build(list(specs))
        self.workflow_runs = list(workflow_runs)
        self.calls = []

    def __call__(self, method, path):
        self.calls.append((method, path))
        base = "/repos/%s" % self.repo
        run_id = self.run["id"]
        parts = urlsplit(path)
        if method == "POST":
            return {}
        if parts.path == "%s/actions/runs/%d" % (base, run_id):
            return copy.deepcopy(self.run)
        if parts.path == "%s/actions/runs/%d/jobs" % (base, run_id):
            return {"jobs": copy.deepcopy(self.jobs)}
        m = re.fullmatch(re.escape(base) + r"/check-runs/(\d+)/annotations", parts.path)
        if m:
            return copy.deepcopy(self.annotations.get(int(m.group(1)), []))
        if parts.path == "%s/actions/workflows/%d/runs" % (base, self.run["workflow_id"]):
            return {"workflow_runs": copy.deepcopy(self.workflow_runs)}
        raise AssertionError("unexpected API call: %s %s" % (method, path))

    def posts(self):
        return [p for m, p in self.calls if m == "POST"]

    def gets(self):
        return [p for m, p in self.calls if m == "GET"]

    def annotation_job_ids(self):
        return sorted(
            int(re.search(r"/check-runs/(\d+)/annotations", p).group(1))
            for p in self.gets()
            if "/check-runs/" in p
        )

    def workflow_run_queries(self):
        return [p for p in self.gets() if "/actions/workflows/" in p]


def run_main(argv, api):
    err = io.StringIO()
    out = io.StringIO()
    with contextlib.redirect_stderr(err), contextlib.redirect_stdout(out):
        try:
            code = rc().main(argv, api=api)
        except SystemExit as exit_:
            code = exit_.code if isinstance(exit_.code, int) else 1
    return code, out.getvalue(), err.getvalue()


RERUN_PATH = "/repos/o/r/actions/runs/5/rerun-failed-jobs"


def lost_mac_specs():
    return healthy_linux() + [lost_shard(1), J("Mac tests shard 2/3", "success", MAC), lost_shard(3), failed_aggregate()]


class MainTests(unittest.TestCase):
    ARGV = ["--repo", "o/r", "--run-id", "5"]

    def test_a_lost_runner_run_is_rerun_exactly_once(self):
        api = FakeApi(specs=lost_mac_specs())
        code, _, _ = run_main(self.ARGV, api)
        self.assertEqual(code, 0)
        self.assertEqual(api.posts(), [RERUN_PATH])

    def test_a_run_with_a_real_failure_posts_nothing_and_still_exits_zero(self):
        api = FakeApi(specs=[J("Rust tests shard 1/4", "failure", LIN, steps_failed("Test"), [EXIT2]), lost_shard(1)])
        code, _, _ = run_main(self.ARGV, api)
        self.assertEqual(code, 0)
        self.assertEqual(api.posts(), [])

    def test_dry_run_decides_but_posts_nothing(self):
        api = FakeApi(specs=lost_mac_specs())
        code, _, _ = run_main(self.ARGV + ["--dry-run"], api)
        self.assertEqual(code, 0)
        self.assertEqual(api.posts(), [])
        self.assertTrue(api.gets(), "a dry run still reads the run to decide")

    def test_annotations_are_fetched_only_for_non_passing_macos_jobs(self):
        specs = [
            J("Mac tests shard 1/3", "cancelled", MAC, [], [NOT_ACQUIRED]),  # 1001: fetched
            J("Mac tests shard 2/3", "success", MAC),  # 1002: passed, not fetched
            J("Rust tests shard 1/4", "failure", LIN, steps_failed("Test")),  # 1003: Linux, not fetched
            J("Swift tests (NostromoKit)", "skipped", MAC),  # 1004: skipped, not fetched
            J("iOS simulator build", "neutral", MAC),  # 1005: neutral, not fetched
            J("Mac tests shard 3/3", "failure", MAC, steps_failed("make mac-test (shard)"), [EXIT2]),  # 1006: fetched
        ]
        api = FakeApi(specs=specs)
        run_main(self.ARGV, api)
        self.assertEqual(api.annotation_job_ids(), [1001, 1006])

    def test_a_pull_request_run_checks_for_a_newer_push(self):
        api = FakeApi(specs=lost_mac_specs())
        run_main(self.ARGV, api)
        self.assertEqual(len(api.workflow_run_queries()), 1)
        parts = urlsplit(api.workflow_run_queries()[0])
        self.assertEqual(parts.path, "/repos/o/r/actions/workflows/7/runs")
        query = parse_qs(parts.query)
        self.assertEqual(query["event"], ["pull_request"])
        self.assertEqual(query["per_page"], ["20"])

    def test_the_branch_in_the_newer_push_query_is_url_quoted(self):
        api = FakeApi(run=run_dict(id=5, head_branch="ci/fix it&x=1"), specs=lost_mac_specs())
        run_main(self.ARGV, api)
        (query_path,) = api.workflow_run_queries()
        self.assertNotIn(" ", query_path)
        self.assertNotIn("&x=1", query_path)
        self.assertEqual(parse_qs(urlsplit(query_path).query)["branch"], ["ci/fix it&x=1"])

    def test_a_push_run_checks_for_a_newer_push_to_main(self):
        api = FakeApi(run=run_dict(id=5, event="push", head_branch="main"), specs=lost_mac_specs())
        code, _, _ = run_main(self.ARGV, api)
        self.assertEqual(code, 0)
        (query_path,) = api.workflow_run_queries()
        parts = urlsplit(query_path)
        self.assertEqual(parts.path, "/repos/o/r/actions/workflows/7/runs")
        query = parse_qs(parts.query)
        self.assertEqual(query["event"], ["push"])
        self.assertEqual(query["branch"], ["main"])
        self.assertEqual(query["per_page"], ["20"])
        self.assertEqual(api.posts(), [RERUN_PATH])

    def test_a_newer_push_run_stops_the_rerun_of_a_push_run(self):
        # A re-run would re-enter the workflow-level group as pending and replace the newer pending run.
        api = FakeApi(run=run_dict(id=5, event="push", head_branch="main"), specs=lost_mac_specs(),
                      workflow_runs=[recent(9, head_sha="zzz999", event="push")])
        code, out, _ = run_main(self.ARGV, api)
        self.assertEqual(code, 0)
        self.assertEqual(api.posts(), [])
        self.assertIn("newer push", out)

    def test_a_newer_push_found_by_the_query_stops_the_rerun(self):
        api = FakeApi(specs=lost_mac_specs(), workflow_runs=[recent(9, head_sha="zzz999")])
        code, _, _ = run_main(self.ARGV, api)
        self.assertEqual(code, 0)
        self.assertEqual(api.posts(), [])

    def test_a_newer_run_of_the_same_commit_does_not_stop_the_rerun(self):
        api = FakeApi(specs=lost_mac_specs(), workflow_runs=[recent(9, head_sha="aaa111")])
        run_main(self.ARGV, api)
        self.assertEqual(api.posts(), [RERUN_PATH])

    def test_a_scheduled_full_run_with_a_lost_runner_is_rerun_exactly_once(self):
        api = FakeApi(run=full_run(id=5), specs=full_lost_specs())
        code, _, _ = run_main(self.ARGV, api)
        self.assertEqual(code, 0)
        self.assertEqual(api.posts(), [RERUN_PATH])

    def test_a_scheduled_full_run_checks_for_a_newer_full_run_on_main(self):
        api = FakeApi(run=full_run(id=5), specs=full_lost_specs())
        run_main(self.ARGV, api)
        (query_path,) = api.workflow_run_queries()
        parts = urlsplit(query_path)
        self.assertEqual(parts.path, "/repos/o/r/actions/workflows/7/runs")
        query = parse_qs(parts.query)
        self.assertEqual((query["event"], query["branch"]), (["workflow_dispatch"], ["main"]))

    def test_a_newer_full_run_found_by_the_query_stops_the_rerun_even_at_the_same_commit(self):
        api = FakeApi(run=full_run(id=5), specs=full_lost_specs(), workflow_runs=[recent_full(9)])
        code, _, _ = run_main(self.ARGV, api)
        self.assertEqual(code, 0)
        self.assertEqual(api.posts(), [])

    def test_a_run_someone_already_reran_is_left_alone(self):
        api = FakeApi(run=run_dict(id=5, run_attempt=2), specs=lost_mac_specs())
        code, _, _ = run_main(self.ARGV, api)
        self.assertEqual(code, 0)
        self.assertEqual(api.posts(), [])

    def test_jobs_are_read_from_the_latest_attempt_only(self):
        api = FakeApi(specs=lost_mac_specs())
        run_main(self.ARGV, api)
        job_gets = [p for p in api.gets() if urlsplit(p).path.endswith("/jobs")]
        self.assertEqual(len(job_gets), 1)
        self.assertEqual(parse_qs(urlsplit(job_gets[0]).query)["filter"], ["latest"])

    def test_every_call_is_an_absolute_repo_path_on_the_given_repo(self):
        api = FakeApi(specs=lost_mac_specs())
        run_main(self.ARGV, api)
        self.assertTrue(api.calls)
        for _method, path in api.calls:
            self.assertTrue(path.startswith("/repos/o/r/"), path)

    def test_malformed_arguments_exit_nonzero_without_touching_the_api(self):
        bad_argvs = [
            ["--repo", "no-slash", "--run-id", "5"],
            ["--repo", "o/r/extra", "--run-id", "5"],
            ["--repo", "o/r;rm -rf", "--run-id", "5"],
            ["--repo", "o/../x y", "--run-id", "5"],
            ["--repo", "/r", "--run-id", "5"],
            ["--repo", "o/r", "--run-id", "abc"],
            ["--repo", "o/r", "--run-id", "5/../6"],
            ["--repo", "o/r", "--run-id", ""],
            ["--repo", "o/r"],
            ["--run-id", "5"],
        ]
        for argv in bad_argvs:
            with self.subTest(argv=argv):
                api = FakeApi(specs=lost_mac_specs())
                code, _, _ = run_main(argv, api)
                self.assertNotEqual(code, 0)
                self.assertEqual(api.calls, [])


# ---------------------------------------------------------------------------
# The workflow policy
# ---------------------------------------------------------------------------

def _code(text):
    """The text without full-line comments (prose in comments may name the things the policy forbids)."""
    return "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))


def _indent(line):
    return len(line) - len(line.lstrip(" "))


def _top_block(text, key):
    """Non-blank lines under a top-level `key:` (None if absent or not a mapping/list block)."""
    lines = _code(text).splitlines()
    for i, line in enumerate(lines):
        if re.match(r"^%s:\s*$" % re.escape(key), line):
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
        m = re.match(r"^(\s*)(- )?%s:[ \t]*(.*?)[ \t]*$" % re.escape(key), line)
        if not m:
            continue
        indent = len(m.group(1)) + (2 if m.group(2) else 0)
        value = m.group(3)
        if re.fullmatch(r"[|>][+-]?", value):
            body = []
            for nxt in lines[i + 1:]:
                if nxt.strip() and _indent(nxt) <= indent:
                    break
                body.append(nxt.strip())
            value = "\n".join(body)
        out.append((indent, value))
    return out


def _inline_list(value):
    value = value.strip()
    if value.startswith("[") and value.endswith("]"):
        return [v.strip().strip("'\"") for v in value[1:-1].split(",") if v.strip()]
    return None


def check_trigger(text):
    out = []
    code = _code(text)
    if re.search(r"pull_request_target", code):
        out.append("`pull_request_target` must never appear: it runs with write access on untrusted code")
    body = _top_block(text, "on")
    if body is None:
        return out + ["no `on:` block"]
    keys = [l.strip().rstrip(":") for l in body if _indent(l) == 2 and re.match(r"^\s{2}[A-Za-z_]+:", l)]
    if keys != ["workflow_run"]:
        out.append("the only trigger must be `workflow_run`, found %s" % keys)
    block = "\n".join(body)
    wf = [v for _i, v in _key_values(block, "workflows")]
    if len(wf) != 1 or _inline_list(wf[0]) != ["CI"]:
        out.append("`workflows:` must be exactly [CI]")
    ty = [v for _i, v in _key_values(block, "types")]
    if len(ty) != 1 or _inline_list(ty[0]) != ["completed"]:
        out.append("`types:` must be exactly [completed]")
    return out


def check_permissions(text):
    out = []
    body = _top_block(text, "permissions")
    if body is None:
        return ["no top-level `permissions:` block"]
    got = sorted(re.sub(r"\s+", " ", l.strip()) for l in body)
    if got != ["actions: write", "checks: read", "contents: read"]:
        out.append("top-level permissions must be exactly actions: write, checks: read, contents: read; got %s" % got)
    code = _code(text)
    if len(re.findall(r"(?m)^\s*permissions:", code)) != 1:
        out.append("permissions must be set once at the top level, never per job")
    writes = re.findall(r"(?m)^\s*([\w-]+):\s*write\b", code)
    if writes != ["actions"]:
        out.append("the only write scope allowed is `actions: write`, found %s" % writes)
    if re.search(r"write-all", code):
        out.append("`write-all` is forbidden")
    return out


FORBIDDEN_REFS = re.compile(
    r"head_sha|head_branch|head_ref|head_repository|github\.event\.pull_request|refs/pull/|merge_commit|\bmerge\b"
)


def check_checkouts(text):
    out = []
    checkouts = [b for b in step_blocks(text) if re.search(r"(?m)^\s*(?:- )?uses:\s*actions/checkout@", b)]
    if not checkouts:
        out.append("the job never checks out the repository, so it cannot run the script from main")
    for n, block in enumerate(checkouts, 1):
        inputs = {}
        for key in ("ref", "persist-credentials"):
            vals = [v.strip("'\"") for _i, v in _key_values(block, key)]
            inputs[key] = vals[0] if vals else None
        if inputs["ref"] != "main":
            out.append("checkout %d must have the literal `ref: main`, has %r" % (n, inputs["ref"]))
        if inputs["persist-credentials"] != "false":
            out.append("checkout %d must set `persist-credentials: false`" % n)
        sparse = _key_values(block, "sparse-checkout")
        if not sparse:
            out.append("checkout %d must use `sparse-checkout:` limited to scripts/" % n)
        else:
            paths = [p.strip().lstrip("/") for p in sparse[0][1].replace(",", "\n").splitlines() if p.strip()]
            if not paths:
                out.append("checkout %d has an empty sparse-checkout" % n)
            for p in paths:
                if not (p == "scripts" or p.startswith("scripts/")):
                    out.append("checkout %d sparse-checkout names %r, outside scripts/" % (n, p))
    code = _code(text)
    for m in FORBIDDEN_REFS.finditer(code):
        out.append("the workflow must never reference a PR ref or head: found %r" % m.group(0))
    return out


ALLOWED_RUN_FIELDS = {"id", "run_attempt", "conclusion", "event"}


def check_event_fields(text):
    out = []
    code = _code(text)
    for m in re.finditer(r"github\.event\.workflow_run\.(\w+)", code):
        if m.group(1) not in ALLOWED_RUN_FIELDS:
            out.append("`github.event.workflow_run.%s` is not on the allow-list %s" % (m.group(1), sorted(ALLOWED_RUN_FIELDS)))
    if re.search(r"github\.event\.workflow_run(?!\.\w)", code):
        out.append("the whole `github.event.workflow_run` object must not be used")
    return out


def check_no_expressions_in_run(text):
    out = []
    for _indent_, value in _key_values(text, "run"):
        if "${{" in value:
            out.append("a `${{ }}` expression inside a `run:` block: pass it through `env:` instead")
    return out


def check_job_condition(text):
    conds = [v for i, v in _key_values(text, "if") if i == 4]
    if len(conds) != 1:
        return ["the job needs exactly one job-level `if:`"]
    cond = conds[0]
    out = []
    if not re.search(r"run_attempt\s*==\s*1\b", cond):
        out.append("`if:` must require run_attempt == 1")
    for word in ("'failure'", "'cancelled'", "'pull_request'", "'push'"):
        if word not in cond:
            out.append("`if:` must mention %s" % word)
    if not re.search(r"github\.event\.workflow_run\.event\s*==\s*'workflow_dispatch'", cond):
        out.append("`if:` must admit 'workflow_dispatch' runs (the scheduled full run)")
    return out


def check_script_step(text):
    runs = [v for _i, v in _key_values(text, "run")]
    if not any("scripts/ci_rerun_lost_runners.py" in v and "--run-id" in v for v in runs):
        return ["no `run:` step runs scripts/ci_rerun_lost_runners.py with --run-id"]
    return []


CHECKS = {
    "trigger": check_trigger,
    "permissions": check_permissions,
    "checkouts": check_checkouts,
    "event fields": check_event_fields,
    "no expressions in run": check_no_expressions_in_run,
    "job condition": check_job_condition,
    "script step": check_script_step,
}


def all_violations(text):
    return {name: check(text) for name, check in CHECKS.items() if check(text)}


GOOD = """name: CI rerun lost runners

on:
  workflow_run:
    workflows: [CI]
    types: [completed]

permissions:
  actions: write
  checks: read
  contents: read

jobs:
  rerun:
    name: Rerun lost macOS runners
    if: >-
      github.event.workflow_run.run_attempt == 1 &&
      (github.event.workflow_run.conclusion == 'failure' || github.event.workflow_run.conclusion == 'cancelled') &&
      (github.event.workflow_run.event == 'pull_request' || github.event.workflow_run.event == 'push' ||
       github.event.workflow_run.event == 'workflow_dispatch')
    runs-on: ubuntu-24.04
    timeout-minutes: 5
    steps:
      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2
        with:
          ref: main
          persist-credentials: false
          sparse-checkout: |
            scripts
      - name: Rerun the run once if a macOS runner was lost
        env:
          GH_TOKEN: ${{ github.token }}
          REPO: ${{ github.repository }}
          RUN_ID: ${{ github.event.workflow_run.id }}
        run: |
          python3 scripts/ci_rerun_lost_runners.py --repo "$REPO" --run-id "$RUN_ID"
"""


def real_text():
    return WORKFLOW.read_text()


def mutate(text, pattern, repl, count=1):
    """Regex-substitute and require that something changed, so a bites test is never vacuous."""
    new = re.sub(pattern, repl, text, count=count, flags=re.M)
    if new == text:
        raise AssertionError("mutation %r did not apply: the workflow's shape differs from what the policy expects" % pattern)
    return new


def drop_key(text, key):
    """Remove every `key:` line and the more-indented lines under it."""
    lines, out, skip_indent = text.splitlines(keepends=True), [], None
    for line in lines:
        if skip_indent is not None:
            if not line.strip() or _indent(line) > skip_indent:
                continue
            skip_indent = None
        m = re.match(r"^([ \t]*)(- )?%s:" % re.escape(key), line)
        if m:
            skip_indent = len(m.group(1)) + (2 if m.group(2) else 0)
            continue
        out.append(line)
    if "".join(out) == text:
        raise AssertionError("no %r key to drop" % key)
    return "".join(out)


def add_sparse_path(text, path):
    """Add one more path to the checkout's sparse-checkout, whether it is written inline or as a block."""
    lines = text.splitlines(keepends=True)
    for i, line in enumerate(lines):
        m = re.match(r"^([ \t]*)sparse-checkout:[ \t]*(.*?)\s*$", line)
        if not m:
            continue
        pad = m.group(1)
        if re.fullmatch(r"[|>][+-]?", m.group(2)):
            j = i + 1
            while j < len(lines) and lines[j].strip() and _indent(lines[j]) > len(pad):
                j += 1
            lines.insert(j, "%s  %s\n" % (pad, path))
        else:
            lines[i] = "%ssparse-checkout: |\n%s  %s\n%s  %s\n" % (pad, pad, m.group(2), pad, path)
        return "".join(lines)
    raise AssertionError("no sparse-checkout to extend")


def with_plain_second_checkout(text):
    block = next(b for b in step_blocks(text) if re.search(r"uses:\s*actions/checkout@", b))
    first = block.splitlines()[0]
    value = re.search(r"uses:\s*(\S+)(.*)$", block, re.M)
    plain = "%s- uses: %s%s" % (" " * _indent(first), value.group(1), value.group(2))
    return text.replace(block, plain + "\n" + block, 1)


def with_expression_in_run(text):
    lines = text.splitlines(keepends=True)
    for i, line in enumerate(lines):
        m = re.match(r"^(\s*)(- )?run:[ \t]*(.*?)\s*$", line)
        if not m:
            continue
        if re.fullmatch(r"[|>][+-]?", m.group(3)):
            body_indent = " " * _indent(lines[i + 1])
            lines.insert(i + 1, '%secho "${{ github.event.workflow_run.display_title }}"\n' % body_indent)
        else:
            lines[i] = line.rstrip("\n") + ' "${{ github.event.workflow_run.display_title }}"\n'
        return "".join(lines)
    raise AssertionError("no run: step to mutate")


class WorkflowPolicyChecks:
    """Mixin: each concrete TestCase supplies `base()`, the text every test in it mutates."""

    def base(self):
        raise NotImplementedError

    def assertBites(self, check, mutated, needle=None):
        found = CHECKS[check](mutated)
        self.assertTrue(found, "%s check did not fail on the mutated workflow" % check)
        if needle:
            self.assertTrue(any(needle in v for v in found), "%s: no violation mentions %r in %s" % (check, needle, found))

    # -- the unmutated text holds every property ---------------------------------------------
    def test_every_property_holds(self):
        self.assertEqual(all_violations(self.base()), {})

    # -- trigger ------------------------------------------------------------------------------
    def test_bites_when_pull_request_target_is_added(self):
        bad = mutate(self.base(), r"^on:[ \t]*\n", "on:\n  pull_request_target:\n    branches: [main]\n")
        self.assertBites("trigger", bad, "pull_request_target")

    def test_bites_when_a_pull_request_trigger_is_added(self):
        bad = mutate(self.base(), r"^on:[ \t]*\n", "on:\n  pull_request:\n    branches: [main]\n")
        self.assertBites("trigger", bad, "workflow_run")

    def test_bites_when_a_push_trigger_is_added(self):
        bad = mutate(self.base(), r"^on:[ \t]*\n", "on:\n  push:\n    branches: [main]\n")
        self.assertBites("trigger", bad, "workflow_run")

    def test_bites_when_it_listens_to_another_workflow(self):
        bad = mutate(self.base(), r"^(\s*)workflows:.*$", r"\1workflows: [CI, Other]")
        self.assertBites("trigger", bad, "[CI]")

    def test_bites_when_it_runs_on_more_than_completed(self):
        bad = mutate(self.base(), r"^(\s*)types:.*$", r"\1types: [completed, requested]")
        self.assertBites("trigger", bad, "[completed]")

    def test_a_comment_naming_pull_request_target_is_allowed(self):
        text = "# never pull_request_target here\n" + self.base()
        self.assertEqual(check_trigger(text), [])

    # -- permissions --------------------------------------------------------------------------
    def test_bites_when_a_write_scope_is_added(self):
        bad = mutate(self.base(), r"^permissions:[ \t]*\n", "permissions:\n  pull-requests: write\n")
        self.assertBites("permissions", bad)

    def test_bites_when_contents_becomes_write(self):
        bad = mutate(self.base(), r"contents: read", "contents: write")
        self.assertBites("permissions", bad)

    def test_bites_when_checks_or_actions_are_missing(self):
        self.assertBites("permissions", mutate(self.base(), r"^\s*checks: read\n", ""))
        self.assertBites("permissions", mutate(self.base(), r"actions: write", "actions: read"))

    def test_bites_on_a_job_level_permissions_block(self):
        bad = mutate(self.base(), r"^(    runs-on:.*)$", "\\1\n    permissions:\n      actions: write")
        self.assertBites("permissions", bad)

    # -- checkout -----------------------------------------------------------------------------
    def test_bites_when_checkout_uses_the_pr_head(self):
        bad = mutate(self.base(), r"^(\s*ref:)\s*main\b.*$", r"\1 ${{ github.event.workflow_run.head_sha }}")
        self.assertBites("checkouts", bad)
        self.assertBites("event fields", bad, "head_sha")

    def test_bites_when_the_checkout_has_no_ref(self):
        bad = drop_key(self.base(), "ref")
        self.assertBites("checkouts", bad, "ref: main")

    def test_bites_when_the_ref_is_not_literally_main(self):
        bad = mutate(self.base(), r"^(\s*ref:)\s*main\b.*$", r"\1 ${{ github.ref }}")
        self.assertBites("checkouts", bad, "ref: main")

    def test_bites_when_a_second_plain_checkout_is_added(self):
        self.assertBites("checkouts", with_plain_second_checkout(self.base()), "ref: main")

    def test_bites_when_credentials_persist(self):
        bad = mutate(self.base(), r"^(\s*persist-credentials:).*$", r"\1 true")
        self.assertBites("checkouts", bad, "persist-credentials")
        self.assertBites("checkouts", drop_key(self.base(), "persist-credentials"), "persist-credentials")

    def test_bites_when_the_sparse_checkout_is_dropped_or_reaches_outside_scripts(self):
        self.assertBites("checkouts", drop_key(self.base(), "sparse-checkout"), "sparse")
        self.assertBites("checkouts", add_sparse_path(self.base(), "macOS"), "macOS")

    def test_bites_on_a_merge_ref_or_head_branch_mention(self):
        for token in ("refs/pull/1/merge", "github.event.workflow_run.head_branch", "github.head_ref", "head_repository"):
            with self.subTest(token):
                self.assertBites("checkouts", self.base() + "\n      - run: echo %s\n" % token)

    # -- expressions --------------------------------------------------------------------------
    def test_bites_when_an_attacker_controlled_field_is_interpolated_into_a_run_block(self):
        bad = with_expression_in_run(self.base())
        self.assertBites("no expressions in run", bad, "run:")
        self.assertBites("event fields", bad, "display_title")

    def test_bites_on_a_non_allow_listed_field_even_outside_run(self):
        bad = mutate(self.base(), r"github\.event\.workflow_run\.id\b", "github.event.workflow_run.head_commit.message")
        self.assertBites("event fields", bad, "head_commit")

    def test_bites_when_the_whole_event_object_is_used(self):
        bad = mutate(self.base(), r"github\.event\.workflow_run\.id\b", "toJSON(github.event.workflow_run)")
        self.assertBites("event fields", bad, "whole")

    # -- job condition ------------------------------------------------------------------------
    def test_bites_when_the_run_attempt_clause_is_dropped(self):
        bad = mutate(self.base(), r"run_attempt\s*==\s*1\b", "run_attempt >= 1")
        self.assertBites("job condition", bad, "run_attempt")

    def test_bites_when_a_conclusion_or_event_is_dropped_from_the_condition(self):
        for token in ("'failure'", "'cancelled'", "'pull_request'", "'push'", "'workflow_dispatch'"):
            with self.subTest(token):
                bad = mutate(self.base(), re.escape(token), "'x'", count=0)
                self.assertBites("job condition", bad, token)

    def test_bites_without_a_job_condition(self):
        bad = mutate(self.base(), r"^    if:.*\n(?:      .*\n)*", "")
        self.assertBites("job condition", bad)

    # -- the script ---------------------------------------------------------------------------
    def test_bites_when_the_script_or_run_id_is_not_passed(self):
        self.assertBites("script step", mutate(self.base(), r"--run-id", "--run"))
        # The run line, not the sparse-checkout line, which may name the same file.
        self.assertBites("script step", mutate(self.base(), r"(python3 (?:-I )?)scripts/ci_rerun_lost_runners\.py", r"\1scripts/other.py"))


class SyntheticWorkflowPolicyTests(WorkflowPolicyChecks, unittest.TestCase):
    def base(self):
        return GOOD


class RealWorkflowPolicyTests(WorkflowPolicyChecks, unittest.TestCase):
    def base(self):
        return real_text()

    def test_the_workflow_file_exists(self):
        self.assertTrue(WORKFLOW.is_file(), "%s does not exist" % WORKFLOW)


if __name__ == "__main__":
    unittest.main()
