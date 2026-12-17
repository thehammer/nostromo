"""Policy for the three test-selection workflows, the Makefile hook and `ci.yml` (text scanning).

    .github/workflows/test-class-map-nightly.yml    records which files each Mac test class executes (main only)
    .github/workflows/test-selection-advisory.yml   reports, per pull request, what selection WOULD run
    .github/workflows/test-selection-outcomes.yml   joins that advice with what CI then did (main only)

None of them may gate, comment, write or run attacker-controlled text:

  * nightly: triggers only `schedule` and `workflow_dispatch`, a read-only token, every job guarded to
    `refs/heads/main` (so a dispatch on another ref publishes nothing), three shards, a test step that
    times out before its job does, and the same Xcode and font pin as the PR shards in `ci.yml`;
  * advisory: `pull_request` only, `contents: read` and `actions: read` only, `continue-on-error`, a
    Linux runner, a workflow and job name that is not a required check, and no way to comment on a
    pull request (no `gh pr comment`, no `pull-requests`/`issues` permission, no issues API);
  * outcomes: schedule and dispatch only, read permissions only, main only;
  * all three: no `pull_request_target`, no `workflow_run`, no `secrets.`, no `${{ }}` inside any
    `run:` block (expressions reach shell only through `env:`), no `write` permission;
  * `Makefile`: `MAC_TEST_EXTRA_FLAGS ?=` is empty and used in the `mac-test` recipe, so the PR
    command is unchanged; `ci.yml` never mentions the recorder, the selector or the coverage variable.

The workflows are scanned as text (no YAML parser in this repo). Every check is a function returning
a list of violation labels: the real files must produce none, and each check has "bites" tests that
mutate the real text in memory and require its label to appear. The suite never skips
(`python-tooling-linux` fails on any reported skip).

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_test_selection_workflows.py' -v
"""

import ast
import re
import unittest
from pathlib import Path

from workflow_steps import step_blocks

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"
NIGHTLY_PATH = WORKFLOWS / "test-class-map-nightly.yml"
ADVISORY_PATH = WORKFLOWS / "test-selection-advisory.yml"
OUTCOMES_PATH = WORKFLOWS / "test-selection-outcomes.yml"
CI_PATH = WORKFLOWS / "ci.yml"
MAKEFILE_PATH = ROOT / "Makefile"
HERE = Path(__file__).resolve().parent

MAIN_GUARD = "github.ref == 'refs/heads/main'"
BLOCK_INDICATOR = re.compile(r"^[|>][+-]?\d*[+-]?$")


def read(path):
    return path.read_text(encoding="utf-8")


# ---------------------------------------------------------------------------
# Text helpers (no YAML parser)
# ---------------------------------------------------------------------------

def strip_comment(line):
    """`line` without a trailing or whole-line YAML comment (a `#` after whitespace, outside quotes)."""
    quote = None
    for index, char in enumerate(line):
        if quote:
            if char == quote:
                quote = None
        elif char in "\"'":
            quote = char
        elif char == "#" and (index == 0 or line[index - 1] in " \t"):
            return line[:index].rstrip()
    return line.rstrip()


def code_lines(text):
    return [stripped for stripped in (strip_comment(line) for line in text.splitlines()) if stripped.strip()]


def code_text(text):
    return "\n".join(code_lines(text))


def top_level_block(text, key):
    """The lines under a top-level `key:` (an inline value is returned as the single line after the colon)."""
    lines = text.splitlines()
    for index, line in enumerate(lines):
        match = re.match(r"^" + re.escape(key) + r":[ \t]*(.*)$", line)
        if not match:
            continue
        inline = strip_comment(match.group(1)).strip()
        if inline:
            return [inline]
        block = []
        for following in lines[index + 1:]:
            if following.strip() and not following.lstrip().startswith("#") and not following.startswith((" ", "\t")):
                break
            block.append(following)
        return block
    return None


def on_triggers(text):
    block = top_level_block(text, "on")
    if block is None:
        return None
    if len(block) == 1 and not block[0].startswith(" "):
        return set(re.findall(r"[A-Za-z_]+", block[0]))
    return {m.group(1) for m in (re.match(r"^  ([A-Za-z_]+):", strip_comment(line)) for line in block) if m}


def top_permissions(text):
    """{permission: value} of the top-level `permissions:`; `{"*": value}` for `permissions: write-all`; None if absent."""
    block = top_level_block(text, "permissions")
    if block is None:
        return None
    if len(block) == 1 and not block[0].startswith(" "):
        return {"*": block[0]}
    out = {}
    for line in block:
        match = re.match(r"^  ([A-Za-z-]+):[ \t]*(\S+)[ \t]*$", strip_comment(line))
        if match:
            out[match.group(1)] = match.group(2)
    return out


