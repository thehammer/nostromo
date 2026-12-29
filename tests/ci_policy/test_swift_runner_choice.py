"""The Swift jobs must not need a macOS runner when the path classifier skipped their steps.

Docs-only PRs #521 and #522 (2026-11-23, GitHub macOS capacity shortage) sat 40-49 min on
`Mac tests shard N/3` and `Swift tests (NostromoKit)` waiting for a macOS runner to run zero
steps, then failed. The shard, NostromoKit and iOS jobs therefore pick `runs-on` from
its own output of `needs.changes` (`mac` for the shards, `kit`, `ios`). A job-level `if:` on the classifier is NOT the fix: a skipped job
posts its check under the raw `name:` expression, so a required check stays "Expected" (PR #370).

`Python tooling tests` is three jobs. `python-tooling-linux` (ubuntu-24.04, every step but checkout
gated on `code`) and `python-tooling-macos` (the only Python job on a macOS runner: `runs-on` is
`needs.changes.outputs.pymac == 'true' && <pool> || 'ubuntu-24.04'`, every step but checkout gated
on `pymac`) are the parts; `python-tooling` is the aggregate that keeps the required check name
`Python tooling tests` and judges both parts under `always()`, like `Build & Lint`. The Rust parts stay
on ubuntu-24.04. Each Swift job is gated only on its own output (shards and the `Swift tests (Mac app)`
aggregate on `mac`, NostromoKit on `kit`, iOS on `ios`); nothing reads the old coarse `swift` output.

The five jobs that can take a macOS runner (the Mac shards, NostromoKit, iOS, `python-tooling-macos`,
`rust-macos`) also wait for `rust-fmt`: their `runs-on` switch is
`needs.changes.outputs.<out> == 'true' && needs.rust-fmt.result != 'failure' && <pool> || 'ubuntu-24.04'`,
so a PR whose `Rust format` failed takes no macOS runner. `<pool>` is
`(needs.changes.outputs.<sh_out> == 'true' && 'nostromo-macos-vm' || 'macos-26')`: the optional self-hosted
pool (docs/self-hosted-runners.md). With the pool's output unset or `false` it is exactly `macos-26`, so
every job runs where it ran before; tests/ci_policy/test_self_hosted_runners.py owns the pool's rules. Such a job runs on Linux and FAILS in its first
step (tests/ci_policy/test_ci_dispatch.py owns that step); it is never skipped, because a skipped required
check counts as passing. Check names are unchanged.

Each rule is a check function over the workflow text; the "bites" tests mutate the real file in
memory and require the check to fail. Stdlib only.

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_swift_runner_choice.py' -v
"""

import json
import re
import unittest
from pathlib import Path

import test_ci_dispatch as d

CI_YML = Path(d.CI_YML_PATH)
RUNNER_JOBS = (d.SHARD_JOB, "swift-tests-kit", "ios-simulator-build")
ALL_OUTPUTS = ("swift", "mac", "kit", "ios", "code", "pymac", "rsmac", "bundle", "archive")
CLASSIFIER_OUTPUT = r"outputs\.(?:swift|mac|kit|ios)\b"
ANY_CLASSIFIER_OUTPUT = r"outputs\.(?:swift|mac|kit|ios|code|pymac|rsmac|bundle|archive)\b"
RUST_MACOS = d.RUST_MACOS
PY_LINUX, PY_MACOS, PY_AGGREGATE, PY_PARTS = d.PY_LINUX, d.PY_MACOS, d.PY_AGGREGATE, d.PY_PARTS
PY_NAME = {
    PY_LINUX: "Python tooling tests (Linux)",
    PY_MACOS: "Python tooling tests (macOS-only set)",
    PY_AGGREGATE: "Python tooling tests",
}
PY_TARGET = {PY_LINUX: "python-test-linux", PY_MACOS: "python-test-macos-only"}
# Check names GitHub branch protection requires on main -> job key whose `name:` yields them
# (on a non-dispatch event). Gating the Rust parts and the Python parts on the classifier must not rename any.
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
    return [] if re.search(r"== 'true' && .*'macos-26'\)? \|\| 'ubuntu-24.04'", expr) else ["swift=true no longer selects macos-26"]


def _part_steps(block):
    """The steps the classifier gates: everything but checkout and the `Stop when Rust format failed`
    step (which is gated on `rust-fmt`, not the classifier; test_ci_dispatch.py holds it to its exact form)."""
    return [
        st for st in d._steps_of(block)
        if "actions/checkout" not in st.splitlines()[0] and not d._is_stop_step(st)
    ]


