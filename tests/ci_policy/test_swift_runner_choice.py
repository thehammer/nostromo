"""The Swift jobs must not need a macOS runner when the path classifier skipped their steps.

Docs-only PRs #521 and #522 (2026-11-23, GitHub macOS capacity shortage) sat 40-49 min on
`Mac tests shard N/3` and `Swift tests (NostromoKit)` waiting for a macOS runner to run zero
steps, then failed. The shard, NostromoKit and iOS jobs therefore pick `runs-on` from
its own output of `needs.changes` (`mac` for the shards, `kit`, `ios`). A job-level `if:` on the classifier is NOT the fix: a skipped job
posts its check under the raw `name:` expression, so a required check stays "Expected" (PR #370).

`Python tooling tests` follows the same pattern on the classifier's `code` output: its `runs-on` is
`needs.changes.outputs.code == 'true' && 'macos-26' || 'ubuntu-24.04'` (macOS, pinned, whenever its
steps run; Linux when every step is skipped) and every step but checkout is gated on `code`. The Rust
parts stay on ubuntu-24.04. Each Swift job is gated only on its own output (shards and the
`Swift tests (Mac app)` aggregate on `mac`, NostromoKit on `kit`, iOS on `ios`); nothing reads the
old coarse `swift` output.

Each rule is a check function over the workflow text; the "bites" tests mutate the real file in
memory and require the check to fail. Stdlib only.

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_swift_runner_choice.py' -v
"""

import re
import unittest
from pathlib import Path

import test_ci_dispatch as d

CI_YML = Path(d.CI_YML_PATH)
RUNNER_JOBS = (d.SHARD_JOB, "swift-tests-kit", "ios-simulator-build")
ALL_OUTPUTS = ("swift", "mac", "kit", "ios", "code")
CLASSIFIER_OUTPUT = r"outputs\.(?:swift|mac|kit|ios)\b"
# Check names GitHub branch protection requires on main -> job key whose `name:` yields them
# (on a non-dispatch event). Gating the Rust parts and Python tooling on `code` must not rename any.
REQUIRED = {
    "Build & Lint": "build",
    "Rust format": "rust-fmt",
    "Rust clippy": "rust-clippy",
    "Rust tests": "rust-test",
    "Python tooling tests": "python-tooling",
    "Detect changed paths": "changes",
    "Swift tests (Mac app)": "swift-tests-mac",
    "Swift tests (NostromoKit)": "swift-tests-kit",
    "iOS simulator build": "ios-simulator-build",
}


def check_runs_on_follows_the_classifier(text):
    blocks = d._job_blocks(text)
    out = []
    for key in RUNNER_JOBS:
        got = d._job_level(blocks.get(key, ""), "runs-on")
        if got != d.RUNS_ON[key]:
            out.append("job `%s` runs-on is %r, expected %r" % (key, got, d.RUNS_ON[key]))
    return out


def check_no_job_level_if_on_the_classifier(text):
    blocks = d._job_blocks(text)
    out = []
    for key in RUNNER_JOBS:
        cond = d._job_level(blocks.get(key, ""), "if") or ""
        if re.search(CLASSIFIER_OUTPUT, cond):
            out.append("job `%s` has a job-level `if:` on the classifier: %r" % (key, cond))
    return out


def _split_top_level(expr, op):
    """`expr` split on `op` outside quotes and parentheses (GitHub expression syntax: strings are
    single-quoted, `''` is a quote inside one)."""
    parts, depth, start, i = [], 0, 0, 0
    while i < len(expr):
        c = expr[i]
        if c == "'":
            i += 1
            while i < len(expr) and not (expr[i] == "'" and expr[i + 1:i + 2] != "'"):
                i += 2 if expr[i:i + 2] == "''" else 1
        elif c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
        elif depth == 0 and expr.startswith(op, i):
            parts.append(expr[start:i])
            start = i + len(op)
            i += len(op) - 1
        i += 1
    parts.append(expr[start:])
    return [p.strip() for p in parts]


def _literal(operand):
    """The string a single-quoted literal or `format('literal', ...)` call produces, else None."""
    m = re.fullmatch(r"'((?:[^']|'')*)'", operand)
    if m is None:
        m = re.fullmatch(r"format\(\s*'((?:[^']|'')*)'\s*(?:,.*)?\)", operand, re.S)
    return None if m is None else m.group(1).replace("''", "'")


