"""Source-scanning policy tests over `.github/workflows/ci.yml` for the manual
`workflow_dispatch` trigger that `make ci-remote` uses to run slices of CI on
GitHub's runners.

Like `test_macos_launch_smoke_workflow.py`, each rule is a text-scanning check
function returning a list of violations, a "bites" companion test proves the
check can fail (run on a synthetic workflow string), and real-file tests run the
checks against the committed `ci.yml`. No YAML parser: stdlib only.

The path classifier (`changes` job) gates five groups of jobs, all per STEP and
never per job (a job skipped by a job-level `if:` posts its check under the raw
`name:` expression, so a required check would stay "Expected"):

  * the Swift jobs, each on its own output: the Mac shards and their aggregate on
    `needs.changes.outputs.mac`, NostromoKit on `kit`, iOS on `ios`
    (`check_swift_jobs_wait_for_the_path_classifier`);
  * `rust-fmt`, `rust-clippy`, the `rust-test-shard` matrix and `python-tooling-linux`, on
    `needs.changes.outputs.code`
    (`check_code_jobs_wait_for_the_path_classifier`); `rust-test` (`Rust tests`) is the aggregate of the
    shards and reads `code` but always evaluates (`check_rust_aggregate_judges_every_shard`);
  * `python-tooling-macos`, on `needs.changes.outputs.pymac`
    (`check_pymac_job_waits_for_the_path_classifier`).

The macOS-capable jobs (the Mac shards, NostromoKit, iOS, `python-tooling-macos`, `rust-macos`) also
wait for `rust-fmt`: when `Rust format` failed they must not take a macOS runner. They run on
Linux and FAIL with a clear error as their first step instead (`check_macos_jobs_wait_for_rust_fmt_and_stop_first`,
`check_macos_runs_on_leaves_the_runner_alone_when_rust_fmt_failed`). They are never SKIPPED because
of it: a skipped required check counts as passing, and a job skipped by a job-level `if:` posts its
check under the raw `name:` expression. So no job-level `if:` may read `needs.rust-fmt`
(`check_no_job_level_if_reads_rust_fmt`), and the four jobs that did not already run under `!cancelled()`
now start `!cancelled() && needs.changes.result == 'success'` so a skipped `rust-fmt` (a dispatch with
`only=swift`) does not skip them (`check_macos_job_ifs_keep_the_classifier_verdict`).

`build` (`Build & Lint`, the required check) is never gated: it needs the three
Rust parts and passes only if each concluded `success`
(`check_build_and_lint_fails_when_a_part_did_not_succeed`). `python-tooling` (`Python tooling
tests`, also required) is the aggregate of the two Python parts and is likewise never gated
(tests/ci_policy/test_swift_runner_choice.py owns its verdict).

Run with:
    python3 -m unittest discover -s tests/ci_policy -v
"""

import ast
import json
import os
import re
import unittest

REPO_ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
CI_YML_PATH = os.path.join(REPO_ROOT, ".github", "workflows", "ci.yml")

ONLY_OPTIONS = ["all", "rust", "python", "swift", "mac", "kit", "ios", "tv"]

# job key -> (original display name, selector set that must run it, condition wrapper).
# wrapper None: the `if:` is exactly the dispatch selector. "always": the aggregate
# required check, which must run even when a part failed or was cancelled. "classifier-ok" and
# "not-cancelled": a macOS-capable job that waits for `rust-fmt` (see WRAPPER_PREFIX).
# The Swift jobs are NOT skipped by a job-level `if:` on the path classifier: a job skipped
# that way posts its check under the raw, unevaluated `name:` expression, so a required
# `Swift tests (Mac app)` would stay "Expected" and block the PR. They are gated per step
# instead (see check_swift_jobs_wait_for_the_path_classifier), so they report success under
# their real names.
JOBS = {
    "rust-fmt": ("Rust format", {"all", "rust"}, None),
    "rust-clippy": ("Rust clippy", {"all", "rust"}, None),
    # The aggregate of the four Rust test shards; see check_rust_aggregate_judges_every_shard.
    "rust-test": ("Rust tests", {"all", "rust"}, "always"),
    # The only Rust part on a macOS runner when `rsmac` is true; feeds `Build & Lint`.
    "rust-macos": ("Rust macOS (platform code)", {"all", "rust"}, "classifier-ok"),
    "build": ("Build & Lint", {"all", "rust"}, "always"),
    # The two Python parts are selected like any job; the aggregate keeps the required check name
    # and, like `build`, must run (and fail) even when a part failed or was cancelled.
    "python-tooling-linux": ("Python tooling tests (Linux)", {"all", "python"}, None),
    "python-tooling-macos": ("Python tooling tests (macOS-only set)", {"all", "python"}, "classifier-ok"),
    "python-tooling": ("Python tooling tests", {"all", "python"}, "always"),
    "swift-tests-kit": ("Swift tests (NostromoKit)", {"all", "swift", "kit"}, "classifier-ok"),
    # `needs` Kit so the two share one macOS slot; `!cancelled()` so a Kit result never skips it.
    "ios-simulator-build": ("iOS simulator build", {"all", "swift", "ios"}, "not-cancelled"),
    # Same guard as iOS; `needs` iOS too so the Swift jobs share one macOS slot at a time.
    "tvos-simulator-build": ("tvOS simulator build", {"all", "swift", "tv"}, "not-cancelled"),
    # Last on purpose: the "bites" tests below patch the first matching line, which must belong
    # to a step-gated Swift job, not to this aggregate.
    # The aggregate of the three Mac test shards; see check_mac_aggregate_judges_every_shard.
    "swift-tests-mac": ("Swift tests (Mac app)", {"all", "swift", "mac"}, "always"),
}
# The matrix job that actually runs the Mac tests. Its name is a format() expression over
# matrix.shard, so it is checked by check_mac_shard_job instead of the plain-name regex.
SHARD_JOB = "swift-tests-mac-shard"
SHARD_SELECTORS = {"all", "swift", "mac"}
SHARD_ENTRY = (SHARD_JOB, (None, SHARD_SELECTORS, "classifier-ok"))
SHARD_NAME_RE = re.compile(
    r"^\$\{\{ github\.event_name == 'workflow_dispatch' && format\('Mac tests shard \{0\}/3 \(dispatch\)', matrix\.shard\) "
    r"\|\| format\('Mac tests shard \{0\}/3', matrix\.shard\) \}\}$"
)
# The matrix job that runs the Rust tests, checked by check_rust_shard_job.
RUST_SHARD_JOB = "rust-test-shard"
RUST_SHARD_ENTRY = (RUST_SHARD_JOB, (None, {"all", "rust"}, None))
RUST_SHARD_NAME_RE = re.compile(
    r"^\$\{\{ github\.event_name == 'workflow_dispatch' && format\('Rust tests shard \{0\}/4 \(dispatch\)', matrix\.shard\) "
    r"\|\| format\('Rust tests shard \{0\}/4', matrix\.shard\) \}\}$"
)
RUST_AGGREGATE = "rust-test"
# Both matrix jobs, whose names are format() expressions.
SHARD_ENTRIES = [SHARD_ENTRY, RUST_SHARD_ENTRY]
PY_LINUX = "python-tooling-linux"
PY_MACOS = "python-tooling-macos"
PY_AGGREGATE = "python-tooling"
PY_PARTS = (PY_LINUX, PY_MACOS)
RUST_MACOS = "rust-macos"
FMT_JOB = "rust-fmt"
# The distributed-app bundle check (M2): its own macOS job, which reads the classifier and waits for `rust-fmt`
# like the five above but is not part of their per-job checks.
BUNDLE_CHECK = "mac-bundle-check"
# The five jobs that can take a macOS runner. Each waits for `rust-fmt` and, when it failed, stops on
# Linux as its first step instead of starting a macOS runner.
MACOS_JOBS = (SHARD_JOB, "swift-tests-kit", PY_MACOS, RUST_MACOS, "ios-simulator-build", "tvos-simulator-build")
# The four whose job-level `if:` gained `!cancelled() && needs.changes.result == 'success'`
# (iOS already ran under `!cancelled()`).
CLASSIFIER_OK_JOBS = (SHARD_JOB, "swift-tests-kit", PY_MACOS, RUST_MACOS)
NEEDS = {
    PY_MACOS: ["changes", FMT_JOB],
    RUST_MACOS: ["changes", FMT_JOB],
    PY_AGGREGATE: [PY_LINUX, PY_MACOS],
    RUST_AGGREGATE: ["changes", RUST_SHARD_JOB],
    "swift-tests-mac": ["changes", SHARD_JOB],
    SHARD_JOB: ["changes", FMT_JOB],
    "swift-tests-kit": ["changes", FMT_JOB],
    "ios-simulator-build": ["changes", FMT_JOB, "swift-tests-kit"],
    "tvos-simulator-build": ["changes", FMT_JOB, "swift-tests-kit", "ios-simulator-build"],
}
WRAPPER_PREFIX = {
    "always": "always()",
    # `needs.swift-tests-kit.result != 'cancelled'`: a Kit job cancelled by a newer push must not
    # start a stale iOS job (see the comment above the job in ci.yml).
    "not-cancelled": "!cancelled() && needs.swift-tests-kit.result != 'cancelled'",
    # `!cancelled()` keeps a dispatch with `only=swift` (where `rust-fmt` is skipped) running these
    # jobs; `needs.changes.result == 'success'` keeps the old behaviour of skipping them when the
    # classifier job itself failed.
    "classifier-ok": "!cancelled() && needs.changes.result == 'success'",
}
# Job-level `if:` of every wrapper but "always" is written `${{ ... }}`: a bare scalar starting with
# `!` is a YAML tag, not a string.
BARE_WRAPPERS = ("always",)
# The runner switch of a macOS-capable job: macOS only when its own classifier output says its steps
# will run AND `Rust format` did not fail; Linux otherwise (a failed format then stops the job on Linux).
FMT_NOT_FAILED = "needs.rust-fmt.result != 'failure'"


# Inside the macOS branch, the self-hosted pool's output picks the custom label `nostromo-macos-vm`
# instead of `macos-26` (docs/self-hosted-runners.md). With the pool output unset or `false` the switch
# yields exactly `macos-26` or `ubuntu-24.04` under the same conditions as before; the path gate and
# the `rust-fmt` guard stay in front of both macOS labels (test_self_hosted_runners.py owns the rest).
POOL_OUTPUT = {"pymac": "sh_pymac", "mac": "sh_mac", "kit": "sh_rest", "ios": "sh_rest", "rsmac": "sh_rest",
               "bundle": "sh_rest"}
POOL_OUTPUTS = ("sh_pymac", "sh_mac", "sh_rest")
SELF_HOSTED_LABEL = "nostromo-macos-vm"


def macos_runs_on(output, pool=None):
    pool = pool or POOL_OUTPUT[output]
    return ("${{ needs.changes.outputs.%s == 'true' && %s && (needs.changes.outputs.%s == 'true' "
            "&& '%s' || 'macos-26') || 'ubuntu-24.04' }}") % (output, FMT_NOT_FAILED, pool, SELF_HOSTED_LABEL)


# The first step of each macOS-capable job (before checkout).
STOP_STEP_NAME = "Stop when Rust format failed"
STOP_STEP_IF = "needs.rust-fmt.result == 'failure'"
STOP_STEP_LINES = [
    "      - name: %s" % STOP_STEP_NAME,
    "        if: %s" % STOP_STEP_IF,
    "        run: |",
    '          echo "::error::Rust format failed on this commit, so this job stopped on Linux instead of '
    'taking a macOS runner. Run cargo fmt, push, and every check runs again."',
    "          exit 1",
]
# macOS only when Swift steps will run; Linux when the classifier skipped them
# (tests/ci_policy/test_swift_runner_choice.py owns the rule).
# Each Swift job is gated only on its own output (`mac`, `kit` or `ios`).
OWN_OUTPUT = {
    "swift-tests-mac-shard": "mac",
    "swift-tests-mac": "mac",
    "swift-tests-kit": "kit",
    "ios-simulator-build": "ios",
    "tvos-simulator-build": "ios",
}
# `swift-tests-mac` (the aggregate) has no runner switch: it is always ubuntu-24.04.
RUNS_ON = {key: macos_runs_on(out) for key, out in OWN_OUTPUT.items() if key != "swift-tests-mac"}
GATE = {key: "needs.changes.outputs.%s == 'true'" % out for key, out in OWN_OUTPUT.items()}
# Generic bites tests that do not care which Swift job they mutate use Kit's.
KIT_GATE = GATE["swift-tests-kit"]
CHANGES_OUTPUTS = ("mac", "kit", "ios", "code", "pymac", "rsmac", "bundle", "archive")
# The distributed-app bundle check is gated on `bundle`, not on the Mac shards' `mac`.
BUNDLE_GATE = "needs.changes.outputs.bundle == 'true'"
BUNDLE_NAME = ("${{ github.event_name == 'workflow_dispatch' && 'Distributed app bundle (dispatch)' "
               "|| 'Distributed app bundle' }}")
BUNDLE_IF = ("${{ !cancelled() && needs.changes.result == 'success' && (github.event_name != "
             "'workflow_dispatch' || contains(fromJSON('[\"all\",\"swift\",\"mac\"]'), inputs.only)) }}")
BUNDLE_GROUP = BUNDLE_CHECK + "-${{ github.event_name }}-${{ github.ref }}"
# The one step that carries a second path gate: the iOS job's archive check (no other step may).
ARCHIVE_STEP = "Archive for TestFlight (unsigned) and check it"
ARCHIVE_GATE = "needs.changes.outputs.ios == 'true' && needs.changes.outputs.archive == 'true'"
# The workflow-level block: one group for pushes, so a newer push replaces the pending push run (never the
# running one); every other event gets a group of its own, so it is never touched.
WORKFLOW_GROUP = (
    "${{ github.event_name == 'push' && format('ci-{0}-{1}', github.event_name, github.ref) || "
    "format('ci-{0}-{1}', github.event_name, github.run_id) }}"
)
# The Rust parts and the Linux Python part are gated the same way on the classifier's `code` output;
# the macOS Python part on `pymac`, which implies `code`.
CODE_GATE = "needs.changes.outputs.code == 'true'"
PYMAC_GATE = "needs.changes.outputs.pymac == 'true'"
RSMAC_GATE = "needs.changes.outputs.rsmac == 'true'"
RSMAC_GATE_ALWAYS = (
    "${{ needs.changes.outputs.rsmac == 'true' && always() && steps.test.outcome != 'success' "
    "&& steps.test.outcome != 'skipped' }}"
)
RSMAC_RUNS_ON = macos_runs_on("rsmac")
PYMAC_RUNS_ON = macos_runs_on("pymac")
# After a failed `Test` step the step that names the hung tests must still run (when code
# is true), so it carries `always()`; not when `Test` was skipped, which leaves no log.
CODE_ALWAYS_GATE = (
    "${{ needs.changes.outputs.code == 'true' && always() && steps.test.outcome != 'success' "
    "&& steps.test.outcome != 'skipped' }}"
)
# An idle Rust shard installs and builds nothing; doc tests go with shard 1.
RUST_RUN_GATE = CODE_GATE + " && steps.plan.outputs.run == 'true'"
RUST_DOC_GATE = CODE_GATE + " && steps.plan.outputs.doc == 'true'"
# A failed shard must still report, or the aggregate could not name the failing test.
RUST_REPORT_GATE = "${{ needs.changes.outputs.code == 'true' && always() }}"
# The steps of the code jobs whose `if:` is not CODE_GATE: each has exactly the one gate named here.
CODE_STEP_GATES = {
    (RUST_SHARD_JOB, "Install Rust toolchain"): RUST_RUN_GATE,
    (RUST_SHARD_JOB, "Install cargo-nextest"): RUST_RUN_GATE,
    (RUST_SHARD_JOB, "Test"): RUST_RUN_GATE,
    (RUST_SHARD_JOB, "Doc tests"): RUST_DOC_GATE,
    (RUST_SHARD_JOB, "Name the tests still running"): CODE_ALWAYS_GATE,
    (RUST_SHARD_JOB, "Write shard report"): RUST_REPORT_GATE,
    (RUST_SHARD_JOB, "Upload shard report"): RUST_REPORT_GATE,
}
# The old macOS switch on `code`. No job may use it any more: it is the "moved to a macOS runner on
# the wrong output" mutation the bites tests apply (tests/ci_policy/test_swift_runner_choice.py owns
# the real Python runner rules).
CODE_RUNS_ON = "${{ needs.changes.outputs.code == 'true' && 'macos-26' || 'ubuntu-24.04' }}"
CHANGES_JOB = ("changes", "Detect changed paths")
# The only job whose display name may be the required check's name.
REQUIRED_CHECK_NAME = "Build & Lint"
# The Rust parts that stay on ubuntu-24.04, and every part `Build & Lint` aggregates (the macOS one too).
RUST_LINUX_PARTS = ("rust-fmt", "rust-clippy", "rust-test")
RUST_PARTS = RUST_LINUX_PARTS + (RUST_MACOS,)
BUILD_NEEDS = "needs: [%s]" % ", ".join(RUST_PARTS)
# Jobs whose every step (but checkout) is gated per step on the path classifier.
SWIFT_JOBS = (SHARD_JOB, "swift-tests-kit", "ios-simulator-build", "tvos-simulator-build")
CODE_JOBS = ("rust-fmt", "rust-clippy", RUST_SHARD_JOB, PY_LINUX)
# Jobs that must stay on ubuntu-24.04 whatever the classifier says (`rust-test` too: see its own check).
UBUNTU_CODE_JOBS = CODE_JOBS
CODE_NEEDS = ["changes"]
# The aggregate reads the classifier too, but evaluates its verdict unconditionally.
MAC_AGGREGATE = "swift-tests-mac"
RUST_VERDICT = (
    'python3 -I scripts/ci_rust_shards.py aggregate --code="$CODE" --shards-result="$SHARDS" --reports rust-shard-reports'
)
# Extra step conditions allowed on the shard job only (after the swift gate).
SHARD_STEP_SUFFIXES = (" && github.event_name != 'pull_request'", " && matrix.shard == 1")

