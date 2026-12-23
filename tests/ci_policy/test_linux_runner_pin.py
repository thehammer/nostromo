"""Every runner is pinned to an explicit image, never `*-latest`.

`ubuntu-latest` rolled to 26.04 on 2026-11-16 and broke the PTY tests in
tests/mcp_terminal_guards.rs (the shell prints OSC 3008 markers). Those tests now strip OSC
sequences and always run against a shell that prints them, so they no longer depend on the image;
the pin stays anyway, on purpose: a pin is a feature. A runner image changes the compiler
environment, the system shell, the preinstalled tools and the Python the policy suites run under,
and a rollover should show up as a diff in the pull request that bumps it, not as an unexplained
red on an unrelated PR.

To bump an image deliberately: change the literal in every workflow (this test lists them), dispatch
`ci.yml` (and any other workflow you touched) on the branch (`gh workflow run ci.yml --ref <branch>`),
and merge only when it is green. Never replace the pin with `*-latest`.

Accepted: `ubuntu-NN.NN`, `macos-NN`, `windows-YYYY`. A `runs-on` expression is checked on each
quoted literal it can yield, and an expression with no literal at all (`${{ matrix.os }}`) is
rejected: what it yields cannot be checked here. Inside an expression the literals `'true'` and
`'false'` (output comparisons) and the job-result names (`'success'`, `'failure'`, `'cancelled'`,
`'skipped'`) are conditions, not runners: the macOS-capable jobs pick their runner with
`... && needs.rust-fmt.result != 'failure' && 'macos-26' || 'ubuntu-24.04'` so a failed `Rust format`
takes no macOS runner. Anything else, `'ubuntu-latest'` and `'macos-latest'` included, is still a runner
and must be explicit. (A plain `runs-on: failure` is not an expression and is rejected.)

One custom label is accepted, in one place: `nostromo-macos-vm`, the self-hosted macOS pool, as a
quoted literal inside a `runs-on` expression in `ci.yml` (`violations("ci.yml", text)`). Every other
workflow file, every other custom label (`self-hosted`, `nostromo-macos-vm2`, `my-mac`) and the label
as a plain, non-expression `runs-on` value stay rejected, so no other workflow can quietly start
running on the pool. tests/ci_policy/test_self_hosted_runners.py owns where in `ci.yml` it may appear.

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_linux_runner_pin.py' -v
"""

import re
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"
RUNS_ON = re.compile(r"^\s*runs-on:\s*(.+?)\s*$", re.M)
QUOTED = re.compile(r"'([^']*)'")
EXPLICIT_RUNNER = re.compile(r"^(ubuntu-\d\d\.\d\d|macos-\d+|windows-\d{4})$")
# Quoted literals in a `runs-on` expression that are conditions, not runner images.
NOT_RUNNERS = ("true", "false", "success", "failure", "cancelled", "skipped")
# The self-hosted macOS pool's label: a literal runner inside a `runs-on` expression, in this file only.
POOL_LABEL = "nostromo-macos-vm"
POOL_WORKFLOW = "ci.yml"


def workflow_files(directory):
    """Every workflow file: GitHub reads both `.yml` and `.yaml`."""
    return sorted(directory.glob("*.y*ml"))


def violations(name, text):
    out = []
    for runner in RUNS_ON.findall(text):
        # A comment after the value is not part of it.
        runner = re.sub(r"\s+#.*$", "", runner)
        in_expression = runner.startswith("${{")
        if in_expression:
            # An expression (`${{ cond && 'macos-26' || 'ubuntu-24.04' }}`) is checked on each
            # quoted literal it can yield; one that yields no literal cannot be checked.
            runners = [q for q in QUOTED.findall(runner) if q not in NOT_RUNNERS]
            if not runners:
                out.append(f"{name}: runs-on {runner!r} is an expression with no literal runner to check")
        else:
            runners = [runner.strip("'\"")]
        for r in runners:
            if in_expression and name == POOL_WORKFLOW and r == POOL_LABEL:
                continue
            if not EXPLICIT_RUNNER.match(r):
                out.append(f"{name}: runs-on {r!r} is not an explicit ubuntu-NN.NN, macos-NN or windows-YYYY")
    return out


class LinuxRunnerPinTests(unittest.TestCase):
    def test_real_workflows_pinned(self):
        files = workflow_files(WORKFLOWS)
        self.assertTrue(files)
        found = 0
        out = []
        for f in files:
            text = f.read_text()
            found += len(RUNS_ON.findall(text))
            out += violations(f.name, text)
        self.assertGreater(found, 0)
        self.assertEqual(out, [])