def _step_gate(step):
    m = re.search(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", step)
    return m.group(1) if m else ""


def check_python_jobs_exist(text):
    """The three job keys exist, and `python-tooling` still produces the required name."""
    blocks = d._job_blocks(text)
    out = ["job `%s` is missing" % key for key in (PY_LINUX, PY_MACOS, PY_AGGREGATE) if key not in blocks]
    if PY_AGGREGATE in blocks and final_name(d._job_level(blocks[PY_AGGREGATE], "name") or "") != "Python tooling tests":
        out.append("job `python-tooling` no longer produces the check name `Python tooling tests`")
    for key in PY_PARTS:
        if key in blocks and final_name(d._job_level(blocks[key], "name") or "") != PY_NAME[key]:
            out.append("job `%s` must produce the check name `%s`" % (key, PY_NAME[key]))
    return out


def check_python_aggregate_judges_both_parts(text):
    """`python-tooling` (`Python tooling tests`, a required check) needs both parts and passes only if
    each concluded exactly `success`. It runs under `always()` (a skipped required check counts as
    passing, so a failed or cancelled part must fail it, not skip it) and is never gated on the
    classifier: no `changes` dependency, no step-level `if:`."""
    block = d._job_blocks(text).get(PY_AGGREGATE)
    if block is None:
        return ["job `python-tooling` is missing"]
    out = []
    if sorted(d._needs_of(block) or []) != sorted(PY_PARTS):
        out.append("job `python-tooling` needs %r, expected exactly %r" % (d._needs_of(block), sorted(PY_PARTS)))
    cond = d._unquote(d._job_level(block, "if") or "").strip()
    cond = re.sub(r"^\$\{\{\s*(.*?)\s*\}\}$", r"\1", cond)
    if not re.match(r"^always\(\)\s*&&\s*\(", cond):
        out.append("job `python-tooling` `if:` is %r; it must start `always() && (`" % cond)
    if "needs.changes" in block or re.search(ANY_CLASSIFIER_OUTPUT, block):
        out.append("job `python-tooling` reads the path classifier; the required check is never gated")
    if d._job_level(block, "runs-on") != "ubuntu-24.04":
        out.append("job `python-tooling` runs-on is %r, expected ubuntu-24.04" % d._job_level(block, "runs-on"))
    bound = dict(
        (m.group(1), m.group(2))
        for m in re.finditer(r"(?m)^\s+(\w+):\s*\$\{\{\s*needs\.([a-z-]+)\.result\s*\}\}\s*$", block)
    )
    if sorted(bound.values()) != sorted(PY_PARTS):
        out.append("job `python-tooling` binds results for %r, expected exactly %r" % (sorted(bound.values()), sorted(PY_PARTS)))
    commands = re.findall(r"(?m)^\s+run:[ \t]*\|?[ \t]*\n?(?:\s*echo[^\n]*\n)?\s*(\[ [^\n]*)$", block)
    tested = re.findall(r'\[ "\$(\w+)" = success \]', commands[0]) if commands else []
    rest = re.sub(r'\[ "\$\w+" = success \]', "", commands[0]).replace("&&", "").strip() if commands else "?"
    if not commands or rest or sorted(tested) != sorted(bound):
        out.append(
            "job `python-tooling` must test exactly `[ \"$VAR\" = success ]` for each bound result var %r "
            "(tests %r, leftover %r)" % (sorted(bound), sorted(tested), rest)
        )
    for step in d._steps_of(block):
        if re.search(r"(?m)^        if:", step):
            out.append("job `python-tooling` has a step-level `if:`; the aggregate check must always evaluate")
    if re.search(r"(?m)^\s+continue-on-error:", block):
        out.append("job `python-tooling` has continue-on-error; a failed part would report success")
    return out


def check_python_linux_part(text):
    """`python-tooling-linux` runs on ubuntu-24.04 and gates every step after checkout on exactly
    `code`, never at job level, and never on another output."""
    block = d._job_blocks(text).get(PY_LINUX)
    if block is None:
        return ["job `%s` is missing" % PY_LINUX]
    out = []
    if d._job_level(block, "runs-on") != "ubuntu-24.04":
        out.append("%s runs-on is %r, expected ubuntu-24.04" % (PY_LINUX, d._job_level(block, "runs-on")))
    if "macos" in block.lower():
        out.append("%s mentions macOS; it is the Linux part" % PY_LINUX)
    if re.search(ANY_CLASSIFIER_OUTPUT, d._job_level(block, "if") or ""):
        out.append("%s has a job-level `if:` on the classifier" % PY_LINUX)
    if re.search(r"outputs\.(?:swift|mac|kit|ios|pymac)\b", block):
        out.append("%s reads an output other than `code`" % PY_LINUX)
    steps = _part_steps(block)
    if len(steps) < 2:
        out.append("%s has fewer than two steps after checkout; there is nothing to gate" % PY_LINUX)
    for step in steps:
        if _step_gate(step) != d.CODE_GATE:
            out.append("%s step %r is not gated on exactly `%s`" % (PY_LINUX, step.splitlines()[0].strip(), d.CODE_GATE))
    return out


def check_python_macos_part(text):
    """`python-tooling-macos` is the only Python job on a macOS runner: `runs-on` is exactly the `pymac`
    switch (macos-26 pinned, never macos-latest, Linux when every step is skipped), every step after
    checkout is gated on exactly `pymac`, and nothing at job level reads any classifier output."""
    block = d._job_blocks(text).get(PY_MACOS)
    if block is None:
        return ["job `%s` is missing" % PY_MACOS]
    out = []
    got = d._job_level(block, "runs-on")
    if got != d.PYMAC_RUNS_ON:
        out.append("%s runs-on is %r, expected %r" % (PY_MACOS, got, d.PYMAC_RUNS_ON))
    if "macos-latest" in block:
        out.append("%s must stay pinned to macos-26, not macos-latest" % PY_MACOS)
    if re.search(ANY_CLASSIFIER_OUTPUT, d._job_level(block, "if") or ""):
        out.append("%s has a job-level `if:` on the classifier" % PY_MACOS)
    if re.search(r"outputs\.(?:swift|mac|kit|ios|code|rsmac)\b", block):
        out.append("%s reads an output other than `pymac`" % PY_MACOS)
    steps = _part_steps(block)
    if len(steps) < 2:
        out.append("%s has fewer than two steps after checkout; there is nothing to gate" % PY_MACOS)
    for step in steps:
        if _step_gate(step) != d.PYMAC_GATE:
            out.append("%s step %r is not gated on exactly `%s`" % (PY_MACOS, step.splitlines()[0].strip(), d.PYMAC_GATE))
    return out


def check_rust_macos_job(text):
    """`rust-macos` (`Rust macOS (platform code)`) is the only Rust job on a macOS runner: `runs-on` is
    exactly the `rsmac` switch (macos-26 pinned, Linux when every step is skipped), every step after
    checkout is gated on exactly `rsmac`, nothing at job level reads the classifier, the toolchain is
    the pinned one with clippy, clippy runs over all targets with warnings denied before the runner,
    each step limit is under the job limit, and the concurrency is per event and cancels only PRs.
    `Build & Lint` aggregates it and requires `success` (check_required_check_is_the_aggregate...)."""
    block = d._job_blocks(text).get(RUST_MACOS)
    if block is None:
        return ["job `%s` is missing" % RUST_MACOS]
    out = []
    got = d._job_level(block, "runs-on")
    if got != d.RSMAC_RUNS_ON:
        out.append("%s runs-on is %r, expected %r" % (RUST_MACOS, got, d.RSMAC_RUNS_ON))
    if "macos-latest" in block:
        out.append("%s must stay pinned to macos-26, not macos-latest" % RUST_MACOS)
    if final_name(d._job_level(block, "name") or "") != "Rust macOS (platform code)":
        out.append("%s must produce the check name `Rust macOS (platform code)`" % RUST_MACOS)
    if re.search(ANY_CLASSIFIER_OUTPUT, d._job_level(block, "if") or ""):
        out.append("%s has a job-level `if:` on the classifier" % RUST_MACOS)
    if re.search(r"outputs\.(?:swift|mac|kit|ios|code|pymac)\b", block):
        out.append("%s reads an output other than `rsmac`" % RUST_MACOS)
    steps = _part_steps(block)
    if len(steps) < 2:
        out.append("%s has fewer than two steps after checkout; there is nothing to gate" % RUST_MACOS)
    for step in steps:
        if _step_gate(step) not in (d.RSMAC_GATE, d.RSMAC_GATE_ALWAYS):
            out.append("%s step %r is not gated on `%s`" % (RUST_MACOS, step.splitlines()[0].strip(), d.RSMAC_GATE))
    uses = [st for st in steps if "dtolnay/rust-toolchain@" in st]
    if len(uses) != 1 or not re.search(r"toolchain:\s*1\.100\.0\b", uses[0]) or "components: clippy" not in uses[0]:
        out.append("%s must install the pinned toolchain 1.100.0 with the clippy component" % RUST_MACOS)
    runs = "\n".join(re.findall(r"(?m)^\s+run:.*$|^          .*$", block))
    clippy = runs.find("cargo clippy --all-targets -- -D warnings")
    runner = runs.find("python3 scripts/ci_rust_macos.py run")
    if clippy < 0 or runner < 0 or clippy > runner:
        out.append("%s must run `cargo clippy --all-targets -- -D warnings`, then the runner" % RUST_MACOS)
    if re.search(r"(?m)^\s+run:.*cargo test\b", block):
        out.append("%s must not run cargo test directly (the runner lists the tests)" % RUST_MACOS)
    if "actions/cache" in block:
        out.append("%s must not use a cargo cache (docs/ci.md, Where the time goes)" % RUST_MACOS)
    job_limit = re.search(r"(?m)^    timeout-minutes:\s*(\d+)\s*$", block)
    if not job_limit or int(job_limit.group(1)) != 40:
        out.append("%s job timeout must be 40 minutes" % RUST_MACOS)
    else:
        step_limits = [int(m) for m in re.findall(r"(?m)^        timeout-minutes:\s*(\d+)\s*$", block)]
        if len(step_limits) < 2 or any(n >= 40 for n in step_limits) or sum(step_limits) >= 40:
            out.append("%s step timeouts %r must be set and sum to under the 40-minute job limit"
                       % (RUST_MACOS, step_limits))
    expected = {
        "group": "rust-macos-${{ github.event_name }}-${{ github.ref }}",
        "cancel-in-progress": d.CANCEL_EXPECTED,
    }
    for key, want in expected.items():
        m = re.search(r"(?m)^      %s:[ \t]*(.*?)[ \t]*$" % key, block)
        if not m or m.group(1) != want:
            out.append("%s concurrency %s is %r, expected %r" % (RUST_MACOS, key, m.group(1) if m else None, want))
    return out


def check_no_python_part_has_a_job_level_if_on_the_classifier(text):
    blocks = d._job_blocks(text)
    return [
        "job `%s` has a job-level `if:` on the classifier: %r" % (key, d._job_level(blocks.get(key, ""), "if"))
        for key in PY_PARTS
        if re.search(ANY_CLASSIFIER_OUTPUT, d._job_level(blocks.get(key, ""), "if") or "")
    ]


def check_python_parts_run_their_target_then_the_skip_check(text):
    """Each part runs its own make target with output teed to a log, then scripts/ci_python_skips.py
    on that same log. Neither runs the other's target nor the serial `make python-test`."""
    blocks = d._job_blocks(text)
    out = []
    for key, target in PY_TARGET.items():
        block = blocks.get(key)
        if block is None:
            out.append("job `%s` is missing" % key)
            continue
        runs = [st for st in d._steps_of(block) if re.search(r"make %s\b" % re.escape(target), st)]
        if len(runs) != 1:
            out.append("%s must run `make %s` in exactly one step, found %d" % (key, target, len(runs)))
            continue
        lines = runs[0].splitlines()
        make_at = next(i for i, l in enumerate(lines) if "make %s" % target in l)
        tee = re.search(r"2>&1 \| tee (\S+)", lines[make_at])
        if tee is None:
            out.append("%s must tee the make output (`2>&1 | tee <log>`)" % key)
        if not any("set -o pipefail" in l for l in lines[:make_at]):
            out.append("%s must `set -o pipefail` before the make pipeline (a failed run would pass through tee)" % key)
        skips = [(i, re.search(r"scripts/ci_python_skips\.py --log (\S+)", l)) for i, l in enumerate(lines)]
        skips = [(i, m) for i, m in skips if m]
        if len(skips) != 1 or skips[0][0] <= make_at:
            out.append("%s must run `scripts/ci_python_skips.py --log <log>` once, after the make target" % key)
        elif tee is not None and skips[0][1].group(1) != tee.group(1):
            out.append("%s reads %s but tee wrote %s" % (key, skips[0][1].group(1), tee.group(1)))
        for other_key, other_target in PY_TARGET.items():
            if other_key != key and re.search(r"make %s\b" % re.escape(other_target), block):
                out.append("%s runs the other part's target `make %s`" % (key, other_target))
        if re.search(r"make python-test(?![\w-])", block):
            out.append("%s runs the serial `make python-test`" % key)
    return out


def check_python_linux_shellcheck_is_pinned(text):
    """On Linux, shellcheck is a pinned release download verified against a sha256 before it is
    unpacked, not apt (whose version drifts from the one the macOS runner brews)."""
    block = d._job_blocks(text).get(PY_LINUX)
    if block is None:
        return ["job `%s` is missing" % PY_LINUX]
    out = []
    if re.search(r"\bapt(?:-get)?\b", block):
        out.append("%s installs with apt; shellcheck must be a pinned release download" % PY_LINUX)
    if "brew" in block:
        out.append("%s uses brew on a Linux runner" % PY_LINUX)
    url = re.search(r"https://github\.com/koalaman/shellcheck/releases/download/(v\d+\.\d+\.\d+)/\S+", block)
    if url is None:
        out.append("%s does not download a version-pinned shellcheck release" % PY_LINUX)
    if "latest" in block:
        out.append("%s mentions `latest`; every download must be pinned" % PY_LINUX)
    if not re.search(r"\b[0-9a-f]{64}\b", block):
        out.append("%s has no 64-hex sha256 for the shellcheck archive" % PY_LINUX)
    check_at, tar_at = block.find("sha256sum -c"), block.find("tar ")
    if check_at < 0:
        out.append("%s never verifies the archive with `sha256sum -c`" % PY_LINUX)
    elif 0 <= tar_at < check_at:
        out.append("%s unpacks the archive before verifying it" % PY_LINUX)
    install = next((st for st in d._steps_of(block) if "shellcheck" in st and "koalaman" in st), None)
    tests = next((st for st in d._steps_of(block) if "make %s" % PY_TARGET[PY_LINUX] in st), None)
    steps = d._steps_of(block)
    if install is None or tests is None or steps.index(install) > steps.index(tests):
        out.append("%s must install shellcheck before it runs the tests" % PY_LINUX)
    return out


def check_python_jobs_are_selected_by_the_python_group(text):
    """The dispatch `if:` of all three Python jobs includes exactly `["all","python"]`."""
    blocks = d._job_blocks(text)
    out = []
    for key in (PY_LINUX, PY_MACOS, PY_AGGREGATE):
        cond = d._unquote(d._job_level(blocks.get(key, ""), "if") or "")
        m = re.search(r"contains\(\s*fromJSON\(\s*'(\[[^']*\])'\s*\)\s*,\s*inputs\.only\s*\)", cond)
        if m is None or sorted(json.loads(m.group(1))) != ["all", "python"]:
            out.append("job `%s` is not selected by exactly [\"all\",\"python\"]: %r" % (key, cond))
    return out


def check_rust_parts_stay_on_ubuntu(text):
    blocks = d._job_blocks(text)
    return [
        "job `%s` runs-on is %r, expected ubuntu-24.04" % (key, d._job_level(blocks.get(key, ""), "runs-on"))
        for key in d.RUST_LINUX_PARTS
        if d._job_level(blocks.get(key, ""), "runs-on") != "ubuntu-24.04"
    ]


def check_no_job_is_gated_on_the_wrong_output(text):
    """Each Swift job reads only its own output (`mac` for the shards and the aggregate, `kit`,
    `ios`); the Rust parts and the Linux Python part read only `code`, the macOS Python part only
    `pymac`, the Python aggregate nothing. Nothing reads `swift`."""
    blocks = d._job_blocks(text)
    out = []
    for key in RUNNER_JOBS + (d.MAC_AGGREGATE,):
        own = d.OWN_OUTPUT[key]
        for other in ALL_OUTPUTS:
            # The one second output: the iOS job's archive step also reads `archive` (test_ci_dispatch.py
            # pins which step may carry it).
            if (key, other) == ("ios-simulator-build", "archive"):
                continue
            if other != own and re.search(r"outputs\.%s\b" % other, blocks.get(key, "")):
                out.append("Swift job `%s` reads the `%s` output; it may read only `%s`" % (key, other, own))
    for key in d.CODE_JOBS:
        if re.search(CLASSIFIER_OUTPUT, blocks.get(key, "")):
            out.append("code job `%s` reads a Swift group output" % key)
    for key, block in blocks.items():
        if key not in (RUST_MACOS, "changes") and re.search(r"outputs\.rsmac\b", block):
            out.append("job `%s` reads the `rsmac` output; only `%s` may" % (key, RUST_MACOS))
    if re.search(r"outputs\.(?:swift|mac|kit|ios|code|rsmac)\b", blocks.get(PY_MACOS, "")):
        out.append("`%s` reads an output other than `pymac`" % PY_MACOS)
    if re.search(ANY_CLASSIFIER_OUTPUT, blocks.get(PY_AGGREGATE, "")):
        out.append("`%s` (the required check) reads the classifier" % PY_AGGREGATE)
    return out


def check_python_linux_is_bounded_and_parallel(text):
    """`python-tooling-linux` has a job-level `timeout-minutes` from 5 to 20 (a hung unit must end the job
    long before the 360 minute default) and passes `PY_JOBS=<positive integer>` to its make target."""
    block = d._job_blocks(text).get(PY_LINUX)
    if block is None:
        return ["job `%s` is missing" % PY_LINUX]
    out = []
    timeout = d._job_level(block, "timeout-minutes")
    if timeout is None or not re.fullmatch(r"\d+", timeout) or not 5 <= int(timeout) <= 20:
        out.append("%s job-level timeout-minutes is %r, expected 5 to 20" % (PY_LINUX, timeout))
    target = r"make %s(?![\w-])" % re.escape(PY_TARGET[PY_LINUX])
    calls = [l for st in d._steps_of(block) for l in st.splitlines() if re.search(target, l)]
    if len(calls) != 1 or not re.search(target + r"[^|;&]*?[ \t]PY_JOBS=[1-9]\d*(?=\s|$)", calls[0]):
        out.append("%s must pass PY_JOBS=<positive integer> to its one make call: %r" % (PY_LINUX, calls))
    return out


CHECKS = (
    check_runs_on_follows_the_classifier,
    check_no_job_level_if_on_the_classifier,
    check_required_names_are_produced,
    check_macos_label_when_swift_true,
    check_python_jobs_exist,
    check_python_aggregate_judges_both_parts,
    check_python_linux_part,
    check_python_macos_part,
    check_rust_macos_job,
    check_no_python_part_has_a_job_level_if_on_the_classifier,
    check_python_parts_run_their_target_then_the_skip_check,
    check_python_linux_shellcheck_is_pinned,
    check_python_jobs_are_selected_by_the_python_group,
    check_rust_parts_stay_on_ubuntu,
    check_no_job_is_gated_on_the_wrong_output,
    check_python_linux_is_bounded_and_parallel,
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

    def test_a_rust_part_on_the_code_switch_fails(self):
        for key in d.RUST_LINUX_PARTS:
            mutated = mutate_job(
                self.text, key,
                lambda b: b.replace("runs-on: ubuntu-24.04", "runs-on: " + d.CODE_RUNS_ON, 1))
            with self.subTest(job=key):
                self.assertTrue(check_rust_parts_stay_on_ubuntu(mutated))

    def test_a_swift_job_on_the_code_output_fails(self):
        for key in RUNNER_JOBS:
            mutated = mutate_job(
                self.text, key,
                lambda b: b.replace("outputs.%s == 'true' &&" % d.OWN_OUTPUT[key],
                                    "outputs.code == 'true' &&", 1))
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


class RustMacosBitesTests(unittest.TestCase):
    """Mutation proofs for `rust-macos`: every rule of check_rust_macos_job trips on the real workflow."""

    def setUp(self):
        self.text = CI_YML.read_text()

    def bites(self, fn, check=check_rust_macos_job):
        self.assertTrue(check(mutate_job(self.text, RUST_MACOS, fn)))

    def test_the_real_job_passes(self):
        self.assertEqual(check_rust_macos_job(self.text), [])

    def test_a_missing_job_fails(self):
        self.assertTrue(check_rust_macos_job(self.text.replace("  rust-macos:\n", "  renamed:\n", 1)))

    def test_runs_on_must_follow_rsmac(self):
        for bad in ("macos-26", "ubuntu-24.04", d.CODE_RUNS_ON, d.PYMAC_RUNS_ON,
                    d.RSMAC_RUNS_ON.replace("macos-26", "macos-latest")):
            with self.subTest(runs_on=bad):
                self.bites(lambda b: b.replace(d.RSMAC_RUNS_ON, bad, 1))

    def test_a_job_level_if_on_the_classifier_fails(self):
        self.bites(lambda b: b.replace("\n    if: ", "\n    if: needs.changes.outputs.rsmac == 'true' && ", 1))

    def test_an_ungated_step_fails(self):
        for step in ("Install Rust toolchain", "Log toolchain and OS versions",
                     "Compile every target for macOS (clippy)", "Platform tests (macOS)"):
            with self.subTest(step=step):
                self.bites(lambda b: re.sub(r"(      - name: %s\n)        if: [^\n]*\n" % re.escape(step), r"\1", b, count=1))

    def test_a_step_on_another_output_fails(self):
        for other in ("code", "pymac", "mac"):
            with self.subTest(other=other):
                self.bites(lambda b: b.replace("outputs.rsmac == 'true'\n        uses", "outputs.%s == 'true'\n        uses" % other, 1))

    def test_the_toolchain_must_be_pinned_with_clippy(self):
        self.bites(lambda b: b.replace("toolchain: 1.100.0", "toolchain: stable", 1))
        self.bites(lambda b: b.replace("components: clippy", "components: rustfmt", 1))

    def test_clippy_must_cover_all_targets_deny_warnings_and_come_first(self):
        self.bites(lambda b: b.replace("cargo clippy --all-targets -- -D warnings", "cargo clippy -- -D warnings", 1))
        self.bites(lambda b: b.replace("cargo clippy --all-targets -- -D warnings", "cargo clippy --all-targets", 1))
        self.bites(lambda b: b.replace("run: cargo clippy --all-targets -- -D warnings", "run: true", 1))

    def test_a_bare_cargo_test_fails(self):
        self.bites(lambda b: b.replace("python3 scripts/ci_rust_macos.py run", "cargo test", 1))
        self.bites(lambda b: b + "      - name: x\n        if: %s\n        run: cargo test\n" % d.RSMAC_GATE)

    def test_a_cache_fails(self):
        self.bites(lambda b: b + "      - uses: actions/cache@v4\n        if: %s\n" % d.RSMAC_GATE)

    def test_timeouts_must_nest_under_the_job_limit(self):
        self.bites(lambda b: b.replace("timeout-minutes: 40", "timeout-minutes: 60", 1))
        self.bites(lambda b: b.replace("timeout-minutes: 20", "timeout-minutes: 40", 1))
        self.bites(lambda b: b.replace("        timeout-minutes: 15\n", "", 1))

    def test_concurrency_must_be_per_event_and_cancel_only_prs(self):
        self.bites(lambda b: b.replace("rust-macos-${{ github.event_name }}-", "rust-macos-", 1))
        self.bites(lambda b: b.replace("cancel-in-progress: ${{ github.event_name == 'pull_request' }}", "cancel-in-progress: true", 1))

    def test_build_and_lint_must_need_it_and_require_success(self):
        text = self.text
        self.assertIn("rust-macos]", text)
        self.assertTrue(d.check_required_check_is_the_aggregate_of_the_rust_parts(
            mutate_job(text, "build", lambda b: b.replace("rust-test, rust-macos]", "rust-test]", 1))))
        self.assertTrue(d.check_required_check_is_the_aggregate_of_the_rust_parts(
            mutate_job(text, "build", lambda b: b.replace('[ "$MACOS" = success ]', "true", 1))))

    def test_another_job_reading_rsmac_fails(self):
        mutated = mutate_job(self.text, "build", lambda b: b.replace("    steps:", "    env:\n      X: ${{ needs.changes.outputs.rsmac }}\n    steps:", 1))
        self.assertTrue(check_no_job_is_gated_on_the_wrong_output(mutated))

    def test_only_the_ios_job_may_read_archive_and_no_swift_job_may_read_bundle(self):
        for job, output in (("swift-tests-kit", "archive"), ("swift-tests-mac", "archive"),
                            ("swift-tests-mac-shard", "bundle"), ("ios-simulator-build", "bundle")):
            with self.subTest(job=job, output=output):
                mutated = mutate_job(self.text, job, lambda b: b.replace(
                    "    steps:", "    env:\n      X: ${{ needs.changes.outputs.%s }}\n    steps:" % output, 1))
                self.assertTrue(check_no_job_is_gated_on_the_wrong_output(mutated))

    def test_the_required_check_names_are_unchanged(self):
        self.assertEqual(set(REQUIRED), {
            "Build & Lint", "Rust format", "Rust clippy", "Rust tests", "Python tooling tests",
            "Detect changed paths", "Swift tests (Mac app)", "Swift tests (NostromoKit)", "iOS simulator build"})


class PythonToolingBitesTests(unittest.TestCase):
    """Mutation proofs for the three Python jobs: every rule trips on the real workflow, and the
    unmutated workflow passes it."""

    def setUp(self):
        self.text = CI_YML.read_text()

    def bite(self, check, key, old, new, count=1):
        """Apply old -> new inside job `key` and require `check` to fail (it must pass unmutated)."""
        self.assertEqual(check(self.text), [], "the real workflow must pass %s first" % check.__name__)
        mutated = mutate_job(self.text, key, lambda b: b.replace(old, new, count))
        self.assertTrue(check(mutated), "%s did not notice %r -> %r in %s" % (check.__name__, old, new, key))
        return mutated

    def drop_each(self, check, key, line):
        count = d._raw_job(self.text, key).count(line)
        self.assertGreaterEqual(count, 2, "expected at least two gated steps in %s" % key)
        for nth in range(count):
            def drop(block, nth=nth):
                parts = block.split(line)
                return "".join(p + ("" if i == nth else line) for i, p in enumerate(parts[:-1])) + parts[-1]
            with self.subTest(job=key, nth=nth):
                self.assertTrue(check(mutate_job(self.text, key, drop)))

    # -- the three keys and the required name ------------------------------------------------------
    def test_the_three_job_keys_exist(self):
        blocks = d._job_blocks(self.text)
        for key in (PY_LINUX, PY_MACOS, PY_AGGREGATE):
            self.assertIn(key, blocks)

    def test_a_missing_job_key_fails(self):
        for key in (PY_LINUX, PY_MACOS, PY_AGGREGATE):
            mutated = self.text.replace("\n  %s:\n" % key, "\n  %s-renamed:\n" % key, 1)
            with self.subTest(job=key):
                self.assertNotEqual(mutated, self.text)
                self.assertTrue(check_python_jobs_exist(mutated))

    def test_the_aggregate_keeps_producing_the_name_python_tooling_tests(self):
        blocks = d._job_blocks(self.text)
        self.assertEqual(final_name(d._job_level(blocks[PY_AGGREGATE], "name")), "Python tooling tests")
        self.assertIn("'Python tooling tests (dispatch)'", d._job_level(blocks[PY_AGGREGATE], "name"))
        mutated = self.bite(check_python_jobs_exist, PY_AGGREGATE, "|| 'Python tooling tests' }}", "|| 'Python tests' }}")
        self.assertTrue(check_required_names_are_produced(mutated))

    def test_the_parts_produce_their_own_names(self):
        for key in PY_PARTS:
            with self.subTest(job=key):
                self.bite(check_python_jobs_exist, key, "|| '%s' }}" % PY_NAME[key], "|| 'Python tooling tests' }}")

    # -- the aggregate -----------------------------------------------------------------------------
    def test_the_aggregate_not_running_under_always_fails(self):
        for bad in ("if: (", "if: success() && (", "if: !cancelled() && ("):
            with self.subTest(wrapper=bad):
                self.bite(check_python_aggregate_judges_both_parts, PY_AGGREGATE, "if: always() && (", bad)

    def test_the_aggregate_accepting_anything_but_success_fails(self):
        for var in ("LINUX", "MACOS"):
            for bad in (
                '[ "$%s" != failure ]' % var,
                '{ [ "$%s" = success ] || [ "$%s" = skipped ]; }' % (var, var),
                '[ "$%s" = success ] || true' % var,
            ):
                with self.subTest(var=var, verdict=bad):
                    self.bite(check_python_aggregate_judges_both_parts, PY_AGGREGATE, '[ "$%s" = success ]' % var, bad)

    def test_the_aggregate_no_longer_testing_a_part_fails(self):
        self.bite(check_python_aggregate_judges_both_parts, PY_AGGREGATE, ' && [ "$MACOS" = success ]', "")
        self.bite(check_python_aggregate_judges_both_parts, PY_AGGREGATE, '[ "$LINUX" = success ] && ', "")

    def test_the_aggregate_not_needing_a_part_fails(self):
        for part in PY_PARTS:
            needs = ", ".join(p for p in PY_PARTS if p != part)
            with self.subTest(part=part):
                self.bite(check_python_aggregate_judges_both_parts, PY_AGGREGATE,
                          "needs: [%s]" % ", ".join(PY_PARTS), "needs: [%s]" % needs)

    def test_the_aggregate_reading_a_wrong_result_fails(self):
        self.bite(check_python_aggregate_judges_both_parts, PY_AGGREGATE,
                  "MACOS: ${{ needs.python-tooling-macos.result }}", "MACOS: ${{ needs.python-tooling-linux.result }}")

    def test_the_aggregate_gated_on_the_classifier_fails(self):
        self.bite(
            check_python_aggregate_judges_both_parts, PY_AGGREGATE,
            "needs: [%s]" % ", ".join(PY_PARTS), "needs: [%s, changes]" % ", ".join(PY_PARTS))
        for gate in (d.CODE_GATE, d.PYMAC_GATE):
            with self.subTest(gate=gate):
                self.bite(check_python_aggregate_judges_both_parts, PY_AGGREGATE,
                          "      - name: Both Python parts must have succeeded\n",
                          "      - name: Both Python parts must have succeeded\n        if: %s\n" % gate)
        self.bite(check_python_aggregate_judges_both_parts, PY_AGGREGATE,
                  "        env:\n", "        env:\n          CODE: ${{ needs.changes.outputs.code }}\n")

    def test_the_aggregate_with_a_step_condition_or_continue_on_error_fails(self):
        self.bite(check_python_aggregate_judges_both_parts, PY_AGGREGATE,
                  "      - name: Both Python parts must have succeeded\n",
                  "      - name: Both Python parts must have succeeded\n        if: always()\n")
        self.bite(check_python_aggregate_judges_both_parts, PY_AGGREGATE,
                  "      - name: Both Python parts must have succeeded\n",
                  "      - name: Both Python parts must have succeeded\n        continue-on-error: true\n")

    def test_the_aggregate_on_a_macos_runner_fails(self):
        self.bite(check_python_aggregate_judges_both_parts, PY_AGGREGATE, "runs-on: ubuntu-24.04", "runs-on: macos-26")

    # -- the Linux part ----------------------------------------------------------------------------
    def test_linux_off_ubuntu_24_04_fails(self):
        for bad in ("macos-26", "ubuntu-latest", d.PYMAC_RUNS_ON, d.CODE_RUNS_ON):
            with self.subTest(runs_on=bad):
                self.bite(check_python_linux_part, PY_LINUX, "runs-on: ubuntu-24.04", "runs-on: " + bad)

    def test_every_linux_step_gate_is_load_bearing(self):
        self.drop_each(check_python_linux_part, PY_LINUX, "        if: %s\n" % d.CODE_GATE)

    def test_a_linux_step_with_another_condition_fails(self):
        step = "        if: %s\n" % d.CODE_GATE
        for bad in (
            d.PYMAC_GATE,
            "needs.changes.outputs.mac == 'true'",
            "needs.changes.outputs.code != 'false'",
            d.CODE_GATE + " || true",
            d.CODE_GATE + " && failure()",
            "always()",
        ):
            with self.subTest(gate=bad):
                self.bite(check_python_linux_part, PY_LINUX, step, "        if: %s\n" % bad)

    def test_a_job_level_if_on_the_classifier_fails_for_both_parts(self):
        for key in PY_PARTS:
            for output in ("code", "pymac", "mac", "kit", "ios"):
                with self.subTest(job=key, output=output):
                    self.bite(
                        check_no_python_part_has_a_job_level_if_on_the_classifier, key, "\n    if: ",
                        "\n    if: needs.changes.outputs.%s == 'true' && " % output)

    def test_a_part_without_needs_changes_is_caught(self):
        for key, check in ((PY_LINUX, d.check_code_jobs_wait_for_the_path_classifier),
                           (PY_MACOS, d.check_pymac_job_waits_for_the_path_classifier)):
            with self.subTest(job=key):
                self.assertEqual(check(self.text), [])
                self.assertTrue(check(mutate_job(self.text, key, lambda b: re.sub(r"(?m)^    needs:.*\n", "", b, count=1))))

    # -- shellcheck on Linux -----------------------------------------------------------------------
    def test_linux_shellcheck_via_apt_or_brew_fails(self):
        run = "          set -euo pipefail\n"
        for bad in ("sudo apt-get install -y shellcheck", "sudo apt install shellcheck", "brew install shellcheck"):
            with self.subTest(install=bad):
                self.bite(check_python_linux_shellcheck_is_pinned, PY_LINUX, run, run + "          %s\n" % bad)

    def test_linux_shellcheck_without_the_sha256_check_fails(self):
        self.bite(check_python_linux_shellcheck_is_pinned, PY_LINUX, "sha256sum -c -", "cat")
        self.bite(check_python_linux_shellcheck_is_pinned, PY_LINUX,
                  "8c3be12b05d5c177a04c29e3c78ce89ac86f1595681cab149b65b97c4e227198", "not-a-digest")

    def test_linux_shellcheck_unpinned_fails(self):
        self.bite(check_python_linux_shellcheck_is_pinned, PY_LINUX, "download/v0.11.0/", "download/latest/")
        self.bite(check_python_linux_shellcheck_is_pinned, PY_LINUX, "download/v0.11.0/", "download/stable/")

    def test_linux_shellcheck_unpacked_before_it_is_verified_fails(self):
        def reorder(block):
            tar = '          tar -xJf "$dir/shellcheck.tar.xz" -C "$dir"\n'
            verify = [ln for ln in block.splitlines(True) if "sha256sum -c" in ln][0]
            return block.replace(tar, "", 1).replace(verify, tar + verify, 1)
        self.assertEqual(check_python_linux_shellcheck_is_pinned(self.text), [])
        self.assertTrue(check_python_linux_shellcheck_is_pinned(mutate_job(self.text, PY_LINUX, reorder)))

    def test_linux_shellcheck_installed_after_the_tests_fails(self):
        def swap(block):
            parts = block.split("\n      - name: ")
            names = [p.split("\n", 1)[0] for p in parts[1:]]
            i, j = names.index("Install pinned shellcheck"), names.index("Python tooling tests (Linux)")
            parts[1 + i], parts[1 + j] = parts[1 + j], parts[1 + i]
            return "\n      - name: ".join(parts)
        self.assertEqual(check_python_linux_shellcheck_is_pinned(self.text), [])
        self.assertTrue(check_python_linux_shellcheck_is_pinned(mutate_job(self.text, PY_LINUX, swap)))

    # -- the macOS part ----------------------------------------------------------------------------
    def test_the_real_macos_runner_is_the_pinned_pymac_switch(self):
        runs_on = d._job_level(d._job_blocks(self.text)[PY_MACOS], "runs-on")
        self.assertEqual(
            runs_on,
            "${{ needs.changes.outputs.pymac == 'true' && needs.rust-fmt.result != 'failure' && "
            "(needs.changes.outputs.sh_pymac == 'true' && 'nostromo-macos-vm' || 'macos-26') || 'ubuntu-24.04' }}")

    def test_macos_always_linux_fails(self):
        self.bite(check_python_macos_part, PY_MACOS, d.PYMAC_RUNS_ON, "ubuntu-24.04")

    def test_macos_always_macos_fails(self):
        # The switch is the point: a PR that cannot affect the macOS-only set must not wait for a
        # macOS runner to run zero steps.
        self.bite(check_python_macos_part, PY_MACOS, d.PYMAC_RUNS_ON, "macos-26")

    def test_unpinning_macos_fails(self):
        self.bite(check_python_macos_part, PY_MACOS, "'macos-26'", "'macos-latest'")
        self.bite(check_python_macos_part, PY_MACOS, "'macos-26'", "'macos-26-xlarge'")

    def test_the_macos_switch_on_another_output_fails(self):
        for other in ("code", "mac", "kit", "ios", "swift"):
            with self.subTest(output=other):
                self.bite(check_python_macos_part, PY_MACOS, "outputs.pymac == 'true' &&",
                          "outputs.%s == 'true' &&" % other)

    def test_the_macos_switch_with_the_labels_swapped_or_loose_fails(self):
        self.bite(check_python_macos_part, PY_MACOS, "|| 'macos-26') || 'ubuntu-24.04'", "|| 'ubuntu-24.04') || 'macos-26'")
        self.bite(check_python_macos_part, PY_MACOS, "sh_pymac == 'true' && 'nostromo-macos-vm' || 'macos-26'",
                  "sh_pymac == 'true' && 'macos-26' || 'nostromo-macos-vm'")
        self.bite(check_python_macos_part, PY_MACOS, "sh_pymac == 'true'", "sh_rest == 'true'")
        self.bite(check_python_macos_part, PY_MACOS, "pymac == 'true' &&", "pymac != 'false' &&")

    def test_every_macos_step_gate_is_load_bearing(self):
        self.drop_each(check_python_macos_part, PY_MACOS, "        if: %s\n" % d.PYMAC_GATE)

    def test_a_macos_step_gated_on_another_output_fails(self):
        step = "        if: %s\n" % d.PYMAC_GATE
        for bad in (d.CODE_GATE, "needs.changes.outputs.mac == 'true'", d.PYMAC_GATE + " && failure()",
                    "needs.changes.outputs.pymac != 'false'"):
            with self.subTest(gate=bad):
                self.bite(check_python_macos_part, PY_MACOS, step, "        if: %s\n" % bad)

    # -- what each part runs -----------------------------------------------------------------------
    def test_each_part_runs_its_own_target(self):
        for key, target in PY_TARGET.items():
            other = next(t for k, t in PY_TARGET.items() if k != key)
            for bad in (other, "python-test", "python-test-par"):
                with self.subTest(job=key, target=bad):
                    self.bite(check_python_parts_run_their_target_then_the_skip_check, key,
                              "make %s" % target, "make %s" % bad)

    def test_each_part_checks_the_skips_of_the_same_log(self):
        for key in PY_PARTS:
            with self.subTest(job=key):
                self.bite(check_python_parts_run_their_target_then_the_skip_check, key,
                          "ci_python_skips.py --log /tmp/pytests.txt", "ci_python_skips.py --log /tmp/other.txt")

    def test_each_part_runs_the_skip_check_after_the_tests_and_never_drops_it(self):
        skips = "          python3 scripts/ci_python_skips.py --log /tmp/pytests.txt\n"
        for key in PY_PARTS:
            with self.subTest(job=key):
                self.bite(check_python_parts_run_their_target_then_the_skip_check, key, skips, "")

                def before(block):
                    run = [ln for ln in block.splitlines(True) if "python-test-" in ln and "tee" in ln][0]
                    return block.replace(skips, "", 1).replace(run, skips + run, 1)
                self.assertTrue(check_python_parts_run_their_target_then_the_skip_check(
                    mutate_job(self.text, key, before)))

    def test_each_part_tees_the_log_and_sets_pipefail(self):
        for key in PY_PARTS:
            with self.subTest(job=key):
                self.bite(check_python_parts_run_their_target_then_the_skip_check, key, "          set -o pipefail\n", "")
                self.bite(check_python_parts_run_their_target_then_the_skip_check, key, " 2>&1 | tee /tmp/pytests.txt", "")

    # -- time limit and parallelism of the Linux part ----------------------------------------------
    def limit_bite(self, pattern, new):
        """Regex-replace inside the Linux job; the check must pass before and fail after."""
        check = check_python_linux_is_bounded_and_parallel
        self.assertEqual(check(self.text), [], "the real workflow must pass %s first" % check.__name__)
        mutated = mutate_job(self.text, PY_LINUX, lambda b: re.sub(pattern, lambda _: new, b))
        self.assertTrue(check(mutated), "%s did not notice %r -> %r" % (check.__name__, pattern, new))

    def test_linux_without_a_bounded_job_timeout_fails(self):
        line = r"(?m)^    timeout-minutes:.*\n"
        for bad in ("", "    timeout-minutes: 360\n", "    timeout-minutes: 21\n", "    timeout-minutes: 4\n",
                    "    timeout-minutes: 1\n", "    timeout-minutes: ${{ vars.LIMIT }}\n"):
            with self.subTest(line=bad):
                self.limit_bite(line, bad)

    def test_a_step_timeout_is_not_a_job_timeout(self):
        self.limit_bite(r"(?m)^    timeout-minutes:", "        timeout-minutes:")

    def test_linux_without_a_positive_py_jobs_fails(self):
        for bad in ("", " PY_JOBS=0", " PY_JOBS=", " PY_JOBS=$(nproc)"):
            with self.subTest(argument=bad):
                self.limit_bite(r" PY_JOBS=\d+", bad)

    def test_any_positive_job_count_and_a_timeout_at_either_bound_pass(self):
        for jobs, minutes in ((1, 5), (12, 20)):
            with self.subTest(jobs=jobs, minutes=minutes):
                def change(block):
                    block = re.sub(r"PY_JOBS=\d+", "PY_JOBS=%d" % jobs, block)
                    return re.sub(r"(?m)^    timeout-minutes: \d+", "    timeout-minutes: %d" % minutes, block)
                m = re.search(r"(?ms)^  %s:\n.*?(?=^  [A-Za-z0-9_-]+:\n|\Z)" % PY_LINUX, self.text)
                changed = self.text[:m.start()] + change(m.group(0)) + self.text[m.end():]
                self.assertEqual(check_python_linux_is_bounded_and_parallel(changed), [])

    # -- dispatch selection ------------------------------------------------------------------------
    def test_every_python_job_is_selected_by_exactly_all_and_python(self):
        for key in (PY_LINUX, PY_MACOS, PY_AGGREGATE):
            for bad in ('["all","rust"]', '["python"]', '["all","python","kit"]', '["all","swift"]'):
                with self.subTest(job=key, selectors=bad):
                    mutated = self.bite(check_python_jobs_are_selected_by_the_python_group, key, '["all","python"]', bad)
                    self.assertTrue(d.check_job_if_selects_by_only_input(mutated))


class RustFormatRunnerBitesTests(unittest.TestCase):
    """A failed `Rust format` must not take a macOS runner: every macOS-capable job's `runs-on` also
    requires `needs.rust-fmt.result != 'failure'` before it picks `macos-26`. Each job's own runner
    check (the exact expression) must notice the guard going missing, being weakened or moving."""

    GUARD = "needs.rust-fmt.result != 'failure'"
    # job key -> the check that pins that job's exact runs-on expression
    RUNNER_CHECKS = {
        d.SHARD_JOB: check_runs_on_follows_the_classifier,
        "swift-tests-kit": check_runs_on_follows_the_classifier,
        "ios-simulator-build": check_runs_on_follows_the_classifier,
        PY_MACOS: check_python_macos_part,
        RUST_MACOS: check_rust_macos_job,
    }

    def setUp(self):
        self.text = CI_YML.read_text()

    def test_the_real_workflow_passes_every_runner_check(self):
        for key, check in self.RUNNER_CHECKS.items():
            with self.subTest(job=key):
                self.assertEqual(check(self.text), [])

    def test_every_macos_capable_runner_expression_carries_the_format_guard(self):
        blocks = d._job_blocks(self.text)
        for key in self.RUNNER_CHECKS:
            runs_on = d._job_level(blocks[key], "runs-on")
            with self.subTest(job=key):
                self.assertIn(self.GUARD, runs_on)
                self.assertLess(runs_on.index(self.GUARD), runs_on.index("'macos-26'"))
                self.assertIn("'ubuntu-24.04'", runs_on)

    def test_dropping_the_format_guard_fails(self):
        for key, check in self.RUNNER_CHECKS.items():
            with self.subTest(job=key):
                self.assertEqual(check(self.text), [])
                self.assertTrue(check(mutate_job(self.text, key, lambda b: b.replace(" && " + self.GUARD, "", 1))))

    def test_weakening_or_misplacing_the_format_guard_fails(self):
        for key, check in self.RUNNER_CHECKS.items():
            for bad in ("needs.rust-fmt.result == 'success'", "needs.rust-fmt.result != 'cancelled'",
                        "needs.rust-clippy.result != 'failure'"):
                with self.subTest(job=key, guard=bad):
                    self.assertEqual(check(self.text), [])
                    self.assertTrue(check(mutate_job(self.text, key, lambda b: b.replace(self.GUARD, bad, 1))))

    def test_a_runner_switch_that_loses_its_classifier_output_fails(self):
        # The guard adds a condition; it does not replace the classifier's own output.
        for key, check in self.RUNNER_CHECKS.items():
            out = d.OWN_OUTPUT.get(key) or {PY_MACOS: "pymac", RUST_MACOS: "rsmac"}[key]
            with self.subTest(job=key):
                self.assertEqual(check(self.text), [])
                self.assertTrue(check(mutate_job(
                    self.text, key, lambda b: b.replace("needs.changes.outputs.%s == 'true' && " % out, "", 1))))

    def test_the_linux_jobs_and_the_aggregates_have_no_runner_switch(self):
        blocks = d._job_blocks(self.text)
        for key in d.RUST_LINUX_PARTS + (PY_LINUX, PY_AGGREGATE, "build", d.MAC_AGGREGATE):
            with self.subTest(job=key):
                self.assertEqual(d._job_level(blocks[key], "runs-on"), "ubuntu-24.04")

    def test_the_stop_step_is_not_mistaken_for_a_classifier_gated_step(self):
        # `_part_steps` lets exactly the stop step through; any other ungated step still fails.
        self.assertEqual(check_python_macos_part(self.text), [])
        self.assertEqual(check_rust_macos_job(self.text), [])
        for key, check in ((PY_MACOS, check_python_macos_part), (RUST_MACOS, check_rust_macos_job)):
            extra = "      - name: Something else\n        if: needs.rust-fmt.result == 'failure'\n        run: true\n"
            with self.subTest(job=key):
                self.assertTrue(check(mutate_job(self.text, key, lambda b: b + extra)))

    def test_the_required_check_names_do_not_change(self):
        self.assertEqual(check_required_names_are_produced(self.text), [])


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