def final_name(name_value):
    """The check name a job's `name:` value yields when no earlier branch applies.

    A plain scalar is its own value. An expression `${{ A && 'x' || B || 'Check' }}` is read by
    splitting on its top-level `||` and taking the last operand, so spacing, quoting style and
    a `format('Check', ...)` call do not matter. None when the last operand is not a literal.
    """
    value = d._unquote(name_value.strip())
    m = re.fullmatch(r"\$\{\{(.*)\}\}", value, re.S)
    if m is None:
        return value
    return _literal(_split_top_level(m.group(1).strip(), "||")[-1])


def check_required_names_are_produced(text):
    """The final branch of each required job's `name:` is exactly the required check."""
    blocks = d._job_blocks(text)
    out = []
    for check, key in REQUIRED.items():
        name = d._job_level(blocks.get(key, ""), "name") or ""
        if final_name(name) != check:
            out.append("job `%s` name %r does not evaluate to %r" % (key, name, check))
    return out


def check_macos_label_when_swift_true(text):
    expr = d._job_level(d._job_blocks(text).get(d.SHARD_JOB, ""), "runs-on") or ""
    return [] if re.search(r"== 'true' && 'macos-26' \|\|", expr) else ["swift=true no longer selects macos-26"]


def check_python_tooling_runner_follows_the_code_gate(text):
    """`Python tooling tests` needs macOS (shellcheck, BSD `ps`, Swift-tree policy scans) when its
    steps run, so `runs-on` is exactly the `code` switch: macos-26 (pinned, not macos-latest) when
    `code` is true, Linux when the classifier skipped every step. It is gated per step on `code`,
    never at job level, and never on `swift`."""
    block = d._job_blocks(text).get("python-tooling", "")
    if not block:
        return ["job `python-tooling` is missing"]
    out = []
    got = d._job_level(block, "runs-on")
    if got != d.CODE_RUNS_ON:
        out.append("python-tooling runs-on is %r, expected %r" % (got, d.CODE_RUNS_ON))
    if "macos-latest" in block:
        out.append("python-tooling must stay pinned to macos-26, not macos-latest")
    if re.search(CLASSIFIER_OUTPUT, block):
        out.append("python-tooling must not be gated on a Swift group output")
    cond = d._job_level(block, "if") or ""
    if "needs.changes" in cond:
        out.append("python-tooling has a job-level `if:` on the classifier: %r" % cond)
    steps = [s for s in d._steps_of(block) if "actions/checkout" not in s.splitlines()[0]]
    if not steps:
        out.append("python-tooling has no steps to gate")
    for step in steps:
        m = re.search(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", step)
        if (m.group(1) if m else "") != d.CODE_GATE:
            out.append(
                "python-tooling step %r is not gated on exactly `%s`"
                % (step.splitlines()[0].strip(), d.CODE_GATE)
            )
    return out


def check_rust_parts_stay_on_ubuntu(text):
    blocks = d._job_blocks(text)
    return [
        "job `%s` runs-on is %r, expected ubuntu-24.04" % (key, d._job_level(blocks.get(key, ""), "runs-on"))
        for key in d.RUST_PARTS
        if d._job_level(blocks.get(key, ""), "runs-on") != "ubuntu-24.04"
    ]


def check_no_job_is_gated_on_the_wrong_output(text):
    """Each Swift job reads only its own output (`mac` for the shards and the aggregate, `kit`,
    `ios`); the Rust parts and Python tooling read only `code`. Nothing reads `swift`."""
    blocks = d._job_blocks(text)
    out = []
    for key in RUNNER_JOBS + (d.MAC_AGGREGATE,):
        own = d.OWN_OUTPUT[key]
        for other in ALL_OUTPUTS:
            if other != own and re.search(r"outputs\.%s\b" % other, blocks.get(key, "")):
                out.append("Swift job `%s` reads the `%s` output; it may read only `%s`" % (key, other, own))
    for key in d.CODE_JOBS:
        if re.search(CLASSIFIER_OUTPUT, blocks.get(key, "")):
            out.append("code job `%s` reads a Swift group output" % key)
    return out


CHECKS = (
    check_runs_on_follows_the_classifier,
    check_no_job_level_if_on_the_classifier,
    check_required_names_are_produced,
    check_macos_label_when_swift_true,
    check_python_tooling_runner_follows_the_code_gate,
    check_rust_parts_stay_on_ubuntu,
    check_no_job_is_gated_on_the_wrong_output,
)


def mutate_job(text, key, fn):
    """Apply `fn` to the raw (comments kept) text of job `key`; assert something changed."""
    m = re.search(r"(?ms)^  %s:\n.*?(?=^  [A-Za-z0-9_-]+:\n|\Z)" % re.escape(key), text)
    assert m, key
    new = fn(m.group(0))
    assert new != m.group(0), "mutation was a no-op"
    return text[:m.start()] + new + text[m.end():]


class RealWorkflowTests(unittest.TestCase):
    def test_real_ci_yml_passes_every_check(self):
        text = CI_YML.read_text()
        for check in CHECKS:
            with self.subTest(check=check.__name__):
                self.assertEqual(check(text), [])


class BitesTests(unittest.TestCase):
    """Mutation proofs: each deliberate regression must trip its check."""

    def setUp(self):
        self.text = CI_YML.read_text()

    def test_reverting_runs_on_to_macos_fails(self):
        for key in RUNNER_JOBS:
            mutated = mutate_job(self.text, key, lambda b: b.replace(d.RUNS_ON[key], "macos-26"))
            with self.subTest(job=key):
                self.assertTrue(check_runs_on_follows_the_classifier(mutated))

    def test_always_linux_fails_the_macos_label_check(self):
        mutated = mutate_job(
            self.text, d.SHARD_JOB, lambda b: b.replace(d.RUNS_ON[d.SHARD_JOB], "ubuntu-24.04"))
        self.assertTrue(check_macos_label_when_swift_true(mutated))

    def test_job_level_if_on_the_classifier_fails(self):
        for key in RUNNER_JOBS:
            mutated = mutate_job(
                self.text, key,
                lambda b: b.replace("\n    if: ", "\n    if: needs.changes.outputs.%s == 'true' && " % d.OWN_OUTPUT[key], 1))
            with self.subTest(job=key):
                self.assertTrue(check_no_job_level_if_on_the_classifier(mutated))

    def test_renaming_a_required_job_fails(self):
        for check, key in REQUIRED.items():
            mutated = mutate_job(
                self.text, key,
                lambda b: re.sub(r"(?m)^    name: .*$", "    name: Renamed check", b, count=1))
            with self.subTest(check=check):
                self.assertTrue(check_required_names_are_produced(mutated))

    def test_python_tooling_always_linux_fails(self):
        mutated = mutate_job(
            self.text, "python-tooling", lambda b: b.replace(d.CODE_RUNS_ON, "ubuntu-24.04"))
        self.assertTrue(check_python_tooling_runner_follows_the_code_gate(mutated))

    def test_python_tooling_always_macos_fails(self):
        # The switch is the point: a docs-only PR must not wait for a macOS runner to run zero steps.
        mutated = mutate_job(
            self.text, "python-tooling", lambda b: b.replace(d.CODE_RUNS_ON, "macos-26"))
        self.assertTrue(check_python_tooling_runner_follows_the_code_gate(mutated))

    def test_unpinning_python_tooling_fails(self):
        mutated = mutate_job(
            self.text, "python-tooling", lambda b: b.replace("'macos-26'", "'macos-latest'"))
        self.assertTrue(check_python_tooling_runner_follows_the_code_gate(mutated))

    def test_python_tooling_switch_on_the_swift_output_fails(self):
        mutated = mutate_job(
            self.text, "python-tooling",
            lambda b: b.replace("outputs.code == 'true' && 'macos-26'", "outputs.mac == 'true' && 'macos-26'"))
        self.assertTrue(check_python_tooling_runner_follows_the_code_gate(mutated))
        self.assertTrue(check_no_job_is_gated_on_the_wrong_output(mutated))

    def test_python_tooling_switch_with_the_labels_swapped_fails(self):
        mutated = mutate_job(
            self.text, "python-tooling",
            lambda b: b.replace("&& 'macos-26' || 'ubuntu-24.04'", "&& 'ubuntu-24.04' || 'macos-26'"))
        self.assertTrue(check_python_tooling_runner_follows_the_code_gate(mutated))

    def test_python_tooling_switch_compared_loosely_fails(self):
        mutated = mutate_job(
            self.text, "python-tooling", lambda b: b.replace("code == 'true' &&", "code != 'false' &&", 1))
        self.assertTrue(check_python_tooling_runner_follows_the_code_gate(mutated))

    def test_python_tooling_steps_gated_on_swift_fail(self):
        mutated = mutate_job(
            self.text, "python-tooling",
            lambda b: b.replace("        if: needs.changes.outputs.code == 'true'\n",
                                "        if: needs.changes.outputs.mac == 'true'\n"))
        self.assertTrue(check_python_tooling_runner_follows_the_code_gate(mutated))
        self.assertTrue(check_no_job_is_gated_on_the_wrong_output(mutated))

    def test_python_tooling_job_level_if_on_the_classifier_fails(self):
        mutated = mutate_job(
            self.text, "python-tooling",
            lambda b: b.replace("\n    if: ", "\n    if: needs.changes.outputs.code == 'true' && ", 1))
        self.assertTrue(check_python_tooling_runner_follows_the_code_gate(mutated))

    def test_every_python_tooling_step_gate_is_load_bearing(self):
        gate = "        if: needs.changes.outputs.code == 'true'\n"
        count = d._raw_job(self.text, "python-tooling").count(gate)
        self.assertGreaterEqual(count, 2)
        for nth in range(count):
            def drop(block, nth=nth):
                parts = block.split(gate)
                return "".join(p + ("" if i == nth else gate) for i, p in enumerate(parts[:-1])) + parts[-1]
            with self.subTest(nth=nth):
                mutated = mutate_job(self.text, "python-tooling", drop)
                self.assertTrue(check_python_tooling_runner_follows_the_code_gate(mutated))

    def test_python_tooling_without_needs_changes_is_caught(self):
        # The runs-on expression reads `needs`, so dropping it must not go unnoticed.
        mutated = mutate_job(self.text, "python-tooling", lambda b: b.replace("    needs: changes\n", "", 1))
        self.assertTrue(d.check_code_jobs_wait_for_the_path_classifier(mutated))

    def test_a_rust_part_on_the_code_switch_fails(self):
        for key in d.RUST_PARTS:
            mutated = mutate_job(
                self.text, key,
                lambda b: b.replace("runs-on: ubuntu-24.04", "runs-on: " + d.CODE_RUNS_ON, 1))
            with self.subTest(job=key):
                self.assertTrue(check_rust_parts_stay_on_ubuntu(mutated))

    def test_a_swift_job_on_the_code_output_fails(self):
        for key in RUNNER_JOBS:
            mutated = mutate_job(
                self.text, key,
                lambda b: b.replace("outputs.%s == 'true' && 'macos-26'" % d.OWN_OUTPUT[key],
                                    "outputs.code == 'true' && 'macos-26'", 1))
            with self.subTest(job=key):
                self.assertTrue(check_no_job_is_gated_on_the_wrong_output(mutated))

    def test_a_swift_job_on_another_swift_groups_output_fails(self):
        # Each job reads only its own output: a shard step on `kit`, an iOS step on `mac`, Kit's
        # runner on `ios`, the aggregate on `kit` and anything on the old `swift` all trip it.
        cases = (
            (d.SHARD_JOB, "        if: needs.changes.outputs.mac == 'true'\n", "kit"),
            ("ios-simulator-build", "        if: needs.changes.outputs.ios == 'true'\n", "mac"),
            ("swift-tests-kit", "runs-on: ${{ needs.changes.outputs.kit ", "ios"),
            (d.MAC_AGGREGATE, "MAC: ${{ needs.changes.outputs.mac }}", "kit"),
            ("swift-tests-kit", "        if: needs.changes.outputs.kit == 'true'\n", "swift"),
        )
        for key, old, other in cases:
            own = d.OWN_OUTPUT[key]
            mutated = mutate_job(self.text, key, lambda b: b.replace(old, old.replace("outputs." + own, "outputs." + other), 1))
            with self.subTest(job=key, other=other):
                self.assertTrue(check_no_job_is_gated_on_the_wrong_output(mutated))

    def test_the_real_python_tooling_runner_is_the_pinned_code_switch(self):
        runs_on = d._job_level(d._job_blocks(self.text)["python-tooling"], "runs-on")
        self.assertEqual(
            runs_on, "${{ needs.changes.outputs.code == 'true' && 'macos-26' || 'ubuntu-24.04' }}")


class RequiredCheckNamesTests(unittest.TestCase):
    """Gating jobs on the classifier must not rename a check: a required check that stops
    reporting under its name stays "Expected" and blocks every PR."""

    NAMES = [
        "Build & Lint",
        "Rust format",
        "Rust clippy",
        "Rust tests",
        "Python tooling tests",
        "Detect changed paths",
        "Swift tests (Mac app)",
        "Swift tests (NostromoKit)",
        "iOS simulator build",
    ]

    def test_every_required_check_name_comes_out_of_the_real_name_expressions(self):
        self.assertEqual(sorted(REQUIRED), sorted(self.NAMES))
        blocks = d._job_blocks(CI_YML.read_text())
        for check, key in REQUIRED.items():
            with self.subTest(check=check):
                self.assertEqual(final_name(d._job_level(blocks[key], "name")), check)

    def test_the_dispatch_branch_of_each_name_is_suffixed_so_it_never_matches_a_required_check(self):
        blocks = d._job_blocks(CI_YML.read_text())
        for check, key in REQUIRED.items():
            with self.subTest(check=check):
                self.assertIn("'%s (dispatch)'" % check, d._job_level(blocks[key], "name"))

    def test_the_mac_shard_names_are_unchanged(self):
        name = d._job_level(d._job_blocks(CI_YML.read_text())[d.SHARD_JOB], "name")
        self.assertRegex(d._unquote(name), d.SHARD_NAME_RE)


class FinalNameParserTests(unittest.TestCase):
    """The name parser reads the expression, not one spelling of it."""

    def test_the_real_spelling(self):
        self.assertEqual(
            final_name("${{ github.event_name == 'workflow_dispatch' && 'Build & Lint (dispatch)' || 'Build & Lint' }}"),
            "Build & Lint")

    def test_a_harmless_reformat_still_parses(self):
        for value in (
            "${{github.event_name=='workflow_dispatch'&&'X (dispatch)'||'X'}}",
            "${{   github.event_name == 'workflow_dispatch'   &&   'X (dispatch)'   ||   'X'   }}",
            '"${{ github.event_name == \'workflow_dispatch\' && \'X (dispatch)\' || \'X\' }}"',
            "X",
            "'X'",
            "${{ format('X') }}",
            "${{ github.event_name == 'workflow_dispatch' && format('X {0} (dispatch)', matrix.shard) || format('X', matrix.shard) }}",
        ):
            with self.subTest(value=value):
                self.assertEqual(final_name(value), "X")

    def test_an_or_inside_a_string_or_call_is_not_a_branch(self):
        self.assertEqual(final_name("${{ a && 'p || q' || 'X' }}"), "X")
        self.assertEqual(final_name("${{ a && 'p' || format('X || {0}', b) }}"), "X || {0}")
        self.assertEqual(final_name("${{ a && 'it''s' || 'X' }}"), "X")
        self.assertEqual(final_name("${{ a && 'x' || 'p || X' }}"), "p || X")
        self.assertEqual(final_name("${{ a && 'x' || format('p ) || X', b) }}"), "p ) || X")

    def test_a_final_branch_that_is_not_a_literal_is_none(self):
        self.assertIsNone(final_name("${{ a && 'X' || github.job }}"))
        self.assertIsNone(final_name("${{ a && 'X' || b.c }}"))

    def test_a_reformatted_real_workflow_still_passes_the_check(self):
        text = CI_YML.read_text()
        reformatted = text.replace("' || 'Build & Lint' }}", "'||'Build & Lint'}}")
        self.assertNotEqual(reformatted, text)
        self.assertEqual(check_required_names_are_produced(reformatted), [])

    def test_a_wrong_final_branch_fails_the_check(self):
        text = CI_YML.read_text()
        mutated = text.replace("|| 'Build & Lint' }}", "|| 'Build and Lint' }}")
        self.assertNotEqual(mutated, text)
        self.assertTrue(check_required_names_are_produced(mutated))


if __name__ == "__main__":
    unittest.main()