DISPATCH_NAME_RE = re.compile(
    r"^\s*\$\{\{\s*github\.event_name\s*==\s*'workflow_dispatch'\s*&&\s*'(?P<dispatch>[^']*)'"
    r"\s*\|\|\s*'(?P<plain>[^']*)'\s*\}\}\s*$"
)
IF_RE = re.compile(
    r"^\s*github\.event_name\s*!=\s*'workflow_dispatch'\s*\|\|\s*"
    r"contains\(\s*fromJSON\(\s*'(?P<list>\[[^']*\])'\s*\)\s*,\s*inputs\.only\s*\)\s*$"
)
CANCEL_EXPECTED = "${{ github.event_name == 'pull_request' }}"


# ---------------------------------------------------------------------------
# Text helpers
# ---------------------------------------------------------------------------

def _strip_comments(text):
    """Drop full-line comments (the real file's prose mentions keys such as
    path filters, which must not be mistaken for configuration)."""
    return "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))


def _indent(l):
    return len(l) - len(l.lstrip(" "))


def _top_level_block(text, key):
    """Lines (without the key line) of a top-level `key:` mapping, comments and
    blanks removed. None if the key is absent."""
    lines = _strip_comments(text).splitlines()
    for i, l in enumerate(lines):
        if re.match(r"^%s:\s*$" % re.escape(key), l):
            body = []
            for nxt in lines[i + 1:]:
                if not nxt.strip():
                    continue
                if _indent(nxt) == 0:
                    break
                body.append(nxt)
            return body
    return None


def _job_blocks(text):
    """{job key: text of that job's block} for two-space-indented `key:` lines
    under `jobs:`. Comments are removed."""
    body = _top_level_block(text, "jobs")
    if body is None:
        return {}
    blocks = {}
    current = None
    for l in body:
        m = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", l)
        if m:
            current = m.group(1)
            blocks[current] = []
        elif current is not None:
            blocks[current].append(l)
    return {k: "\n".join(v) for k, v in blocks.items()}


def _job_level(block, key):
    """Value of a four-space-indented `key: value` line in a job block."""
    m = re.search(r"(?m)^    %s:[ \t]*(.*?)[ \t]*$" % re.escape(key), block)
    return None if m is None else m.group(1)


def _unquote(v):
    if len(v) >= 2 and v[0] == v[-1] and v[0] in "\"'" and not v.startswith("'${{"):
        return v[1:-1]
    return v


# ---------------------------------------------------------------------------
# Checks (each returns a list of violation strings)
# ---------------------------------------------------------------------------

def check_dispatch_trigger_and_only_input(text):
    on = _top_level_block(text, "on")
    if on is None:
        return ["no top-level `on:` block"]
    try:
        wd = next(i for i, l in enumerate(on) if re.match(r"^  workflow_dispatch:\s*$", l))
    except StopIteration:
        return ["`on:` has no `workflow_dispatch:` trigger"]
    wd_lines = []
    for l in on[wd + 1:]:
        if _indent(l) <= 2:
            break
        wd_lines.append(l)
    try:
        only = next(i for i, l in enumerate(wd_lines) if re.match(r"^      only:\s*$", l))
    except StopIteration:
        return ["`workflow_dispatch` has no `only:` input"]
    only_lines = []
    for l in wd_lines[only + 1:]:
        if _indent(l) <= 6:
            break
        only_lines.append(l)

    violations = []
    if not any(re.match(r"^\s+type:\s*choice\s*$", l) for l in only_lines):
        violations.append("`only` input is not `type: choice`")
    if not any(re.match(r"^\s+default:\s*['\"]?all['\"]?\s*$", l) for l in only_lines):
        violations.append("`only` input does not have `default: all`")
    options = []
    in_options = False
    for l in only_lines:
        flow = re.match(r"^\s+options:\s*\[(.*)\]\s*$", l)
        if flow:
            options = [o.strip().strip("'\"") for o in flow.group(1).split(",") if o.strip()]
            continue
        if re.match(r"^\s+options:\s*$", l):
            in_options = True
            continue
        if in_options:
            m = re.match(r"^\s+-\s*['\"]?([^'\"\s]+)['\"]?\s*$", l)
            if m:
                options.append(m.group(1))
            else:
                in_options = False
    if not options:
        violations.append("`only` input has no `options:` list")
    elif sorted(options) != sorted(ONLY_OPTIONS) or len(options) != len(set(options)):
        violations.append(
            "`only` options are %r, expected exactly %r" % (options, ONLY_OPTIONS)
        )
    return violations


def check_job_names_carry_dispatch_suffix(text):
    blocks = _job_blocks(text)
    violations = []
    names = {k: v[0] for k, v in JOBS.items()}
    names[CHANGES_JOB[0]] = CHANGES_JOB[1]
    for key, original in names.items():
        if key not in blocks:
            violations.append("job `%s` is missing" % key)
            continue
        raw = _job_level(blocks[key], "name")
        if raw is None:
            violations.append("job `%s` has no `name:`" % key)
            continue
        m = DISPATCH_NAME_RE.match(_unquote(raw))
        if m is None:
            violations.append(
                "job `%s` name is %r, not the `github.event_name == 'workflow_dispatch' "
                "&& '<name> (dispatch)' || '<name>'` expression" % (key, raw)
            )
            continue
        if m.group("plain") != original:
            violations.append(
                "job `%s` non-dispatch name is %r, must be exactly %r"
                % (key, m.group("plain"), original)
            )
        if m.group("dispatch") != original + " (dispatch)":
            violations.append(
                "job `%s` dispatch name is %r, must be exactly %r"
                % (key, m.group("dispatch"), original + " (dispatch)")
            )
    return violations


def check_job_if_selects_by_only_input(text):
    blocks = _job_blocks(text)
    violations = []
    for key, (_, selectors, wrapper) in list(JOBS.items()) + SHARD_ENTRIES:
        if key not in blocks:
            violations.append("job `%s` is missing" % key)
            continue
        raw = _job_level(blocks[key], "if")
        if raw is None:
            violations.append("job `%s` has no job-level `if:`" % key)
            continue
        expr = _unquote(raw).strip()
        wrapped = re.match(r"^\$\{\{\s*(.*?)\s*\}\}$", expr)
        if wrapped:
            expr = wrapped.group(1)
        if wrapper is not None:
            prefix = WRAPPER_PREFIX[wrapper]
            m = re.match(r"^(?P<prefix>.+?)\s*&&\s*\((?P<inner>.*)\)$", expr)
            if m is None or m.group("prefix").strip() != prefix:
                violations.append(
                    "job `%s` `if:` is %r; expected `%s && (<dispatch selector>)`"
                    % (key, raw, prefix)
                )
                continue
            expr = m.group("inner").strip()
        m = IF_RE.match(expr)
        if m is None:
            violations.append(
                "job `%s` `if:` is %r; expected `github.event_name != 'workflow_dispatch' "
                "|| contains(fromJSON('[...]'), inputs.only)` (the `!=` escape keeps "
                "push/PR runs running every job)" % (key, raw)
            )
            continue
        try:
            got = json.loads(m.group("list"))
        except ValueError:
            violations.append("job `%s` selector list is not valid JSON: %r" % (key, m.group("list")))
            continue
        if set(got) != selectors or len(got) != len(set(got)):
            violations.append(
                "job `%s` selectors are %r, expected exactly %r"
                % (key, sorted(got), sorted(selectors))
            )
    return violations


def _needs_of(block):
    """The job's `needs:` as a list (inline `[a, b]`, a bare scalar, or a block list)."""
    m = re.search(r"(?m)^    needs:[ \t]*(.*?)[ \t]*$", block)
    if m is None:
        return None
    value = m.group(1)
    if value.startswith("["):
        return [n.strip().strip("'\"") for n in value.strip("[]").split(",") if n.strip()]
    if value:
        return [value.strip("'\"")]
    after = block[m.end():].splitlines()[1:]
    out = []
    for l in after:
        item = re.match(r"^      -\s*['\"]?([A-Za-z0-9_-]+)['\"]?\s*$", l)
        if not item:
            break
        out.append(item.group(1))
    return out


def check_required_check_is_the_aggregate_of_the_rust_parts(text):
    """`Build & Lint` is the required status check. It must stay one job with exactly that
    name, depend on every Rust part, and succeed only if each part's result is `success`
    (a skipped or cancelled part is not success). No other job may carry that name."""
    blocks = _job_blocks(text)
    violations = []
    if "build" not in blocks:
        return ["job `build` (the required `%s` check) is missing" % REQUIRED_CHECK_NAME]
    needs = _needs_of(blocks["build"])
    if needs is None or sorted(needs) != sorted(RUST_PARTS):
        violations.append("job `build` needs %r, expected exactly %r" % (needs, sorted(RUST_PARTS)))
    block = blocks["build"]
    for part in RUST_PARTS:
        if "needs.%s.result" % part not in block:
            violations.append("job `build` never reads `needs.%s.result`" % part)
    # Each part's result must be bound to its own env var, and the step's command must be
    # exactly the conjunction of `[ "$VAR" = success ]` over those vars (no var tested
    # twice, none missing), so a copy-paste slip cannot leave a part unchecked.
    bound = dict(
        (m.group(2), m.group(1))
        for m in re.finditer(r"(?m)^\s+(\w+):\s*\$\{\{\s*needs\.([a-z-]+)\.result\s*\}\}\s*$", block)
    )
    if sorted(bound) != sorted(RUST_PARTS):
        violations.append("job `build` binds results for %r, expected exactly %r" % (sorted(bound), sorted(RUST_PARTS)))
    commands = re.findall(r"(?m)^\s+run:[ \t]*\|?[ \t]*\n?(?:\s*echo[^\n]*\n)?\s*(\[ [^\n]*)$", block)
    tested = re.findall(r'\[ "\$(\w+)" = success \]', commands[0]) if commands else []
    rest = re.sub(r'\[ "\$\w+" = success \]', "", commands[0]).replace("&&", "").strip() if commands else "?"
    if not commands or rest or sorted(tested) != sorted(bound.values()):
        violations.append(
            "job `build` must test exactly `[ \"$VAR\" = success ]` for each bound result var %r (tests %r, leftover %r)"
            % (sorted(bound.values()), sorted(tested), rest)
        )
    if re.search(r"(?m)^\s+continue-on-error:", text):
        violations.append("`continue-on-error` is present in the workflow; a part that fails would report success")
    for step in _steps_of(block):
        if re.search(r"(?m)^        if:", step):
            violations.append("job `build` has a step-level `if:`; the aggregate check must always evaluate")
    for key, raw_block in blocks.items():
        if key == "build":
            continue
        name = _job_level(raw_block, "name") or ""
        if REQUIRED_CHECK_NAME in name:
            violations.append(
                "job `%s` is named %r; only `build` may carry the required check's name" % (key, name)
            )
    return violations


def _steps_of(block):
    """List of step blocks (text) in a job block."""
    steps, current = [], None
    in_steps = False
    for l in block.splitlines():
        if l == "    steps:":
            in_steps = True
            continue
        if not in_steps:
            continue
        if re.match(r"^      - ", l):
            current = [l]
            steps.append(current)
        elif current is not None:
            current.append(l)
    return ["\n".join(c) for c in steps]


