"""Pull requests take no macOS runner unless labelled `run-macos`; `main` runs the macOS checks.

The behaviour of the classifier step is in test_changes_job_classify_step.py and the launch smoke's
rule is also in test_macos_launch_smoke_workflow.py. This file holds what keeps the rule from being
lost by a later workflow edit: every way a pull request could reach a macOS runner, the required check
names, and the marker step that `make ci-remote` reads. Each rule is a check function over the workflow
text, tried on the real file and, in a "bites" test, on a mutation that must trip it. Stdlib only.

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_pr_macos_deferral.py' -v
"""

import importlib.util
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

import test_ci_dispatch as d
import test_rust_test_hang_guard as hg
import test_swift_runner_choice as sw

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"
CI_YML = WORKFLOWS / "ci.yml"
SMOKE_YML = WORKFLOWS / "macos-launch-smoke.yml"
CI_REMOTE = ROOT / "scripts" / "ci_remote.py"

LABEL = "run-macos"
LABEL_IF = ("github.event_name != 'pull_request' || "
            "contains(github.event.pull_request.labels.*.name, 'run-macos')")
RUN_MACOS = ("${{ github.event_name == 'pull_request' && "
             "contains(github.event.pull_request.labels.*.name, 'run-macos') }}")
DEFERRED_STEP = "macOS checks deferred to main"
DEFERRED_IF = "steps.classify.outputs.deferred == 'true'"
# The outputs an unlabelled pull request has forced to `false`.
FORCED_OUTPUTS = ("mac", "kit", "ios", "pymac", "rsmac", "bundle", "archive")
REQUIRED_SWIFT_AND_BUILD = ("Build & Lint", "Swift tests (Mac app)", "Swift tests (NostromoKit)",
                            "iOS simulator build")


# ---------------------------------------------------------------------------
# Text helpers
# ---------------------------------------------------------------------------

def job_if(block):
    """A job block's job-level `if:` as one line, without quotes or `${{ }}`; None if it has none."""
    raw = d._job_level(block, "if")
    if raw is None:
        return None
    if raw in (">", ">-", "|", "|-"):
        m = re.search(r"(?m)^    if:.*\n((?:      .*\n?)+)", block)
        raw = " ".join(line.strip() for line in m.group(1).splitlines()) if m else ""
    value = d._unquote(raw.strip())
    m = re.fullmatch(r"\$\{\{\s*(.*?)\s*\}\}", value)
    return m.group(1) if m else value


def runs_on(block):
    """The whole `runs-on:` value, including a block list or mapping under it."""
    m = re.search(r"(?m)^    runs-on:(.*(?:\n      .*)*)", block)
    return "" if m is None else m.group(1).strip()


def can_take_macos(block):
    value = runs_on(block)
    if "macos" in value:
        return True
    # A runner chosen elsewhere in the job (a matrix, say) cannot be read from `runs-on` alone.
    return bool(re.search(r"\b(?:matrix|inputs|vars)\.", value)) and "macos" in block


def triggers_on_pull_request(text):
    stripped = d._strip_comments(text)
    if re.search(r"(?m)^on:[ \t]*\[?[^\n#]*\bpull_request\b", stripped):
        return True
    on = d._top_level_block(text, "on") or []
    return any(re.match(r"^  (?:- )?pull_request\b(?!_)", line) for line in on)


def pull_request_keys(text):
    """The lines nested under `on.pull_request`."""
    out, inside = [], False
    for line in d._top_level_block(text, "on") or []:
        if d._indent(line) <= 2:
            inside = re.match(r"^  pull_request:", line) is not None
            if inside:
                out.append(line.split(":", 1)[1])
        elif inside:
            out.append(line)
    return out


def classify_step(text):
    return hg._step(hg._job(text, "changes"), "Classify changed paths")