def jobs(text):
    """{job id: [lines]} under the top-level `jobs:`."""
    block = top_level_block(text, "jobs") or []
    out, current = {}, None
    for line in block:
        match = re.match(r"^  ([A-Za-z0-9_-]+):[ \t]*$", strip_comment(line))
        if match:
            current = out.setdefault(match.group(1), [])
        elif current is not None:
            current.append(line)
    return out


def job_key(lines, key):
    """The value of a job-level (4-space indent) `key:` or None."""
    for line in lines:
        match = re.match(r"^    " + re.escape(key) + r":[ \t]*(.*)$", strip_comment(line))
        if match:
            return match.group(1).strip()
    return None


def workflow_name(text):
    match = re.search(r"^name:[ \t]*(.*)$", text, re.M)
    return strip_comment(match.group(1)).strip().strip("'\"") if match else None


def run_blocks(text):
    """The text of every `run:` value; a block scalar (`|`, `>-`, ...) is its indented body, comments included."""
    lines = text.splitlines()
    blocks = []
    for index, line in enumerate(lines):
        match = re.match(r"^(\s*)(- )?run:[ \t]*(.*)$", line)
        if not match:
            continue
        key_indent = len(match.group(1)) + (2 if match.group(2) else 0)
        value = match.group(3).strip()
        if BLOCK_INDICATOR.match(strip_comment(value).strip()):
            body = []
            for following in lines[index + 1:]:
                if following.strip() and len(following) - len(following.lstrip()) <= key_indent:
                    break
                body.append(following)
            blocks.append("\n".join(body))
        else:
            blocks.append(value)
    return blocks


def mutate(text, old, new, count=1):
    """`text` with `old` replaced; fails loudly when the anchor is gone, so a bites test can never go vacuous."""
    assert old in text, "mutation anchor missing: %r" % old
    return text.replace(old, new, count)


def mutate_line(text, pattern, replacement):
    """Replace the first line matching `pattern` (a whole line, no newline); `replacement` None deletes the line."""
    regex = re.compile(r"^" + pattern + r"\n?", re.M)
    assert regex.search(text), "mutation anchor missing: %r" % pattern
    return regex.sub("" if replacement is None else replacement + "\n", text, count=1)


def insert_after_line(text, pattern, addition):
    regex = re.compile(r"^(" + pattern + r")\n", re.M)
    assert regex.search(text), "mutation anchor missing: %r" % pattern
    return regex.sub(lambda m: m.group(1) + "\n" + addition, text, count=1)


def with_trigger(text, trigger):
    return mutate(text, "\non:\n", "\non:\n  %s:\n" % trigger)


def with_step(text, body):
    """`text` with one more step appended to the last job (the files end inside a job's steps)."""
    return text.rstrip("\n") + "\n" + body


def has(violations, label):
    return any(v.startswith(label) for v in violations)


# ---------------------------------------------------------------------------
# The checks
# ---------------------------------------------------------------------------

def common_violations(text):
    """What none of the three workflows may contain."""
    code = code_text(text)
    out = []
    if "pull_request_target" in code:
        out.append("pull_request_target")
    if "workflow_run" in code:
        out.append("workflow_run")
    if re.search(r"\bsecrets\s*[.\[]", code):
        out.append("secrets")
    if any("${{" in block for block in run_blocks(text)):
        out.append("expression in run")
    if re.search(r"^\s*[\w-]+:\s*write(-all)?\s*$", code, re.M) or re.search(r"\bpermissions:\s*write-all\b", code):
        out.append("write permission")
    for job_id, lines in jobs(text).items():
        if any(re.match(r"^    permissions:", strip_comment(line)) for line in lines):
            out.append("job permissions: " + job_id)
    return out


def main_guard_violations(text):
    out = []
    for job_id, lines in jobs(text).items():
        condition = job_key(lines, "if")
        if condition is None or MAIN_GUARD not in condition:
            out.append("main guard: " + job_id)
    if not jobs(text):
        out.append("main guard: no jobs found")
    return out


def required_check_names(ci_text):
    """Every check name `ci.yml` can produce (its job `name:` literals, `{0}` expanded over the shards) plus `CI`."""
    names = {"CI"}
    for lines in jobs(ci_text).values():
        value = job_key(lines, "name") or ""
        if value and "${{" not in value:
            names.add(value.strip("'\""))
        for literal in re.findall(r"'([^']*)'", value):
            if literal == "workflow_dispatch":
                continue
            for name in ([literal.replace("{0}", str(n)) for n in (1, 2, 3)] if "{0}" in literal else [literal]):
                names.add(name)
                names.add(re.sub(r" \(dispatch\)$", "", name))
    return names