def check_swift_jobs_wait_for_the_path_classifier(text):
    """The Swift jobs depend on `changes` and gate every step (but checkout) on its output,
    never the whole job (a job-level skip posts the check under an unevaluated name)."""
    blocks = _job_blocks(text)
    violations = []
    changes = blocks.get(CHANGES_JOB[0])
    if changes is None:
        return ["job `changes` is missing"]
    if _job_level(changes, "if") is not None:
        violations.append("job `changes` has an `if:`; it must run on every event")
    for key in SWIFT_JOBS:
        if key not in blocks:
            violations.append("job `%s` is missing" % key)
            continue
        block = blocks[key]
        if sorted(_needs_of(block) or []) != sorted(NEEDS[key]):
            violations.append("job `%s` needs %r, expected %r" % (key, _needs_of(block), NEEDS[key]))
        # `needs.changes.result` (the classifier job's own verdict) is allowed at job level, see
        # check_macos_job_ifs_keep_the_classifier_verdict; its path OUTPUTS are not.
        if "needs.changes.outputs" in (_job_level(block, "if") or ""):
            violations.append(
                "job `%s` is skipped by a job-level `if:` on the classifier; that posts the check "
                "under the raw name expression. Gate the steps instead." % key
            )
        steps = _steps_of(block)
        if not steps:
            violations.append("job `%s` has no steps" % key)
        for step in steps:
            first = step.splitlines()[0]
            if "actions/checkout" in first or _is_stop_step(step):
                continue
            m = re.search(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", step)
            cond = m.group(1) if m else ""
            allowed = [GATE[key], GATE[key] + " && failure()"]
            if key == "ios-simulator-build" and _step_name(step) == ARCHIVE_STEP:
                allowed = [ARCHIVE_GATE]
            if key == SHARD_JOB:
                allowed += [GATE[key] + suffix for suffix in SHARD_STEP_SUFFIXES]
            if cond not in allowed:
                violations.append(
                    "job `%s` step %r `if:` is %r; it must be exactly `%s` (optionally `&& failure()`)"
                    % (key, first.strip(), cond, GATE[key])
                )
    violations.extend(_stray_classifier_readers(blocks))
    return violations


def _stray_classifier_readers(blocks):
    """Only the Swift jobs, the four code jobs and the two shard aggregates that read the verdict
    may read the classifier. `build` (`Build & Lint`) and every other job must not."""
    allowed = set(SWIFT_JOBS) | set(CODE_JOBS) | {CHANGES_JOB[0], MAC_AGGREGATE, RUST_AGGREGATE, PY_MACOS, RUST_MACOS, BUNDLE_CHECK}
    return [
        "job `%s` is gated on the path classifier; only the Swift jobs, %s, `%s`, `%s` and `%s` may be"
        % (key, ", ".join("`%s`" % j for j in CODE_JOBS), PY_MACOS, RUST_MACOS, BUNDLE_CHECK)
        for key, block in blocks.items()
        if key not in allowed and "needs.changes" in block
    ]


def _step_name(step):
    first = step.splitlines()[0]
    m = re.match(r"^      - (?:name:[ \t]*(.*?)|uses:[ \t]*(.*?)|run:[ \t]*(.*?))[ \t]*$", first)
    return first.strip() if m is None else (m.group(1) or m.group(2) or m.group(3) or "")


def _is_stop_step(step):
    """The `Stop when Rust format failed` step. The step-gate checks let it through: it is the ONE
    non-checkout step that is not gated on a classifier output (check_macos_jobs_wait_for_rust_fmt_and_stop_first
    holds it to one copy, first in its job, with exactly its `if:` and a failing `run:`)."""
    return _step_name(step) == STOP_STEP_NAME


def check_code_jobs_wait_for_the_path_classifier(text):
    """`rust-fmt`, `rust-clippy`, `rust-test-shard` and `python-tooling-linux` depend on `changes` and gate
    every step (but checkout) on its `code` output, never the whole job (a job-level skip posts the
    check under an unevaluated name), and never on a Swift group's output or `pymac`. The shard steps in
    CODE_STEP_GATES add a condition, exactly as listed. They stay on
    ubuntu-24.04; `build`, `python-tooling` and every other job stay ungated."""
    blocks = _job_blocks(text)
    violations = []
    if blocks.get(CHANGES_JOB[0]) is None:
        return ["job `changes` is missing"]
    for key in CODE_JOBS:
        if key not in blocks:
            violations.append("job `%s` is missing" % key)
            continue
        block = blocks[key]
        if _needs_of(block) != CODE_NEEDS:
            violations.append("job `%s` needs %r, expected %r" % (key, _needs_of(block), CODE_NEEDS))
        if "needs.changes" in (_job_level(block, "if") or ""):
            violations.append(
                "job `%s` is skipped by a job-level `if:` on the classifier; that posts the check "
                "under the raw name expression. Gate the steps instead." % key
            )
        if key in UBUNTU_CODE_JOBS and _job_level(block, "runs-on") != "ubuntu-24.04":
            violations.append(
                "job `%s` runs-on is %r, must stay ubuntu-24.04" % (key, _job_level(block, "runs-on"))
            )
        if re.search(r"outputs\.(?:swift|mac|kit|ios|pymac)\b", block):
            violations.append("job `%s` reads another group's output; it is gated on `code`" % key)
        gated = 0
        for step in _steps_of(block):
            first = step.splitlines()[0]
            if "actions/checkout" in first:
                continue
            m = re.search(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", step)
            cond = m.group(1) if m else ""
            want = CODE_STEP_GATES.get((key, _step_name(step)), CODE_GATE)
            if cond != want:
                violations.append(
                    "job `%s` step %r `if:` is %r; it must be exactly `%s`" % (key, first.strip(), cond, want)
                )
            else:
                gated += 1
        if gated == 0:
            violations.append("job `%s` has no step gated on `%s`" % (key, CODE_GATE))
    violations.extend(_stray_classifier_readers(blocks))
    return violations


def check_pymac_job_waits_for_the_path_classifier(text):
    """`python-tooling-macos` depends on `changes`, picks its runner and gates every step (but
    checkout) on the `pymac` output only, never the whole job (a job-level skip posts the check under
    an unevaluated name) and never on another group's output."""
    block = _job_blocks(text).get(PY_MACOS)
    if block is None:
        return ["job `%s` is missing" % PY_MACOS]
    violations = []
    if sorted(_needs_of(block) or []) != sorted(NEEDS[PY_MACOS]):
        violations.append("job `%s` needs %r, expected %r" % (PY_MACOS, _needs_of(block), NEEDS[PY_MACOS]))
    if "needs.changes.outputs" in (_job_level(block, "if") or ""):
        violations.append(
            "job `%s` is skipped by a job-level `if:` on the classifier; that posts the check "
            "under the raw name expression. Gate the steps instead." % PY_MACOS
        )
    if re.search(r"outputs\.(?:swift|mac|kit|ios|code)\b", block):
        violations.append("job `%s` reads another group's output; it is gated on `pymac` only" % PY_MACOS)
    gated = 0
    for step in _steps_of(block):
        first = step.splitlines()[0]
        if "actions/checkout" in first or _is_stop_step(step):
            continue
        m = re.search(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", step)
        if (m.group(1) if m else "") != PYMAC_GATE:
            violations.append(
                "job `%s` step %r `if:` is %r; it must be exactly `%s`"
                % (PY_MACOS, first.strip(), m.group(1) if m else "", PYMAC_GATE)
            )
        else:
            gated += 1
    if gated == 0:
        violations.append("job `%s` has no step gated on `%s`" % (PY_MACOS, PYMAC_GATE))
    return violations


def check_build_and_lint_fails_when_a_part_did_not_succeed(text):
    """`Build & Lint` is the required check and a skipped required check counts as passing, so it
    must never be skipped itself and must fail unless every Rust part concluded exactly `success`.
    The parts are allowed to be skipped-green by the classifier; `build` is what catches a part that
    was failed, cancelled or skipped by anything else."""
    block = _job_blocks(text).get("build")
    if block is None:
        return ["job `build` (the required `%s` check) is missing" % REQUIRED_CHECK_NAME]
    violations = []
    if sorted(_needs_of(block) or []) != sorted(RUST_PARTS):
        violations.append("job `build` needs %r, expected exactly %r" % (_needs_of(block), sorted(RUST_PARTS)))
    cond = _unquote(_job_level(block, "if") or "").strip()
    wrapped = re.match(r"^\$\{\{\s*(.*?)\s*\}\}$", cond)
    cond = wrapped.group(1) if wrapped else cond
    if not re.match(r"^always\(\)\s*&&\s*\(", cond):
        violations.append(
            "job `build` `if:` is %r; it must start `always() && (` so a failed or cancelled part fails it "
            "instead of skipping it (a skipped required check counts as passing)" % cond
        )
    if "needs.changes" in block:
        violations.append("job `build` reads the path classifier; the required check is never gated")
    verdict = [s for s in _steps_of(block) if "= success" in s]
    if len(verdict) != 1:
        violations.append("job `build` must have exactly one verdict step testing `= success`, found %d" % len(verdict))
    else:
        script = verdict[0]
        for var in ("FMT", "CLIPPY", "TEST"):
            if '[ "$%s" = success ]' % var not in script:
                violations.append("job `build` verdict never requires `$%s` = success" % var)
        for weakening in ("skipped", "cancelled", "||", "!=", "continue-on-error"):
            if weakening in script:
                violations.append("job `build` verdict contains %r: it must accept `success` only" % weakening)
    return violations


def check_mac_shard_job(text):
    """The matrix job: three shards, never fail-fast, on macOS, one concurrency group per shard,
    running the sharded make target."""
    blocks = _job_blocks(text)
    block = blocks.get(SHARD_JOB)
    if block is None:
        return ["job `%s` is missing" % SHARD_JOB]
    violations = []
    name = _unquote(_job_level(block, "name") or "")
    if not SHARD_NAME_RE.match(name):
        violations.append("job `%s` name is %r, not the shard format() expression with a (dispatch) variant" % (SHARD_JOB, name))
    if not re.search(r"(?m)^      matrix:\s*\n\s+shard:\s*\[1, 2, 3\]\s*$", block):
        violations.append("job `%s` matrix is not exactly `shard: [1, 2, 3]`" % SHARD_JOB)
    if not re.search(r"(?m)^      fail-fast:\s*false\s*$", block):
        violations.append("job `%s` must set `fail-fast: false` so one run shows every failing shard" % SHARD_JOB)
    if _job_level(block, "runs-on") != RUNS_ON[SHARD_JOB]:
        violations.append("job `%s` runs-on must be %s" % (SHARD_JOB, RUNS_ON[SHARD_JOB]))
    group = re.search(r"(?m)^      group:[ \t]*(.*)$", block)
    if group is None or "matrix.shard" not in group.group(1):
        violations.append("job `%s` concurrency group must include `matrix.shard` (one group per shard)" % SHARD_JOB)
    if "make mac-test SHARD=${{ matrix.shard }}" not in block:
        violations.append("job `%s` never runs `make mac-test SHARD=${{ matrix.shard }}`" % SHARD_JOB)
    if re.search(r"(?m)^\s+continue-on-error:", block):
        violations.append("job `%s` has continue-on-error" % SHARD_JOB)
    return violations


def check_mac_aggregate_judges_every_shard(text):
    """`Swift tests (Mac app)` must be an ubuntu job that depends on the shard job, always runs,
    and delegates its verdict to scripts/ci_mac_aggregate.py with the shard result and the
    path-classifier output. Skipped counts as passing on GitHub, so a bare `needs` would be a hole."""
    blocks = _job_blocks(text)
    block = blocks.get(MAC_AGGREGATE)
    if block is None:
        return ["job `%s` (the `Swift tests (Mac app)` check) is missing" % MAC_AGGREGATE]
    violations = []
    if sorted(_needs_of(block) or []) != sorted(NEEDS[MAC_AGGREGATE]):
        violations.append("job `%s` needs %r, expected %r" % (MAC_AGGREGATE, _needs_of(block), NEEDS[MAC_AGGREGATE]))
    if _job_level(block, "runs-on") != "ubuntu-24.04":
        violations.append("job `%s` must run on ubuntu-24.04 (no macOS slot)" % MAC_AGGREGATE)
    if "needs.%s.result" % SHARD_JOB not in block:
        violations.append("job `%s` never reads `needs.%s.result`" % (MAC_AGGREGATE, SHARD_JOB))
    if "needs.changes.outputs.mac" not in block:
        violations.append("job `%s` never reads the path classifier's `mac` output" % MAC_AGGREGATE)
    if not re.search(r"ci_mac_aggregate\.py --mac \"\$MAC\" --shards-result \"\$SHARDS\"", block):
        violations.append("job `%s` must run scripts/ci_mac_aggregate.py with --mac and --shards-result" % MAC_AGGREGATE)
    steps = _steps_of(block)
    if not steps or "ci_mac_aggregate.py" not in steps[-1]:
        violations.append("job `%s`: the last step must be the aggregate verdict" % MAC_AGGREGATE)
    elif re.search(r"(?m)^        if:", steps[-1]):
        violations.append("job `%s`: the verdict step must be unconditional" % MAC_AGGREGATE)
    if re.search(r"(?m)^\s+continue-on-error:", block):
        violations.append("job `%s` has continue-on-error" % MAC_AGGREGATE)
    return violations


def check_rust_shard_job(text):
    """The Rust matrix job: four shards, never fail-fast, named so that no shard can pass for the required
    `Rust tests` check, and nothing in it can hide a failure."""
    block = _job_blocks(text).get(RUST_SHARD_JOB)
    if block is None:
        return ["job `%s` is missing" % RUST_SHARD_JOB]
    violations = []
    name = _unquote(_job_level(block, "name") or "")
    if not RUST_SHARD_NAME_RE.match(name):
        violations.append("job `%s` name is %r, not the shard format() expression with a (dispatch) variant"
                          % (RUST_SHARD_JOB, name))
    if not re.search(r"(?m)^      matrix:\s*\n\s+shard:\s*\[1, 2, 3, 4\]\s*$", block):
        violations.append("job `%s` matrix is not exactly `shard: [1, 2, 3, 4]`" % RUST_SHARD_JOB)
    if not re.search(r"(?m)^      fail-fast:\s*false\s*$", block):
        violations.append("job `%s` must set `fail-fast: false` so one run shows every failing shard" % RUST_SHARD_JOB)
    if re.search(r"(?m)^\s+continue-on-error:", block):
        violations.append("job `%s` has continue-on-error" % RUST_SHARD_JOB)
    return violations


def check_rust_aggregate_judges_every_shard(text):
    """`Rust tests` must be an ubuntu job that depends on the shard job, always runs, and takes its verdict
    from scripts/ci_rust_shards.py with the shard result and the `code` output."""
    block = _job_blocks(text).get(RUST_AGGREGATE)
    if block is None:
        return ["job `%s` (the `Rust tests` check) is missing" % RUST_AGGREGATE]
    violations = []
    if sorted(_needs_of(block) or []) != sorted(NEEDS[RUST_AGGREGATE]):
        violations.append("job `%s` needs %r, expected %r" % (RUST_AGGREGATE, _needs_of(block), NEEDS[RUST_AGGREGATE]))
    if _job_level(block, "runs-on") != "ubuntu-24.04":
        violations.append("job `%s` must run on ubuntu-24.04" % RUST_AGGREGATE)
    for binding in ("CODE: ${{ needs.changes.outputs.code }}", "SHARDS: ${{ needs.%s.result }}" % RUST_SHARD_JOB):
        if not re.search(r"(?m)^          %s$" % re.escape(binding), block):
            violations.append("job `%s` must set `%s`" % (RUST_AGGREGATE, binding))
    steps = _steps_of(block)
    run = re.search(r"(?m)^        run:[ \t]*(.*?)[ \t]*$", steps[-1]) if steps else None
    if run is None or run.group(1) != RUST_VERDICT:
        violations.append("job `%s`: the last step must be exactly `%s`" % (RUST_AGGREGATE, RUST_VERDICT))
    elif re.search(r"(?m)^        if:", steps[-1]):
        violations.append("job `%s`: the verdict step must be unconditional" % RUST_AGGREGATE)
    for step in steps[:-1]:
        cond = re.search(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", step)
        if "actions/checkout" not in step.splitlines()[0] and (cond.group(1) if cond else "") != CODE_GATE:
            violations.append("job `%s` step %r must be gated on exactly `%s`" % (RUST_AGGREGATE, _step_name(step), CODE_GATE))
    if re.search(r"(?m)^\s+continue-on-error:", block):
        violations.append("job `%s` has continue-on-error" % RUST_AGGREGATE)
    return violations


def check_ios_runs_after_kit_without_being_skipped_by_it(text):
    """Kit and iOS share one macOS slot via `needs`; `always()` (checked by the selector check) stops
    a Kit failure or dispatch-skip from skipping iOS."""
    block = _job_blocks(text).get("ios-simulator-build")
    if block is None:
        return ["job `ios-simulator-build` is missing"]
    if "swift-tests-kit" not in (_needs_of(block) or []):
        return ["job `ios-simulator-build` does not need `swift-tests-kit`; the Swift jobs would exceed the macOS slot budget"]
    return []


def _job_if_text(block):
    """The job-level `if:` (its line and any continuation lines), "" when the job has none."""
    header = block.split("\n    steps:")[0].splitlines()
    for i, l in enumerate(header):
        if re.match(r"^    if:", l):
            out = [l.split(":", 1)[1].strip()]
            out += [n.strip() for n in header[i + 1:] if n.strip() and _indent(n) > 4]
            return " ".join(out)
    return ""


def _unwrap_expression(raw):
    m = re.match(r"^\$\{\{\s*(.*?)\s*\}\}$", raw.strip(), re.S)
    return m.group(1) if m else raw.strip()


def check_macos_jobs_wait_for_rust_fmt_and_stop_first(text):
    """The macOS-capable jobs `need` `rust-fmt`, and the FIRST step of each (before checkout) is
    `Stop when Rust format failed`: `if: needs.rust-fmt.result == 'failure'`, and a `run:` that prints
    an `::error::Rust format failed ...` annotation and `exit 1`. The job therefore FAILS (on Linux,
    see check_macos_runs_on_stays_on_linux_when_rust_fmt_failed) instead of starting a macOS runner;
    it is never skipped, because a skipped required check counts as passing."""
    blocks = _job_blocks(text)
    if FMT_JOB not in blocks:
        return ["job `%s` is missing" % FMT_JOB]
    violations = []
    for key in MACOS_JOBS:
        if key not in blocks:
            violations.append("job `%s` is missing" % key)
            continue
        block = blocks[key]
        needs = _needs_of(block) or []
        if FMT_JOB not in needs:
            violations.append("job `%s` does not need `%s` (needs %r)" % (key, FMT_JOB, needs))
        elif sorted(needs) != sorted(NEEDS[key]):
            violations.append("job `%s` needs %r, expected %r" % (key, needs, NEEDS[key]))
        steps = _steps_of(block)
        stops = [i for i, st in enumerate(steps) if _is_stop_step(st)]
        if len(stops) != 1:
            violations.append(
                "job `%s` has %d steps named %r, expected exactly one" % (key, len(stops), STOP_STEP_NAME)
            )
            continue
        if stops[0] != 0:
            violations.append(
                "job `%s` stop step is step %d; it must be the FIRST step, before `actions/checkout`, so a "
                "failed format never waits for a checkout on a macOS runner" % (key, stops[0] + 1)
            )
        stop = steps[stops[0]]
        m = re.search(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", stop)
        if (m.group(1) if m else None) != STOP_STEP_IF:
            violations.append(
                "job `%s` stop step `if:` is %r, expected exactly `%s`" % (key, m.group(1) if m else None, STOP_STEP_IF)
            )
        run = re.search(r"(?ms)^        run:(.*)\Z", stop)
        body = run.group(1) if run else ""
        if "::error::Rust format failed" not in body:
            violations.append("job `%s` stop step never prints `::error::Rust format failed ...`" % key)
        if not re.search(r"\bexit 1(?!\d)", body):
            violations.append("job `%s` stop step never runs `exit 1`; the job would pass" % key)
        if "continue-on-error" in stop:
            violations.append("job `%s` stop step has continue-on-error; the job would pass" % key)
    return violations


def check_macos_runs_on_stays_on_linux_when_rust_fmt_failed(text):
    """Each macOS-capable job's `runs-on` only picks macOS when `needs.rust-fmt.result != 'failure'`
    (and both macOS labels, the self-hosted `nostromo-macos-vm` and hosted `macos-26`, are on the branch
    that condition guards), so a failed format takes a Linux runner."""
    blocks = _job_blocks(text)
    violations = []
    for key in MACOS_JOBS:
        if key not in blocks:
            violations.append("job `%s` is missing" % key)
            continue
        runs_on = _job_level(blocks[key], "runs-on") or ""
        at = runs_on.find(FMT_NOT_FAILED)
        for label in ("'%s'" % SELF_HOSTED_LABEL, "'macos-26'"):
            where = runs_on.find(label)
            if at < 0 or where < 0 or at > where:
                violations.append(
                    "job `%s` runs-on is %r; `%s` must guard `%s` so a failed format takes a Linux runner"
                    % (key, runs_on, FMT_NOT_FAILED, label)
                )
    return violations


def check_no_job_level_if_reads_rust_fmt(text):
    """No job-level `if:` may read `needs.rust-fmt`: that would turn a format failure into a SKIPPED
    job, a skipped required check counts as passing, and a job skipped by a job-level `if:` posts its
    check under the raw `name:` expression."""
    return [
        "job `%s` has a job-level `if:` that reads `needs.rust-fmt`: %r" % (key, _job_if_text(block))
        for key, block in _job_blocks(text).items()
        if "needs.rust-fmt" in _job_if_text(block)
    ]


def check_macos_job_ifs_keep_the_classifier_verdict(text):
    """The job-level `if:` of the Mac shards, NostromoKit, `python-tooling-macos` and `rust-macos`
    begins `!cancelled() && needs.changes.result == 'success' && (<dispatch selector>)`: `!cancelled()`
    keeps them running when `rust-fmt` was skipped (a dispatch with `only=swift`) or failed, and
    `needs.changes.result == 'success'` keeps skipping them when the classifier job itself failed.
    Every macOS-capable job's `if:` (iOS too) is written `${{ ... }}`: a bare scalar starting with `!`
    is a YAML tag."""
    blocks = _job_blocks(text)
    violations = []
    for key in MACOS_JOBS:
        if key not in blocks:
            violations.append("job `%s` is missing" % key)
            continue
        raw = _job_if_text(blocks[key])
        if not raw.startswith("${{"):
            violations.append("job `%s` `if:` is %r; it must be written `${{ ... }}`" % (key, raw))
        if key in CLASSIFIER_OK_JOBS:
            prefix = WRAPPER_PREFIX["classifier-ok"] + " && ("
            if not _unwrap_expression(raw).startswith(prefix):
                violations.append("job `%s` `if:` is %r; it must begin `%s`" % (key, raw, prefix))
    return violations


def check_concurrency_is_per_event_and_cancels_only_prs(text):
    """The per-job groups (six-space indent). The workflow-level block has its own check below."""
    clean = _strip_comments(text)
    groups = re.findall(r"(?m)^      group:[ \t]*(.*?)[ \t]*$", clean)
    cancels = re.findall(r"(?m)^      cancel-in-progress:[ \t]*(.*?)[ \t]*$", clean)
    violations = []
    if len(groups) < 3:
        violations.append("expected at least 3 concurrency groups (the swift jobs), found %d" % len(groups))
    for g in groups:
        if "github.event_name" not in g:
            violations.append(
                "concurrency group %r does not include `github.event_name`; a dispatch "
                "run would share a group with (and cancel) a PR run" % g
            )
    if len(cancels) < 3:
        violations.append("expected at least 3 `cancel-in-progress:` lines, found %d" % len(cancels))
    for c in cancels:
        if _unquote(c) != CANCEL_EXPECTED:
            violations.append(
                "`cancel-in-progress: %s` must be exactly `%s`" % (c, CANCEL_EXPECTED)
            )
    return violations


def check_workflow_concurrency_serialises_main_pushes(text):
    """The workflow-level `concurrency:` is exactly: one group shared by the pushes to a ref, a group per
    run for every other event, and nothing running is ever cancelled."""
    body = _top_level_block(text, "concurrency")
    if body is None:
        return ["no workflow-level `concurrency:` block"]
    got = [l.strip() for l in body]
    want = ["group: %s" % WORKFLOW_GROUP, "cancel-in-progress: false"]
    if got != want:
        return ["workflow `concurrency:` is %r, expected exactly %r" % (got, want)]
    return []


def check_bundle_job_is_gated_on_bundle(text):
    """`mac-bundle-check` takes a macOS runner and runs its steps only when `bundle` is true, keeps its
    name and job-level `if:`, and has its own concurrency group that cancels only superseded PR runs."""
    block = _job_blocks(text).get(BUNDLE_CHECK)
    if block is None:
        return ["job `%s` is missing" % BUNDLE_CHECK]
    violations = []
    for key, want in (("name", BUNDLE_NAME), ("if", BUNDLE_IF), ("runs-on", macos_runs_on("bundle"))):
        got = _job_level(block, key)
        if got != want:
            violations.append("job `%s` `%s:` is %r, expected %r" % (BUNDLE_CHECK, key, got, want))
    if sorted(_needs_of(block) or []) != sorted(["changes", FMT_JOB]):
        violations.append("job `%s` needs %r" % (BUNDLE_CHECK, _needs_of(block)))
    gated = 0
    for step in _steps_of(block):
        if "actions/checkout" in step.splitlines()[0] or _is_stop_step(step):
            continue
        m = re.search(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", step)
        gated += 1
        if m is None or m.group(1) != BUNDLE_GATE:
            violations.append("job `%s` step %r is not gated on exactly `%s`"
                              % (BUNDLE_CHECK, step.splitlines()[0].strip(), BUNDLE_GATE))
    if not gated:
        violations.append("job `%s` has no gated step" % BUNDLE_CHECK)
    group = re.search(r"(?m)^      group:[ \t]*(.*?)[ \t]*$", block)
    cancel = re.search(r"(?m)^      cancel-in-progress:[ \t]*(.*?)[ \t]*$", block)
    if group is None or group.group(1) != BUNDLE_GROUP:
        violations.append("job `%s` concurrency group must be exactly `%s`" % (BUNDLE_CHECK, BUNDLE_GROUP))
    if cancel is None or _unquote(cancel.group(1)) != CANCEL_EXPECTED:
        violations.append("job `%s` must set `cancel-in-progress: %s`" % (BUNDLE_CHECK, CANCEL_EXPECTED))
    return violations


def check_python_tooling_cancels_only_superseded_prs(text):
    """Each Python part holds a runner, so a newer push to a PR cancels it. The group is per part and
    per event, so only pull_request runs are ever cancelled (never main, never a dispatch), and the
    Linux and macOS parts never share a group (one would cancel the other). The aggregate has none."""
    blocks = _job_blocks(text)
    violations = []
    for key in PY_PARTS:
        block = blocks.get(key)
        if block is None:
            violations.append("job `%s` is missing" % key)
            continue
        group = re.search(r"(?m)^      group:[ \t]*(.*?)[ \t]*$", block)
        cancel = re.search(r"(?m)^      cancel-in-progress:[ \t]*(.*?)[ \t]*$", block)
        expected = key + "-${{ github.event_name }}-${{ github.ref }}"
        if group is None or group.group(1) != expected:
            violations.append("job `%s` concurrency group must be exactly `%s`" % (key, expected))
        if cancel is None or _unquote(cancel.group(1)) != CANCEL_EXPECTED:
            violations.append("job `%s` must set `cancel-in-progress: %s`" % (key, CANCEL_EXPECTED))
    return violations


def check_changes_declares_exactly_the_group_outputs(text):
    block = _job_blocks(text).get("changes")
    if block is None:
        return ["job `changes` is missing"]
    m = re.search(r"(?m)^    outputs:\n((?:      .*\n?)+)", block)
    if m is None:
        return ["job `changes` declares no outputs"]
    declared = [l.split(":")[0].strip() for l in m.group(1).splitlines() if l.strip()]
    expected = list(CHANGES_OUTPUTS) + list(POOL_OUTPUTS)
    if declared != expected:
        return ["job `changes` outputs are %r, expected exactly %r" % (declared, expected)]
    return []


def check_no_job_reads_the_swift_output(text):
    """The old coarse `swift` output is gone; a job still reading it would never be true."""
    return [
        "job `%s` reads needs.changes.outputs.swift" % key
        for key, block in _job_blocks(text).items()
        if re.search(r"outputs\.swift\b", _strip_comments(block))
    ]


def check_permissions_are_read_only(text):
    body = _top_level_block(text, "permissions")
    violations = []
    if body is None:
        violations.append("no workflow-level `permissions:` block")
    elif [l.strip() for l in body] != ["contents: read"]:
        violations.append(
            "workflow `permissions:` is %r, must be exactly ['contents: read']"
            % [l.strip() for l in body]
        )
    for m in re.finditer(r"(?m)^\s*([a-z-]+):\s*write\b", _strip_comments(text)):
        violations.append("a `%s: write` permission is present" % m.group(1))
    return violations


def check_no_path_filters(text):
    return [
        "path filter `%s` is present; a skipped path-filtered job reports as passing" % m.group(1)
        for m in re.finditer(r"(?m)^\s*(paths(?:-ignore)?):", _strip_comments(text))
    ]


# ---------------------------------------------------------------------------
# Synthetic workflow used by the "bites" tests
# ---------------------------------------------------------------------------

def good_workflow(
    options=tuple(ONLY_OPTIONS),
    names=None,
    ifs=None,
    group_suffix="${{ github.event_name }}-${{ github.ref }}",
    cancel=CANCEL_EXPECTED,
    permissions=("contents: read",),
    extra_job_lines="",
    only_type="choice",
    only_default="all",
    workflow_group=WORKFLOW_GROUP,
    workflow_cancel="false",
):
    names = names or {}
    ifs = ifs or {}
    opts = "\n".join("          - %s" % o for o in options)
    perms = "\n".join("  %s" % p for p in permissions)
    out = [
        "name: CI",
        "",
        "on:",
        "  push:",
        "    branches: [main]",
        "  pull_request:",
        "    branches: [main]",
        "  workflow_dispatch:",
        "    inputs:",
        "      only:",
        "        description: which slice",
        "        type: %s" % only_type,
        "        default: %s" % only_default,
        "        options:",
        opts,
        "",
        "# a comment mentioning paths: and actions: write must be ignored",
        "permissions:",
        perms,
        "",
        "concurrency:",
        "  group: %s" % workflow_group,
        "  cancel-in-progress: %s" % workflow_cancel,
        "",
        "jobs:",
    ]
    out.append("  %s:" % CHANGES_JOB[0])
    out.append(
        "    name: ${{ github.event_name == 'workflow_dispatch' && '%s (dispatch)' || '%s' }}"
        % (CHANGES_JOB[1], CHANGES_JOB[1])
    )
    out += ["    runs-on: ubuntu-24.04", "    outputs:"]
    out += ["      %s: ${{ steps.%s.outputs.%s }}" % (o, "pool" if o.startswith("sh_") else "classify", o)
            for o in CHANGES_OUTPUTS + POOL_OUTPUTS]
    out += ["    steps:", "      - uses: actions/checkout@v4", ""]
    out += ["  %s:" % BUNDLE_CHECK,
            "    needs: [changes, %s]" % FMT_JOB,
            "    if: %s" % BUNDLE_IF,
            "    name: %s" % BUNDLE_NAME,
            "    runs-on: %s" % macos_runs_on("bundle"),
            "    concurrency:",
            "      group: %s-%s" % (BUNDLE_CHECK, group_suffix),
            "      cancel-in-progress: %s" % cancel,
            "    steps:"]
    out += STOP_STEP_LINES
    out += ["      - uses: actions/checkout@v4",
            "      - name: Build the app with the daemon bundled and verify it",
            "        if: %s" % BUNDLE_GATE,
            "        run: make mac-bundle-check",
            ""]
    for key, (original, selectors, wrapper) in list(JOBS.items()) + SHARD_ENTRIES:
        if key == SHARD_JOB:
            default_name = (
                "${{ github.event_name == 'workflow_dispatch' && format('Mac tests shard {0}/3 (dispatch)', "
                "matrix.shard) || format('Mac tests shard {0}/3', matrix.shard) }}"
            )
        elif key == RUST_SHARD_JOB:
            default_name = (
                "${{ github.event_name == 'workflow_dispatch' && format('Rust tests shard {0}/4 (dispatch)', "
                "matrix.shard) || format('Rust tests shard {0}/4', matrix.shard) }}"
            )
        else:
            default_name = (
                "${{ github.event_name == 'workflow_dispatch' && '%s (dispatch)' || '%s' }}" % (original, original)
            )
        name = names.get(key, default_name)
        cond = "github.event_name != 'workflow_dispatch' || contains(fromJSON('%s'), inputs.only)" % (
            json.dumps(sorted(selectors)),
        )
        if wrapper is not None:
            cond = "%s && (%s)" % (WRAPPER_PREFIX[wrapper], cond)
            if wrapper not in BARE_WRAPPERS:
                cond = "${{ %s }}" % cond
        cond = ifs.get(key, cond)
        out.append("  %s:" % key)
        if name is not None:
            out.append("    name: %s" % name)
        if key in NEEDS:
            out.append("    needs: [%s]" % ", ".join(NEEDS[key]))
        if key in CODE_JOBS:
            out.append("    needs: [%s]" % ", ".join(CODE_NEEDS))
        if key == "build":
            out.append("    needs: [%s]" % ", ".join(RUST_PARTS))
        if cond is not None:
            out.append("    if: %s" % cond)
        runs_on = {
            SHARD_JOB: RUNS_ON[SHARD_JOB],
            "swift-tests-kit": RUNS_ON["swift-tests-kit"],
            "ios-simulator-build": RUNS_ON["ios-simulator-build"],
            "tvos-simulator-build": RUNS_ON["tvos-simulator-build"],
            PY_MACOS: PYMAC_RUNS_ON,
            RUST_MACOS: RSMAC_RUNS_ON,
        }.get(key, "ubuntu-24.04")
        out.append("    runs-on: %s" % runs_on)
        if key == SHARD_JOB:
            out += ["    strategy:", "      fail-fast: false", "      matrix:", "        shard: [1, 2, 3]"]
        if key == RUST_SHARD_JOB:
            out += ["    strategy:", "      fail-fast: false", "      matrix:", "        shard: [1, 2, 3, 4]"]
        if key != PY_AGGREGATE:  # the aggregate has no concurrency group
            out.append("    concurrency:")
            out.append("      group: %s-%s" % (key if key != SHARD_JOB else SHARD_JOB + "-${{ matrix.shard }}", group_suffix))
            out.append("      cancel-in-progress: %s" % cancel)
        if extra_job_lines:
            out.append(extra_job_lines)
        out.append("    steps:")
        if key in MACOS_JOBS:
            out += STOP_STEP_LINES
        out.append("      - uses: actions/checkout@v4")
        if key == MAC_AGGREGATE:
            out += [
                "      - name: Download shard reports",
                "        if: %s" % GATE[MAC_AGGREGATE],
                "        run: true",
                "      - name: Every Mac shard must have run and passed",
                "        env:",
                "          MAC: ${{ needs.changes.outputs.mac }}",
                "          SHARDS: ${{ needs.%s.result }}" % SHARD_JOB,
                '        run: python3 scripts/ci_mac_aggregate.py --mac "$MAC" --shards-result "$SHARDS" --reports shard-reports',
                "",
            ]
            continue
        if key == RUST_AGGREGATE:
            out += [
                "      - name: Download shard reports",
                "        if: %s" % CODE_GATE,
                "        run: true",
                "      - name: Every Rust test shard must have run and passed",
                "        env:",
                "          CODE: ${{ needs.changes.outputs.code }}",
                "          SHARDS: ${{ needs.%s.result }}" % RUST_SHARD_JOB,
                "        run: %s" % RUST_VERDICT,
                "",
            ]
            continue
        if key == SHARD_JOB:
            out += [
                "      - name: Run the shard",
                "        if: %s" % GATE[SHARD_JOB],
                "        run: make mac-test SHARD=${{ matrix.shard }}",
                "      - name: Compile gate",
                "        if: %s && matrix.shard == 1" % GATE[SHARD_JOB],
                "        run: true",
            ]
        if key in SWIFT_JOBS:
            out += [
                "      - name: Select Xcode",
                "        if: %s" % GATE[key],
                "        run: true",
                "      - name: Upload log",
                "        if: %s && failure()" % GATE[key],
                "        run: true",
            ]
        if key == "ios-simulator-build":
            out += ["      - name: %s" % ARCHIVE_STEP, "        if: %s" % ARCHIVE_GATE, "        run: true"]
        if key == "build":
            out += [
                "      - name: Every Rust part must have succeeded",
                "        env:",
                "          FMT: ${{ needs.rust-fmt.result }}",
                "          CLIPPY: ${{ needs.rust-clippy.result }}",
                "          TEST: ${{ needs.rust-test.result }}",
                "          MACOS: ${{ needs.rust-macos.result }}",
                "        run: |",
                '          [ "$FMT" = success ] && [ "$CLIPPY" = success ] && [ "$TEST" = success ] && [ "$MACOS" = success ]',
            ]
        if key in CODE_JOBS:
            out += ["      - name: Do the work", "        if: %s" % CODE_GATE, "        run: true"]
        if key == PY_MACOS:
            out += ["      - name: Do the work", "        if: %s" % PYMAC_GATE, "        run: true"]
        if key == RUST_MACOS:
            out += ["      - name: Do the work", "        if: %s" % RSMAC_GATE, "        run: true"]
        if key == PY_AGGREGATE:
            out += [
                "      - name: Both Python parts must have succeeded",
                "        env:",
                "          LINUX: ${{ needs.%s.result }}" % PY_LINUX,
                "          MACOS: ${{ needs.%s.result }}" % PY_MACOS,
                "        run: |",
                '          [ "$LINUX" = success ] && [ "$MACOS" = success ]',
            ]
        if key == RUST_SHARD_JOB:
            for (_, step), gate in CODE_STEP_GATES.items():
                out += ["      - name: %s" % step, "        if: %s" % gate, "        run: true"]
        out += ["      - name: Build & Lint inside a step"]
        if key in CODE_JOBS:
            out.append("        if: %s" % CODE_GATE)
        elif key == PY_MACOS:
            out.append("        if: %s" % PYMAC_GATE)
        elif key == RUST_MACOS:
            out.append("        if: %s" % RSMAC_GATE)
        elif key not in ("build", PY_AGGREGATE):  # the aggregates' steps must be unconditional
            out.append("        if: %s" % (GATE[key] + " && failure()" if key in SWIFT_JOBS else "failure()"))
        out += ["        run: true", ""]
    return "\n".join(out)


def _without_line(text, predicate):
    return "\n".join(l for l in text.splitlines() if not predicate(l))


def _real_ci_yml():
    with open(CI_YML_PATH, "r", encoding="utf-8") as f:
        return f.read()


def _in_job(text, key, old, new, count=1):
    """`text` with `old` replaced by `new` inside job `key` only; fails if that changes nothing."""
    block = _job_blocks(text)[key]
    mutated = block.replace(old, new, count)
    assert mutated != block, "mutation of job %r was a no-op: %r not found" % (key, old)
    return text.replace(block, mutated, 1)


def _mutable_real_ci_yml():
    """The real workflow without comments and blank lines, the form `_in_job` can mutate."""
    return "\n".join(l for l in _strip_comments(_real_ci_yml()).splitlines() if l.strip())


def _raw_job(text, key):
    """The raw text (comments kept) of job `key` in a workflow file."""
    m = re.search(r"(?ms)^  %s:\n.*?(?=^  [A-Za-z0-9_-]+:\n|\Z)" % re.escape(key), text)
    assert m, key
    return m.group(0)


def _mutate_raw_job(text, key, fn):
    block = _raw_job(text, key)
    new = fn(block)
    assert new != block, "mutation of job %r was a no-op" % key
    return text.replace(block, new, 1)


# ---------------------------------------------------------------------------
# Synthetic baseline sanity
# ---------------------------------------------------------------------------

class SyntheticBaselineTests(unittest.TestCase):
    def test_the_good_synthetic_workflow_satisfies_every_check(self):
        text = good_workflow()
        for check in (
            check_dispatch_trigger_and_only_input,
            check_job_names_carry_dispatch_suffix,
            check_job_if_selects_by_only_input,
            check_concurrency_is_per_event_and_cancels_only_prs,
            check_workflow_concurrency_serialises_main_pushes,
            check_bundle_job_is_gated_on_bundle,
            check_permissions_are_read_only,
            check_no_path_filters,
            check_required_check_is_the_aggregate_of_the_rust_parts,
            check_swift_jobs_wait_for_the_path_classifier,
            check_code_jobs_wait_for_the_path_classifier,
            check_pymac_job_waits_for_the_path_classifier,
            check_python_tooling_cancels_only_superseded_prs,
            check_build_and_lint_fails_when_a_part_did_not_succeed,
            check_mac_shard_job,
            check_mac_aggregate_judges_every_shard,
            check_rust_shard_job,
            check_rust_aggregate_judges_every_shard,
            check_ios_runs_after_kit_without_being_skipped_by_it,
            check_macos_jobs_wait_for_rust_fmt_and_stop_first,
            check_macos_runs_on_stays_on_linux_when_rust_fmt_failed,
            check_no_job_level_if_reads_rust_fmt,
            check_macos_job_ifs_keep_the_classifier_verdict,
        ):
            self.assertEqual(check(text), [], check.__name__)

    def test_job_block_splitter_finds_every_job(self):
        self.assertEqual(sorted(_job_blocks(good_workflow())), sorted(list(JOBS) + [SHARD_JOB, RUST_SHARD_JOB, CHANGES_JOB[0], BUNDLE_CHECK]))


# ---------------------------------------------------------------------------
# 1. workflow_dispatch with an `only` choice input
# ---------------------------------------------------------------------------

class DispatchTriggerTests(unittest.TestCase):
    def test_bites_without_workflow_dispatch(self):
        text = good_workflow().replace("  workflow_dispatch:", "  schedule:")
        self.assertTrue(check_dispatch_trigger_and_only_input(text))

    def test_bites_when_option_missing(self):
        self.assertTrue(check_dispatch_trigger_and_only_input(
            good_workflow(options=[o for o in ONLY_OPTIONS if o != "ios"])))

    def test_bites_when_extra_option(self):
        self.assertTrue(check_dispatch_trigger_and_only_input(
            good_workflow(options=ONLY_OPTIONS + ["docs"])))

    def test_flow_style_options_list_is_accepted_and_still_checked(self):
        block = "        options:\n" + "\n".join("          - %s" % o for o in ONLY_OPTIONS)
        good = good_workflow()
        self.assertIn(block, good)
        flow = good.replace(block, "        options: [%s]" % ", ".join(ONLY_OPTIONS))
        self.assertEqual(check_dispatch_trigger_and_only_input(flow), [])
        bad = good.replace(block, "        options: [all, rust]")
        self.assertTrue(check_dispatch_trigger_and_only_input(bad))

    def test_bites_when_not_a_choice(self):
        self.assertTrue(check_dispatch_trigger_and_only_input(good_workflow(only_type="string")))

    def test_bites_when_default_is_not_all(self):
        self.assertTrue(check_dispatch_trigger_and_only_input(good_workflow(only_default="kit")))

    def test_real_ci_yml_has_dispatch_with_only_choice_input(self):
        self.assertEqual(check_dispatch_trigger_and_only_input(_real_ci_yml()), [])


# ---------------------------------------------------------------------------
# 2. job names
# ---------------------------------------------------------------------------

class JobNameTests(unittest.TestCase):
    def test_bites_on_plain_name(self):
        text = good_workflow(names={"build": "Build & Lint"})
        self.assertTrue(check_job_names_carry_dispatch_suffix(text))

    def test_bites_on_mismatched_non_dispatch_branch(self):
        bad = ("${{ github.event_name == 'workflow_dispatch' && 'Build & Lint (dispatch)' "
               "|| 'Build and Lint' }}")
        self.assertTrue(check_job_names_carry_dispatch_suffix(good_workflow(names={"build": bad})))

    def test_bites_on_missing_suffix(self):
        bad = ("${{ github.event_name == 'workflow_dispatch' && 'Build & Lint' "
               "|| 'Build & Lint' }}")
        self.assertTrue(check_job_names_carry_dispatch_suffix(good_workflow(names={"build": bad})))

    def test_bites_on_missing_name_line(self):
        text = _without_line(good_workflow(), lambda l: l.startswith("    name: ${{") and "Python tooling" in l)
        self.assertTrue(check_job_names_carry_dispatch_suffix(text))

    def test_real_ci_yml_job_names_carry_dispatch_suffix(self):
        self.assertEqual(check_job_names_carry_dispatch_suffix(_real_ci_yml()), [])


# ---------------------------------------------------------------------------
# 3. job if: selectors
# ---------------------------------------------------------------------------

class JobIfTests(unittest.TestCase):
    def test_bites_on_missing_if(self):
        text = _without_line(good_workflow(), lambda l: l.startswith("    if: "))
        self.assertTrue(check_job_if_selects_by_only_input(text))

    def test_bites_on_missing_dispatch_escape(self):
        bad = "contains(fromJSON('[\"all\",\"rust\"]'), inputs.only)"
        violations = check_job_if_selects_by_only_input(good_workflow(ifs={"build": bad}))
        self.assertTrue(violations)

    def test_bites_on_wrong_selector_set(self):
        bad = ("github.event_name != 'workflow_dispatch' || "
               "contains(fromJSON('[\"all\",\"rust\",\"kit\"]'), inputs.only)")
        self.assertTrue(check_job_if_selects_by_only_input(good_workflow(ifs={"build": bad})))

    def test_selector_order_does_not_matter(self):
        ok = ("always() && (github.event_name != 'workflow_dispatch' || "
              "contains(fromJSON('[\"mac\",\"all\",\"swift\"]'), inputs.only))")
        self.assertEqual(
            check_job_if_selects_by_only_input(good_workflow(ifs={"swift-tests-mac": ok})), [])

    def test_step_level_if_does_not_satisfy_the_job_level_requirement(self):
        text = _without_line(good_workflow(), lambda l: l.startswith("    if: "))
        self.assertTrue(check_job_if_selects_by_only_input(text))  # steps still carry `if: failure()`

    def test_real_ci_yml_job_if_selectors(self):
        self.assertEqual(check_job_if_selects_by_only_input(_real_ci_yml()), [])


# ---------------------------------------------------------------------------
# 4. concurrency
# ---------------------------------------------------------------------------

class ConcurrencyTests(unittest.TestCase):
    def test_bites_when_group_lacks_event_name(self):
        self.assertTrue(check_concurrency_is_per_event_and_cancels_only_prs(
            good_workflow(group_suffix="${{ github.ref }}")))

    def test_bites_when_cancel_in_progress_is_unconditional(self):
        self.assertTrue(check_concurrency_is_per_event_and_cancels_only_prs(
            good_workflow(cancel="true")))

    def test_bites_when_cancel_condition_is_wrong(self):
        self.assertTrue(check_concurrency_is_per_event_and_cancels_only_prs(
            good_workflow(cancel="${{ github.event_name != 'push' }}")))

    def test_bites_with_fewer_than_three_groups(self):
        lines = good_workflow().splitlines()
        kept, dropping = [], False
        for l in lines:
            if l.startswith("    concurrency:") and sum("concurrency:" in k for k in kept) >= 2:
                dropping = True
                continue
            if dropping and l.startswith("      "):
                continue
            dropping = False
            kept.append(l)
        self.assertTrue(check_concurrency_is_per_event_and_cancels_only_prs("\n".join(kept)))

    def test_the_workflow_level_block_is_not_held_to_the_per_job_rule(self):
        # It shares a group across pushes and cancels nothing; only job-level groups are scanned here.
        self.assertIn("cancel-in-progress: false", good_workflow())
        self.assertEqual(check_concurrency_is_per_event_and_cancels_only_prs(good_workflow()), [])

    def test_real_ci_yml_concurrency(self):
        self.assertEqual(check_concurrency_is_per_event_and_cancels_only_prs(_real_ci_yml()), [])


class WorkflowConcurrencyTests(unittest.TestCase):
    def assert_bites(self, text):
        self.assertTrue(check_workflow_concurrency_serialises_main_pushes(text))

    def test_the_good_workflow_passes(self):
        self.assertEqual(check_workflow_concurrency_serialises_main_pushes(good_workflow()), [])

    def test_bites_when_a_running_run_would_be_cancelled(self):
        self.assert_bites(good_workflow(workflow_cancel="true"))
        self.assert_bites(good_workflow(workflow_cancel=CANCEL_EXPECTED))

    def test_bites_when_other_events_do_not_get_a_group_per_run(self):
        self.assert_bites(good_workflow(workflow_group=WORKFLOW_GROUP.replace("github.run_id", "github.ref")))

    def test_bites_when_pushes_and_pull_requests_share_a_group(self):
        self.assert_bites(good_workflow(workflow_group="ci-${{ github.ref }}"))
        self.assert_bites(good_workflow(workflow_group=WORKFLOW_GROUP.replace(
            "github.event_name == 'push' &&", "(github.event_name == 'push' || github.event_name == 'pull_request') &&")))

    def test_bites_when_the_block_is_missing(self):
        text = good_workflow()
        stripped = re.sub(r"(?m)^concurrency:\n(?:  .*\n)+", "", text)
        self.assertNotEqual(text, stripped)
        self.assert_bites(stripped)

    def test_real_ci_yml_serialises_main_pushes(self):
        self.assertEqual(check_workflow_concurrency_serialises_main_pushes(_real_ci_yml()), [])


class BundleJobGateTests(unittest.TestCase):
    def bites(self, old, new):
        self.assertTrue(check_bundle_job_is_gated_on_bundle(_in_job(good_workflow(), BUNDLE_CHECK, old, new)))

    def test_the_good_workflow_passes(self):
        self.assertEqual(check_bundle_job_is_gated_on_bundle(good_workflow()), [])

    def test_bites_when_the_runner_switch_stays_on_mac(self):
        self.bites(macos_runs_on("bundle"), macos_runs_on("mac"))

    def test_bites_when_a_step_stays_on_mac_or_is_ungated(self):
        self.bites("if: %s" % BUNDLE_GATE, "if: needs.changes.outputs.mac == 'true'")
        self.bites("        if: %s\n" % BUNDLE_GATE, "")

    def test_bites_without_its_concurrency_group_or_when_it_cancels_more_than_prs(self):
        self.bites("group: %s" % BUNDLE_CHECK, "group: swift-tests")
        self.bites("cancel-in-progress: %s" % CANCEL_EXPECTED, "cancel-in-progress: true")
        self.bites("    concurrency:\n      group: %s-${{ github.event_name }}-${{ github.ref }}\n"
                   "      cancel-in-progress: %s\n" % (BUNDLE_CHECK, CANCEL_EXPECTED), "")

    def test_bites_when_the_name_or_job_level_if_changes(self):
        self.bites("|| 'Distributed app bundle' }}", "|| 'Bundle' }}")
        self.bites("needs.changes.result == 'success' && ", "needs.changes.outputs.bundle == 'true' && ")

    def test_real_ci_yml_bundle_job_is_gated_on_bundle(self):
        self.assertEqual(check_bundle_job_is_gated_on_bundle(_real_ci_yml()), [])


class GroupOutputsTests(unittest.TestCase):
    def good_with_changes_outputs(self, outputs):
        text = good_workflow()
        block = _job_blocks(text)["changes"]
        lines = "".join("      %s: ${{ steps.%s.outputs.%s }}\n" % (o, "pool" if o.startswith("sh_") else "classify", o)
                        for o in outputs)
        mutated, count = re.subn(r"(?m)^    outputs:\n(?:      .*\n)+", lambda _m: "    outputs:\n" + lines, block, count=1)
        assert count == 1
        return text.replace(block, mutated, 1)

    def test_passes_with_the_path_and_pool_outputs_in_order(self):
        self.assertEqual(
            check_changes_declares_exactly_the_group_outputs(
                self.good_with_changes_outputs(CHANGES_OUTPUTS + POOL_OUTPUTS)), [])

    def test_bites_when_a_pool_output_is_missing_or_the_pool_outputs_are_reordered(self):
        for outputs in (
            CHANGES_OUTPUTS,
            CHANGES_OUTPUTS + ("sh_pymac", "sh_mac"),
            CHANGES_OUTPUTS + ("sh_mac", "sh_pymac", "sh_rest"),
            POOL_OUTPUTS + CHANGES_OUTPUTS,
        ):
            with self.subTest(outputs=outputs):
                self.assertTrue(check_changes_declares_exactly_the_group_outputs(
                    self.good_with_changes_outputs(outputs)))

    def test_bites_on_the_old_swift_output(self):
        for outputs in (
            ("swift", "code"),
            ("mac", "kit", "ios", "swift", "code", "pymac"),
            ("mac", "kit", "code", "pymac"),
            ("mac", "kit", "ios", "code"),  # the four-output classifier: pymac is missing
            ("mac", "kit", "ios", "code", "pymac"),  # the five-output classifier: rsmac is missing
            ("mac", "kit", "ios", "code", "pymac", "rsmac"),  # the six-output classifier: bundle and archive
            ("mac", "kit", "ios", "code", "pymac", "rsmac", "archive", "bundle"),
            ("mac", "kit", "ios", "pymac", "code"),  # order matters: it is the CLI's line order
        ):
            with self.subTest(outputs=outputs):
                self.assertTrue(check_changes_declares_exactly_the_group_outputs(
                    self.good_with_changes_outputs(outputs)))

    def test_bites_when_a_job_reads_the_swift_output(self):
        text = _in_job(good_workflow(), "swift-tests-kit", KIT_GATE, "needs.changes.outputs.swift == 'true'")
        self.assertTrue(check_no_job_reads_the_swift_output(text))
        self.assertEqual(check_no_job_reads_the_swift_output(good_workflow()), [])

    def test_bites_when_a_swift_job_step_uses_another_jobs_output(self):
        for key, other in (("swift-tests-kit", "mac"), ("ios-simulator-build", "mac"), (SHARD_JOB, "kit")):
            with self.subTest(job=key, other=other):
                step = "        if: %s\n" % GATE[key]
                text = _in_job(good_workflow(), key, step, step.replace(OWN_OUTPUT[key], other))
                self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_the_aggregate_reads_another_output(self):
        text = _in_job(good_workflow(), MAC_AGGREGATE, "needs.changes.outputs.mac", "needs.changes.outputs.kit", 2)
        self.assertTrue(check_mac_aggregate_judges_every_shard(text))

    def test_bites_when_a_runs_on_uses_another_jobs_output(self):
        text = _in_job(good_workflow(), SHARD_JOB, RUNS_ON[SHARD_JOB], RUNS_ON["swift-tests-kit"])
        self.assertTrue(check_mac_shard_job(text))


class PythonToolingConcurrencyTests(unittest.TestCase):
    def test_good_workflow_passes(self):
        self.assertEqual(check_python_tooling_cancels_only_superseded_prs(good_workflow()), [])

    def test_bites_when_group_lacks_event_name(self):
        self.assertTrue(check_python_tooling_cancels_only_superseded_prs(
            good_workflow(group_suffix="${{ github.ref }}")))

    def test_bites_when_cancel_is_unconditional(self):
        self.assertTrue(check_python_tooling_cancels_only_superseded_prs(good_workflow(cancel="true")))

    def test_bites_when_either_part_loses_its_group(self):
        for key in PY_PARTS:
            with self.subTest(job=key):
                text = good_workflow()
                block = _job_blocks(text)[key]
                stripped = re.sub(r"    concurrency:\n      group:.*\n      cancel-in-progress:.*\n", "", block)
                self.assertNotEqual(block, stripped)
                self.assertTrue(check_python_tooling_cancels_only_superseded_prs(text.replace(block, stripped, 1)))

    def test_bites_when_the_two_parts_share_a_group(self):
        # One group for both would let the macOS part cancel the Linux one (and the reverse).
        text = _in_job(good_workflow(), PY_MACOS, "group: %s-" % PY_MACOS, "group: %s-" % PY_LINUX)
        self.assertTrue(check_python_tooling_cancels_only_superseded_prs(text))

    def test_bites_when_a_part_keeps_the_old_shared_group_name(self):
        for key in PY_PARTS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, "group: %s-" % key, "group: python-tooling-")
                self.assertTrue(check_python_tooling_cancels_only_superseded_prs(text))

    def test_bites_when_a_part_cancels_every_event(self):
        for key in PY_PARTS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, "cancel-in-progress: " + CANCEL_EXPECTED, "cancel-in-progress: true")
                self.assertTrue(check_python_tooling_cancels_only_superseded_prs(text))

    def test_bites_when_a_part_is_missing(self):
        for key in PY_PARTS:
            with self.subTest(job=key):
                text = good_workflow().replace("  %s:\n" % key, "  %s-renamed:\n" % key)
                self.assertTrue(check_python_tooling_cancels_only_superseded_prs(text))

    def test_real_ci_yml(self):
        self.assertEqual(check_python_tooling_cancels_only_superseded_prs(_real_ci_yml()), [])

    def test_real_ci_yml_groups_are_the_two_per_part_names(self):
        blocks = _job_blocks(_real_ci_yml())
        groups = {
            key: re.search(r"(?m)^      group:[ \t]*(.*?)[ \t]*$", blocks[key]).group(1) for key in PY_PARTS
        }
        self.assertEqual(groups, {
            PY_LINUX: "python-tooling-linux-${{ github.event_name }}-${{ github.ref }}",
            PY_MACOS: "python-tooling-macos-${{ github.event_name }}-${{ github.ref }}",
        })


# ---------------------------------------------------------------------------
# 5. permissions
# ---------------------------------------------------------------------------

class PermissionsTests(unittest.TestCase):
    def test_bites_on_extra_permission(self):
        self.assertTrue(check_permissions_are_read_only(
            good_workflow(permissions=("contents: read", "pull-requests: read"))))

    def test_bites_on_actions_write(self):
        self.assertTrue(check_permissions_are_read_only(
            good_workflow(permissions=("contents: read", "actions: write"))))

    def test_bites_on_contents_write(self):
        self.assertTrue(check_permissions_are_read_only(
            good_workflow(permissions=("contents: write",))))

    def test_bites_on_write_permission_inside_a_job(self):
        self.assertTrue(check_permissions_are_read_only(
            good_workflow(extra_job_lines="    permissions:\n      actions: write")))

    def test_bites_on_missing_block(self):
        text = good_workflow().replace("permissions:\n  contents: read\n", "")
        self.assertTrue(check_permissions_are_read_only(text))

    def test_real_ci_yml_permissions(self):
        self.assertEqual(check_permissions_are_read_only(_real_ci_yml()), [])


# ---------------------------------------------------------------------------
# 6. no path filters
# ---------------------------------------------------------------------------

class NoPathFilterTests(unittest.TestCase):
    def test_bites_on_paths(self):
        self.assertTrue(check_no_path_filters(
            good_workflow(extra_job_lines="    paths:\n      - 'src/**'")))

    def test_bites_on_paths_ignore(self):
        text = good_workflow().replace(
            "  pull_request:\n    branches: [main]",
            "  pull_request:\n    branches: [main]\n    paths-ignore:\n      - 'docs/**'",
        )
        self.assertTrue(check_no_path_filters(text))

    def test_real_ci_yml_has_no_path_filters(self):
        self.assertEqual(check_no_path_filters(_real_ci_yml()), [])


# ---------------------------------------------------------------------------
# 7. `Build & Lint` stays the required check, as the aggregate of the Rust parts
# ---------------------------------------------------------------------------

class RequiredCheckAggregateTests(unittest.TestCase):
    def _check(self, text):
        return check_required_check_is_the_aggregate_of_the_rust_parts(text)

    def test_bites_when_a_part_is_not_a_dependency(self):
        text = good_workflow().replace(BUILD_NEEDS, "needs: [rust-fmt, rust-test]")
        self.assertTrue(self._check(text))

    def test_bites_when_a_part_result_is_never_read(self):
        text = good_workflow().replace("needs.rust-clippy.result", "needs.rust-fmt.result")
        self.assertTrue(self._check(text))

    def test_bites_when_success_is_not_required(self):
        # `!= failure` would let a skipped or cancelled part pass.
        text = good_workflow().replace('"$CLIPPY" = success', '"$CLIPPY" != failure')
        self.assertTrue(self._check(text))

    def test_bites_when_the_wrong_variable_is_tested(self):
        # `$TEST` (rust-test) is never checked: a failing test suite would pass.
        text = good_workflow().replace('"$TEST" = success', '"$FMT" = success')
        self.assertTrue(self._check(text))

    def test_bites_on_continue_on_error(self):
        text = good_workflow().replace("  rust-test:\n    name:", "  rust-test:\n    continue-on-error: true\n    name:", 1)
        self.assertIn("continue-on-error", text)
        self.assertTrue(self._check(text))

    def test_bites_when_the_aggregate_step_is_conditional(self):
        text = good_workflow().replace(
            "      - name: Every Rust part must have succeeded\n",
            "      - name: Every Rust part must have succeeded\n        if: false\n", 1)
        self.assertTrue(self._check(text))

    def test_bites_when_a_part_job_takes_the_required_name(self):
        text = good_workflow(names={"rust-test": "Build & Lint"})
        self.assertTrue(self._check(text))

    def test_bites_without_the_aggregate_job(self):
        text = good_workflow().replace("  build:\n", "  build-renamed:\n")
        self.assertTrue(self._check(text))

    def test_bites_when_the_aggregate_is_not_always_run(self):
        text = good_workflow().replace("if: always() && (", "if: (")
        self.assertTrue(check_job_if_selects_by_only_input(text))

    def test_real_ci_yml_required_check_is_the_aggregate(self):
        self.assertEqual(self._check(_real_ci_yml()), [])


# ---------------------------------------------------------------------------
# 8. The Swift jobs may be skipped only through the path classifier
# ---------------------------------------------------------------------------

class SwiftJobsPathGateTests(unittest.TestCase):
    def test_bites_when_a_swift_job_does_not_need_changes(self):
        text = _in_job(good_workflow(), "swift-tests-kit", "    needs: [changes, rust-fmt]\n", "    needs: [rust-fmt]\n")
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))
        text = _in_job(good_workflow(), "swift-tests-kit", "    needs: [changes, rust-fmt]\n", "")
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_a_swift_job_does_not_need_rust_fmt(self):
        for key in SWIFT_JOBS:
            with self.subTest(job=key):
                needs = [n for n in NEEDS[key] if n != FMT_JOB]
                text = _in_job(good_workflow(), key, "needs: [%s]" % ", ".join(NEEDS[key]), "needs: [%s]" % ", ".join(needs))
                self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_the_job_level_if_may_read_the_classifier_verdict_but_not_its_outputs(self):
        # `needs.changes.result == 'success'` (the four jobs' wrapper) is fine; a path output is not.
        self.assertIn("needs.changes.result", _job_if_text(_job_blocks(good_workflow())["swift-tests-kit"]))
        self.assertEqual(check_swift_jobs_wait_for_the_path_classifier(good_workflow()), [])
        text = _in_job(good_workflow(), "swift-tests-kit", "needs.changes.result == 'success'",
                       "needs.changes.outputs.kit == 'true'")
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_the_stop_step_is_the_only_extra_step_the_gate_check_lets_through(self):
        # An ungated step of another name fails, even when its condition is the stop step's.
        text = _in_job(good_workflow(), "swift-tests-kit", "      - name: Select Xcode\n        if: %s\n" % KIT_GATE,
                       "      - name: Select Xcode\n        if: %s\n" % STOP_STEP_IF)
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))
        text = _in_job(good_workflow(), "swift-tests-kit", "      - name: Select Xcode\n        if: %s\n" % KIT_GATE,
                       "      - name: Select Xcode\n")
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))
        self.assertEqual(check_swift_jobs_wait_for_the_path_classifier(good_workflow()), [])

    def test_bites_when_a_step_is_not_gated(self):
        text = good_workflow().replace("        if: %s\n" % KIT_GATE, "", 1)
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_a_failure_only_step_forgets_the_gate(self):
        text = good_workflow().replace("if: %s && failure()" % KIT_GATE, "if: failure()", 1)
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_the_gate_is_or_ed_with_true(self):
        text = good_workflow().replace("        if: %s\n" % KIT_GATE, "        if: %s || true\n" % KIT_GATE, 1)
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_the_gate_is_compared_loosely(self):
        # `!= 'false'` would also be true if the output went missing; the gate must demand 'true'.
        text = good_workflow().replace("        if: %s\n" % KIT_GATE, "        if: needs.changes.outputs.kit != 'false'\n", 1)
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_the_whole_job_is_skipped_by_the_classifier(self):
        # A job-level skip posts the check under the raw name expression.
        text = good_workflow(ifs={"swift-tests-mac": "%s && (github.event_name != 'workflow_dispatch' || "
                                  "contains(fromJSON('[\"all\",\"swift\",\"mac\"]'), inputs.only))" % GATE[MAC_AGGREGATE]})
        self.assertTrue(
            check_swift_jobs_wait_for_the_path_classifier(text) or check_job_if_selects_by_only_input(text))

    def test_bites_when_rust_is_gated_on_the_classifier(self):
        text = good_workflow().replace("    needs: [rust-fmt, rust-clippy, rust-test]\n",
                                       "    needs: [rust-fmt, rust-clippy, rust-test, changes]\n", 1)
        text = _in_job(text, "build", "needs.rust-fmt.result", "needs.changes.outputs.swift")
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text)
                        or check_required_check_is_the_aggregate_of_the_rust_parts(text))

    def test_bites_without_the_changes_job(self):
        text = good_workflow().replace("  changes:\n", "  changes-renamed:\n")
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_a_non_swift_non_code_job_is_gated_on_the_classifier(self):
        # The four code jobs may read the classifier; any other job (here `build`) may not.
        text = _in_job(good_workflow(), "build", BUILD_NEEDS,
                       BUILD_NEEDS[:-1] + ", changes]")
        text = _in_job(text, "build", "      - name: Every Rust part must have succeeded\n",
                       "      - name: Every Rust part must have succeeded\n        if: %s\n" % CODE_GATE)
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_the_changes_job_itself_is_gated(self):
        text = _in_job(good_workflow(), "changes", "    runs-on: ubuntu-24.04\n",
                       "    if: %s\n    runs-on: ubuntu-24.04\n" % CODE_GATE)
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_the_archive_gate_is_the_one_extra_gate_and_only_on_the_archive_step(self):
        self.assertEqual(check_swift_jobs_wait_for_the_path_classifier(good_workflow()), [])
        other = "      - name: Select Xcode\n        if: %s\n"
        for key in SWIFT_JOBS:
            with self.subTest("another step carries it", job=key):
                text = _in_job(good_workflow(), key, other % GATE[key], other % ARCHIVE_GATE)
                self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_the_archive_step_has_only_the_ios_gate_or_another_one(self):
        for bad in (
            GATE["ios-simulator-build"],
            "needs.changes.outputs.archive == 'true'",
            "needs.changes.outputs.ios == 'true' || needs.changes.outputs.archive == 'true'",
            ARCHIVE_GATE + " && failure()",
        ):
            with self.subTest(bad):
                text = _in_job(good_workflow(), "ios-simulator-build", "if: %s\n" % ARCHIVE_GATE, "if: %s\n" % bad)
                self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_another_job_carries_the_archive_step_and_gate(self):
        step = "      - name: %s\n        if: %s\n        run: true\n" % (ARCHIVE_STEP, ARCHIVE_GATE)
        text = _in_job(good_workflow(), "swift-tests-kit", "      - name: Select Xcode\n",
                       step + "      - name: Select Xcode\n")
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_real_ci_yml_swift_jobs_wait_for_the_classifier(self):
        self.assertEqual(check_swift_jobs_wait_for_the_path_classifier(_real_ci_yml()), [])


