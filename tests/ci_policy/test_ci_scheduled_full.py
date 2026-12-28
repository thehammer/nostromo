"""The scheduled full run dispatcher (`scripts/ci_scheduled_full.py`, `ci-scheduled-full.yml`).

`decide` is a table, `main()` runs against a fake API (the only write it may make is the one dispatch
of `ci.yml` on `main` with `only=all`), and the workflow, which holds `actions: write`, is checked as
text (no YAML parser here) with a "bites" mutation per property, on a synthetic good workflow and on
the real file. The text helpers are reused by `test_ci_main_alert.py`.

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_scheduled_full.py' -v
"""

import contextlib
import io
import re
import tempfile
import unittest
from pathlib import Path

import test_ci_main_runs as mrt
from test_ci_main_runs import REPO, ROOT, RunsApi, full, sha
from workflow_steps import step_blocks, uses_steps

WORKFLOW = ROOT / ".github" / "workflows" / "ci-scheduled-full.yml"
EVERY_4H = "23 */4 * * *"
NIGHTLY = "13 10 * * *"
CHECKOUT = "actions/checkout@11d5960a326750d5838078e36cf38b85af677262"
DISPATCH = ("POST", "/repos/o/r/actions/workflows/ci.yml/dispatches", {"ref": "main", "inputs": {"only": "all"}})
MAIN = sha(500)


def sf():
    return mrt.load("ci_scheduled_full")


def done(head_sha, run_id=10, conclusion="success"):
    return full(run_id, head_sha=head_sha, conclusion=conclusion)


ACTIVE = [full(20, status="in_progress")]

# (name, dispatch?, event, cron, force, active runs, last run)
ROWS = [
    ("4-hour cron, main unmoved", False, "schedule", EVERY_4H, False, [], done(MAIN)),
    ("4-hour cron, main unmoved since a red run", False, "schedule", EVERY_4H, False, [],
     done(MAIN, conclusion="failure")),
    ("4-hour cron, main moved", True, "schedule", EVERY_4H, False, [], done(sha(1))),
    ("4-hour cron, no earlier full run", True, "schedule", EVERY_4H, False, [], None),
    ("4-hour cron, moved but a full run is active", False, "schedule", EVERY_4H, False, ACTIVE, done(sha(1))),
    ("4-hour cron, active and no earlier run", False, "schedule", EVERY_4H, False, ACTIVE, None),
    ("nightly, main unmoved", True, "schedule", NIGHTLY, False, [], done(MAIN)),
    ("nightly, main moved", True, "schedule", NIGHTLY, False, [], done(sha(1))),
    ("nightly, a full run is active", False, "schedule", NIGHTLY, False, ACTIVE, done(sha(1))),
    ("force is ignored on a schedule (unmoved)", False, "schedule", EVERY_4H, True, [], done(MAIN)),
    ("force is ignored on a schedule (active)", False, "schedule", NIGHTLY, True, ACTIVE, done(sha(1))),
    ("manual force, unmoved", True, "workflow_dispatch", "", True, [], done(MAIN)),
    ("manual force, even with a full run active", True, "workflow_dispatch", "", True, ACTIVE, done(MAIN)),
    ("manual without force, unmoved", False, "workflow_dispatch", "", False, [], done(MAIN)),
    ("manual without force, moved", True, "workflow_dispatch", "", False, [], done(sha(1))),
    ("manual without force, active", False, "workflow_dispatch", "", False, ACTIVE, done(sha(1))),
    ("unknown cron", False, "schedule", "0 0 * * *", False, [], done(sha(1))),
    ("empty cron", False, "schedule", "", False, [], None),
    ("unknown event", False, "push", "", False, [], done(sha(1))),
    ("unknown event with force", False, "pull_request", "", True, [], None),
]


class DecideTests(unittest.TestCase):
    def test_every_row_of_the_decision_table(self):
        for name, expected, event, cron, force, active, last in ROWS:
            with self.subTest(name):
                dispatch, reason = sf().decide(event, cron, force, MAIN, list(active), last)
                self.assertIs(dispatch, expected, reason)
                self.assertIsInstance(reason, str)
                self.assertTrue(reason.strip(), "every decision states a reason")

    def test_the_cron_constants(self):
        self.assertEqual((sf().EVERY_4H_CRON, sf().NIGHTLY_CRON), (EVERY_4H, NIGHTLY))


class FakeApi(RunsApi):
    def __init__(self, runs=(), head=MAIN):
        super().__init__(runs)
        self.head = head

    def read(self, path):
        if path == "/repos/%s/commits/main" % REPO:
            return {"sha": self.head}
        return super().read(path)

    def write(self, method, path, body):
        return None