def ci_mac_shard_value(ci_text, pattern):
    shard_job = jobs(ci_text).get("swift-tests-mac-shard")
    assert shard_job is not None, "ci.yml has no swift-tests-mac-shard job"
    found = re.findall(pattern, code_text("\n".join(shard_job)), re.M)
    assert found, "ci.yml's shard job has no match for %r" % pattern
    return found[0]


def nightly_violations(text, ci_text):
    out = common_violations(text) + main_guard_violations(text)
    if on_triggers(text) != {"schedule", "workflow_dispatch"}:
        out.append("triggers")
    if top_permissions(text) != {"contents": "read"}:
        out.append("permissions")
    code = code_text(text)
    if not re.search(r"^\s+shard:\s*\[1,\s*2,\s*3\]\s*$", code, re.M):
        out.append("matrix")

    test_steps = [b for b in step_blocks(text) if "make mac-test SHARD=" in code_text(b)]
    record_jobs = {j: lines for j, lines in jobs(text).items() if any("make mac-test SHARD=" in strip_comment(line) for line in lines)}
    if len(test_steps) != 1 or len(record_jobs) != 1:
        out.append("test step")
    else:
        step_timeout = re.search(r"^\s+timeout-minutes:\s*(\d+)\s*$", code_text(test_steps[0]), re.M)
        job_timeout = re.fullmatch(r"\d+", job_key(list(record_jobs.values())[0], "timeout-minutes") or "")
        if not step_timeout or not job_timeout or int(step_timeout.group(1)) >= int(job_timeout.group(0)):
            out.append("step timeout")

    xcode = re.findall(r"xcode-select -s (/Applications/Xcode_[^\s]+\.app)", code)
    if len(set(xcode)) != 1 or set(xcode) != {ci_mac_shard_value(ci_text, r"xcode-select -s (/Applications/Xcode_[^\s]+\.app)")}:
        out.append("xcode")
    for key in ("FIRA_VERSION", "FIRA_SHA256"):
        mine = re.findall(r"^\s*" + key + r":\s*(\S+)\s*$", code, re.M)
        if len(mine) != 1 or mine[0] != ci_mac_shard_value(ci_text, r"^\s*" + key + r":\s*(\S+)\s*$"):
            out.append("font pin: " + key)
    return out


ADVISORY_FORBIDDEN = ["gh pr comment", "gh pr review", "/issues", "/comments", "pull-requests:", "issues:"]


def advisory_violations(text, ci_text):
    out = common_violations(text)
    if on_triggers(text) != {"pull_request"}:
        out.append("triggers")
    if top_permissions(text) != {"contents": "read", "actions": "read"}:
        out.append("permissions")
    required = required_check_names(ci_text)
    if workflow_name(text) in required:
        out.append("required name: workflow")
    job_list = jobs(text)
    if len(job_list) != 1:
        out.append("one job")
    for job_id, lines in job_list.items():
        if job_key(lines, "continue-on-error") != "true":
            out.append("continue-on-error")
        if job_key(lines, "runs-on") != "ubuntu-24.04":
            out.append("runs-on")
        if (job_key(lines, "name") or "").strip("'\"") in required:
            out.append("required name: job " + job_id)
    code = code_text(text)
    for token in ADVISORY_FORBIDDEN:
        if token in code:
            out.append("forbidden: " + token)
    return out


OUTCOMES_PERMISSIONS = {"actions", "contents", "pull-requests"}


def outcomes_violations(text):
    out = common_violations(text) + main_guard_violations(text)
    if on_triggers(text) != {"schedule", "workflow_dispatch"}:
        out.append("triggers")
    permissions = top_permissions(text)
    if not permissions or set(permissions) - OUTCOMES_PERMISSIONS or set(permissions.values()) != {"read"}:
        out.append("permissions")
    return out


def makefile_violations(text):
    out = []
    if not re.search(r"^MAC_TEST_EXTRA_FLAGS[ \t]*\?=[ \t]*$", text, re.M):
        out.append("empty default")
    recipe = []
    lines = text.splitlines()
    for index, line in enumerate(lines):
        if re.match(r"^mac-test:", line):
            for following in lines[index + 1:]:
                if following.strip() and not following.startswith("\t"):
                    break
                recipe.append(following)
            break
    if not any("$(MAC_TEST_EXTRA_FLAGS)" in line for line in recipe):
        out.append("used in the mac-test recipe")
    return out


CI_FORBIDDEN = ["MAC_TEST_EXTRA_FLAGS", "test_selection", "NOSTROMO_TEST_COVERAGE_DIR"]


