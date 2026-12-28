"""The test class map watchdog (`.github/workflows/test-class-map-watchdog.yml`).

The nightly that publishes the class map can fail or be disabled for days without anyone seeing it
(nothing gates on it). The watchdog asks `test_selection.py map-health` once a day and keeps one
issue, `Test class map missing or stale`, open while the answer is no. Properties a YAML edit could
silently lose, each with a "bites" test:

1. it runs on a daily schedule and by hand, on `main` only, on a pinned Linux runner, with a timeout;
2. `check` reads only (`actions`, `contents`), checks out without credentials, has the token the
   lookup needs, and hands `healthy` and `detail` to the other jobs;
3. `notify` (scheduled runs, unhealthy) and `recover` (healthy) get `issues: write` and nothing else,
   run no action and check nothing out, so no repository code runs with a write token;
4. every condition is a conjunction (no `||` that would widen it), no `${{ }}` reaches a `run:`
   script, no secrets, no `pull_request_target` or `workflow_run`, every action pinned by SHA.

The workflow is scanned as text (no YAML parser). The bites tests mutate a synthetic workflow that
passes, so they hold however the real file words its messages; the real file must pass too.

The suite never skips. Stdlib only. Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_test_class_map_watchdog.py' -v
"""

import re
import unittest
from pathlib import Path

import test_action_pins
import test_test_selection_workflows as w
from workflow_steps import step_blocks, uses_steps

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW_PATH = ROOT / ".github" / "workflows" / "test-class-map-watchdog.yml"
WATCHDOG = WORKFLOW_PATH.read_text(encoding="utf-8") if WORKFLOW_PATH.exists() else ""

CRON = "43 20 * * *"
ISSUE_TITLE = "Test class map missing or stale"
MAIN = w.MAIN_GUARD
SCHEDULED = "github.event_name == 'schedule'"
UNHEALTHY = "needs.check.outputs.healthy == 'false'"
HEALTHY = "needs.check.outputs.healthy == 'true'"
HEALTH_COMMAND = (
    'python3 -I scripts/test_selection.py map-health --repo "$GITHUB_REPOSITORY" --max-age-hours 72 '
    '--output "$GITHUB_OUTPUT" --summary "$GITHUB_STEP_SUMMARY"'
)


# ---------------------------------------------------------------------------
# Text helpers
# ---------------------------------------------------------------------------

def indented_under(lines, header, indent):
    """The code lines deeper than `indent` that follow the line matching `header`; None when it is absent."""
    code = w.code_lines("\n".join(lines))
    for index, line in enumerate(code):
        if re.match(header, line):
            body = []
            for following in code[index + 1:]:
                if len(following) - len(following.lstrip()) <= indent:
                    break
                body.append(following)
            return body
    return None


def job_condition(lines):
    """The job-level `if:` as one expression without `${{ }}` (block scalars joined); "" when absent."""
    value = w.job_key(lines, "if")
    if value is None:
        return ""
    if w.BLOCK_INDICATOR.match(value):
        value = " ".join(l.strip() for l in indented_under(lines, r"^    if:", 4) or [])
    value = value.strip().strip('"')
    wrapped = re.fullmatch(r"\$\{\{(.*)\}\}", value)
    return (wrapped.group(1) if wrapped else value).strip()


def job_permissions(lines):
    """None when the job has no `permissions:`, {"*": value} for an inline value, else {name: value}."""
    inline = w.job_key(lines, "permissions")
    if inline is None:
        return None
    if inline:
        return {"*": inline}
    out = {}
    for line in indented_under(lines, r"^    permissions:\s*$", 4) or []:
        key, _, value = line.strip().partition(":")
        out[key] = value.strip()
    return out


def script_lines(step):
    """The shell lines of a step's `run:`, comments dropped, continuations (and folded blocks) joined."""
    lines = step.splitlines()
    for index, line in enumerate(lines):
        match = re.match(r"^(\s*)(- )?run:[ \t]*(.*)$", line)
        if not match:
            continue
        indent = len(match.group(1)) + (2 if match.group(2) else 0)
        value = match.group(3).strip()
        if not w.BLOCK_INDICATOR.match(value):
            return [" ".join(value.split())]
        body = []
        for following in lines[index + 1:]:
            if following.strip() and len(following) - len(following.lstrip()) <= indent:
                break
            body.append(following)
        code = [l.strip() for l in w.code_lines("\n".join(body))]
        joined = " ".join(code) if value.startswith(">") else "\n".join(code).replace("\\\n", " ")
        return [" ".join(l.split()) for l in joined.splitlines()]
    return []