# ---------------------------------------------------------------------------
# 8b. The Rust parts and Python tooling are skipped only through the `code` output
# ---------------------------------------------------------------------------

class CodeJobsPathGateTests(unittest.TestCase):
    def _check(self, text):
        return check_code_jobs_wait_for_the_path_classifier(text)

    def test_the_four_code_jobs_are_the_gated_ones(self):
        self.assertEqual(sorted(CODE_JOBS), ["python-tooling-linux", "rust-clippy", "rust-fmt", "rust-test-shard"])

    def test_bites_when_a_step_gate_is_removed_from_each_code_job(self):
        for key in CODE_JOBS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, "        if: %s\n" % CODE_GATE, "")
                self.assertTrue(self._check(text))

    def test_bites_when_a_step_gate_is_removed_from_the_real_workflow(self):
        real = _real_ci_yml()
        for key in CODE_JOBS:
            with self.subTest(job=key):
                mutated = _mutate_raw_job(
                    real, key, lambda b: b.replace("        if: %s\n" % CODE_GATE, "", 1))
                self.assertTrue(self._check(mutated))

    def test_bites_when_each_step_gate_is_removed_from_the_real_workflow(self):
        real = _real_ci_yml()
        for key in CODE_JOBS:
            count = _raw_job(real, key).count("        if: %s\n" % CODE_GATE)
            for nth in range(count):
                with self.subTest(job=key, nth=nth):
                    def drop(block, nth=nth):
                        parts = block.split("        if: %s\n" % CODE_GATE)
                        return "".join(
                            part + ("" if i == nth else "        if: %s\n" % CODE_GATE)
                            for i, part in enumerate(parts[:-1])
                        ) + parts[-1]
                    self.assertTrue(self._check(_mutate_raw_job(real, key, drop)))

    def test_bites_when_a_job_level_if_on_the_classifier_is_added(self):
        for key in CODE_JOBS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, "\n    if: ", "\n    if: %s && " % CODE_GATE)
                self.assertTrue(self._check(text))

    def test_bites_when_a_job_level_if_on_the_classifier_is_added_to_the_rust_shards(self):
        text = _in_job(good_workflow(), RUST_SHARD_JOB,
                       "    if: github.event_name != 'workflow_dispatch'",
                       "    if: needs.changes.outputs.code == 'true' && github.event_name != 'workflow_dispatch'")
        self.assertTrue(self._check(text))

    def test_bites_when_the_classifier_is_and_ed_into_the_dispatch_selector(self):
        selector = ("%s && (github.event_name != 'workflow_dispatch' || "
                    "contains(fromJSON('[\"all\",\"rust\"]'), inputs.only))" % CODE_GATE)
        text = good_workflow(ifs={RUST_SHARD_JOB: selector})
        self.assertTrue(self._check(text))
        self.assertTrue(check_job_if_selects_by_only_input(text))

    def test_bites_when_the_swift_output_is_used_instead_of_code(self):
        for key in CODE_JOBS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, CODE_GATE, KIT_GATE)
                self.assertTrue(self._check(text))

    def test_bites_when_needs_changes_is_dropped(self):
        for key in CODE_JOBS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, "    needs: [changes]\n", "")
                self.assertTrue(self._check(text))

    def test_bites_when_needs_changes_is_dropped_from_the_real_workflow(self):
        real = _real_ci_yml()
        for key in CODE_JOBS:
            with self.subTest(job=key):
                mutated = _mutate_raw_job(real, key, lambda b: b.replace("    needs: changes\n", "", 1))
                self.assertTrue(self._check(mutated))

    def test_bites_when_needs_gains_another_job(self):
        text = _in_job(good_workflow(), "rust-fmt", "needs: [changes]", "needs: [changes, rust-test]")
        self.assertTrue(self._check(text))

    def test_bites_when_the_gate_is_or_ed_with_true(self):
        text = _in_job(good_workflow(), "rust-clippy", CODE_GATE, CODE_GATE + " || true")
        self.assertTrue(self._check(text))

    def test_bites_when_the_gate_is_compared_loosely(self):
        # `!= 'false'` would also be true if the output went missing; the gate must demand 'true'.
        text = _in_job(good_workflow(), "rust-clippy", CODE_GATE, "needs.changes.outputs.code != 'false'")
        self.assertTrue(self._check(text))

    def test_bites_when_a_step_condition_is_not_the_exact_gate(self):
        text = _in_job(good_workflow(), "rust-fmt", CODE_GATE, CODE_GATE + " && failure()")
        self.assertTrue(self._check(text))

    def test_bites_when_a_code_job_has_no_gated_step_at_all(self):
        block = _job_blocks(good_workflow())["rust-fmt"]
        steps_at = block.index("    steps:")
        stripped = block[:steps_at] + "    steps:\n      - uses: actions/checkout@v4\n"
        text = good_workflow().replace(block, stripped, 1)
        self.assertTrue(self._check(text))

    def test_bites_when_a_code_job_reads_pymac(self):
        # The Linux Python part follows `code`; `pymac` belongs to the macOS part alone.
        for key in CODE_JOBS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, CODE_GATE, PYMAC_GATE)
                self.assertTrue(self._check(text))

    def test_bites_when_a_code_job_moves_off_ubuntu(self):
        for key in UBUNTU_CODE_JOBS:
            for bad in (CODE_RUNS_ON, PYMAC_RUNS_ON, "macos-26"):
                with self.subTest(job=key, runs_on=bad):
                    text = _in_job(good_workflow(), key, "runs-on: ubuntu-24.04", "runs-on: " + bad)
                    self.assertTrue(self._check(text))

    def test_bites_when_the_python_aggregate_reads_the_classifier(self):
        # `Python tooling tests` is a required check: like `Build & Lint` it is never gated.
        text = _in_job(good_workflow(), PY_AGGREGATE, "needs: [%s, %s]" % PY_PARTS,
                       "needs: [%s, %s, changes]" % PY_PARTS)
        text = _in_job(text, PY_AGGREGATE, "      - name: Both Python parts must have succeeded\n",
                       "      - name: Both Python parts must have succeeded\n        if: %s\n" % CODE_GATE)
        self.assertTrue(self._check(text))

    def test_bites_when_a_rust_part_moves_off_ubuntu(self):
        for key, check in (("rust-fmt", self._check), ("rust-clippy", self._check), (RUST_SHARD_JOB, self._check),
                           (RUST_AGGREGATE, check_rust_aggregate_judges_every_shard)):
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, "runs-on: ubuntu-24.04", "runs-on: " + CODE_RUNS_ON)
                self.assertTrue(check(text))

    def test_bites_when_build_is_gated_on_the_classifier(self):
        text = _in_job(good_workflow(), "build", BUILD_NEEDS,
                       BUILD_NEEDS[:-1] + ", changes]")
        text = _in_job(text, "build", "      - name: Every Rust part must have succeeded\n",
                       "      - name: Every Rust part must have succeeded\n        if: %s\n" % CODE_GATE)
        self.assertTrue(self._check(text))
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_build_reads_the_classifier_output_in_its_env(self):
        text = _in_job(good_workflow(), "build", "          FMT: ${{ needs.rust-fmt.result }}",
                       "          FMT: ${{ needs.changes.outputs.code }}")
        self.assertTrue(self._check(text))

    def test_bites_when_a_swift_job_is_gated_on_code_instead_of_swift(self):
        # The two groups do not share a gate: a Swift step on `code` would run the Mac build for a docs-free Rust change.
        text = _in_job(good_workflow(), "swift-tests-kit", "        if: %s\n" % KIT_GATE, "        if: %s\n" % CODE_GATE)
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_the_always_step_forgets_the_code_gate(self):
        text = _in_job(good_workflow(), RUST_SHARD_JOB, CODE_ALWAYS_GATE,
                       "${{ always() && steps.test.outcome != 'success' }}")
        self.assertTrue(self._check(text))

    def test_bites_when_the_always_step_is_gated_on_swift(self):
        text = _in_job(good_workflow(), RUST_SHARD_JOB, CODE_ALWAYS_GATE,
                       CODE_ALWAYS_GATE.replace("code", "kit"))
        self.assertTrue(self._check(text))

    def test_bites_when_the_always_step_loses_its_always(self):
        # Without `always()` the step is skipped exactly when it is needed: after the Test step failed.
        text = _in_job(good_workflow(), RUST_SHARD_JOB, CODE_ALWAYS_GATE,
                       "${{ needs.changes.outputs.code == 'true' && steps.test.outcome != 'success' }}")
        self.assertTrue(self._check(text))

    def test_the_always_gate_is_only_allowed_on_the_named_rust_shard_step(self):
        text = _in_job(good_workflow(), "rust-fmt", "        if: %s\n" % CODE_GATE,
                       "        if: %s\n" % CODE_ALWAYS_GATE)
        self.assertTrue(self._check(text))
        text = _in_job(good_workflow(), RUST_SHARD_JOB, "      - name: Test\n        if: %s\n" % RUST_RUN_GATE,
                       "      - name: Test\n        if: %s\n" % CODE_ALWAYS_GATE)
        self.assertTrue(self._check(text))

    def test_bites_when_any_listed_shard_step_has_another_gate(self):
        # CODE_GATE alone would make an idle shard build; a report without `always()` is missing after a failure.
        for workflow in (good_workflow(), _mutable_real_ci_yml()):
            for (job, step), gate in CODE_STEP_GATES.items():
                for bad in {CODE_GATE, RUST_RUN_GATE, RUST_DOC_GATE, CODE_ALWAYS_GATE, RUST_REPORT_GATE, "always()"} - {gate}:
                    with self.subTest(step=step, bad=bad):
                        text = _in_job(workflow, job, "      - name: %s\n        if: %s\n" % (step, gate),
                                       "      - name: %s\n        if: %s\n" % (step, bad))
                        self.assertTrue(self._check(text))

    def test_the_always_step_is_accepted_in_its_exact_form(self):
        text = good_workflow()
        self.assertIn(CODE_ALWAYS_GATE, text)
        self.assertEqual(self._check(text), [])

    def test_the_dispatch_selector_job_level_if_is_fine(self):
        text = good_workflow()
        for key in CODE_JOBS:
            self.assertIn("    if: github.event_name != 'workflow_dispatch'", _job_blocks(text)[key])
        self.assertEqual(self._check(text), [])
        self.assertEqual(check_job_if_selects_by_only_input(text), [])

    def test_bites_without_the_changes_job(self):
        text = good_workflow().replace("  changes:\n", "  changes-renamed:\n")
        self.assertTrue(self._check(text))

    def test_real_ci_yml_code_jobs_wait_for_the_classifier(self):
        self.assertEqual(self._check(_real_ci_yml()), [])

    def test_real_ci_yml_gates_the_four_jobs_and_only_them_per_step(self):
        blocks = _job_blocks(_real_ci_yml())
        for key in CODE_JOBS:
            with self.subTest(job=key):
                self.assertEqual(_needs_of(blocks[key]), CODE_NEEDS)
                self.assertGreaterEqual(blocks[key].count(CODE_GATE), 1)
        for key in ("changes", "build"):
            with self.subTest(job=key):
                self.assertNotIn(CODE_GATE, blocks[key])
        for key in SWIFT_JOBS:
            with self.subTest(job=key):
                self.assertNotIn("outputs.code", blocks[key])
                self.assertNotIn("outputs.pymac", blocks[key])
        self.assertNotIn("needs.changes", blocks[PY_AGGREGATE])
        self.assertNotIn("outputs.code", blocks[PY_MACOS])

    def test_real_ci_yml_classify_step_exports_every_output(self):
        changes = _job_blocks(_real_ci_yml())["changes"]
        for name in CHANGES_OUTPUTS:
            self.assertIn("%s: ${{ steps.classify.outputs.%s }}" % (name, name), changes)
        self.assertEqual(check_changes_declares_exactly_the_group_outputs(_real_ci_yml()), [])
        self.assertEqual(check_no_job_reads_the_swift_output(_real_ci_yml()), [])