class MainTests(unittest.TestCase):
    def call(self, runs=(), env=None, argv=()):
        api = FakeApi(runs)
        out, err = io.StringIO(), io.StringIO()
        mod = sf()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = mod.main(["--repo", REPO, *argv], env=env or {}, api=api)
        return code, out.getvalue(), api

    def cron(self, cron, **extra):
        return dict(EVENT_NAME="schedule", SCHEDULE=cron, GITHUB_TOKEN="t", **extra)

    def test_a_moved_main_dispatches_ci_on_main_with_only_all_exactly_once(self):
        code, out, api = self.call([done(sha(1))], self.cron(EVERY_4H))
        self.assertEqual(code, 0)
        self.assertEqual(api.writes(), [DISPATCH])
        self.assertIn("dispatched", out)

    def test_an_unmoved_main_dispatches_nothing_and_exits_0(self):
        code, out, api = self.call([done(MAIN)], self.cron(EVERY_4H))
        self.assertEqual((code, api.writes()), (0, []))
        self.assertNotIn("dispatched", out)
        self.assertTrue(out.strip())

    def test_the_last_full_run_is_the_newest_finished_one_not_cancelled_or_human(self):
        runs = [
            done(sha(1), 10),
            done(MAIN, 11, conclusion="cancelled"),
            full(12, head_sha=MAIN, actor="thehammer"),
        ]
        _, _, api = self.call(runs, self.cron(EVERY_4H))
        self.assertEqual(api.writes(), [DISPATCH])

    def test_a_queued_full_run_blocks_even_the_nightly(self):
        code, _, api = self.call([full(12, status="queued")], self.cron(NIGHTLY))
        self.assertEqual((code, api.writes()), (0, []))

    def test_force_true_is_read_from_the_environment(self):
        for value, expected in (("true", [DISPATCH]), ("false", []), ("", [])):
            with self.subTest(value):
                env = dict(EVENT_NAME="workflow_dispatch", SCHEDULE="", FORCE=value, GITHUB_TOKEN="t")
                _, _, api = self.call([done(MAIN)], env)
                self.assertEqual(api.writes(), expected)

    def test_no_event_name_behaves_as_a_manual_run_without_force(self):
        _, _, api = self.call([done(MAIN)], {})
        self.assertEqual(api.writes(), [])
        _, _, api = self.call([done(sha(1))], {})
        self.assertEqual(api.writes(), [DISPATCH])

    def test_a_dry_run_writes_nothing(self):
        code, out, api = self.call([done(sha(1))], self.cron(NIGHTLY), argv=["--dry-run"])
        self.assertEqual((code, api.writes()), (0, []))
        self.assertTrue(out.strip())

    def test_the_decision_is_appended_to_the_step_summary(self):
        with tempfile.TemporaryDirectory() as tmp:
            summary = Path(tmp) / "summary"
            summary.write_text("earlier\n")
            self.call([done(MAIN)], self.cron(EVERY_4H, GITHUB_STEP_SUMMARY=str(summary)))
            text = summary.read_text()
        self.assertTrue(text.startswith("earlier\n"))
        self.assertTrue(text[len("earlier\n"):].strip())


# ---------------------------------------------------------------------------
# Workflow text helpers
# ---------------------------------------------------------------------------

def code_of(text):
    """The workflow without comments."""
    lines = [ln for ln in text.splitlines() if not ln.lstrip().startswith("#")]
    return "\n".join(re.sub(r"\s+#.*$", "", ln) for ln in lines) + "\n"


def top_block(text, key):
    """The indented lines under the top-level `key:` of comment-free text, or None."""
    m = re.search(r"(?m)^%s:[ \t]*\n((?:[ \t].*\n|[ \t]*\n)*)" % re.escape(key), text)
    return None if m is None else "\n".join(ln for ln in m.group(1).splitlines() if ln.strip())


def keys_at(block, indent):
    return re.findall(r"(?m)^ {%d}([A-Za-z0-9_-]+):" % indent, block or "")


def scalar(text, key, indent):
    """The value of `key:` at `indent`; a folded or literal block is joined with single spaces."""
    lines = text.splitlines()
    for i, line in enumerate(lines):
        m = re.match(r"^ {%d}(?:- )?%s:[ \t]*(.*?)[ \t]*$" % (indent, re.escape(key)), line)
        if not m:
            continue
        value = m.group(1)
        if value not in ("|", ">", "|-", ">-"):
            return value
        body = []
        for nxt in lines[i + 1:]:
            if nxt.strip() and len(nxt) - len(nxt.lstrip()) <= indent:
                break
            if nxt.strip():
                body.append(nxt.strip())
        return " ".join(body)
    return None