def ci_remote_marker():
    spec = importlib.util.spec_from_file_location("ci_remote_for_marker", CI_REMOTE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return getattr(module, "DEFERRED_STEP", None)


def other_workflows():
    return {p.name: p.read_text() for p in sorted(WORKFLOWS.glob("*.y*ml")) if p.name != CI_YML.name}


def all_workflows():
    return dict(other_workflows(), **{CI_YML.name: CI_YML.read_text()})


# ---------------------------------------------------------------------------
# Checks (each returns a list of violation strings)
# ---------------------------------------------------------------------------

def check_ci_macos_jobs_are_gated_on_a_forced_output(text):
    """Every `ci.yml` job that can reach a macOS runner picks it only when one of the outputs that an
    unlabelled pull request has forced to `false` is `true`, and is on ubuntu-24.04 otherwise."""
    out = []
    macos = {k: b for k, b in d._job_blocks(text).items() if can_take_macos(b)}
    if not macos:
        out.append("no job in ci.yml can take a macOS runner; the check is reading the wrong thing")
    for key, block in macos.items():
        value = d._unquote(runs_on(block))
        m = re.fullmatch(r"\$\{\{(.*)\}\}", value, re.S)
        branches = sw._split_top_level(m.group(1).strip(), "||") if m else []
        gate = sw._split_top_level(branches[0], "&&")[0] if branches else ""
        gated = re.fullmatch(r"needs\.changes\.outputs\.(\w+) == 'true'", gate)
        if len(branches) != 2 or branches[-1] != "'ubuntu-24.04'" or not gated or gated.group(1) not in FORCED_OUTPUTS:
            out.append("job `%s` can take a macOS runner on a pull request: runs-on is %r" % (key, value))
    return out


def check_other_workflow_macos_jobs_need_the_label(text):
    """In a workflow other than `ci.yml` that runs on pull requests, a macOS job is skipped unless labelled."""
    if not triggers_on_pull_request(text):
        return []
    return [
        "job `%s` takes a macOS runner on a pull request; its job-level `if:` is %r, expected `%s`"
        % (key, job_if(block), LABEL_IF)
        for key, block in d._job_blocks(text).items()
        if can_take_macos(block) and job_if(block) != LABEL_IF
    ]


def check_no_pull_request_target(text):
    return ["the workflow uses `pull_request_target`"] if "pull_request_target" in d._strip_comments(text) else []


def check_pull_request_declares_no_types(text):
    """With the default types a label alone starts no run; listing types would change which events do."""
    if any(re.search(r"\btypes:", line) for line in pull_request_keys(text)):
        return ["`on.pull_request` declares `types:`"]
    return []


def check_required_checks_are_never_skipped_by_path_or_label(text):
    """A job skipped at job level posts no usable required check, so these names are gated per step."""
    out = []
    blocks = d._job_blocks(text)
    for name in REQUIRED_SWIFT_AND_BUILD:
        keys = [k for k, b in blocks.items() if sw.final_name(d._job_level(b, "name") or "") == name]
        if len(keys) != 1:
            out.append("required check %r is produced by %r, expected exactly one job" % (name, keys))
            continue
        cond = job_if(blocks[keys[0]]) or ""
        if re.search(r"outputs\.|labels|run-macos|RUN_MACOS|deferred", cond):
            out.append("job `%s` (%r) has a job-level `if:` on the classifier or the label: %r"
                       % (keys[0], name, cond))
    return out


def check_run_macos_comes_from_the_label(text):
    values = re.findall(r"(?m)^          RUN_MACOS:[ \t]*(.*?)[ \t]*$", classify_step(text))
    if values != [RUN_MACOS]:
        return ["the classify step's RUN_MACOS is %r, expected `%s`" % (values, RUN_MACOS)]
    return []


def labels_read(text):
    return set(re.findall(r"labels\.\*\.name,\s*'([^']*)'", d._strip_comments(text)))


def check_both_workflows_read_the_same_label(ci_text, smoke_text):
    out = []
    for name, text in (("ci.yml", ci_text), ("macos-launch-smoke.yml", smoke_text)):
        if labels_read(text) != {LABEL}:
            out.append("%s reads the labels %r, expected exactly %r" % (name, sorted(labels_read(text)), LABEL))
    return out


def check_deferred_marker_step(text, marker):
    """The step straight after the classifier that says so, and that `make ci-remote` looks for."""
    steps = d._steps_of(d._job_blocks(text).get("changes", ""))
    names = [d._step_name(s) for s in steps]
    out = []
    if marker != DEFERRED_STEP:
        out.append("scripts/ci_remote.py DEFERRED_STEP is %r, expected %r" % (marker, DEFERRED_STEP))
    if names.count(DEFERRED_STEP) != 1:
        return out + ["job `changes` needs exactly one step named %r" % DEFERRED_STEP]
    at = names.index(DEFERRED_STEP)
    if at == 0 or names[at - 1] != "Classify changed paths":
        out.append("%r must come straight after `Classify changed paths`" % DEFERRED_STEP)
    found = re.findall(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", steps[at])
    if found not in ([DEFERRED_IF], ["${{ %s }}" % DEFERRED_IF]):
        out.append("%r `if:` is %r, expected `%s`" % (DEFERRED_STEP, found, DEFERRED_IF))
    return out


# ---------------------------------------------------------------------------
# Synthetic workflows the bites tests mutate
# ---------------------------------------------------------------------------

GOOD_CI = """on:
  pull_request:
    branches: [main]

jobs:
  changes:
    name: Detect changed paths
    runs-on: ubuntu-24.04
    steps:
      - name: Classify changed paths
        id: classify
        env:
          RUN_MACOS: %s
        run: |
          true
      - name: %s
        if: %s
        run: |
          true
""" % (RUN_MACOS, DEFERRED_STEP, DEFERRED_IF)

GOOD_OTHER = """on:
  pull_request:
    branches: [main]

jobs:
  smoke:
    if: %s
    runs-on: macos-26
""" % LABEL_IF


class Checks(unittest.TestCase):
    def bites(self, check, text, old, new, *args):
        self.assertEqual(check(text, *args), [], "the baseline must pass")
        mutated = text.replace(old, new, 1)
        self.assertNotEqual(mutated, text, "mutation was a no-op: %r" % old)
        self.assertTrue(check(mutated, *args), "%r -> %r went unnoticed" % (old, new))


class CiMacosJobsTests(Checks):
    def setUp(self):
        self.text = CI_YML.read_text()

    def test_every_macos_capable_job_is_gated_on_an_output_a_pull_request_has_forced_off(self):
        self.assertEqual(check_ci_macos_jobs_are_gated_on_a_forced_output(self.text), [])

    def test_bites(self):
        check = check_ci_macos_jobs_are_gated_on_a_forced_output
        first = "runs-on: ${{ needs.changes.outputs.mac == 'true' && "
        for old, new in (
            (first, "runs-on: ${{ needs.changes.outputs.code == 'true' && "),
            (first, "runs-on: ${{ "),
            (first, "runs-on: ${{ needs.changes.outputs.mac == 'true' || "),
            ("|| 'ubuntu-24.04' }}", "|| 'macos-26' }}"),
            ("    runs-on: ubuntu-24.04\n", "    runs-on: macos-26\n"),
            ("    runs-on: ubuntu-24.04\n", "    runs-on: nostromo-macos-vm\n"),
            ("    runs-on: ubuntu-24.04\n", "    runs-on: [self-hosted, nostromo-macos-vm]\n"),
        ):
            with self.subTest(old=old, new=new):
                self.bites(check, self.text, old, new)


class OtherWorkflowTests(Checks):
    def test_every_other_workflows_macos_job_needs_the_label_on_a_pull_request(self):
        for name, text in other_workflows().items():
            with self.subTest(workflow=name):
                self.assertEqual(check_other_workflow_macos_jobs_need_the_label(text), [])

    def test_bites(self):
        check = check_other_workflow_macos_jobs_need_the_label
        for old, new in (
            ("    if: %s\n" % LABEL_IF, ""),
            (LABEL_IF, "always()"),
            (LABEL_IF, LABEL_IF + " || true"),
            ("'run-macos'", "'macos'"),
        ):
            with self.subTest(old=old, new=new):
                self.bites(check, GOOD_OTHER, old, new)

    def test_bites_whatever_form_the_trigger_takes(self):
        unguarded = "jobs:\n  smoke:\n    runs-on: macos-26\n"
        for on in ("on: pull_request\n", "on: [push, pull_request]\n", "on:\n  pull_request:\n",
                   "on:\n  - pull_request\n"):
            with self.subTest(on=on):
                self.assertTrue(check_other_workflow_macos_jobs_need_the_label(on + unguarded))
        self.assertEqual(check_other_workflow_macos_jobs_need_the_label("on:\n  push:\n" + unguarded), [])


class TriggerTests(Checks):
    def test_no_workflow_uses_pull_request_target(self):
        for name, text in all_workflows().items():
            with self.subTest(workflow=name):
                self.assertEqual(check_no_pull_request_target(text), [])

    def test_the_pull_request_target_check_bites(self):
        self.bites(check_no_pull_request_target, CI_YML.read_text(), "  pull_request:\n", "  pull_request_target:\n")

    def test_the_gated_workflows_declare_no_pull_request_types(self):
        for path in (CI_YML, SMOKE_YML):
            with self.subTest(workflow=path.name):
                self.assertEqual(check_pull_request_declares_no_types(path.read_text()), [])

    def test_the_types_check_bites(self):
        for path in (CI_YML, SMOKE_YML):
            for new in ("  pull_request:\n    types: [labeled]\n", "  pull_request:\n    types:\n      - labeled\n"):
                with self.subTest(workflow=path.name, new=new):
                    self.bites(check_pull_request_declares_no_types, path.read_text(), "  pull_request:\n", new)


class RequiredCheckTests(Checks):
    def test_no_required_check_is_skipped_at_job_level_by_path_or_label(self):
        self.assertEqual(check_required_checks_are_never_skipped_by_path_or_label(CI_YML.read_text()), [])

    def test_bites(self):
        text = CI_YML.read_text()
        for key in ("build", "swift-tests-mac", "swift-tests-kit", "ios-simulator-build"):
            for extra in ("needs.changes.outputs.mac == 'true' && ",
                          "contains(github.event.pull_request.labels.*.name, 'run-macos') && "):
                with self.subTest(job=key, extra=extra):
                    mutated = sw.mutate_job(text, key, lambda b: re.sub(
                        r"(?m)^(    if: (?:\$\{\{ )?)", lambda m: m.group(1) + extra, b, count=1))
                    self.assertTrue(check_required_checks_are_never_skipped_by_path_or_label(mutated))


class LabelTests(Checks):
    def test_run_macos_is_exactly_the_label_on_a_pull_request(self):
        self.assertEqual(check_run_macos_comes_from_the_label(CI_YML.read_text()), [])

    def test_the_run_macos_check_bites(self):
        for old, new in (
            ("          RUN_MACOS: %s\n" % RUN_MACOS, ""),
            (RUN_MACOS, "true"),
            ("event_name == 'pull_request' &&", "event_name != 'push' &&"),
            ("'run-macos'", "'macos'"),
        ):
            with self.subTest(old=old, new=new):
                self.bites(check_run_macos_comes_from_the_label, GOOD_CI, old, new)

    def test_ci_and_the_launch_smoke_read_the_same_label(self):
        self.assertEqual(
            check_both_workflows_read_the_same_label(CI_YML.read_text(), SMOKE_YML.read_text()), [])

    def test_the_same_label_check_bites(self):
        check = check_both_workflows_read_the_same_label
        self.assertEqual(check(GOOD_CI, GOOD_OTHER), [])
        self.assertTrue(check(GOOD_CI.replace("'run-macos'", "'macos'"), GOOD_OTHER))
        self.assertTrue(check(GOOD_CI, GOOD_OTHER.replace("'run-macos'", "'macos'")))
        self.assertTrue(check(GOOD_CI, "on:\n  pull_request:\n"))


class DeferredMarkerTests(Checks):
    def test_the_marker_step_exists_and_ci_remote_looks_for_the_same_name(self):
        self.assertEqual(check_deferred_marker_step(CI_YML.read_text(), ci_remote_marker()), [])

    def test_bites(self):
        for old, new in (
            ("- name: %s" % DEFERRED_STEP, "- name: macOS deferred"),
            ("        if: %s\n" % DEFERRED_IF, ""),
            (DEFERRED_IF, "always()"),
            ("      - name: %s\n" % DEFERRED_STEP,
             "      - name: Other\n        run: true\n      - name: %s\n" % DEFERRED_STEP),
        ):
            with self.subTest(old=old, new=new):
                self.bites(check_deferred_marker_step, GOOD_CI, old, new, DEFERRED_STEP)

    def test_bites_when_ci_remote_looks_for_another_name(self):
        self.assertTrue(check_deferred_marker_step(GOOD_CI, "macOS deferred"))
        self.assertTrue(check_deferred_marker_step(GOOD_CI, None))


class DeferredSummaryTests(unittest.TestCase):
    """The marker step's own `run:` block, executed: what a person reads on the PR's run page."""

    def summary(self):
        step = hg._step(hg._job(CI_YML.read_text(), "changes"), DEFERRED_STEP)
        script = hg._run_script(step)
        self.assertNotIn("${{", script)
        with tempfile.TemporaryDirectory() as tmp:
            target = os.path.join(tmp, "summary.md")
            done = subprocess.run(
                ["bash", "-e", "-c", script], cwd=tmp, capture_output=True, text=True, timeout=30,
                env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": tmp, "GITHUB_STEP_SUMMARY": target},
            )
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            with open(target) as f:
                return f.read()

    def test_it_says_nothing_macos_ran_that_green_is_not_compiled_and_how_to_opt_in(self):
        text = self.summary()
        for phrase in ("main", "Swift check", "compiled", "run-macos", "close", "reopen",
                       # Not the literal `make` command: the Swift-job script scan would read it as a call.
                       "ci-remote", "ONLY=swift DISPATCH=1"):
            with self.subTest(phrase):
                self.assertIn(phrase, text)


if __name__ == "__main__":
    unittest.main()