# ---------------------------------------------------------------------------
# 8b'. The macOS Python part is skipped only through the `pymac` output
# ---------------------------------------------------------------------------

class PymacJobPathGateTests(unittest.TestCase):
    def _check(self, text):
        return check_pymac_job_waits_for_the_path_classifier(text)

    def test_the_good_workflow_passes_and_the_real_one_does(self):
        self.assertEqual(self._check(good_workflow()), [])
        self.assertEqual(self._check(_real_ci_yml()), [])

    def test_bites_when_the_job_is_missing(self):
        self.assertTrue(self._check(good_workflow().replace("  %s:\n" % PY_MACOS, "  renamed:\n")))

    def test_bites_when_a_step_gate_is_removed(self):
        text = _in_job(good_workflow(), PY_MACOS, "        if: %s\n" % PYMAC_GATE, "")
        self.assertTrue(self._check(text))

    def test_bites_when_each_step_gate_is_removed_from_the_real_workflow(self):
        real = _real_ci_yml()
        gate = "        if: %s\n" % PYMAC_GATE
        count = _raw_job(real, PY_MACOS).count(gate)
        self.assertGreaterEqual(count, 2)
        for nth in range(count):
            def drop(block, nth=nth):
                parts = block.split(gate)
                return "".join(part + ("" if i == nth else gate) for i, part in enumerate(parts[:-1])) + parts[-1]
            with self.subTest(nth=nth):
                self.assertTrue(self._check(_mutate_raw_job(real, PY_MACOS, drop)))

    def test_bites_when_a_step_is_gated_on_another_output(self):
        for other in ("code", "mac", "kit", "ios", "swift"):
            with self.subTest(other=other):
                step = "        if: %s\n" % PYMAC_GATE
                text = _in_job(good_workflow(), PY_MACOS, step, step.replace("pymac", other))
                self.assertTrue(self._check(text))

    def test_bites_when_the_gate_is_compared_loosely_or_extended(self):
        for bad in (
            "needs.changes.outputs.pymac != 'false'",
            PYMAC_GATE + " || true",
            PYMAC_GATE + " && failure()",
            "needs.changes.outputs.pymac == 'true' && needs.changes.outputs.code == 'true'",
        ):
            with self.subTest(gate=bad):
                step = "        if: %s\n" % PYMAC_GATE
                self.assertTrue(self._check(_in_job(good_workflow(), PY_MACOS, step, "        if: %s\n" % bad)))

    def test_bites_when_a_job_level_if_on_the_classifier_is_added(self):
        for output in ("pymac", "code", "mac", "kit", "ios"):
            with self.subTest(output=output):
                text = _in_job(good_workflow(), PY_MACOS, "\n    if: ",
                               "\n    if: needs.changes.outputs.%s == 'true' && " % output)
                self.assertTrue(self._check(text))

    def test_bites_when_needs_changes_is_dropped_or_extended(self):
        self.assertTrue(self._check(_in_job(good_workflow(), PY_MACOS, "    needs: [changes, rust-fmt]\n", "    needs: [rust-fmt]\n")))
        self.assertTrue(self._check(_in_job(good_workflow(), PY_MACOS, "    needs: [changes, rust-fmt]\n", "")))
        self.assertTrue(self._check(_in_job(good_workflow(), PY_MACOS, "needs: [changes, rust-fmt]",
                                            "needs: [changes, rust-fmt, %s]" % PY_LINUX)))
        self.assertTrue(self._check(_in_job(good_workflow(), PY_MACOS, "needs: [changes, rust-fmt]", "needs: [changes]")))
        real = _mutate_raw_job(_real_ci_yml(), PY_MACOS, lambda b: re.sub(r"(?m)^    needs:.*\n", "", b, count=1))
        self.assertTrue(self._check(real))

    def test_the_stray_reader_check_allows_the_macos_part_and_nothing_new(self):
        self.assertEqual(check_swift_jobs_wait_for_the_path_classifier(good_workflow()), [])
        text = _in_job(good_workflow(), PY_AGGREGATE, "      - name: Both Python parts must have succeeded\n",
                       "      - name: Both Python parts must have succeeded\n        if: %s\n" % PYMAC_GATE)
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))