def run_bodies(text):
    """The command of every step that has a `run:`."""
    out = []
    for block in step_blocks(text):
        for line in block.splitlines():
            m = re.match(r"^( *)(- )?run:", line)
            if m:
                out.append(scalar(block, "run", len(m.group(1)) + len(m.group(2) or "")))
    return out


def sparse_paths(block):
    lines = block.splitlines()
    for i, line in enumerate(lines):
        m = re.match(r"^( *)sparse-checkout:[ \t]*(.*?)[ \t]*$", line)
        if not m:
            continue
        if m.group(2) not in ("|", "|-", ">", ">-"):
            return [m.group(2)]
        out = []
        for nxt in lines[i + 1:]:
            if len(nxt) - len(nxt.lstrip()) <= len(m.group(1)):
                break
            out.append(nxt.strip())
        return out
    return []


def common_violations(text, permissions, scripts, command):
    """The properties both new workflows share; `text` is comment-free."""
    out = []
    granted = top_block(text, "permissions")
    if granted is None or sorted(ln.strip() for ln in granted.splitlines()) != sorted(permissions):
        out.append("permissions must be exactly %s" % permissions)
    if re.search(r"(?m)^ +permissions:", text):
        out.append("no job may set its own permissions")
    if len(keys_at(top_block(text, "jobs"), 2)) != 1:
        out.append("exactly one job")
    if scalar(text, "runs-on", 4) != "ubuntu-24.04" or text.count("runs-on:") != 1:
        out.append("runs-on must be ubuntu-24.04")
    if not re.fullmatch(r"\d+", scalar(text, "timeout-minutes", 4) or ""):
        out.append("the job needs timeout-minutes")
    if "secrets." in text or re.search(r"(?m)^ +secrets:", text):
        out.append("no secrets")
    if "nostromo-macos-vm" in text or "self-hosted" in text:
        out.append("no self-hosted label")
    uses = uses_steps(text)
    if len(uses) != 1 or uses[0]["value"] != CHECKOUT:
        out.append("the only action is checkout, pinned by SHA")
    else:
        inputs = uses[0]["inputs"]
        if inputs.get("ref") != "main":
            out.append("checkout must be `ref: main`")
        if inputs.get("persist-credentials") != "false":
            out.append("checkout must not persist credentials")
        if inputs.get("sparse-checkout-cone-mode") != "false":
            out.append("sparse checkout must not use cone mode")
        if sorted(sparse_paths(uses[0]["block"])) != sorted(scripts):
            out.append("sparse checkout must be exactly %s" % scripts)
    runs = run_bodies(text)
    if runs != [command]:
        out.append("the only shell command must be `%s`, found %r" % (command, runs))
    if any("${{" in (r or "") for r in runs):
        out.append("no expression inside `run:`")
    return out


# ---------------------------------------------------------------------------
# ci-scheduled-full.yml
# ---------------------------------------------------------------------------

def violations(text, crons=(EVERY_4H, NIGHTLY)):
    text = code_of(text)
    out = common_violations(
        text,
        ["actions: write", "contents: read"],
        ["scripts/ci_scheduled_full.py", "scripts/ci_main_runs.py"],
        'python3 -I scripts/ci_scheduled_full.py --repo "$GITHUB_REPOSITORY"',
    )
    if re.search(r"(?m)^name:[ \t]*CI[ \t]*$", text):
        out.append("the dispatcher must not be named `CI`")
    on = top_block(text, "on") or ""
    if sorted(keys_at(on, 2)) != ["schedule", "workflow_dispatch"]:
        out.append("triggers must be exactly schedule and workflow_dispatch")
    found = re.findall(r"""(?m)^\s*- cron:[ \t]*["']([^"']*)["'][ \t]*$""", on)
    if sorted(found) != sorted(crons):
        out.append("crons must be exactly %r, found %r" % (list(crons), found))
    if keys_at(on, 6) != ["force"]:
        out.append("the only dispatch input is `force`")
    if scalar(on, "type", 8) != "boolean" or scalar(on, "default", 8) != "false":
        out.append("`force` must be a boolean defaulting to false")
    for line in (
        "GITHUB_TOKEN: ${{ github.token }}",
        "EVENT_NAME: ${{ github.event_name }}",
        "SCHEDULE: ${{ github.event.schedule }}",
        "FORCE: ${{ inputs.force }}",
    ):
        if not re.search(r"(?m)^ +%s$" % re.escape(line), text):
            out.append("the step env must have `%s`" % line)
    return out