# ---------------------------------------------------------------------------
# The checks
# ---------------------------------------------------------------------------

def workflow_level_violations(text):
    out = []
    code = w.code_text(text)
    if w.on_triggers(text) != {"schedule", "workflow_dispatch"}:
        out.append("triggers")
    crons = [c.strip().strip("'\"") for c in re.findall(r"^\s*-\s*cron:\s*(.*)$", code, re.M)]
    if crons != [CRON]:
        out.append("cron")
    if w.top_permissions(text) != {"actions": "read", "contents": "read"}:
        out.append("top permissions")
    if set(w.jobs(text)) != {"check", "notify", "recover"}:
        out.append("jobs")
    for token in ("pull_request_target", "workflow_run"):
        if token in code:
            out.append(token)
    if re.search(r"\bsecrets\b", code):
        out.append("secrets")
    if any("${{" in block for block in w.run_blocks(text)):
        out.append("expression in run")
    if test_action_pins.violations("watchdog", text):
        out.append("unpinned action")
    return out


def common_job_violations(job_id, lines, required_terms):
    out = []
    if w.job_key(lines, "runs-on") != "ubuntu-24.04":
        out.append("%s: runs-on" % job_id)
    if not re.fullmatch(r"\d+", w.job_key(lines, "timeout-minutes") or ""):
        out.append("%s: timeout" % job_id)
    condition = job_condition(lines)
    if "||" in condition:
        out.append("%s: || in the condition" % job_id)
    terms = [" ".join(t.split()) for t in condition.split("&&")]
    for label, term in required_terms:
        if term not in terms:
            out.append("%s: %s" % (job_id, label))
    return out


def check_job_violations(lines):
    out = common_job_violations("check", lines, [("main guard", MAIN)])
    if job_permissions(lines) is not None:
        out.append("check: job permissions")
    text = "\n".join(lines)
    checkouts = [s for s in uses_steps(text) if s["action"] == "actions/checkout"]
    if len(checkouts) != 1 or checkouts[0]["inputs"].get("persist-credentials") != "false":
        out.append("check: checkout without persisted credentials")
    steps = [s for s in step_blocks(text) if any("map-health" in l for l in script_lines(s))]
    if len(steps) != 1:
        return out + ["check: map-health step"]
    if HEALTH_COMMAND not in script_lines(steps[0]):
        out.append("check: map-health command")
    token = r"^\s+GITHUB_TOKEN:\s*\$\{\{\s*github\.token\s*\}\}\s*$"
    if not re.search(token, w.code_text(steps[0]), re.M):
        out.append("check: the lookup has no token")
    step_id = re.search(r"^\s+(?:- )?id:\s*([\w-]+)\s*$", w.code_text(steps[0]), re.M)
    outputs = [l.strip() for l in indented_under(lines, r"^    outputs:\s*$", 4) or []]
    for name in ("healthy", "detail"):
        wanted = None if step_id is None else r"%s:\s*\$\{\{\s*steps\.%s\.outputs\.%s\s*\}\}" % (name, step_id.group(1), name)
        if wanted is None or not any(re.fullmatch(wanted, line) for line in outputs):
            out.append("check: output " + name)
    return out