# ---------------------------------------------------------------------------
# 8c. `Build & Lint` still fails when a Rust part failed, was cancelled or was skipped
# ---------------------------------------------------------------------------

class BuildAndLintFailsWhenAPartDidNotSucceedTests(unittest.TestCase):
    def _check(self, text):
        return check_build_and_lint_fails_when_a_part_did_not_succeed(text)

    def test_the_good_workflow_passes(self):
        self.assertEqual(self._check(good_workflow()), [])

    def test_bites_when_the_verdict_accepts_a_skipped_part(self):
        for var in ("FMT", "CLIPPY", "TEST"):
            with self.subTest(var=var):
                text = _in_job(good_workflow(), "build", '[ "$%s" = success ]' % var,
                               '{ [ "$%s" = success ] || [ "$%s" = skipped ]; }' % (var, var))
                self.assertTrue(self._check(text))
                self.assertTrue(check_required_check_is_the_aggregate_of_the_rust_parts(text))

    def test_bites_when_the_verdict_only_rejects_failure(self):
        text = _in_job(good_workflow(), "build", '[ "$TEST" = success ]', '[ "$TEST" != failure ]')
        self.assertTrue(self._check(text))

    def test_bites_when_a_part_is_no_longer_tested(self):
        text = _in_job(good_workflow(), "build", ' && [ "$TEST" = success ]', "")
        self.assertTrue(self._check(text))

    def test_bites_when_build_stops_always_running(self):
        text = _in_job(good_workflow(), "build", "if: always() && (", "if: (")
        self.assertTrue(self._check(text))

    def test_bites_when_build_is_not_always_but_success(self):
        text = _in_job(good_workflow(), "build", "if: always() && (", "if: success() && (")
        self.assertTrue(self._check(text))

    def test_bites_when_build_stops_needing_a_part(self):
        for part in RUST_PARTS:
            with self.subTest(part=part):
                needs = ", ".join(p for p in RUST_PARTS if p != part)
                text = _in_job(good_workflow(), "build", "needs: [%s]" % ", ".join(RUST_PARTS), "needs: [%s]" % needs)
                self.assertTrue(self._check(text))

    def test_bites_when_build_is_gated_on_the_classifier(self):
        text = _in_job(good_workflow(), "build", BUILD_NEEDS,
                       BUILD_NEEDS[:-1] + ", changes]")
        self.assertTrue(self._check(text))

    def test_bites_when_build_is_missing(self):
        self.assertTrue(self._check(good_workflow().replace("  build:\n", "  build-renamed:\n")))

    def test_real_ci_yml_build_and_lint_fails_when_a_part_did_not_succeed(self):
        self.assertEqual(self._check(_real_ci_yml()), [])

    def test_real_ci_yml_weakened_to_accept_skipped_is_reported(self):
        real = _real_ci_yml()
        mutated = _mutate_raw_job(
            real, "build", lambda b: b.replace('[ "$TEST" = success ]', '[ "$TEST" != failure ]'))
        self.assertTrue(self._check(mutated))
        mutated = _mutate_raw_job(
            real, "build",
            lambda b: b.replace('[ "$CLIPPY" = success ]', '{ [ "$CLIPPY" = success ] || [ "$CLIPPY" = skipped ]; }'))
        self.assertTrue(self._check(mutated))
        mutated = _mutate_raw_job(real, "build", lambda b: b.replace("if: always() && (", "if: ("))
        self.assertTrue(self._check(mutated))