GOOD = """name: CI scheduled full run
# comment
on:
  schedule:
    - cron: "23 */4 * * *"
    - cron: "13 10 * * *"
  workflow_dispatch:
    inputs:
      force:
        description: Dispatch even if main has not moved
        type: boolean
        default: false

permissions:
  actions: write
  contents: read

jobs:
  dispatch:
    name: Dispatch the full run
    # Pinned, not ubuntu-latest.
    runs-on: ubuntu-24.04
    timeout-minutes: 5
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0
        with:
          ref: main
          persist-credentials: false
          sparse-checkout: |
            scripts/ci_scheduled_full.py
            scripts/ci_main_runs.py
          sparse-checkout-cone-mode: false

      - name: Dispatch
        env:
          GITHUB_TOKEN: ${{ github.token }}
          EVENT_NAME: ${{ github.event_name }}
          SCHEDULE: ${{ github.event.schedule }}
          FORCE: ${{ inputs.force }}
        run: python3 -I scripts/ci_scheduled_full.py --repo "$GITHUB_REPOSITORY"
"""

# (name, old, new)
MUTATIONS = [
    ("a push trigger is added", "on:\n", "on:\n  push:\n"),
    ("pull_request_target is added", "on:\n", "on:\n  pull_request_target:\n"),
    ("a cron drifts", '"23 */4 * * *"', '"23 */2 * * *"'),
    ("the nightly cron is dropped", '    - cron: "13 10 * * *"\n', ""),
    ("force is not boolean", "type: boolean", "type: string"),
    ("force defaults to true", "default: false", "default: true"),
    ("a second input appears", "      force:\n", "      ref:\n        type: string\n      force:\n"),
    ("contents becomes writable", "contents: read", "contents: write"),
    ("an extra permission", "  contents: read\n", "  contents: read\n  issues: write\n"),
    ("a job widens permissions", "    timeout-minutes: 5\n",
     "    timeout-minutes: 5\n    permissions:\n      contents: write\n"),
    ("the runner floats", "runs-on: ubuntu-24.04", "runs-on: ubuntu-latest"),
    ("a self-hosted label", "runs-on: ubuntu-24.04", "runs-on: nostromo-macos-vm"),
    ("the timeout is removed", "    timeout-minutes: 5\n", ""),
    ("a secret is read", "${{ github.token }}", "${{ secrets.PAT }}"),
    ("the action is unpinned", "@11d5960a326750d5838078e36cf38b85af677262", "@v4"),
    ("another ref is checked out", "ref: main", "ref: ${{ github.ref }}"),
    ("credentials persist", "persist-credentials: false", "persist-credentials: true"),
    ("an extra path is checked out", "            scripts/ci_main_runs.py\n",
     "            scripts/ci_main_runs.py\n            .\n"),
    ("cone mode", "sparse-checkout-cone-mode: false", "sparse-checkout-cone-mode: true"),
    ("an expression in run", '--repo "$GITHUB_REPOSITORY"', '--repo "${{ github.repository }}"'),
    ("a second command", "        run: python3", "        run: echo hi\n      - name: x\n        run: python3"),
    ("force is not passed on", "          FORCE: ${{ inputs.force }}\n", ""),
    ("it takes the CI name", "name: CI scheduled full run", "name: CI"),
]


class BitesMixin:
    def assert_bites(self, text, check, mutations):
        self.assertEqual(check(text), [], "the baseline must be clean")
        for name, old, new in mutations:
            with self.subTest(name):
                self.assertIn(old, text, "the mutation must apply")
                self.assertTrue(check(text.replace(old, new, 1)), "the check did not bite: " + name)


class WorkflowTests(BitesMixin, unittest.TestCase):
    def test_the_checks_bite_on_a_synthetic_good_workflow(self):
        self.assert_bites(GOOD, violations, MUTATIONS)

    def test_the_real_workflow_passes(self):
        self.assertEqual(violations(WORKFLOW.read_text()), [])

    def test_the_real_workflow_crons_are_the_script_constants(self):
        crons = (sf().EVERY_4H_CRON, sf().NIGHTLY_CRON)
        self.assertEqual(violations(WORKFLOW.read_text(), crons), [])
        self.assertTrue(violations(WORKFLOW.read_text(), ("1 * * * *", crons[1])))

    def test_the_checks_bite_on_the_real_workflow(self):
        # Comment-free, so a pinned action's version comment or a commented-out line cannot hide a mutation.
        self.assert_bites(code_of(WORKFLOW.read_text()), violations, MUTATIONS)


if __name__ == "__main__":
    unittest.main()