def ci_violations(text):
    return ["forbidden: " + token for token in CI_FORBIDDEN if token in text]


NIGHTLY = read(NIGHTLY_PATH) if NIGHTLY_PATH.exists() else ""
ADVISORY = read(ADVISORY_PATH) if ADVISORY_PATH.exists() else ""
OUTCOMES = read(OUTCOMES_PATH) if OUTCOMES_PATH.exists() else ""
CI = read(CI_PATH)
MAKEFILE = read(MAKEFILE_PATH)
ALL_THREE = [("nightly", NIGHTLY), ("advisory", ADVISORY), ("outcomes", OUTCOMES)]


# ---------------------------------------------------------------------------
# The helpers themselves
# ---------------------------------------------------------------------------

class HelperTests(unittest.TestCase):
    def test_strip_comment_keeps_quoted_hashes_and_drops_real_comments(self):
        self.assertEqual(strip_comment("  uses: a/b@abc # v1"), "  uses: a/b@abc")
        self.assertEqual(strip_comment("  # whole line"), "")
        self.assertEqual(strip_comment('  run: echo "a # b"'), '  run: echo "a # b"')
        self.assertEqual(strip_comment("  run: echo a#b"), "  run: echo a#b")
        self.assertEqual(strip_comment("  run: echo \"it's\" # why"), '  run: echo "it\'s"')

    def test_run_blocks_reads_single_line_literal_and_folded_values_and_stops_at_the_next_key(self):
        text = (
            "jobs:\n"
            "  j:\n"
            "    steps:\n"
            "      - name: a\n"
            "        run: echo ${{ one }}\n"
            "      - name: b\n"
            "        env:\n"
            "          X: ${{ not_in_run }}\n"
            "        run: |\n"
            "          echo literal\n"
            "          # ${{ in_comment }}\n"
            "\n"
            "          echo more\n"
            "      - name: c\n"
            "        run: >-\n"
            "          echo folded\n"
            "          ${{ folded }}\n"
            "        env:\n"
            "          Y: ${{ not_in_run_either }}\n"
            "      - run: echo dash\n"
        )
        blocks = run_blocks(text)
        self.assertEqual(len(blocks), 4)
        self.assertIn("${{ one }}", blocks[0])
        self.assertIn("echo more", blocks[1])
        self.assertIn("${{ in_comment }}", blocks[1])
        self.assertNotIn("not_in_run", blocks[1])
        self.assertIn("${{ folded }}", blocks[2])
        self.assertNotIn("not_in_run_either", blocks[2])
        self.assertEqual(blocks[3], "echo dash")

    def test_jobs_and_job_keys_read_only_the_job_level(self):
        text = (
            "name: x\n"
            "jobs:\n"
            "  a:\n"
            "    name: Job A\n"
            "    if: github.ref == 'refs/heads/main'\n"
            "    steps:\n"
            "      - name: not a job key\n"
            "        if: nope\n"
            "  b:\n"
            "    runs-on: ubuntu-24.04\n"
        )
        parsed = jobs(text)
        self.assertEqual(sorted(parsed), ["a", "b"])
        self.assertEqual(job_key(parsed["a"], "name"), "Job A")
        self.assertEqual(job_key(parsed["a"], "if"), "github.ref == 'refs/heads/main'")
        self.assertIsNone(job_key(parsed["b"], "if"))

    def test_on_triggers_and_permissions_read_the_blocks_and_the_inline_forms(self):
        text = "name: x\non:\n  push:\n    branches: [main]\n  workflow_dispatch:\npermissions:\n  contents: read\n  actions: read\njobs:\n  a:\n    steps: []\n"
        self.assertEqual(on_triggers(text), {"push", "workflow_dispatch"})
        self.assertEqual(top_permissions(text), {"contents": "read", "actions": "read"})
        self.assertEqual(on_triggers("on: [push, pull_request]\n"), {"push", "pull_request"})
        self.assertEqual(top_permissions("permissions: write-all\n"), {"*": "write-all"})
        self.assertIsNone(top_permissions("name: x\n"))

    def test_the_makefile_recipe_check_stops_at_the_next_target(self):
        text = "MAC_TEST_EXTRA_FLAGS ?=\nmac-test:\n\techo hi\nother:\n\t$(MAC_TEST_EXTRA_FLAGS)\n"
        self.assertEqual(makefile_violations(text), ["used in the mac-test recipe"])

    def test_the_required_check_names_cover_the_checks_branch_protection_can_name(self):
        names = required_check_names(CI)
        for expected in (
            "Build & Lint",
            "Swift tests (Mac app)",
            "Python tooling tests",
            "Swift tests (NostromoKit)",
            "iOS simulator build",
            "Rust format",
            "Mac tests shard 1/3",
            "Mac tests shard 2/3",
            "Mac tests shard 3/3",
        ):
            self.assertIn(expected, names)