def issue_job_violations(job_id, lines, required_terms, verbs):
    """What `notify` and `recover` share: a write token for issues only, and no code from anywhere else."""
    out = common_job_violations(job_id, lines, required_terms)
    needs = (w.job_key(lines, "needs") or "").replace("[", "").replace("]", "").strip()
    if needs != "check":
        out.append("%s: needs" % job_id)
    if job_permissions(lines) != {"issues": "write"}:
        out.append("%s: permissions" % job_id)
    text = "\n".join(lines)
    code = w.code_text(text)
    if re.search(r"\buses\s*:", code):
        out.append("%s: uses an action" % job_id)
    tokens = re.findall(r"^\s+GH_TOKEN:\s*(.*?)\s*$", code, re.M)
    if not tokens or any(t != "${{ github.token }}" for t in tokens):
        out.append("%s: token" % job_id)

    commands = [line for step in step_blocks(text) for line in script_lines(step)]
    for verb in verbs:
        if not any(re.search(r"\bgh issue %s\b" % verb, c) for c in commands):
            out.append("%s: no gh issue %s" % (job_id, verb))
    # Nothing is checked out, so `gh` cannot guess the repository.
    if not re.search(r"^\s+GH_REPO:", code, re.M):
        if any("gh issue " in c and not re.search(r"(?:--repo|-R)[ =]", c) for c in commands):
            out.append("%s: gh without a repository" % job_id)
    # The whole title, quoted in the script or as a whole `env:` value: no prefix or suffix.
    exact = r"""(?:(["'])%s\1|^\s+[A-Za-z_]+:[ \t]*%s[ \t]*$)""" % (ISSUE_TITLE, ISSUE_TITLE)
    mentions = code.count(ISSUE_TITLE)
    if not mentions or mentions != len(list(re.finditer(exact, code, re.M))):
        out.append("%s: issue title" % job_id)
    if not any(".title ==" in c for c in commands):
        out.append("%s: the issue is not picked by its exact title" % job_id)
    return out


def violations(text):
    out = workflow_level_violations(text)
    job_list = w.jobs(text)
    if "check" in job_list:
        out += check_job_violations(job_list["check"])
    if "notify" in job_list:
        out += issue_job_violations(
            "notify", job_list["notify"],
            [("main guard", MAIN), ("scheduled runs only", SCHEDULED), ("unhealthy only", UNHEALTHY)],
            ("list", "create", "comment"),
        )
    if "recover" in job_list:
        out += issue_job_violations(
            "recover", job_list["recover"], [("main guard", MAIN), ("healthy only", HEALTHY)], ("list", "close"),
        )
        closes = [
            line for step in step_blocks("\n".join(job_list["recover"])) for line in script_lines(step)
            if re.search(r"\bgh issue close\b", line)
        ]
        if closes and not all(re.search(r"\s(?:--comment|-c)[ =]", line) for line in closes):
            out.append("recover: close without a comment")
    return out


# ---------------------------------------------------------------------------
# A workflow that passes, for the bites tests
# ---------------------------------------------------------------------------

GOOD = """name: Test class map watchdog

on:
  schedule:
    - cron: '43 20 * * *'
  workflow_dispatch:

permissions:
  actions: read
  contents: read

jobs:
  check:
    name: Check the class map
    if: github.ref == 'refs/heads/main'
    runs-on: ubuntu-24.04
    timeout-minutes: 6
    outputs:
      healthy: ${{ steps.health.outputs.healthy }}
      detail: ${{ steps.health.outputs.detail }}
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0
        with:
          persist-credentials: false
      - name: Look for a fresh map
        id: health
        env:
          GITHUB_TOKEN: ${{ github.token }}
        run: >-
          python3 -I scripts/test_selection.py map-health --repo "$GITHUB_REPOSITORY"
          --max-age-hours 72 --output "$GITHUB_OUTPUT" --summary "$GITHUB_STEP_SUMMARY"

  notify:
    name: Report a missing map
    needs: check
    if: ${{ github.ref == 'refs/heads/main' && github.event_name == 'schedule' && needs.check.outputs.healthy == 'false' }}
    runs-on: ubuntu-24.04
    timeout-minutes: 7
    permissions:
      issues: write
    steps:
      - name: Open an issue, or comment on the open one
        env:
          GH_TOKEN: ${{ github.token }}
          REPO: ${{ github.repository }}
          DETAIL: ${{ needs.check.outputs.detail }}
        run: |
          title="Test class map missing or stale"
          open=$(gh issue list --repo "$REPO" --state open --limit 100 --json number,title \\
            --jq "[.[] | select(.title == \\"$title\\")][0].number // empty")
          if [ -n "$open" ]; then
            gh issue comment "$open" --repo "$REPO" --body "$DETAIL"
          else
            gh issue create --repo "$REPO" --title "$title" --body "$DETAIL"
          fi

  recover:
    name: Close the report
    needs: check
    if: ${{ github.ref == 'refs/heads/main' && needs.check.outputs.healthy == 'true' }}
    runs-on: ubuntu-24.04
    timeout-minutes: 8
    permissions:
      issues: write
    steps:
      - name: Close the open issue
        env:
          GH_TOKEN: ${{ github.token }}
          REPO: ${{ github.repository }}
          DETAIL: ${{ needs.check.outputs.detail }}
        run: |
          title="Test class map missing or stale"
          open=$(gh issue list --repo "$REPO" --state open --limit 100 --json number,title \\
            --jq "[.[] | select(.title == \\"$title\\")][0].number // empty")
          if [ -n "$open" ]; then
            gh issue close "$open" --repo "$REPO" --comment "The map is back: $DETAIL"
          fi
"""