# ---------------------------------------------------------------------------
# 9. The Mac tests are three shards, judged by an aggregate that cannot be skipped green
# ---------------------------------------------------------------------------

class MacShardJobTests(unittest.TestCase):
    def test_bites_when_fail_fast_is_not_disabled(self):
        text = good_workflow().replace("      fail-fast: false\n", "", 1)
        self.assertTrue(check_mac_shard_job(text))

    def test_bites_when_the_matrix_loses_a_shard(self):
        text = good_workflow().replace("shard: [1, 2, 3]", "shard: [1, 2]", 1)
        self.assertTrue(check_mac_shard_job(text))

    def test_bites_when_the_shard_group_is_shared(self):
        text = good_workflow().replace(SHARD_JOB + "-${{ matrix.shard }}-", SHARD_JOB + "-", 1)
        self.assertTrue(check_mac_shard_job(text))

    def test_bites_when_the_job_does_not_run_the_sharded_target(self):
        text = good_workflow().replace("make mac-test SHARD=${{ matrix.shard }}", "make mac-test", 1)
        self.assertTrue(check_mac_shard_job(text))

    def test_bites_when_the_dispatch_name_variant_is_missing(self):
        text = good_workflow(names={SHARD_JOB: "Mac tests shard ${{ matrix.shard }}/3"})
        self.assertTrue(check_mac_shard_job(text))

    def test_bites_when_the_shard_job_is_not_selected_by_mac(self):
        bad = ("github.event_name != 'workflow_dispatch' || "
               "contains(fromJSON('[\"all\",\"swift\"]'), inputs.only)")
        self.assertTrue(check_job_if_selects_by_only_input(good_workflow(ifs={SHARD_JOB: bad})))

    def test_bites_when_a_shard_step_loses_the_swift_gate(self):
        text = good_workflow().replace("        if: %s\n        run: make mac-test" % GATE[SHARD_JOB], "        run: make mac-test", 1)
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_bites_when_a_shard_step_has_an_unknown_extra_condition(self):
        text = good_workflow().replace("%s && matrix.shard == 1" % GATE[SHARD_JOB], "%s && matrix.shard == 2" % GATE[SHARD_JOB], 1)
        self.assertTrue(check_swift_jobs_wait_for_the_path_classifier(text))

    def test_real_ci_yml_shard_job(self):
        self.assertEqual(check_mac_shard_job(_real_ci_yml()), [])


class MacAggregateTests(unittest.TestCase):
    def _check(self, text):
        return check_mac_aggregate_judges_every_shard(text)

    def test_bites_when_the_aggregate_does_not_need_the_shards(self):
        text = good_workflow().replace("needs: [changes, %s]" % SHARD_JOB, "needs: [changes]", 1)
        self.assertTrue(self._check(text))

    def test_bites_when_it_stops_reading_the_shard_result(self):
        text = good_workflow().replace("needs.%s.result" % SHARD_JOB, "needs.changes.result", 1)
        self.assertTrue(self._check(text))

    def test_bites_when_it_moves_to_macos(self):
        text = good_workflow().replace(
            "  swift-tests-mac:\n    name:", "  swift-tests-mac:\n    name:", 1)
        block = _job_blocks(text)[MAC_AGGREGATE]
        moved = text.replace(block, block.replace("runs-on: ubuntu-24.04", "runs-on: macos-26"), 1)
        self.assertTrue(self._check(moved))

    def test_bites_when_the_verdict_step_is_conditional(self):
        text = good_workflow().replace(
            "      - name: Every Mac shard must have run and passed\n",
            "      - name: Every Mac shard must have run and passed\n        if: success()\n", 1)
        self.assertTrue(self._check(text))

    def test_bites_when_the_verdict_is_a_bare_needs_comparison(self):
        text = good_workflow().replace(
            'run: python3 scripts/ci_mac_aggregate.py --mac "$MAC" --shards-result "$SHARDS" --reports shard-reports',
            'run: test "$SHARDS" != failure', 1)
        self.assertTrue(self._check(text))

    def test_bites_when_it_is_not_always_run(self):
        text = good_workflow()
        block = _job_blocks(text)[MAC_AGGREGATE]
        self.assertIn("always() && (", block)
        text = text.replace(block, block.replace("always() && (", "(", 1), 1)
        self.assertTrue(check_job_if_selects_by_only_input(text))

    def test_real_ci_yml_aggregate(self):
        self.assertEqual(self._check(_real_ci_yml()), [])


class RustShardJobTests(unittest.TestCase):
    MUTATIONS = (
        ("three shards", "shard: [1, 2, 3, 4]", "shard: [1, 2, 3]"),
        ("a fifth shard", "shard: [1, 2, 3, 4]", "shard: [1, 2, 3, 4, 5]"),
        ("fail-fast", "fail-fast: false", "fail-fast: true"),
        ("no dispatch suffix", " (dispatch)", ""),
        ("a wrong count in the name", "{0}/4'", "{0}/3'"),
        ("the required check's name", "'Rust tests shard {0}/4'", "'Rust tests'"),
        ("continue-on-error", "    steps:\n", "    continue-on-error: true\n    steps:\n"),
    )

    def test_bites(self):
        for workflow in (good_workflow(), _mutable_real_ci_yml()):
            for label, old, new in self.MUTATIONS:
                with self.subTest(label=label):
                    self.assertTrue(check_rust_shard_job(_in_job(workflow, RUST_SHARD_JOB, old, new)))

    def test_bites_when_the_job_is_missing(self):
        self.assertTrue(check_rust_shard_job(good_workflow().replace("  rust-test-shard:\n", "  other:\n")))

    def test_real_ci_yml_rust_shard_job_is_well_formed(self):
        self.assertEqual(check_rust_shard_job(_real_ci_yml()), [])


class RustAggregateTests(unittest.TestCase):
    MUTATIONS = (
        ("not waiting for the shards", "needs: [changes, rust-test-shard]", "needs: [changes]"),
        ("the shard result hard-coded", "SHARDS: ${{ needs.rust-test-shard.result }}", "SHARDS: success"),
        ("the classifier hard-coded", "CODE: ${{ needs.changes.outputs.code }}", "CODE: 'false'"),
        ("a macOS runner", "runs-on: ubuntu-24.04", "runs-on: macos-26"),
        ("a swallowed verdict", "--reports rust-shard-reports", "--reports rust-shard-reports || true"),
        ("no script", "run: python3 -I scripts/ci_rust_shards.py aggregate", "run: echo"),
        ("a gated verdict", "      - name: Every Rust test shard must have run and passed\n",
         "      - name: Every Rust test shard must have run and passed\n        if: %s\n" % CODE_GATE),
        ("an ungated download", "        if: %s\n" % CODE_GATE, ""),
        ("continue-on-error", "    steps:\n", "    continue-on-error: true\n    steps:\n"),
    )

    def test_bites(self):
        for workflow in (good_workflow(), _mutable_real_ci_yml()):
            for label, old, new in self.MUTATIONS:
                with self.subTest(label=label):
                    text = _in_job(workflow, RUST_AGGREGATE, old, new)
                    self.assertTrue(check_rust_aggregate_judges_every_shard(text))

    def test_bites_when_a_step_follows_the_verdict(self):
        text = _in_job(good_workflow(), RUST_AGGREGATE, RUST_VERDICT, RUST_VERDICT + "\n      - run: true")
        self.assertTrue(check_rust_aggregate_judges_every_shard(text))

    def test_bites_when_the_aggregate_can_be_skipped(self):
        for workflow in (good_workflow(), _mutable_real_ci_yml()):
            text = _in_job(workflow, RUST_AGGREGATE, "if: always() && ", "if: ")
            self.assertTrue(check_job_if_selects_by_only_input(text))

    def test_bites_when_the_job_is_missing(self):
        self.assertTrue(check_rust_aggregate_judges_every_shard(good_workflow().replace("  rust-test:\n", "  other:\n")))

    def test_real_ci_yml_rust_aggregate_judges_every_shard(self):
        self.assertEqual(check_rust_aggregate_judges_every_shard(_real_ci_yml()), [])