# ---------------------------------------------------------------------------
# The real files satisfy every check
# ---------------------------------------------------------------------------

class RealFilesTests(unittest.TestCase):
    def test_the_three_workflows_exist(self):
        for path in (NIGHTLY_PATH, ADVISORY_PATH, OUTCOMES_PATH):
            self.assertTrue(path.exists(), str(path))

    def test_the_nightly_workflow_satisfies_its_policy(self):
        self.assertEqual(nightly_violations(NIGHTLY, CI), [])

    def test_the_advisory_workflow_satisfies_its_policy(self):
        self.assertEqual(advisory_violations(ADVISORY, CI), [])

    def test_the_outcomes_workflow_satisfies_its_policy(self):
        self.assertEqual(outcomes_violations(OUTCOMES), [])

    def test_the_makefile_hook_is_empty_and_used(self):
        self.assertEqual(makefile_violations(MAKEFILE), [])

    def test_ci_yml_knows_nothing_about_selection_or_coverage(self):
        self.assertEqual(ci_violations(CI), [])

    def test_the_real_files_have_the_shape_the_checks_need(self):
        # Vacuity guard: the scanners must actually find what they check.
        self.assertEqual(on_triggers(NIGHTLY), {"schedule", "workflow_dispatch"})
        self.assertEqual(on_triggers(ADVISORY), {"pull_request"})
        self.assertEqual(on_triggers(OUTCOMES), {"schedule", "workflow_dispatch"})
        self.assertEqual(sorted(jobs(NIGHTLY)), ["merge", "record"])
        self.assertEqual(len(jobs(ADVISORY)), 1)
        self.assertEqual(len(jobs(OUTCOMES)), 1)
        for _name, text in ALL_THREE:
            self.assertGreater(len(run_blocks(text)), 0)
            self.assertIsNotNone(top_permissions(text))
        self.assertGreaterEqual(len(step_blocks(NIGHTLY)), 6)


# ---------------------------------------------------------------------------
# Common checks bite, on each of the three files
# ---------------------------------------------------------------------------

class CommonChecksBiteTests(unittest.TestCase):
    def test_pull_request_target_is_caught(self):
        for name, text in ALL_THREE:
            with self.subTest(name):
                self.assertTrue(has(common_violations(with_trigger(text, "pull_request_target")), "pull_request_target"))

    def test_workflow_run_is_caught(self):
        for name, text in ALL_THREE:
            with self.subTest(name):
                self.assertTrue(has(common_violations(with_trigger(text, "workflow_run")), "workflow_run"))

    def test_a_secret_is_caught(self):
        step = "      - name: leak\n        env:\n          T: ${{ secrets.DEPLOY_TOKEN }}\n        run: echo hi\n"
        for name, text in ALL_THREE:
            with self.subTest(name):
                self.assertTrue(has(common_violations(with_step(text, step)), "secrets"))

    def test_an_expression_inside_a_run_block_is_caught_in_every_run_form(self):
        forms = {
            "a single-line run": "      - name: bad\n        run: echo ${{ github.head_ref }}\n",
            "a literal block": "      - name: bad\n        run: |\n          echo start\n          echo \"${{ github.event.pull_request.title }}\"\n",
            "a folded block": "      - name: bad\n        run: >-\n          echo\n          ${{ github.event.pull_request.title }}\n",
            "a shell comment inside a block": "      - name: bad\n        run: |\n          # ${{ github.head_ref }}\n          echo ok\n",
            "a dash-run step": "      - run: echo ${{ github.head_ref }}\n",
        }
        for name, text in ALL_THREE:
            for form, step in forms.items():
                with self.subTest("%s / %s" % (name, form)):
                    self.assertTrue(has(common_violations(with_step(text, step)), "expression in run"))

    def test_an_expression_in_env_is_not_a_violation(self):
        step = "      - name: fine\n        env:\n          T: ${{ github.head_ref }}\n        run: echo \"$T\"\n"
        for name, text in ALL_THREE:
            with self.subTest(name):
                self.assertFalse(has(common_violations(with_step(text, step)), "expression in run"))

    def test_a_write_permission_is_caught_at_the_top_level_and_the_job_level(self):
        for name, text in ALL_THREE:
            with self.subTest(name + " top-level"):
                self.assertTrue(has(common_violations(mutate(text, "contents: read", "contents: write")), "write permission"))
            with self.subTest(name + " write-all"):
                widened = re.sub(r"^permissions:\n(?:  .*\n)+", "permissions: write-all\n", text, count=1, flags=re.M)
                self.assertNotEqual(widened, text)
                self.assertTrue(has(common_violations(widened), "write permission"))
            with self.subTest(name + " job-level"):
                widened = insert_after_line(text, r"    runs-on: .*", "    permissions:\n      contents: write\n")
                violations = common_violations(widened)
                self.assertTrue(has(violations, "write permission"))
                self.assertTrue(has(violations, "job permissions"))

    def test_a_read_only_job_level_permissions_block_is_still_flagged_because_the_policy_is_one_top_level_block(self):
        for name, text in ALL_THREE:
            with self.subTest(name):
                widened = insert_after_line(text, r"    runs-on: .*", "    permissions:\n      contents: read\n")
                self.assertTrue(has(common_violations(widened), "job permissions"))