CHECKOUT = "      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0\n"


def in_job(job_id, old, new, text=GOOD):
    """`text` with `old` replaced inside one job; fails loudly when the anchor is not in that job."""
    start = text.index("\n  %s:\n" % job_id) + 1
    following = re.compile(r"^  [A-Za-z0-9_-]+:[ \t]*$", re.M).search(text, start + len(job_id) + 4)
    end = following.start() if following else len(text)
    return text[:start] + w.mutate(text[start:end], old, new) + text[end:]


class BitesCase(unittest.TestCase):
    def assert_bites(self, mutated, label):
        self.assertNotEqual(mutated, GOOD, "the mutation changed nothing")
        found = violations(mutated)
        self.assertTrue(w.has(found, label), "expected %r in %r" % (label, found))


class RealWorkflowTests(unittest.TestCase):
    def test_the_watchdog_workflow_exists(self):
        self.assertTrue(WORKFLOW_PATH.exists(), str(WORKFLOW_PATH))

    def test_the_watchdog_workflow_satisfies_its_policy(self):
        self.assertEqual(violations(WATCHDOG), [])


class SyntheticWorkflowTests(unittest.TestCase):
    def test_the_synthetic_good_workflow_passes(self):
        self.assertEqual(violations(GOOD), [])

    def test_an_empty_file_does_not_pass(self):
        self.assertTrue(violations(""))

    def test_in_job_refuses_an_anchor_that_is_only_in_another_job(self):
        with self.assertRaises(AssertionError):
            in_job("check", "issues: write", "x")


class WorkflowLevelBiteTests(BitesCase):
    def test_an_extra_trigger_is_caught(self):
        for trigger in ("push", "pull_request", "pull_request_target", "workflow_run"):
            with self.subTest(trigger):
                self.assert_bites(w.with_trigger(GOOD, trigger), "triggers")
        self.assert_bites(w.with_trigger(GOOD, "pull_request_target"), "pull_request_target")
        self.assert_bites(w.with_trigger(GOOD, "workflow_run"), "workflow_run")

    def test_a_missing_trigger_is_caught(self):
        self.assert_bites(w.mutate(GOOD, "  workflow_dispatch:\n", ""), "triggers")

    def test_a_changed_or_second_schedule_is_caught(self):
        self.assert_bites(w.mutate(GOOD, CRON, "43 20 * * 1"), "cron")
        self.assert_bites(w.mutate(GOOD, "'43 20 * * *'\n", "'43 20 * * *'\n    - cron: '* * * * *'\n"), "cron")

    def test_a_widened_or_missing_top_level_permissions_block_is_caught(self):
        for name, mutated in [
            ("a write", w.mutate(GOOD, "  contents: read\n", "  contents: write\n")),
            ("issues added", w.mutate(GOOD, "  contents: read\n", "  contents: read\n  issues: write\n")),
            ("write-all", w.mutate(GOOD, "permissions:\n  actions: read\n  contents: read\n", "permissions: write-all\n")),
            ("no block", w.mutate(GOOD, "permissions:\n  actions: read\n  contents: read\n", "")),
        ]:
            with self.subTest(name):
                self.assert_bites(mutated, "top permissions")

    def test_a_fourth_job_is_caught(self):
        extra = GOOD + "  extra:\n    runs-on: ubuntu-24.04\n    steps: []\n"
        self.assert_bites(extra, "jobs")

    def test_an_expression_inside_a_run_script_is_caught(self):
        self.assert_bites(in_job("notify", '--body "$DETAIL"', '--body "${{ needs.check.outputs.detail }}"'), "expression in run")
        self.assert_bites(in_job("check", "--max-age-hours 72", "--max-age-hours ${{ github.event.inputs.age }}"), "expression in run")

    def test_a_secret_is_caught(self):
        self.assert_bites(in_job("notify", "${{ github.token }}", "${{ secrets.PAT }}"), "secrets")

    def test_an_unpinned_action_is_caught(self):
        unpinned = w.mutate(GOOD, "actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0", "actions/checkout@v4")
        self.assert_bites(unpinned, "unpinned action")