class LinuxRunnerPinBitesTests(unittest.TestCase):
    def test_pinned_passes(self):
        self.assertEqual(violations("x", "    runs-on: ubuntu-24.04\n    runs-on: macos-26\n"), [])

    def test_latest_fails(self):
        self.assertTrue(violations("x", "    runs-on: ubuntu-latest\n"))

    def test_other_latest_linux_fails(self):
        self.assertTrue(violations("x", "    runs-on: ubuntu-slim-latest\n"))

    def test_expression_literals_are_checked(self):
        ok = "    runs-on: ${{ needs.c.outputs.s == 'true' && 'macos-26' || 'ubuntu-24.04' }}\n"
        self.assertEqual(violations("x", ok), [])
        self.assertTrue(violations("x", ok.replace("ubuntu-24.04", "ubuntu-latest")))

    def test_job_result_literals_in_an_expression_are_conditions_not_runners(self):
        guarded = ("    runs-on: ${{ needs.changes.outputs.kit == 'true' && needs.rust-fmt.result != 'failure' "
                   "&& 'macos-26' || 'ubuntu-24.04' }}\n")
        self.assertEqual(violations("x", guarded), [])
        for result in ("success", "failure", "cancelled", "skipped"):
            with self.subTest(result=result):
                line = "    runs-on: ${{ needs.a.result == '%s' && 'macos-26' || 'ubuntu-24.04' }}\n" % result
                self.assertEqual(violations("x", line), [])

    def test_a_guarded_expression_still_rejects_a_floating_runner_on_either_branch(self):
        guarded = ("    runs-on: ${{ needs.changes.outputs.kit == 'true' && needs.rust-fmt.result != 'failure' "
                   "&& 'macos-26' || 'ubuntu-24.04' }}\n")
        for bad in ("macos-latest", "ubuntu-latest", "macos-26-xlarge-latest", "ubuntu-24"):
            for old in ("'macos-26'", "'ubuntu-24.04'"):
                with self.subTest(runner=bad, branch=old):
                    self.assertTrue(violations("x", guarded.replace(old, "'%s'" % bad)))

    def test_only_job_result_names_are_exempt_not_other_words(self):
        # The exemption is a fixed list, not "anything that is not a runner".
        for word in ("failed", "ok", "Failure", "neutral", "timed_out"):
            with self.subTest(word=word):
                line = "    runs-on: ${{ needs.a.result == '%s' && 'macos-26' || 'ubuntu-24.04' }}\n" % word
                self.assertTrue(violations("x", line))

    def test_a_job_result_name_is_not_a_runner_outside_an_expression(self):
        for word in ("failure", "success", "true"):
            with self.subTest(word=word):
                self.assertTrue(violations("x", "    runs-on: %s\n" % word))
                self.assertTrue(violations("x", "    runs-on: '%s'\n" % word))

    def test_a_job_result_literal_alone_in_an_expression_is_not_a_runner_to_check(self):
        # An expression whose only literal is a job result yields no runner at all: rejected.
        self.assertTrue(violations("x", "    runs-on: ${{ needs.a.result == 'failure' && matrix.os }}\n"))

    def test_the_python_tooling_macos_switch_is_pinned_on_both_branches(self):
        ok = ("    runs-on: ${{ needs.changes.outputs.pymac == 'true' && needs.rust-fmt.result != 'failure' "
              "&& 'macos-26' || 'ubuntu-24.04' }}\n")
        self.assertEqual(violations("x", ok), [])
        self.assertTrue(violations("x", ok.replace("'macos-26'", "'macos-latest'")))
        self.assertTrue(violations("x", ok.replace("'ubuntu-24.04'", "'ubuntu-latest'")))
        self.assertTrue(violations("x", ok.replace("'macos-26'", "'macos-26-xlarge-latest'")))

    def test_the_real_python_tooling_macos_runs_on_is_checked_literal_by_literal(self):
        text = (WORKFLOWS / "ci.yml").read_text()
        line = next(l for l in text.splitlines() if "outputs.pymac == 'true'" in l and "'macos-26'" in l)
        self.assertEqual(violations("ci.yml", line + "\n"), [])
        self.assertTrue(violations("ci.yml", line.replace("'macos-26'", "'macos-latest'") + "\n"))
        self.assertTrue(violations("ci.yml", line.replace("'ubuntu-24.04'", "'ubuntu-latest'") + "\n"))

    def test_the_real_python_linux_and_aggregate_jobs_are_pinned_ubuntu(self):
        text = (WORKFLOWS / "ci.yml").read_text()
        for key in ("python-tooling-linux", "python-tooling"):
            block = re.search(r"(?ms)^  %s:\n.*?(?=^  [A-Za-z0-9_-]+:\n|\Z)" % re.escape(key), text).group(0)
            runs_on = RUNS_ON.findall(block)
            with self.subTest(job=key):
                self.assertEqual(runs_on, ["ubuntu-24.04"])
                self.assertTrue(violations("ci.yml", block.replace("ubuntu-24.04", "ubuntu-latest", 1)))

    def test_unversioned_fails(self):
        self.assertTrue(violations("x", "    runs-on: ubuntu-24\n"))

    def test_macos_latest_and_windows_latest_fail(self):
        self.assertTrue(violations("x", "    runs-on: macos-latest\n"))
        self.assertTrue(violations("x", "    runs-on: macos-26-xlarge-latest\n"))
        self.assertTrue(violations("x", "    runs-on: windows-latest\n"))
        self.assertEqual(violations("x", "    runs-on: windows-2025\n"), [])

    def test_a_matrix_expression_is_rejected_because_it_yields_no_literal(self):
        text = "    strategy:\n      matrix:\n        os: [ubuntu-latest, macos-26]\n    runs-on: ${{ matrix.os }}\n"
        self.assertTrue(violations("x", text))

    def test_an_expression_literal_hiding_behind_a_matrix_is_still_checked(self):
        text = "    runs-on: ${{ matrix.big && 'ubuntu-latest' || matrix.os }}\n"
        self.assertTrue(violations("x", text))

    def test_a_flow_list_of_labels_fails(self):
        self.assertTrue(violations("x", "    runs-on: [self-hosted, linux]\n"))

    def test_a_trailing_comment_does_not_hide_or_cause_a_violation(self):
        self.assertEqual(violations("x", "    runs-on: ubuntu-24.04  # pinned\n"), [])
        self.assertTrue(violations("x", "    runs-on: ubuntu-latest  # ubuntu-24.04\n"))