class IosAfterKitTests(unittest.TestCase):
    def test_bites_when_ios_does_not_wait_for_kit(self):
        text = good_workflow().replace("needs: [changes, rust-fmt, swift-tests-kit]", "needs: [changes, rust-fmt]", 1)
        self.assertTrue(check_ios_runs_after_kit_without_being_skipped_by_it(text))

    def test_bites_when_ios_loses_its_cancelled_guard(self):
        text = good_workflow()
        block = _job_blocks(text)["ios-simulator-build"]
        text = text.replace(block, block.replace("!cancelled() && needs.swift-tests-kit.result != 'cancelled' && (", "(", 1), 1)
        self.assertTrue(check_job_if_selects_by_only_input(text))

    def test_bites_when_ios_loses_its_kit_cancelled_guard(self):
        text = good_workflow()
        block = _job_blocks(text)["ios-simulator-build"]
        text = text.replace(block, block.replace("needs.swift-tests-kit.result != 'cancelled' && ", "", 1), 1)
        self.assertTrue(check_job_if_selects_by_only_input(text))

    def test_bites_when_ios_guard_is_weakened_to_success(self):
        text = good_workflow()
        block = _job_blocks(text)["ios-simulator-build"]
        text = text.replace(block, block.replace("result != 'cancelled'", "result == 'success'", 1), 1)
        self.assertTrue(check_job_if_selects_by_only_input(text))

    def test_real_ci_yml_ios_after_kit(self):
        self.assertEqual(check_ios_runs_after_kit_without_being_skipped_by_it(_real_ci_yml()), [])


# ---------------------------------------------------------------------------
# 10. A PR whose `Rust format` failed must not take any macOS runner
# ---------------------------------------------------------------------------

STOP_STEP_TEXT = "\n".join(STOP_STEP_LINES) + "\n"
CHECKOUT_STEP_TEXT = "      - uses: actions/checkout@v4\n"
# A job-level `if:` that reads `rust-fmt` would turn its failure into a SKIPPED job.
READS_FMT = "needs.rust-fmt.result == 'success' && "


def _real_bite(test, check, key, fn):
    """The real workflow must pass `check` first; after `fn` is applied to job `key` it must not."""
    real = _real_ci_yml()
    test.assertEqual(check(real), [], "the real workflow must pass %s before it is mutated" % check.__name__)
    test.assertTrue(check(_mutate_raw_job(real, key, fn)), "%s did not notice the mutation in %s" % (check.__name__, key))


class RustFormatFailureNeverTakesAMacRunnerTests(unittest.TestCase):
    """The macOS-capable jobs wait for `rust-fmt`. When it failed they run on Linux and FAIL in their
    first step, so a format failure costs no macOS runner. They are never skipped: a skipped required
    check counts as passing, and a job skipped by a job-level `if:` posts its check under the raw
    `name:` expression. Check names are unchanged (tests/ci_policy/test_swift_runner_choice.py)."""

    def test_the_macos_capable_jobs(self):
        self.assertEqual(
            sorted(MACOS_JOBS),
            ["ios-simulator-build", "python-tooling-macos", "rust-macos", "swift-tests-kit", "swift-tests-mac-shard",
             "tvos-simulator-build"],
        )

    def test_the_good_synthetic_workflow_passes_every_new_check(self):
        text = good_workflow()
        for check in (
            check_macos_jobs_wait_for_rust_fmt_and_stop_first,
            check_macos_runs_on_stays_on_linux_when_rust_fmt_failed,
            check_no_job_level_if_reads_rust_fmt,
            check_macos_job_ifs_keep_the_classifier_verdict,
        ):
            with self.subTest(check=check.__name__):
                self.assertEqual(check(text), [])

    # -- 1. needs `rust-fmt`, and the stop step comes first -----------------------------------------
    def test_bites_when_a_macos_job_stops_needing_rust_fmt(self):
        for key in MACOS_JOBS:
            with self.subTest(job=key):
                needs = [n for n in NEEDS[key] if n != FMT_JOB]
                text = _in_job(good_workflow(), key, "needs: [%s]" % ", ".join(NEEDS[key]), "needs: [%s]" % ", ".join(needs))
                self.assertTrue(check_macos_jobs_wait_for_rust_fmt_and_stop_first(text))

    def test_bites_when_a_macos_job_needs_something_extra(self):
        text = _in_job(good_workflow(), RUST_MACOS, "needs: [changes, rust-fmt]", "needs: [changes, rust-fmt, rust-test]")
        self.assertTrue(check_macos_jobs_wait_for_rust_fmt_and_stop_first(text))

    def test_bites_when_the_stop_step_is_missing(self):
        for key in MACOS_JOBS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, STOP_STEP_TEXT, "")
                self.assertTrue(check_macos_jobs_wait_for_rust_fmt_and_stop_first(text))

    def test_bites_when_the_stop_step_is_not_the_first_step(self):
        for key in MACOS_JOBS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, STOP_STEP_TEXT + CHECKOUT_STEP_TEXT, CHECKOUT_STEP_TEXT + STOP_STEP_TEXT)
                self.assertTrue(check_macos_jobs_wait_for_rust_fmt_and_stop_first(text))

    def test_bites_when_the_stop_step_is_renamed(self):
        for key in MACOS_JOBS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, STOP_STEP_NAME, "Stop")
                self.assertTrue(check_macos_jobs_wait_for_rust_fmt_and_stop_first(text))

    def test_bites_when_the_stop_step_is_duplicated(self):
        # A second step with the stop step's name must not slip past the step-gate checks.
        text = _in_job(good_workflow(), "swift-tests-kit", STOP_STEP_TEXT, STOP_STEP_TEXT + STOP_STEP_TEXT)
        self.assertTrue(check_macos_jobs_wait_for_rust_fmt_and_stop_first(text))

    def test_bites_when_the_stop_step_condition_is_not_exactly_a_failed_format(self):
        for key in MACOS_JOBS:
            for bad in (
                "always()",
                "needs.rust-fmt.result != 'success'",
                "needs.rust-fmt.result == 'failed'",
                "needs.rust-fmt.result == 'cancelled'",
                "needs.rust-fmt.result == 'failure' || true",
                "needs.rust-fmt.result == 'failure' && failure()",
                "needs.changes.outputs.code == 'true'",
            ):
                with self.subTest(job=key, cond=bad):
                    text = _in_job(good_workflow(), key, "        if: %s\n" % STOP_STEP_IF, "        if: %s\n" % bad)
                    self.assertTrue(check_macos_jobs_wait_for_rust_fmt_and_stop_first(text))

    def test_bites_when_the_stop_step_has_no_condition(self):
        # Unconditional, it would fail every run.
        text = _in_job(good_workflow(), "rust-macos", "        if: %s\n" % STOP_STEP_IF, "")
        self.assertTrue(check_macos_jobs_wait_for_rust_fmt_and_stop_first(text))

    def test_bites_when_the_stop_step_does_not_fail_the_job(self):
        for key in MACOS_JOBS:
            for old, new in (
                ("exit 1", "exit 0"),
                ("          exit 1\n", ""),
                ("::error::Rust format failed", "::warning::Rust format failed"),
                ("::error::Rust format failed", "Rust format failed"),
                ("        run: |\n", "        continue-on-error: true\n        run: |\n"),
            ):
                with self.subTest(job=key, change=new):
                    text = _in_job(good_workflow(), key, old, new)
                    self.assertTrue(check_macos_jobs_wait_for_rust_fmt_and_stop_first(text))

    # -- 2. runs-on leaves the macOS runner alone after a format failure ----------------------------
    def test_bites_when_runs_on_ignores_the_format_result(self):
        for key in MACOS_JOBS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, " && %s" % FMT_NOT_FAILED, "")
                self.assertTrue(check_macos_runs_on_stays_on_linux_when_rust_fmt_failed(text))

    def test_bites_when_the_runs_on_format_condition_is_weakened_or_misplaced(self):
        for key in MACOS_JOBS:
            for bad in (
                "needs.rust-fmt.result == 'success'",
                "needs.rust-fmt.result != 'cancelled'",
                "needs.rust-fmt.result != 'skipped'",
                "needs.changes.result != 'failure'",
            ):
                with self.subTest(job=key, cond=bad):
                    text = _in_job(good_workflow(), key, FMT_NOT_FAILED, bad)
                    self.assertTrue(check_macos_runs_on_stays_on_linux_when_rust_fmt_failed(text))
        # After the macOS labels it guards nothing.
        text = _in_job(good_workflow(), "swift-tests-kit", " && %s && (" % FMT_NOT_FAILED, " && (")
        text = _in_job(text, "swift-tests-kit", "|| 'macos-26')", "|| 'macos-26') && %s" % FMT_NOT_FAILED)
        self.assertTrue(check_macos_runs_on_stays_on_linux_when_rust_fmt_failed(text))
        # The self-hosted label alone moved in front of the guard.
        pool = "(needs.changes.outputs.sh_rest == 'true' && '%s' || 'macos-26')" % SELF_HOSTED_LABEL
        text = _in_job(good_workflow(), "swift-tests-kit", pool, "'macos-26'")
        text = _in_job(text, "swift-tests-kit", "runs-on: ${{ ",
                       "runs-on: ${{ needs.changes.outputs.sh_rest == 'true' && '%s' || " % SELF_HOSTED_LABEL)
        self.assertTrue(check_macos_runs_on_stays_on_linux_when_rust_fmt_failed(text))

    # -- 3. no job-level `if:` reads `needs.rust-fmt` ------------------------------------------------
    def test_bites_when_any_job_level_if_reads_rust_fmt(self):
        # Reading it at job level turns a format failure into a skip, which counts as passing.
        for key in sorted(set(_job_blocks(good_workflow())) - {CHANGES_JOB[0]}):
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, "\n    if: ", "\n    if: " + READS_FMT)
                self.assertTrue(check_no_job_level_if_reads_rust_fmt(text))

    def test_bites_when_a_wrapped_job_level_if_reads_rust_fmt(self):
        for key in MACOS_JOBS:
            with self.subTest(job=key):
                text = _in_job(good_workflow(), key, "\n    if: ${{ ", "\n    if: ${{ " + READS_FMT)
                self.assertTrue(check_no_job_level_if_reads_rust_fmt(text))

    def test_bites_when_a_multi_line_job_level_if_reads_rust_fmt(self):
        text = _in_job(good_workflow(), "rust-macos", "\n    if: ", "\n    if: >-\n      %s\n      " % READS_FMT.rstrip(" &"))
        self.assertTrue(check_no_job_level_if_reads_rust_fmt(text))

    def test_a_step_level_or_runs_on_read_of_rust_fmt_is_fine(self):
        # The stop step's `if:` and the `runs-on:` switch read it; only the job-level `if:` may not.
        text = good_workflow()
        self.assertIn("needs.rust-fmt.result", _job_blocks(text)["rust-macos"])
        self.assertEqual(check_no_job_level_if_reads_rust_fmt(text), [])

    # -- 4. the four jobs keep `!cancelled() && needs.changes.result == 'success'` ------------------
    def test_bites_when_a_job_if_loses_its_cancelled_or_classifier_guard(self):
        prefix = WRAPPER_PREFIX["classifier-ok"] + " && ("
        for key in CLASSIFIER_OK_JOBS:
            for bad in (
                "(",
                "!cancelled() && (",
                "needs.changes.result == 'success' && (",
                "always() && needs.changes.result == 'success' && (",
                "!cancelled() && needs.changes.result != 'failure' && (",
                "!cancelled() && needs.changes.result != 'cancelled' && (",
                "success() && needs.changes.result == 'success' && (",
            ):
                with self.subTest(job=key, prefix=bad):
                    text = _in_job(good_workflow(), key, prefix, bad)
                    self.assertTrue(check_macos_job_ifs_keep_the_classifier_verdict(text))
                    self.assertTrue(check_job_if_selects_by_only_input(text))

    def test_bites_when_a_macos_job_if_is_a_bare_expression(self):
        # `if: !cancelled() && ...` is a YAML tag, not an expression: the workflow would not load.
        for key in MACOS_JOBS:
            with self.subTest(job=key):
                block = _job_blocks(good_workflow())[key]
                bare = re.sub(r"(?m)^(    if: )\$\{\{ (.*) \}\}$", r"\1\2", block, count=1)
                self.assertNotEqual(block, bare)
                self.assertTrue(check_macos_job_ifs_keep_the_classifier_verdict(good_workflow().replace(block, bare, 1)))

    def test_the_ios_job_keeps_its_own_cancelled_guard_not_the_classifier_one(self):
        # iOS already runs under `!cancelled()` and a Kit-result guard; it is not one of the four.
        self.assertNotIn("ios-simulator-build", CLASSIFIER_OK_JOBS)
        self.assertIn(WRAPPER_PREFIX["not-cancelled"], _job_blocks(good_workflow())["ios-simulator-build"])

    # -- the real workflow ---------------------------------------------------------------------------
    def test_real_ci_yml_macos_jobs_wait_for_rust_fmt_and_stop_first(self):
        self.assertEqual(check_macos_jobs_wait_for_rust_fmt_and_stop_first(_real_ci_yml()), [])

    def test_real_ci_yml_macos_runs_on_stays_on_linux_when_rust_fmt_failed(self):
        self.assertEqual(check_macos_runs_on_stays_on_linux_when_rust_fmt_failed(_real_ci_yml()), [])

    def test_real_ci_yml_no_job_level_if_reads_rust_fmt(self):
        self.assertEqual(check_no_job_level_if_reads_rust_fmt(_real_ci_yml()), [])

    def test_real_ci_yml_macos_job_ifs_keep_the_classifier_verdict(self):
        self.assertEqual(check_macos_job_ifs_keep_the_classifier_verdict(_real_ci_yml()), [])

    def test_real_ci_yml_only_the_macos_jobs_wait_for_rust_fmt(self):
        blocks = _job_blocks(_real_ci_yml())
        for key, block in blocks.items():
            needs = _needs_of(block) or []
            with self.subTest(job=key):
                if key in MACOS_JOBS or key == BUNDLE_CHECK:
                    self.assertIn(FMT_JOB, needs)
                else:
                    if key != "build":  # `Build & Lint` aggregates `rust-fmt` like every Rust part
                        self.assertNotIn(FMT_JOB, needs)
                    self.assertNotIn(STOP_STEP_NAME, block)
        for key in CODE_JOBS:
            self.assertEqual(_needs_of(blocks[key]), CODE_NEEDS)

    def test_real_ci_yml_bites_when_the_stop_step_is_dropped_from_a_job(self):
        for key in MACOS_JOBS:
            with self.subTest(job=key):
                _real_bite(self, check_macos_jobs_wait_for_rust_fmt_and_stop_first, key,
                           lambda b: re.sub(r"(?ms)^      - name: %s\n.*?(?=^      - )" % re.escape(STOP_STEP_NAME), "", b, count=1))

    def test_real_ci_yml_bites_when_the_format_guard_leaves_runs_on(self):
        for key in MACOS_JOBS:
            with self.subTest(job=key):
                _real_bite(self, check_macos_runs_on_stays_on_linux_when_rust_fmt_failed, key,
                           lambda b: b.replace(" && %s" % FMT_NOT_FAILED, "", 1))

    def test_real_ci_yml_bites_when_a_job_level_if_starts_reading_rust_fmt(self):
        for key in MACOS_JOBS:
            with self.subTest(job=key):
                _real_bite(self, check_no_job_level_if_reads_rust_fmt, key,
                           lambda b: b.replace("\n    if: ", "\n    if: needs.rust-fmt.result == 'success' && ", 1))

    def test_real_ci_yml_bites_when_a_job_if_loses_the_classifier_verdict(self):
        for key in CLASSIFIER_OK_JOBS:
            with self.subTest(job=key):
                _real_bite(self, check_macos_job_ifs_keep_the_classifier_verdict, key,
                           lambda b: b.replace("!cancelled() && needs.changes.result == 'success' && ", "", 1))


# ---------------------------------------------------------------------------
# Belt and braces: this suite itself must never skip.
# ---------------------------------------------------------------------------

class SuiteNeverSkipsTests(unittest.TestCase):
    """The CI job greps this suite's output for the skip report and fails on
    it; this is a source-level second guard, parsed with `ast` so the check
    can describe what it forbids without matching itself."""

    def test_this_module_defines_no_skip_decorator_or_skipTest_call(self):
        with open(__file__, "r", encoding="utf-8") as f:
            tree = ast.parse(f.read())
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                for dec in node.decorator_list:
                    self.assertNotIn(
                        "skip", ast.dump(dec).lower(),
                        f"{node.name} carries a skip-shaped decorator: {ast.dump(dec)}",
                    )
            if isinstance(node, ast.Call):
                target = node.func
                name = getattr(target, "attr", None) or getattr(target, "id", None)
                self.assertNotEqual(name, "skipTest", "a skipTest(...) call was found in this module")


if __name__ == "__main__":
    unittest.main()