class EveryJobBiteTests(BitesCase):
    def test_each_job_without_the_main_guard_is_caught(self):
        for job_id in ("check", "notify", "recover"):
            condition = "if: github.ref" if job_id == "check" else "if: ${{ github.ref"
            with self.subTest(job_id + " negated"):
                self.assert_bites(in_job(job_id, condition + " ==", condition + " !="), job_id + ": main guard")
            with self.subTest(job_id + " another ref"):
                self.assert_bites(in_job(job_id, "'refs/heads/main'", "'refs/heads/dev'"), job_id + ": main guard")

    def test_a_job_with_no_condition_at_all_is_caught(self):
        self.assert_bites(in_job("check", "    if: github.ref == 'refs/heads/main'\n", ""), "check: main guard")

    def test_a_condition_widened_with_or_is_caught(self):
        self.assert_bites(in_job("check", "main'\n", "main' || github.event_name == 'workflow_dispatch'\n"), "check: ||")
        for job_id in ("notify", "recover"):
            with self.subTest(job_id):
                self.assert_bites(in_job(job_id, " }}\n    runs-on", " || always() }}\n    runs-on"), job_id + ": ||")

    def test_another_runner_or_a_missing_timeout_is_caught(self):
        for job_id, minutes in (("check", 6), ("notify", 7), ("recover", 8)):
            with self.subTest(job_id):
                self.assert_bites(in_job(job_id, "ubuntu-24.04", "ubuntu-latest"), job_id + ": runs-on")
                self.assert_bites(in_job(job_id, "    timeout-minutes: %d\n" % minutes, ""), job_id + ": timeout")


class CheckJobBiteTests(BitesCase):
    def test_issues_write_on_the_check_job_is_caught(self):
        widened = in_job("check", "    outputs:\n", "    permissions:\n      issues: write\n    outputs:\n")
        self.assert_bites(widened, "check: job permissions")

    def test_a_checkout_that_persists_credentials_is_caught(self):
        removed = w.mutate(GOOD, "        with:\n          persist-credentials: false\n", "")
        self.assert_bites(removed, "check: checkout")
        self.assert_bites(w.mutate(GOOD, "persist-credentials: false", "persist-credentials: true"), "check: checkout")

    def test_a_changed_lookup_command_is_caught(self):
        for name, mutated in [
            ("another age", w.mutate(GOOD, "--max-age-hours 72", "--max-age-hours 720")),
            ("no isolated mode", w.mutate(GOOD, "python3 -I ", "python3 ")),
            ("no summary", w.mutate(GOOD, ' --summary "$GITHUB_STEP_SUMMARY"', "")),
            ("failures hidden", w.mutate(GOOD, '"$GITHUB_STEP_SUMMARY"\n', '"$GITHUB_STEP_SUMMARY" || true\n')),
        ]:
            with self.subTest(name):
                self.assert_bites(mutated, "check: map-health command")

    def test_a_lookup_without_the_token_is_caught(self):
        without = in_job("check", "        env:\n          GITHUB_TOKEN: ${{ github.token }}\n", "")
        self.assert_bites(without, "check: the lookup has no token")

    def test_an_output_that_is_dropped_or_reads_another_step_is_caught(self):
        for name in ("healthy", "detail"):
            line = "      %s: ${{ steps.health.outputs.%s }}\n" % (name, name)
            with self.subTest(name):
                self.assert_bites(w.mutate(GOOD, line, ""), "check: output " + name)
                self.assert_bites(w.mutate(GOOD, line, line.replace("steps.health", "steps.other")), "check: output " + name)