POOL_EXPR = (
    "    runs-on: ${{ needs.changes.outputs.mac == 'true' && needs.rust-fmt.result != 'failure' && "
    "(needs.changes.outputs.sh_mac == 'true' && 'nostromo-macos-vm' || 'macos-26') || 'ubuntu-24.04' }}\n"
)


class SelfHostedLabelTests(unittest.TestCase):
    def test_the_pool_label_is_accepted_in_a_runs_on_expression_in_ci_yml(self):
        self.assertEqual(violations("ci.yml", POOL_EXPR), [])

    def test_the_pool_label_is_rejected_in_any_other_workflow_file(self):
        for name in ("deep-fuzz.yml", "macos-launch-smoke.yml", "ci-rerun-lost-runners.yml", "x", "ci.yaml", "my-ci.yml"):
            with self.subTest(name=name):
                self.assertTrue(violations(name, POOL_EXPR))

    def test_another_custom_label_is_rejected_even_in_ci_yml(self):
        for label in ("nostromo-macos-vm2", "nostromo-macos-vm-2", "self-hosted", "my-mac", "Nostromo-macos-vm",
                      "nostromo-macos", "xnostromo-macos-vm"):
            with self.subTest(label=label):
                self.assertTrue(violations("ci.yml", POOL_EXPR.replace("nostromo-macos-vm", label)))

    def test_a_second_custom_label_beside_the_pool_label_is_rejected(self):
        self.assertTrue(violations("ci.yml", POOL_EXPR.replace("'macos-26'", "'self-hosted'")))

    def test_the_pool_label_alone_as_a_plain_runs_on_value_is_rejected_everywhere(self):
        for name in ("ci.yml", "deep-fuzz.yml"):
            for value in ("nostromo-macos-vm", "'nostromo-macos-vm'", '"nostromo-macos-vm"'):
                with self.subTest(name=name, value=value):
                    self.assertTrue(violations(name, "    runs-on: %s\n" % value))

    def test_the_pool_label_in_a_flow_list_is_rejected_everywhere(self):
        for name in ("ci.yml", "deep-fuzz.yml"):
            with self.subTest(name=name):
                self.assertTrue(violations(name, "    runs-on: [self-hosted, nostromo-macos-vm]\n"))

    def test_the_pool_label_does_not_loosen_the_checks_on_the_other_literals(self):
        for bad, old in (("macos-latest", "'macos-26'"), ("ubuntu-latest", "'ubuntu-24.04'")):
            with self.subTest(runner=bad):
                self.assertTrue(violations("ci.yml", POOL_EXPR.replace(old, "'%s'" % bad)))

    def test_the_label_in_a_trailing_comment_does_not_make_a_plain_value_acceptable(self):
        self.assertTrue(violations("ci.yml", "    runs-on: ubuntu-latest  # nostromo-macos-vm\n"))


class WorkflowGlobTests(unittest.TestCase):
    def test_yaml_spelled_both_ways_is_found(self):
        with tempfile.TemporaryDirectory() as tmp:
            for name in ("a.yml", "b.yaml", "c.txt", "d.yml.bak"):
                (Path(tmp) / name).write_text("")
            self.assertEqual([f.name for f in workflow_files(Path(tmp))], ["a.yml", "b.yaml"])


if __name__ == "__main__":
    unittest.main()