# ---------------------------------------------------------------------------
# Nightly
# ---------------------------------------------------------------------------

class NightlyBiteTests(unittest.TestCase):
    def v(self, text, ci=CI):
        return nightly_violations(text, ci)

    def test_extra_triggers_are_caught(self):
        for trigger in ("push", "pull_request", "pull_request_target", "workflow_run"):
            with self.subTest(trigger):
                self.assertTrue(has(self.v(with_trigger(NIGHTLY, trigger)), "triggers"))

    def test_a_missing_trigger_is_caught(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, "  workflow_dispatch:\n", "")), "triggers"))

    def test_widened_or_missing_permissions_are_caught(self):
        for name, mutated in [
            ("an extra read", mutate(NIGHTLY, "  contents: read\n", "  contents: read\n  actions: read\n")),
            ("a write", mutate(NIGHTLY, "contents: read", "contents: write")),
            ("no block", mutate(NIGHTLY, "permissions:\n  contents: read\n\n", "")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(self.v(mutated), "permissions"))

    def test_a_job_without_the_main_guard_is_caught(self):
        for name, mutated in [
            ("record job guard replaced", mutate(NIGHTLY, "    if: " + MAIN_GUARD + "\n", "    if: always()\n")),
            ("record job guard removed", mutate_line(NIGHTLY, r"    if: " + re.escape(MAIN_GUARD), None)),
            ("merge job guard dropped", mutate(NIGHTLY, " && " + MAIN_GUARD, "")),
            ("merge job guard negated", mutate(NIGHTLY, "github.ref == 'refs/heads/main' }}", "github.ref != 'refs/heads/main' }}")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(self.v(mutated), "main guard"))

    def test_a_changed_shard_matrix_is_caught(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, "shard: [1, 2, 3]", "shard: [1, 2]")), "matrix"))

    def test_a_test_step_that_does_not_run_the_sharded_make_target_is_caught(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, 'make mac-test SHARD="$SHARD"', 'make kit-test SHARD="$SHARD"')), "test step"))

    def test_a_step_timeout_that_does_not_beat_the_job_timeout_is_caught(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, "timeout-minutes: 55", "timeout-minutes: 120")), "step timeout"))
        self.assertTrue(has(self.v(mutate(NIGHTLY, "    timeout-minutes: 100", "    timeout-minutes: 50")), "step timeout"))
        self.assertTrue(has(self.v(mutate(NIGHTLY, "timeout-minutes: 55", "timeout-minutes: 100")), "step timeout"))

    def test_a_different_xcode_than_ci_is_caught_whichever_side_moved(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, "Xcode_26.4.1.app", "Xcode_26.0.app")), "xcode"))
        self.assertTrue(has(self.v(NIGHTLY, mutate(CI, "Xcode_26.4.1.app", "Xcode_26.9.app", count=-1)), "xcode"))

    def test_a_different_font_pin_than_ci_is_caught(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, "FIRA_VERSION: v3.4.0", "FIRA_VERSION: v3.5.0")), "font pin: FIRA_VERSION"))
        checksum = re.search(r"FIRA_SHA256: (\S)", NIGHTLY).group(1)
        other = "0" if checksum != "0" else "1"
        self.assertTrue(has(self.v(mutate(NIGHTLY, "FIRA_SHA256: " + checksum, "FIRA_SHA256: " + other)), "font pin: FIRA_SHA256"))
        self.assertTrue(has(self.v(mutate_line(NIGHTLY, r"\s+FIRA_SHA256: \S+", None)), "font pin: FIRA_SHA256"))
        self.assertTrue(has(self.v(NIGHTLY, mutate(CI, "FIRA_VERSION: v3.4.0", "FIRA_VERSION: v3.6.0", count=-1)), "font pin: FIRA_VERSION"))