class IssueJobBiteTests(BitesCase):
    JOBS = ("notify", "recover")

    def test_an_extra_narrowed_or_missing_permission_is_caught(self):
        for job_id in self.JOBS:
            for name, mutated in [
                ("contents write", in_job(job_id, "      issues: write\n", "      issues: write\n      contents: write\n")),
                ("actions read", in_job(job_id, "      issues: write\n", "      issues: write\n      actions: read\n")),
                ("no block", in_job(job_id, "    permissions:\n      issues: write\n", "")),
            ]:
                with self.subTest(job_id + " " + name):
                    self.assert_bites(mutated, job_id + ": permissions")

    def test_a_checkout_or_any_other_action_is_caught(self):
        for job_id in self.JOBS:
            for name, step in [
                ("checkout", CHECKOUT),
                ("another action", "      - uses: some/action@11d5960a326750d5838078e36cf38b85af677262 # v1\n"),
            ]:
                with self.subTest(job_id + " " + name):
                    self.assert_bites(in_job(job_id, "    steps:\n", "    steps:\n" + step), job_id + ": uses an action")

    def test_notify_without_the_schedule_condition_is_caught(self):
        self.assert_bites(in_job("notify", " && github.event_name == 'schedule'", ""), "notify: scheduled runs only")

    def test_notify_without_or_with_an_inverted_health_condition_is_caught(self):
        self.assert_bites(in_job("notify", " && needs.check.outputs.healthy == 'false'", ""), "notify: unhealthy only")
        self.assert_bites(in_job("notify", "healthy == 'false'", "healthy == 'true'"), "notify: unhealthy only")

    def test_recover_firing_on_an_unhealthy_answer_is_caught(self):
        self.assert_bites(in_job("recover", "healthy == 'true'", "healthy == 'false'"), "recover: healthy only")
        self.assert_bites(in_job("recover", " && needs.check.outputs.healthy == 'true'", ""), "recover: healthy only")

    def test_a_job_that_does_not_need_check_is_caught(self):
        for job_id in self.JOBS:
            with self.subTest(job_id):
                self.assert_bites(in_job(job_id, "    needs: check\n", ""), job_id + ": needs")

    def test_another_token_is_caught(self):
        for job_id in self.JOBS:
            with self.subTest(job_id):
                self.assert_bites(in_job(job_id, "GH_TOKEN: ${{ github.token }}", "GH_TOKEN: ${{ env.PAT }}"), job_id + ": token")

    def test_a_missing_issue_command_is_caught(self):
        for job_id, verb in (("notify", "create"), ("notify", "comment"), ("recover", "close")):
            with self.subTest(job_id + " " + verb):
                self.assert_bites(in_job(job_id, "gh issue " + verb, "echo " + verb), "%s: no gh issue %s" % (job_id, verb))

    def test_gh_without_a_repository_is_caught(self):
        self.assert_bites(in_job("notify", 'gh issue create --repo "$REPO"', "gh issue create"), "notify: gh without a repository")
        self.assert_bites(in_job("recover", '"$open" --repo "$REPO" --comment', '"$open" --comment'), "recover: gh without a repository")

    def test_another_longer_or_shorter_title_is_caught(self):
        for job_id in self.JOBS:
            for name, title in [
                ("another", "Class map is broken"),
                ("with a suffix", ISSUE_TITLE + " (today)"),
                ("with the detail", ISSUE_TITLE + ": $DETAIL"),
                ("with a prefix", "Urgent: " + ISSUE_TITLE),
            ]:
                with self.subTest(job_id + " " + name):
                    mutated = in_job(job_id, 'title="%s"' % ISSUE_TITLE, 'title="%s"' % title)
                    self.assert_bites(mutated, job_id + ": issue title")

    def test_picking_the_issue_without_an_exact_title_match_is_caught(self):
        for job_id in self.JOBS:
            with self.subTest(job_id):
                mutated = in_job(job_id, "select(.title == ", "select(.title != ")
                self.assert_bites(mutated, job_id + ": the issue is not picked by its exact title")

    def test_closing_without_a_comment_is_caught(self):
        silent = in_job("recover", ' --comment "The map is back: $DETAIL"', "")
        self.assert_bites(silent, "recover: close without a comment")


if __name__ == "__main__":
    unittest.main()