# ---------------------------------------------------------------------------
# Advisory
# ---------------------------------------------------------------------------

class AdvisoryBiteTests(unittest.TestCase):
    def v(self, text, ci=CI):
        return advisory_violations(text, ci)

    def test_extra_triggers_are_caught(self):
        for trigger in ("push", "workflow_dispatch", "schedule", "pull_request_target", "workflow_run"):
            with self.subTest(trigger):
                self.assertTrue(has(self.v(with_trigger(ADVISORY, trigger)), "triggers"))

    def test_a_missing_pull_request_trigger_is_caught(self):
        self.assertTrue(has(self.v(mutate(ADVISORY, "  pull_request:\n", "  push:\n")), "triggers"))

    def test_widened_or_narrowed_permissions_are_caught(self):
        for name, mutated in [
            ("pull-requests added", mutate(ADVISORY, "  actions: read\n", "  actions: read\n  pull-requests: read\n")),
            ("issues added", mutate(ADVISORY, "  actions: read\n", "  actions: read\n  issues: read\n")),
            ("actions removed", mutate(ADVISORY, "  actions: read\n", "")),
            ("contents removed", mutate(ADVISORY, "  contents: read\n", "")),
            ("no block", mutate(ADVISORY, "permissions:\n  contents: read\n  actions: read\n\n", "")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(self.v(mutated), "permissions"))

    def test_the_job_must_not_fail_the_run(self):
        self.assertTrue(has(self.v(mutate_line(ADVISORY, r"    continue-on-error: true", "    continue-on-error: false")), "continue-on-error"))
        self.assertTrue(has(self.v(mutate_line(ADVISORY, r"    continue-on-error: true", None)), "continue-on-error"))

    def test_the_job_must_run_on_the_pinned_linux_image(self):
        self.assertTrue(has(self.v(mutate(ADVISORY, "runs-on: ubuntu-24.04", "runs-on: macos-26")), "runs-on"))
        self.assertTrue(has(self.v(mutate(ADVISORY, "runs-on: ubuntu-24.04", "runs-on: ubuntu-latest")), "runs-on"))

    def test_the_workflow_name_must_not_be_a_required_check_name(self):
        for required in ("Build & Lint", "Swift tests (Mac app)", "Python tooling tests", "Rust format", "Mac tests shard 1/3", "CI"):
            with self.subTest(required):
                self.assertTrue(has(self.v(mutate_line(ADVISORY, r"name: .*", "name: " + required)), "required name: workflow"))

    def test_the_job_name_must_not_be_a_required_check_name(self):
        for required in ("Build & Lint", "Swift tests (NostromoKit)", "iOS simulator build", "Mac tests shard 3/3"):
            with self.subTest(required):
                self.assertTrue(has(self.v(mutate_line(ADVISORY, r"    name: .*", "    name: " + required)), "required name: job"))

    def test_a_name_that_becomes_required_in_ci_is_caught(self):
        renamed_ci = CI + "\n  extra:\n    name: Test selection (advisory)\n"
        self.assertTrue(has(self.v(ADVISORY, renamed_ci), "required name"))

    def test_every_way_to_comment_on_a_pull_request_is_caught(self):
        steps = {
            "gh pr comment": "      - run: gh pr comment 1 --body hi\n",
            "gh pr review": "      - run: gh pr review 1 --approve\n",
            "/issues": "      - run: gh api repos/o/r/issues/1\n",
            "/comments": "      - run: gh api repos/o/r/pulls/1/comments\n",
        }
        for token, step in steps.items():
            with self.subTest(token):
                self.assertTrue(has(self.v(with_step(ADVISORY, step)), "forbidden: " + token))

    def test_the_pull_requests_and_issues_permission_keys_are_caught_even_read_only(self):
        self.assertTrue(has(self.v(mutate(ADVISORY, "  actions: read\n", "  actions: read\n  pull-requests: read\n")), "forbidden: pull-requests:"))
        self.assertTrue(has(self.v(mutate(ADVISORY, "  actions: read\n", "  actions: read\n  issues: read\n")), "forbidden: issues:"))

    def test_the_forbidden_words_in_a_comment_are_not_violations(self):
        commented = with_step(ADVISORY, "      # never `gh pr comment`, never pull-requests: write, never /issues or /comments\n")
        self.assertEqual(self.v(commented), [])


# ---------------------------------------------------------------------------
# Outcomes
# ---------------------------------------------------------------------------

class OutcomesBiteTests(unittest.TestCase):
    def test_extra_or_missing_triggers_are_caught(self):
        for trigger in ("push", "pull_request", "pull_request_target", "workflow_run"):
            with self.subTest(trigger):
                self.assertTrue(has(outcomes_violations(with_trigger(OUTCOMES, trigger)), "triggers"))
        self.assertTrue(has(outcomes_violations(mutate(OUTCOMES, "  workflow_dispatch:\n", "")), "triggers"))

    def test_any_permission_beyond_the_three_read_ones_is_caught(self):
        for name, mutated in [
            ("pull-requests write", mutate(OUTCOMES, "pull-requests: read", "pull-requests: write")),
            ("actions write", mutate(OUTCOMES, "actions: read", "actions: write")),
            ("issues read", mutate(OUTCOMES, "  actions: read\n", "  actions: read\n  issues: read\n")),
            ("statuses read", mutate(OUTCOMES, "  actions: read\n", "  actions: read\n  statuses: read\n")),
            ("contents none", mutate(OUTCOMES, "contents: read", "contents: none")),
            ("no block", mutate(OUTCOMES, "permissions:\n  actions: read\n  contents: read\n  pull-requests: read\n\n", "")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(outcomes_violations(mutated), "permissions"))

    def test_the_job_must_be_guarded_to_main(self):
        for name, mutated in [
            ("replaced", mutate(OUTCOMES, "    if: " + MAIN_GUARD + "\n", "    if: always()\n")),
            ("removed", mutate_line(OUTCOMES, r"    if: " + re.escape(MAIN_GUARD), None)),
        ]:
            with self.subTest(name):
                self.assertTrue(has(outcomes_violations(mutated), "main guard"))


# ---------------------------------------------------------------------------
# Makefile and ci.yml
# ---------------------------------------------------------------------------

class MakefileBiteTests(unittest.TestCase):
    def test_a_non_empty_default_is_caught(self):
        for name, mutated in [
            ("a value", mutate(MAKEFILE, "MAC_TEST_EXTRA_FLAGS ?=\n", "MAC_TEST_EXTRA_FLAGS ?= -enableCodeCoverage YES\n")),
            ("an immediate assignment", mutate(MAKEFILE, "MAC_TEST_EXTRA_FLAGS ?=\n", "MAC_TEST_EXTRA_FLAGS :=\n")),
            ("an unconditional assignment", mutate(MAKEFILE, "MAC_TEST_EXTRA_FLAGS ?=\n", "MAC_TEST_EXTRA_FLAGS =\n")),
            ("a removed definition", mutate(MAKEFILE, "MAC_TEST_EXTRA_FLAGS ?=\n", "")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(makefile_violations(mutated), "empty default"))

    def test_a_recipe_that_does_not_use_the_variable_is_caught(self):
        self.assertTrue(has(makefile_violations(mutate(MAKEFILE, "$(MAC_TEST_EXTRA_FLAGS) ", "")), "used in the mac-test recipe"))

    def test_the_variable_used_only_outside_the_recipe_is_caught(self):
        moved = mutate(MAKEFILE, "$(MAC_TEST_EXTRA_FLAGS) ", "")
        moved = moved.rstrip("\n") + "\n\nunrelated-target:\n\t@echo $(MAC_TEST_EXTRA_FLAGS)\n"
        self.assertTrue(has(makefile_violations(moved), "used in the mac-test recipe"))


class CiYmlBiteTests(unittest.TestCase):
    def test_each_forbidden_mention_is_caught(self):
        for token in CI_FORBIDDEN:
            with self.subTest(token):
                self.assertTrue(has(ci_violations(CI + "\n# " + token + "\n"), "forbidden: " + token))
                self.assertTrue(has(ci_violations(with_step(CI, "      - run: make mac-test " + token + "=1\n")), "forbidden: " + token))


# ---------------------------------------------------------------------------
# This suite's own files never skip
# ---------------------------------------------------------------------------

class SuiteNeverSkipsTests(unittest.TestCase):
    FILES = (
        "test_test_selection_decide.py",
        "test_test_selection_map.py",
        "test_test_selection_outcomes.py",
        "test_test_selection_workflows.py",
    )

    def test_none_of_the_selection_test_modules_defines_a_skip_decorator_or_skip_call(self):
        for filename in self.FILES:
            with self.subTest(filename):
                tree = ast.parse((HERE / filename).read_text(encoding="utf-8"))
                for node in ast.walk(tree):
                    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                        for decorator in node.decorator_list:
                            self.assertNotIn("skip", ast.dump(decorator).lower(), "%s: %s" % (filename, node.name))
                    if isinstance(node, ast.Call):
                        name = getattr(node.func, "attr", None) or getattr(node.func, "id", None)
                        self.assertNotIn(name, ("skipTest", "skip", "skipIf", "skipUnless"), filename)


if __name__ == "__main__":
    unittest.main()
