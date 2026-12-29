"""Workflow policy for the self-hosted macOS pool (label `nostromo-macos-vm`).

This repository is PUBLIC. A self-hosted runner executes whatever a workflow tells it to, so the
only safe arrangement is: the label is written in exactly one file, in exactly seven `runs-on`
lines, behind a switch that is off unless a repo variable turns it on, in a workflow that fork pull
requests cannot reach with elevated rights. The runtime rules live in scripts/selfhosted/trust.py
(tests/ci_policy/test_ci_mac_runner.py); this module guards the workflow text.

The shape of `ci.yml` these tests pin:

* seven jobs may take the pool: `rust-macos` (sh_rest, gate rsmac), `python-tooling-macos` (sh_pymac,
  gate pymac), `swift-tests-mac-shard` (sh_mac, gate mac), `mac-bundle-check` (sh_rest, gate bundle),
  `swift-tests-kit` (sh_rest, gate kit), `ios-simulator-build` and `tvos-simulator-build` (sh_rest,
  gate ios). Each `runs-on` is exactly
  `${{ needs.changes.outputs.<gate> == 'true' && needs.rust-fmt.result != 'failure' &&
  (needs.changes.outputs.<sh> == 'true' && 'nostromo-macos-vm' || 'macos-26') || 'ubuntu-24.04' }}`;
* the `changes` job has a `Choose macOS runner pool` step (`id: pool`, after `classify`) that sets
  `sh_pymac`, `sh_mac`, `sh_rest` and can never fail the job; with the variable unset every job runs on
  exactly the runner it ran on before. Its `env:` hands the script `BUNDLE` (the classifier's `bundle`
  output), so the bundle job is counted on its own gate.

Each rule is a check over the workflow files (`{file name: text}`) that returns a list of violations.
Every check is proven three ways: the real files pass it; a synthetic good workflow passes it and
each mutation of that workflow (made in memory) fails it; and additive mutations of the real files
add violations on top of whatever the real files already have. No YAML parser: stdlib only.

The suite never skips (`python-tooling-linux` fails on any reported skip).

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_self_hosted_runners.py' -v
"""

import ast
import itertools
import re
import unittest
from pathlib import Path

import test_ci_dispatch as d
import test_swift_runner_choice as s
from workflow_steps import with_inputs

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"
LABEL = "nostromo-macos-vm"
CI = "ci.yml"

# job key -> (output that picks the pool, path gate that picks a macOS runner at all)
POOL_JOBS = {
    "rust-macos": ("sh_rest", "rsmac"),
    "python-tooling-macos": ("sh_pymac", "pymac"),
    "swift-tests-mac-shard": ("sh_mac", "mac"),
    "mac-bundle-check": ("sh_rest", "bundle"),
    "swift-tests-kit": ("sh_rest", "kit"),
    "ios-simulator-build": ("sh_rest", "ios"),
    "tvos-simulator-build": ("sh_rest", "ios"),
}
SH_OUTPUTS = ("sh_pymac", "sh_mac", "sh_rest")
POOL_STEP = "Choose macOS runner pool"
MAX_TIMEOUT_MIN = 60
UNTRUSTED_TRIGGERS = ("workflow_run", "issue_comment", "schedule", "pull_request_target")
HOSTED_MAC, LINUX = "macos-26", "ubuntu-24.04"


def runs_on(gate, sh):
    return (
        "${{ needs.changes.outputs.%s == 'true' && needs.rust-fmt.result != 'failure' && "
        "(needs.changes.outputs.%s == 'true' && '%s' || '%s') || '%s' }}" % (gate, sh, LABEL, HOSTED_MAC, LINUX)
    )


def workflow_files(directory=WORKFLOWS):
    return {p.name: p.read_text() for p in sorted(directory.glob("*.y*ml"))}


# ---------------------------------------------------------------------------
# Text helpers
# ---------------------------------------------------------------------------

def _triggers(text):
    """The comment-free text of the top-level `on:` (a block or an inline value)."""
    stripped = d._strip_comments(text)
    m = re.search(r"(?m)^(?:on|\"on\"|'on'):[ \t]*(\S.*?)[ \t]*$", stripped)
    if m:
        return m.group(1)
    body = d._top_level_block(text, "on")
    return "\n".join(body) if body else ""


def _job_steps(text, job):
    return d._steps_of(d._job_blocks(text).get(job, ""))


def _step_field(step, key):
    m = re.search(r"(?m)^(?:      - |        )%s:[ \t]*(.*?)[ \t]*$" % re.escape(key), step)
    return None if m is None else m.group(1)


def _step_env(step):
    out, inside = {}, False
    for line in step.splitlines():
        if re.match(r"^        env:[ \t]*$", line):
            inside = True
        elif inside:
            m = re.match(r"^          ([A-Za-z_][A-Za-z0-9_]*):[ \t]*(.*?)[ \t]*$", line)
            if m:
                out[m.group(1)] = m.group(2)
            elif line.strip() and len(line) - len(line.lstrip()) < 10:
                inside = False
    return out


def _step_run(step):
    lines, inside = [], False
    for line in step.splitlines():
        if inside:
            if line.strip() and len(line) - len(line.lstrip()) < 10:
                break
            lines.append(line.strip())
        elif re.match(r"^        run:[ \t]*[|>][-+]?[ \t]*$", line):
            inside = True
        elif re.match(r"^        run:[ \t]*\S", line):
            return [line.split("run:", 1)[1].strip()]
    return [l for l in lines if l]


# ---------------------------------------------------------------------------
# Checks: each takes {file name: text} and returns a list of violations
# ---------------------------------------------------------------------------

def check_label_is_confined_to_the_seven_runs_on_lines(files):
    out = []
    for name, text in files.items():
        if name != CI and LABEL in text:
            out.append("%s mentions %s; only %s may" % (name, LABEL, CI))
    ci = files.get(CI)
    if ci is None:
        return out + ["%s is missing" % CI]
    blocks = d._job_blocks(ci)
    accounted = 0
    for job, (sh, gate) in POOL_JOBS.items():
        block = blocks.get(job)
        if block is None:
            out.append("job `%s` is missing" % job)
            continue
        got = d._job_level(block, "runs-on")
        if got != runs_on(gate, sh):
            out.append("job `%s` runs-on is %r, expected %r" % (job, got, runs_on(gate, sh)))
        else:
            accounted += got.count(LABEL)
    if d._strip_comments(ci).count(LABEL) != accounted:
        out.append("%s appears in %s outside the runs-on of the seven pool jobs" % (LABEL, CI))
    return out


def check_no_untrusted_trigger_can_reach_the_pool(files):
    out = []
    for name, text in files.items():
        triggers = _triggers(text)
        if re.search(r"\bpull_request_target\b", triggers):
            out.append("%s has a pull_request_target trigger" % name)
        risky = [t for t in UNTRUSTED_TRIGGERS if re.search(r"\b%s\b" % t, triggers)]
        if risky and LABEL in text:
            out.append("%s has trigger(s) %s and mentions %s" % (name, ", ".join(risky), LABEL))
    return out


def check_ci_has_no_secrets(files):
    stripped = d._strip_comments(files.get(CI, ""))
    return [
        "%s uses secrets (%r)" % (CI, m.group(0))
        for m in re.finditer(r"\bsecrets\s*(?:\.|\[|:\s*inherit)", stripped)
    ]


def check_pool_jobs_do_not_persist_credentials(files):
    out = []
    for job in POOL_JOBS:
        checkouts = [st for st in _job_steps(files.get(CI, ""), job) if re.search(r"uses:\s*actions/checkout@", st)]
        if not checkouts:
            out.append("job `%s` has no actions/checkout step to check" % job)
        for st in checkouts:
            if with_inputs(st).get("persist-credentials") != "false":
                out.append("job `%s` has an actions/checkout without `persist-credentials: false`" % job)
    return out


def _permissions_of(block):
    """(inline value, {key: value}) of a job's `permissions:`; None when there is none."""
    lines = block.splitlines()
    for i, line in enumerate(lines):
        m = re.match(r"^    permissions:[ \t]*(.*?)[ \t]*$", line)
        if not m:
            continue
        children = {}
        for nxt in lines[i + 1:]:
            if not nxt.strip():
                continue
            if len(nxt) - len(nxt.lstrip()) <= 4:
                break
            cm = re.match(r"^\s+([A-Za-z-]+):[ \t]*(.*?)[ \t]*$", nxt)
            if cm:
                children[cm.group(1)] = cm.group(2)
        return m.group(1), children
    return None


def check_only_the_changes_job_has_permissions(files):
    ci = files.get(CI, "")
    out = []
    if d._top_level_block(ci, "permissions") != ["  contents: read"]:
        out.append("workflow-level permissions are not exactly `contents: read`: %r" % d._top_level_block(ci, "permissions"))
    blocks = d._job_blocks(ci)
    for job, block in blocks.items():
        perms = _permissions_of(block)
        if job != "changes":
            if perms is not None:
                out.append("job `%s` has its own permissions" % job)
            continue
        if perms is None:
            out.append("job `changes` has no permissions block")
        elif perms[0] != "" or perms[1] != {"contents": "read", "actions": "read"}:
            out.append("job `changes` permissions are %r, expected exactly contents: read and actions: read" % (perms,))
    if "changes" not in blocks:
        out.append("job `changes` is missing")
    return out


# The only lines the pool step's script may hold besides the call: a default and a guarded write per key.
def _default_line(key):
    return 'echo "%s=false" >> "$GITHUB_OUTPUT"' % key


def _guarded_write(key):
    return ("if printf '%%s\\n' \"$out\" | grep -qx '%s=true'; then echo \"%s=true\" >> \"$GITHUB_OUTPUT\"; fi"
            % (key, key))


def check_the_pool_step_cannot_fail_the_job_and_trusts_nothing(files):
    ci = files.get(CI, "")
    changes = d._job_blocks(ci).get("changes", "")
    steps = d._steps_of(changes)
    ids = [_step_field(st, "id") for st in steps]
    names = [_step_field(st, "name") for st in steps]
    out = []
    pool_idx = [i for i, n in enumerate(names) if n == POOL_STEP]
    if len(pool_idx) != 1:
        return ["the `changes` job needs exactly one step named %r" % POOL_STEP]
    pool = steps[pool_idx[0]]
    if ids[pool_idx[0]] != "pool":
        out.append("the pool step's id is %r, expected `pool`" % ids[pool_idx[0]])
    if "classify" not in ids:
        out.append("the `classify` step is missing")
    elif ids.index("classify") > pool_idx[0]:
        out.append("the pool step runs before the `classify` step")
    # test_ci_dispatch.py forbids continue-on-error anywhere in ci.yml: the step cannot fail by its
    # shape instead (below), so a `continue-on-error` here would be a second, disallowed mechanism.
    if _step_field(pool, "continue-on-error") is not None:
        out.append("the pool step has `continue-on-error`; the step must be unable to fail by its shape instead")
    env = _step_env(pool)
    for key, want in (("TIER", "${{ vars.SELF_HOSTED_MACOS }}"), ("VARS_JSON", "${{ toJSON(vars) }}"),
                      ("GH_TOKEN", "${{ github.token }}"),
                      ("BUNDLE", "${{ steps.classify.outputs.bundle }}")):
        if env.get(key) != want:
            out.append("pool step env %s is %r, expected %r" % (key, env.get(key), want))
    run = _step_run(pool)
    if any("${{" in line for line in run):
        out.append("the pool step interpolates `${{` inside run: (inputs go through env: only)")
    calls = [i for i, line in enumerate(run) if "scripts/ci_mac_runner.py decide" in line]
    if len(calls) != 1:
        return out + ["the pool step must call scripts/ci_mac_runner.py decide exactly once"]
    call = calls[0]
    if not run[call].rstrip().endswith("|| true"):
        out.append("the call to ci_mac_runner.py is not followed by `|| true`")
    for i, line in enumerate(run):
        if i == call or line in [_default_line(k) for k in SH_OUTPUTS]:
            continue
        if line not in [_guarded_write(k) for k in SH_OUTPUTS]:
            out.append("the pool step has a command that could fail the job: %r (allowed: the three defaults, "
                       "the `|| true` call, and one-line `if ... grep -qx 'sh_x=true'; then echo ...; fi`)" % line)
    for key in SH_OUTPUTS:
        default = [
            i for i, line in enumerate(run)
            if re.search(r"""echo\s+["']%s=false["']\s*>>\s*["']?\$GITHUB_OUTPUT["']?\s*$""" % key, line)
        ]
        if not default:
            out.append("the pool step never writes `%s=false` to $GITHUB_OUTPUT" % key)
        elif min(default) > call:
            out.append("`%s=false` is written only after the call to ci_mac_runner.py" % key)
        grep_lines = [
            i for i, line in enumerate(run) if re.search(r"""grep\s+-qx\s+'%s=true'""" % key, line)
        ]
        writes = [
            i for i, line in enumerate(run)
            if re.search(r"""echo\s+["']%s=true["']\s*>>""" % key, line)
        ]
        if not writes:
            out.append("the pool step never writes `%s=true`" % key)
        for w in writes:
            if not any(w - 2 <= g <= w for g in grep_lines):
                out.append("`%s=true` is written without an exact `grep -qx '%s=true'` guard" % (key, key))
            if w < call:
                out.append("`%s=true` is written before the call to ci_mac_runner.py" % key)
    for i, line in enumerate(run):
        if "grep" in line and "sh_" in line and not re.search(r"""grep\s+-qx\s+'sh_(pymac|mac|rest)=true'""", line):
            out.append("a grep on the pool's output is not the exact `grep -qx 'sh_<x>=true'` form: %r" % line)
        for m in re.finditer(r"""echo\s+["']?(sh_(?:pymac|mac|rest))=true""", line):
            if not re.search(r"""grep\s+-qx\s+'%s=true'""" % m.group(1), " ".join(run[max(0, i - 2):i + 1])):
                out.append("`%s=true` is written without its own exact guard" % m.group(1))
    for key in SH_OUTPUTS:
        want = "${{ steps.pool.outputs.%s }}" % key
        if not re.search(r"(?m)^      %s:[ \t]*%s[ \t]*$" % (key, re.escape(want)), changes):
            out.append("the `changes` outputs lack `%s: %s`" % (key, want))
    return sorted(set(out))


def check_pool_jobs_have_a_timeout(files):
    out = []
    blocks = d._job_blocks(files.get(CI, ""))
    for job in POOL_JOBS:
        value = d._job_level(blocks.get(job, ""), "timeout-minutes")
        if value is None or not value.isdigit() or not 0 < int(value) <= MAX_TIMEOUT_MIN:
            out.append("job `%s` timeout-minutes is %r, expected 1..%d" % (job, value, MAX_TIMEOUT_MIN))
    return out


def check_required_check_names_are_unchanged(files):
    return s.check_required_names_are_produced(files.get(CI, ""))


# --- the runner each expression yields --------------------------------------------------------

_TOKEN = re.compile(r"\s*(?:(?P<str>'[^']*')|(?P<op>==|!=|&&|\|\||\(|\))|(?P<id>[A-Za-z_][A-Za-z0-9_.-]*))")


def _truthy(value):
    return value not in (False, "", 0, None)


def evaluate(expr, context):
    """Value of a GitHub `${{ ... }}` expression limited to literals, dotted names, ==, !=, &&, || and
    parentheses. Names come from `context`; `==` on strings ignores case; `&&` yields its left operand
    when that is falsy and its right one otherwise; `||` yields its left operand when truthy."""
    m = re.fullmatch(r"\s*\$\{\{(.*)\}\}\s*", expr, re.S)
    if m is None:
        raise ValueError("not an expression: %r" % expr)
    src, pos, tokens = m.group(1), 0, []
    while src[pos:].strip():
        t = _TOKEN.match(src, pos)
        if t is None:
            raise ValueError("cannot read %r" % src[pos:])
        pos = t.end()
        kind = t.lastgroup
        tokens.append((kind, t.group(kind)))
    state = {"i": 0}

    def peek():
        return tokens[state["i"]] if state["i"] < len(tokens) else (None, None)

    def take():
        tok = peek()
        state["i"] += 1
        return tok

    def primary():
        kind, text = take()
        if kind == "str":
            return text[1:-1]
        if kind == "id":
            if text not in context:
                raise ValueError("unknown name %r" % text)
            return context[text]
        if (kind, text) == ("op", "("):
            value = or_()
            if take() != ("op", ")"):
                raise ValueError("missing )")
            return value
        raise ValueError("unexpected %r" % (text,))

    def eq():
        left = primary()
        kind, text = peek()
        if kind == "op" and text in ("==", "!="):
            take()
            right = primary()
            same = str(left).lower() == str(right).lower()
            return same if text == "==" else not same
        return left

    def and_():
        value = eq()
        while peek() == ("op", "&&"):
            take()
            right = eq()
            value = right if _truthy(value) else value
        return value

    def or_():
        value = and_()
        while peek() == ("op", "||"):
            take()
            right = and_()
            value = value if _truthy(value) else right
        return value

    result = or_()
    if state["i"] != len(tokens):
        raise ValueError("trailing tokens")
    return result


def expected_runner(gate_value, fmt_result, sh_value):
    if gate_value == "true" and fmt_result != "failure":
        return LABEL if sh_value == "true" else HOSTED_MAC
    return LINUX


def _contexts(gate, sh):
    for gv, fmt, sv in itertools.product(("", "true", "false"), ("success", "failure", "skipped", "cancelled"),
                                         ("", "true", "false")):
        yield (gv, fmt, sv), {
            "needs.changes.outputs.%s" % gate: gv,
            "needs.changes.outputs.%s" % sh: sv,
            "needs.rust-fmt.result": fmt,
        }


def check_each_runs_on_yields_the_runner_the_switch_promises(files):
    out = []
    blocks = d._job_blocks(files.get(CI, ""))
    for job, (sh, gate) in POOL_JOBS.items():
        expr = d._job_level(blocks.get(job, ""), "runs-on") or ""
        try:
            for (gv, fmt, sv), ctx in _contexts(gate, sh):
                got = evaluate(expr, ctx)
                if got != expected_runner(gv, fmt, sv):
                    out.append("job `%s`: %s=%r rust-fmt=%r %s=%r yields %r, expected %r" % (
                        job, gate, gv, fmt, sh, sv, got, expected_runner(gv, fmt, sv)))
                    break
        except ValueError as exc:
            out.append("job `%s`: runs-on cannot be evaluated (%s)" % (job, exc))
    return out


CHECKS = {
    "label confined to the seven runs-on lines": check_label_is_confined_to_the_seven_runs_on_lines,
    "no untrusted trigger can reach the pool": check_no_untrusted_trigger_can_reach_the_pool,
    "ci.yml has no secrets": check_ci_has_no_secrets,
    "pool jobs do not persist credentials": check_pool_jobs_do_not_persist_credentials,
    "only the changes job has permissions": check_only_the_changes_job_has_permissions,
    "the pool step cannot fail the job": check_the_pool_step_cannot_fail_the_job_and_trusts_nothing,
    "pool jobs have a timeout": check_pool_jobs_have_a_timeout,
    "required check names are unchanged": check_required_check_names_are_unchanged,
    "each runs-on yields the promised runner": check_each_runs_on_yields_the_runner_the_switch_promises,
}


# ---------------------------------------------------------------------------
# A synthetic good workflow set
# ---------------------------------------------------------------------------

SHA = "11d5960a326750d5838078e36cf38b85af677262"

CHANGES_JOB = """\
  changes:
    name: Detect changed paths
    runs-on: ubuntu-24.04
    timeout-minutes: 5
    # The only job with its own permissions.
    permissions:
      contents: read
      actions: read
    outputs:
      mac: ${{ steps.classify.outputs.mac }}
      kit: ${{ steps.classify.outputs.kit }}
      ios: ${{ steps.classify.outputs.ios }}
      code: ${{ steps.classify.outputs.code }}
      pymac: ${{ steps.classify.outputs.pymac }}
      rsmac: ${{ steps.classify.outputs.rsmac }}
      bundle: ${{ steps.classify.outputs.bundle }}
      archive: ${{ steps.classify.outputs.archive }}
      sh_pymac: ${{ steps.pool.outputs.sh_pymac }}
      sh_mac: ${{ steps.pool.outputs.sh_mac }}
      sh_rest: ${{ steps.pool.outputs.sh_rest }}

    steps:
      - uses: actions/checkout@%(sha)s # v4.4.0
        with:
          fetch-depth: 2

      - name: Classify changed paths
        id: classify
        env:
          EVENT_NAME: ${{ github.event_name }}
        run: |
          mac=true
          echo "mac=$mac" >> "$GITHUB_OUTPUT"

      # Every output is `false` before the script runs.
      - name: Choose macOS runner pool
        id: pool
        env:
          EVENT_NAME: ${{ github.event_name }}
          REF: ${{ github.ref }}
          REPO: ${{ github.repository }}
          HEAD_REPO: ${{ github.event.pull_request.head.repo.full_name }}
          ACTOR: ${{ github.actor }}
          PR_AUTHOR: ${{ github.event.pull_request.user.login }}
          TIER: ${{ vars.SELF_HOSTED_MACOS }}
          VARS_JSON: ${{ toJSON(vars) }}
          GH_TOKEN: ${{ github.token }}
          MAC: ${{ steps.classify.outputs.mac }}
          BUNDLE: ${{ steps.classify.outputs.bundle }}
        run: |
          # shellcheck disable=SC2129
          echo "sh_pymac=false" >> "$GITHUB_OUTPUT"
          echo "sh_mac=false" >> "$GITHUB_OUTPUT"
          echo "sh_rest=false" >> "$GITHUB_OUTPUT"
          out=$(python3 -I scripts/ci_mac_runner.py decide) || true
          if printf '%%s\\n' "$out" | grep -qx 'sh_pymac=true'; then echo "sh_pymac=true" >> "$GITHUB_OUTPUT"; fi
          if printf '%%s\\n' "$out" | grep -qx 'sh_mac=true'; then echo "sh_mac=true" >> "$GITHUB_OUTPUT"; fi
          if printf '%%s\\n' "$out" | grep -qx 'sh_rest=true'; then echo "sh_rest=true" >> "$GITHUB_OUTPUT"; fi
""" % {"sha": SHA}

POOL_JOB = """\
  %(job)s:
    needs: [changes, rust-fmt]
    name: %(name)s
    runs-on: %(runs_on)s
    timeout-minutes: %(timeout)d
    steps:
      - name: Stop when Rust format failed
        if: needs.rust-fmt.result == 'failure'
        run: exit 1

      - uses: actions/checkout@%(sha)s # v4.4.0
        with:
          persist-credentials: false

      - name: Build
        run: make something
"""

PLAIN_JOB = """\
  %(job)s:
    name: %(name)s
    runs-on: ubuntu-24.04
    timeout-minutes: 15
    steps:
      - uses: actions/checkout@%(sha)s # v4.4.0
      - run: make something
"""

NAMES = {
    "rust-fmt": "Rust format", "rust-clippy": "Rust clippy", "rust-test": "Rust tests", "build": "Build & Lint",
    "python-tooling": "Python tooling tests", "swift-tests-mac": "Swift tests (Mac app)",
    "swift-tests-kit": "Swift tests (NostromoKit)", "ios-simulator-build": "iOS simulator build",
    "rust-macos": "Rust macOS", "python-tooling-macos": "Python tooling tests (macOS-only set)",
    "swift-tests-mac-shard": "Mac tests shard", "mac-bundle-check": "Distributed app bundle",
    "tvos-simulator-build": "tvOS simulator build",
}


def synthetic_ci():
    head = (
        "name: CI\n\non:\n  push:\n    branches: [main]\n  pull_request:\n    branches: [main]\n"
        "  workflow_dispatch:\n\npermissions:\n  contents: read\n\nenv:\n  CARGO_TERM_COLOR: always\n\njobs:\n"
    )
    parts = [head, CHANGES_JOB]
    for job in ("rust-fmt", "rust-clippy", "rust-test", "build", "python-tooling", "swift-tests-mac"):
        parts.append("\n" + PLAIN_JOB % {"job": job, "name": NAMES[job], "sha": SHA})
    for job, (sh, gate) in POOL_JOBS.items():
        parts.append("\n" + POOL_JOB % {"job": job, "name": NAMES[job], "runs_on": runs_on(gate, sh),
                                        "timeout": 45, "sha": SHA})
    return "".join(parts)


def synthetic_files():
    return {
        CI: synthetic_ci(),
        "rerun.yml": (
            "name: Rerun\n\non:\n  workflow_run:\n    workflows: [CI]\n    types: [completed]\n\n"
            "permissions:\n  actions: write\n\njobs:\n  rerun:\n    runs-on: ubuntu-24.04\n"
            "    steps:\n      - run: echo hi\n"
        ),
        "nightly.yml": (
            "name: Nightly\n\non:\n  schedule:\n    - cron: '0 3 * * *'\n  workflow_dispatch:\n\n"
            "jobs:\n  job:\n    runs-on: macos-26\n    steps:\n      - run: echo hi\n"
        ),
    }


def sub(text, old, new, count=1):
    """Replace `old`, failing loudly when it is absent so a mutation can never silently do nothing."""
    assert old in text, "mutation target not found: %r" % old
    return text.replace(old, new, count)


def in_job(text, job, old, new):
    m = re.search(r"(?ms)^  %s:\n.*?(?=^  [A-Za-z0-9_-]+:\n|\Z)" % re.escape(job), text)
    assert m, "job %s not found" % job
    return text[:m.start()] + sub(m.group(0), old, new) + text[m.end():]


def ci_mutation(fn):
    def apply(files):
        return dict(files, **{CI: fn(files[CI])})
    return apply


def in_ci(old, new, count=1):
    return ci_mutation(lambda t: sub(t, old, new, count))


def job_edit(job, old, new):
    return ci_mutation(lambda t: in_job(t, job, old, new))


def add_file(name, text):
    return lambda files: dict(files, **{name: text})


def append_job(text_):
    return ci_mutation(lambda t: t.rstrip("\n") + "\n\n" + text_)


POOL_EXPR_KIT = runs_on("kit", "sh_rest")
POOL_STEP_RUN_CALL = "out=$(python3 -I scripts/ci_mac_runner.py decide) || true"
GREP_MAC = "grep -qx 'sh_mac=true'"

BITES = {
    "label confined to the seven runs-on lines": [
        ("the label in another workflow", add_file("evil.yml", "jobs:\n  x:\n    runs-on: %s\n" % LABEL)),
        ("the label in a comment of another workflow", add_file("evil.yml", "# runs on %s someday\nname: x\n" % LABEL)),
        ("the label in an eighth job", job_edit("rust-test", "runs-on: ubuntu-24.04", "runs-on: ${{ 'nostromo-macos-vm' }}")),
        ("the label as a plain runs-on", job_edit("rust-test", "runs-on: ubuntu-24.04", "runs-on: nostromo-macos-vm")),
        ("the label in a step", job_edit("rust-test", "run: make something", "run: echo nostromo-macos-vm")),
        ("the label in the workflow env", in_ci("  CARGO_TERM_COLOR: always", "  CARGO_TERM_COLOR: always\n  POOL: nostromo-macos-vm")),
        ("the label in the changes job", in_ci("    timeout-minutes: 5\n", "    timeout-minutes: 5\n    # x\n    env:\n      P: nostromo-macos-vm\n")),
        ("a pool job without the label", job_edit("swift-tests-kit", "'nostromo-macos-vm' || ", "")),
        ("kit on the wrong sh output", job_edit("swift-tests-kit", "sh_rest", "sh_mac")),
        ("python on the wrong sh output", job_edit("python-tooling-macos", "sh_pymac", "sh_rest")),
        ("shard on the wrong sh output", job_edit("swift-tests-mac-shard", "sh_mac", "sh_rest")),
        ("kit on the wrong gate", job_edit("swift-tests-kit", "outputs.kit == 'true'", "outputs.ios == 'true'")),
        ("a gate dropped", job_edit("tvos-simulator-build", "needs.changes.outputs.ios == 'true' && ", "")),
        ("the rust-fmt guard dropped", job_edit("ios-simulator-build", "needs.rust-fmt.result != 'failure' && ", "")),
        ("the rust-fmt guard weakened", job_edit("ios-simulator-build", "!= 'failure'", "!= 'cancelled'")),
        ("the parentheses dropped", job_edit("rust-macos", "(needs.changes.outputs.sh_rest == 'true' && 'nostromo-macos-vm' || 'macos-26')",
                                            "needs.changes.outputs.sh_rest == 'true' && 'nostromo-macos-vm' || 'macos-26'")),
        ("the hosted fallback changed", job_edit("mac-bundle-check", "|| 'ubuntu-24.04'", "|| 'macos-26'")),
        ("a pool job missing", ci_mutation(lambda t: t.replace("  tvos-simulator-build:", "  tvos-simulator-build-x:"))),
        ("a trailing comment on the line", job_edit("rust-macos", "|| 'ubuntu-24.04' }}", "|| 'ubuntu-24.04' }}  # pool")),
    ],
    "no untrusted trigger can reach the pool": [
        ("pull_request_target in ci.yml", in_ci("  workflow_dispatch:\n", "  workflow_dispatch:\n  pull_request_target:\n    branches: [main]\n")),
        ("pull_request_target in another workflow",
         lambda f: dict(f, **{"nightly.yml": sub(f["nightly.yml"], "  workflow_dispatch:\n", "  pull_request_target:\n")})),
        ("an inline pull_request_target", add_file("inline.yml", "on: pull_request_target\njobs:\n  x:\n    runs-on: ubuntu-24.04\n")),
        ("an inline list with pull_request_target", add_file("inline.yml", "on: [push, pull_request_target]\njobs: {}\n")),
        ("the label in a workflow_run workflow", lambda f: dict(f, **{"rerun.yml": f["rerun.yml"] + "# nostromo-macos-vm\n"})),
        ("the label in a schedule workflow", lambda f: dict(f, **{"nightly.yml": sub(f["nightly.yml"], "runs-on: macos-26", "runs-on: nostromo-macos-vm")})),
        ("an issue_comment workflow with the label",
         add_file("comment.yml", "on:\n  issue_comment:\n    types: [created]\njobs:\n  x:\n    runs-on: ${{ 'nostromo-macos-vm' }}\n")),
        ("ci.yml gains a schedule", in_ci("  workflow_dispatch:\n", "  workflow_dispatch:\n  schedule:\n    - cron: '0 3 * * *'\n")),
        ("ci.yml gains an issue_comment trigger", in_ci("  workflow_dispatch:\n", "  workflow_dispatch:\n  issue_comment:\n    types: [created]\n")),
        ("ci.yml gains a workflow_run trigger", in_ci("  workflow_dispatch:\n", "  workflow_dispatch:\n  workflow_run:\n    workflows: [x]\n")),
    ],
    "ci.yml has no secrets": [
        ("a secret in a step env", job_edit("rust-test", "run: make something", "env:\n          T: ${{ secrets.TOKEN }}\n        run: make something")),
        ("a secret in the workflow env", in_ci("  CARGO_TERM_COLOR: always", "  CARGO_TERM_COLOR: always\n  T: ${{ secrets.TOKEN }}")),
        ("a bracketed secret", in_ci("  CARGO_TERM_COLOR: always", "  CARGO_TERM_COLOR: always\n  T: ${{ secrets['TOKEN'] }}")),
        ("the pool step reading the token from secrets", job_edit("changes", "GH_TOKEN: ${{ github.token }}", "GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}")),
        ("secrets inherited", append_job("  caller:\n    uses: o/r/.github/workflows/x.yml@main\n    secrets: inherit\n")),
    ],
    "pool jobs do not persist credentials": [
        ("the setting dropped from one job", job_edit("swift-tests-kit", "          persist-credentials: false\n", "          fetch-depth: 1\n")),
        ("the setting turned on", job_edit("rust-macos", "persist-credentials: false", "persist-credentials: true")),
        ("a checkout without with", job_edit("tvos-simulator-build", "        with:\n          persist-credentials: false\n", "")),
        ("a second checkout without it",
         job_edit("mac-bundle-check", "      - name: Build\n", "      - uses: actions/checkout@%s # v4\n        with:\n          path: other\n\n      - name: Build\n" % SHA)),
        ("no checkout step at all", job_edit("python-tooling-macos", "      - uses: actions/checkout@%s # v4.4.0\n        with:\n          persist-credentials: false\n" % SHA, "")),
    ],
    "only the changes job has permissions": [
        ("a write scope in a pool job", job_edit("rust-macos", "    timeout-minutes: 45\n", "    timeout-minutes: 45\n    permissions:\n      contents: write\n")),
        ("read-only permissions in a pool job", job_edit("rust-macos", "    timeout-minutes: 45\n", "    timeout-minutes: 45\n    permissions:\n      contents: read\n")),
        ("permissions in another job", job_edit("build", "    timeout-minutes: 15\n", "    timeout-minutes: 15\n    permissions: read-all\n")),
        ("an empty permissions block in another job", job_edit("build", "    timeout-minutes: 15\n", "    timeout-minutes: 15\n    permissions: {}\n")),
        ("changes gains a scope", job_edit("changes", "      actions: read\n", "      actions: read\n      pull-requests: write\n")),
        ("changes loses actions: read", job_edit("changes", "      actions: read\n", "")),
        ("changes gets actions: write", job_edit("changes", "      actions: read\n", "      actions: write\n")),
        ("changes gets contents: write", job_edit("changes", "      contents: read\n", "      contents: write\n")),
        ("changes loses its permissions", job_edit("changes", "    permissions:\n      contents: read\n      actions: read\n", "")),
        ("changes uses read-all", job_edit("changes", "    permissions:\n      contents: read\n      actions: read\n", "    permissions: read-all\n")),
        ("the workflow gains a scope", in_ci("permissions:\n  contents: read\n", "permissions:\n  contents: read\n  actions: read\n")),
        ("the workflow gains write", in_ci("permissions:\n  contents: read\n", "permissions:\n  contents: write\n")),
        ("the workflow loses its permissions", in_ci("permissions:\n  contents: read\n\n", "")),
    ],
    "the pool step cannot fail the job": [
        ("continue-on-error added", job_edit("changes", "        id: pool\n", "        id: pool\n        continue-on-error: true\n")),
        ("an extra command that can fail", job_edit("changes", POOL_STEP_RUN_CALL, POOL_STEP_RUN_CALL + "\n          cat /nonexistent")),
        ("set -e", job_edit("changes", "          echo \"sh_pymac=false\"", "          set -e\n          echo \"sh_pymac=false\"")),
        ("an exit", job_edit("changes", POOL_STEP_RUN_CALL, POOL_STEP_RUN_CALL + "\n          exit 1")),
        ("a guarded write that is not one line",
         job_edit("changes", "; then echo \"sh_mac=true\" >> \"$GITHUB_OUTPUT\"; fi", "; then\n            echo \"sh_mac=true\" >> \"$GITHUB_OUTPUT\"\n          fi")),
        ("`|| true` dropped", job_edit("changes", POOL_STEP_RUN_CALL, "out=$(python3 -I scripts/ci_mac_runner.py decide)")),
        ("a default dropped", job_edit("changes", '          echo "sh_mac=false" >> "$GITHUB_OUTPUT"\n', "")),
        ("a default written after the call",
         job_edit("changes", '          echo "sh_rest=false" >> "$GITHUB_OUTPUT"\n          ' + POOL_STEP_RUN_CALL,
                  "          " + POOL_STEP_RUN_CALL + '\n          echo "sh_rest=false" >> "$GITHUB_OUTPUT"')),
        ("a default of true", job_edit("changes", 'echo "sh_pymac=false"', 'echo "sh_pymac=true"')),
        ("an expression inside run", job_edit("changes", POOL_STEP_RUN_CALL, 'echo "${{ github.actor }}"\n          ' + POOL_STEP_RUN_CALL)),
        ("a grep that is not exact", job_edit("changes", GREP_MAC, "grep -q 'sh_mac=true'")),
        ("a grep without the key anchor", job_edit("changes", GREP_MAC, "grep -qx 'mac=true'")),
        ("a grep on the wrong key", job_edit("changes", GREP_MAC, "grep -qx 'sh_rest=true'")),
        ("a grep for a pattern", job_edit("changes", GREP_MAC, "grep -qxE 'sh_mac=.*'")),
        ("a write with no guard", job_edit("changes", POOL_STEP_RUN_CALL, POOL_STEP_RUN_CALL + '\n          echo "sh_mac=true" >> "$GITHUB_OUTPUT"')),
        ("the call missing", job_edit("changes", "scripts/ci_mac_runner.py decide", "scripts/other.py decide")),
        ("the BUNDLE input dropped",
         job_edit("changes", "          BUNDLE: ${{ steps.classify.outputs.bundle }}\n", "")),
        ("the BUNDLE input read from the mac gate",
         job_edit("changes", "BUNDLE: ${{ steps.classify.outputs.bundle }}", "BUNDLE: ${{ steps.classify.outputs.mac }}")),
        ("the classify step missing",
         job_edit("changes", "      - name: Classify changed paths\n        id: classify\n", "      - name: Classify changed paths\n        id: classify2\n")),
        ("the step renamed", job_edit("changes", "name: Choose macOS runner pool", "name: Choose runner")),
        ("the step id changed", job_edit("changes", "        id: pool\n", "        id: pools\n")),
        ("an output not exported", job_edit("changes", "      sh_rest: ${{ steps.pool.outputs.sh_rest }}\n", "")),
        ("an output wired to the classifier", job_edit("changes", "sh_mac: ${{ steps.pool.outputs.sh_mac }}", "sh_mac: ${{ steps.classify.outputs.mac }}")),
        ("TIER from another variable", job_edit("changes", "vars.SELF_HOSTED_MACOS", "vars.OTHER")),
        ("TIER from an input", job_edit("changes", "TIER: ${{ vars.SELF_HOSTED_MACOS }}", "TIER: ${{ github.event.inputs.tier }}")),
        ("VARS_JSON without the variables", job_edit("changes", "toJSON(vars)", "toJSON(github)")),
        ("GH_TOKEN from a secret", job_edit("changes", "GH_TOKEN: ${{ github.token }}", "GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}")),
        ("GH_TOKEN missing", job_edit("changes", "          GH_TOKEN: ${{ github.token }}\n", "")),
    ],
    "pool jobs have a timeout": [
        ("a timeout of 61", job_edit("rust-macos", "timeout-minutes: 45", "timeout-minutes: 61")),
        ("a timeout of 360", job_edit("tvos-simulator-build", "timeout-minutes: 45", "timeout-minutes: 360")),
        ("no timeout", job_edit("swift-tests-mac-shard", "    timeout-minutes: 45\n", "")),
        ("a timeout of zero", job_edit("mac-bundle-check", "timeout-minutes: 45", "timeout-minutes: 0")),
        ("an expression as the timeout", job_edit("ios-simulator-build", "timeout-minutes: 45", "timeout-minutes: ${{ inputs.t }}")),
    ],
    "required check names are unchanged": [
        ("Build & Lint renamed", job_edit("build", "name: Build & Lint", "name: Build and Lint")),
        ("NostromoKit renamed", job_edit("swift-tests-kit", "name: Swift tests (NostromoKit)", "name: Swift tests (Kit)")),
        ("iOS renamed", job_edit("ios-simulator-build", "name: iOS simulator build", "name: iOS build")),
        ("Detect changed paths renamed", job_edit("changes", "name: Detect changed paths", "name: Detect paths")),
        ("a required job removed", ci_mutation(lambda t: t.replace("  python-tooling:", "  python-tooling-x:"))),
    ],
    "each runs-on yields the promised runner": [
        ("the branches swapped", job_edit("swift-tests-kit", "'nostromo-macos-vm' || 'macos-26'", "'macos-26' || 'nostromo-macos-vm'")),
        ("the pool as the default", job_edit("swift-tests-kit", "(needs.changes.outputs.sh_rest == 'true' && 'nostromo-macos-vm' || 'macos-26')",
                                             "(needs.changes.outputs.sh_rest != 'true' && 'nostromo-macos-vm' || 'macos-26')")),
        ("the rust-fmt guard dropped", job_edit("tvos-simulator-build", "needs.rust-fmt.result != 'failure' && ", "")),
        ("the gate dropped", job_edit("rust-macos", "needs.changes.outputs.rsmac == 'true' && ", "")),
        ("the parentheses dropped", job_edit("rust-macos", "(needs.changes.outputs.sh_rest == 'true' && 'nostromo-macos-vm' || 'macos-26')",
                                            "needs.changes.outputs.sh_rest == 'true' && 'nostromo-macos-vm' || 'macos-26'")),
        ("the Linux fallback swapped for macos-26", job_edit("mac-bundle-check", "|| 'ubuntu-24.04'", "|| 'macos-26'")),
        ("the pool chosen by the gate instead of the switch", job_edit("python-tooling-macos", "outputs.sh_pymac == 'true'", "outputs.pymac == 'true'")),
        ("a syntax error", job_edit("rust-macos", "&& (needs", "&& ((needs")),
    ],
}

# Mutations that only ADD text, so they apply to the real files whatever their current state.
ADDITIVE_BITES = {
    "label confined to the seven runs-on lines": [
        ("the label in another workflow", add_file("evil.yml", "jobs:\n  x:\n    runs-on: %s\n" % LABEL)),
        ("the label in an eighth job", append_job("  evil:\n    runs-on: ${{ 'nostromo-macos-vm' }}\n    steps:\n      - run: echo\n")),
        ("the label in a step", append_job("  evil:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: echo nostromo-macos-vm\n")),
    ],
    "no untrusted trigger can reach the pool": [
        ("a pull_request_target workflow", add_file("evil.yml", "on:\n  pull_request_target:\njobs: {}\n")),
        ("an inline pull_request_target workflow", add_file("evil.yml", "on: pull_request_target\njobs: {}\n")),
        ("a workflow_run workflow with the label", add_file("evil.yml", "on:\n  workflow_run:\n    workflows: [CI]\njobs:\n  x:\n    runs-on: ${{ 'nostromo-macos-vm' }}\n")),
    ],
    "ci.yml has no secrets": [
        ("a secret in a new job", append_job("  evil:\n    runs-on: ubuntu-24.04\n    env:\n      T: ${{ secrets.TOKEN }}\n    steps:\n      - run: echo\n")),
    ],
    "only the changes job has permissions": [
        ("permissions in a new job", append_job("  evil:\n    runs-on: ubuntu-24.04\n    permissions:\n      contents: write\n    steps:\n      - run: echo\n")),
    ],
}


class SyntheticWorkflowTests(unittest.TestCase):
    def test_the_synthetic_good_workflow_passes_every_check(self):
        files = synthetic_files()
        for name, check in CHECKS.items():
            with self.subTest(name):
                self.assertEqual(check(files), [])

    def test_every_check_has_bites_tests(self):
        self.assertEqual(set(BITES), set(CHECKS))
        for name in CHECKS:
            self.assertTrue(BITES[name], name)

    def test_every_mutation_makes_its_check_fail(self):
        for name, mutations in BITES.items():
            for label, mutate in mutations:
                with self.subTest("%s: %s" % (name, label)):
                    mutated = mutate(synthetic_files())
                    self.assertNotEqual(mutated, synthetic_files(), "the mutation changed nothing")
                    self.assertTrue(CHECKS[name](mutated), "no violation reported")

    def test_a_label_in_a_comment_of_ci_yml_is_allowed(self):
        files = ci_mutation(lambda t: sub(t, "name: CI\n", "name: CI\n# the pool label is nostromo-macos-vm\n"))(synthetic_files())
        self.assertEqual(check_label_is_confined_to_the_seven_runs_on_lines(files), [])

    def test_a_comment_naming_the_dangerous_triggers_or_secrets_is_allowed(self):
        files = ci_mutation(lambda t: sub(
            t, "on:\n", "on:\n  # never pull_request_target, workflow_run or schedule; no secrets.TOKEN here\n"))(synthetic_files())
        self.assertEqual(check_no_untrusted_trigger_can_reach_the_pool(files), [])
        self.assertEqual(check_ci_has_no_secrets(files), [])

    def test_sixty_minutes_is_the_longest_allowed_timeout(self):
        ok = job_edit("rust-macos", "timeout-minutes: 45", "timeout-minutes: 60")(synthetic_files())
        self.assertEqual(check_pool_jobs_have_a_timeout(ok), [])

    def test_a_non_pool_job_may_be_slow_and_may_persist_credentials(self):
        files = job_edit("rust-test", "timeout-minutes: 15", "timeout-minutes: 120")(synthetic_files())
        self.assertEqual(check_pool_jobs_have_a_timeout(files), [])
        self.assertEqual(check_pool_jobs_do_not_persist_credentials(files), [])

    def test_the_classify_step_may_be_followed_by_other_steps_before_the_pool_step(self):
        files = job_edit(
            "changes", "      # Every output is `false` before the script runs.\n", "      - name: Other\n        run: echo hi\n"
        )(synthetic_files())
        self.assertEqual(check_the_pool_step_cannot_fail_the_job_and_trusts_nothing(files), [])


class RealWorkflowTests(unittest.TestCase):
    """The real files. These are red until ci.yml carries the pool wiring."""

    @classmethod
    def setUpClass(cls):
        cls.files = workflow_files()

    def test_the_workflow_files_are_found(self):
        self.assertIn(CI, self.files)
        self.assertGreater(len(self.files), 3)

    def test_the_real_workflows_satisfy_every_check(self):
        for name, check in CHECKS.items():
            with self.subTest(name):
                self.assertEqual(check(self.files), [])

    def test_the_label_is_in_ci_yml_and_nowhere_else(self):
        self.assertIn(LABEL, self.files[CI])
        for name, text in self.files.items():
            if name != CI:
                self.assertNotIn(LABEL, text, name)

    def test_no_real_workflow_has_a_pull_request_target_trigger(self):
        for name, text in self.files.items():
            with self.subTest(name):
                self.assertNotRegex(_triggers(text), r"\bpull_request_target\b")

    def test_the_real_workflows_include_a_workflow_run_one_so_the_trigger_check_is_not_vacuous(self):
        self.assertTrue(any(re.search(r"\bworkflow_run\b", _triggers(t)) for t in self.files.values()))

    def test_exactly_seven_runs_on_lines_name_the_label(self):
        lines = [l for l in d._strip_comments(self.files[CI]).splitlines() if LABEL in l]
        self.assertEqual(len(lines), 7, lines)
        self.assertTrue(all(l.strip().startswith("runs-on:") for l in lines), lines)

    def test_every_additive_mutation_of_the_real_files_adds_a_violation(self):
        for name, mutations in ADDITIVE_BITES.items():
            before = set(CHECKS[name](self.files))
            for label, mutate in mutations:
                with self.subTest("%s: %s" % (name, label)):
                    after = set(CHECKS[name](mutate(dict(self.files))))
                    self.assertTrue(after - before, "the mutation was not noticed")


# ---------------------------------------------------------------------------
# The runner each expression yields
# ---------------------------------------------------------------------------

class EvaluatorTests(unittest.TestCase):
    """The tiny evaluator the runner-choice test relies on, held to GitHub's semantics."""

    def ev(self, src, **ctx):
        return evaluate("${{ %s }}" % src, ctx)

    def test_truthiness_and_short_circuit_values(self):
        self.assertEqual(self.ev("'' || 'b'"), "b")
        self.assertEqual(self.ev("'a' || 'b'"), "a")
        self.assertEqual(self.ev("'a' && 'b'"), "b")
        self.assertEqual(self.ev("'' && 'b'"), "")
        self.assertEqual(self.ev("'false' && 'b'"), "b", "the string 'false' is truthy")

    def test_comparison_and_precedence(self):
        self.assertIs(self.ev("x == 'true'", x="true"), True)
        self.assertIs(self.ev("x == 'true'", x="TRUE"), True, "string comparison ignores case")
        self.assertIs(self.ev("x != 'true'", x=""), True)
        self.assertEqual(self.ev("a == 'true' && 'p' || 'q'", a="true"), "p")
        self.assertEqual(self.ev("a == 'true' && 'p' || 'q'", a="false"), "q")
        self.assertEqual(self.ev("'x' && ('' || 'y')"), "y")

    def test_malformed_expressions_are_rejected(self):
        for src in ("'a' &&", "(('a')", "'a' 'b'", "unknown.name", "'a' | 'b'"):
            with self.subTest(src=src):
                with self.assertRaises(ValueError):
                    self.ev(src)
        with self.assertRaises(ValueError):
            evaluate("not an expression", {})


class RunnerChoiceTests(unittest.TestCase):
    def expr(self, gate="kit", sh="sh_rest"):
        return runs_on(gate, sh)

    def result(self, expr, gate_value, fmt, sh_value, gate="kit", sh="sh_rest"):
        return evaluate(expr, {
            "needs.changes.outputs.%s" % gate: gate_value,
            "needs.changes.outputs.%s" % sh: sh_value,
            "needs.rust-fmt.result": fmt,
        })

    def test_with_the_variable_unset_every_job_runs_where_it_ran_before(self):
        # An unset tier leaves the sh_* outputs empty (or `false`): the hosted switch of today.
        for gate, sh in set(POOL_JOBS.values()):
            for sh_value in ("", "false"):
                for fmt in ("success", "skipped", "cancelled"):
                    with self.subTest(gate=gate, sh=sh, sh_value=sh_value, fmt=fmt):
                        e = runs_on(gate, sh)
                        self.assertEqual(self.result(e, "true", fmt, sh_value, gate, sh), HOSTED_MAC)
                        for gate_value in ("false", ""):
                            self.assertEqual(self.result(e, gate_value, fmt, sh_value, gate, sh), LINUX)
                self.assertEqual(self.result(runs_on(gate, sh), "true", "failure", sh_value, gate, sh), LINUX)

    def test_the_pool_is_chosen_only_when_the_gate_is_true_the_format_check_did_not_fail_and_the_switch_is_true(self):
        for gate, sh in set(POOL_JOBS.values()):
            e = runs_on(gate, sh)
            with self.subTest(gate=gate, sh=sh):
                self.assertEqual(self.result(e, "true", "success", "true", gate, sh), LABEL)
                self.assertEqual(self.result(e, "true", "skipped", "true", gate, sh), LABEL)
                self.assertEqual(self.result(e, "true", "failure", "true", gate, sh), LINUX)
                self.assertEqual(self.result(e, "false", "success", "true", gate, sh), LINUX)
                self.assertEqual(self.result(e, "", "success", "true", gate, sh), LINUX)

    def test_any_other_value_of_the_switch_is_hosted(self):
        e = runs_on("kit", "sh_rest")
        for value in ("", "false", "False0", "yes", "1", "pool", "nostromo-macos-vm"):
            with self.subTest(value=value):
                self.assertEqual(self.result(e, "true", "success", value), HOSTED_MAC)

    def test_the_pool_label_is_reachable_only_through_the_true_branch(self):
        for gv, fmt, sv in itertools.product(("", "true", "false"), ("success", "failure", "skipped"), ("", "true", "false")):
            got = self.result(runs_on("kit", "sh_rest"), gv, fmt, sv)
            self.assertEqual(got == LABEL, (gv, fmt, sv) in (("true", "success", "true"), ("true", "skipped", "true")))

    def test_the_real_expressions_follow_the_same_table(self):
        files = workflow_files()
        self.assertEqual(check_each_runs_on_yields_the_runner_the_switch_promises(files), [])

    def test_the_synthetic_expressions_follow_the_same_table(self):
        self.assertEqual(check_each_runs_on_yields_the_runner_the_switch_promises(synthetic_files()), [])

    def test_swapping_the_branches_changes_the_result(self):
        swapped = self.expr().replace("'nostromo-macos-vm' || 'macos-26'", "'macos-26' || 'nostromo-macos-vm'")
        self.assertNotEqual(swapped, self.expr())
        self.assertEqual(self.result(swapped, "true", "success", "true"), HOSTED_MAC)
        self.assertNotEqual(self.result(swapped, "true", "success", "true"), self.result(self.expr(), "true", "success", "true"))

    def test_dropping_the_format_guard_changes_the_result(self):
        unguarded = self.expr().replace("needs.rust-fmt.result != 'failure' && ", "")
        self.assertNotEqual(unguarded, self.expr())
        self.assertEqual(self.result(unguarded, "true", "failure", "true"), LABEL)
        self.assertEqual(self.result(self.expr(), "true", "failure", "true"), LINUX)

    def test_dropping_the_gate_changes_the_result(self):
        ungated = self.expr().replace("needs.changes.outputs.kit == 'true' && ", "")
        self.assertEqual(self.result(ungated, "false", "success", "true"), LABEL)
        self.assertEqual(self.result(self.expr(), "false", "success", "true"), LINUX)

    def test_dropping_the_parentheses_changes_the_result(self):
        flat = self.expr().replace("(needs.changes.outputs.sh_rest == 'true' && 'nostromo-macos-vm' || 'macos-26')",
                                   "needs.changes.outputs.sh_rest == 'true' && 'nostromo-macos-vm' || 'macos-26'")
        self.assertNotEqual(flat, self.expr())
        self.assertEqual(self.result(flat, "false", "success", "false"), HOSTED_MAC)
        self.assertEqual(self.result(self.expr(), "false", "success", "false"), LINUX)


# ---------------------------------------------------------------------------
# Never skips
# ---------------------------------------------------------------------------

class SuiteNeverSkipsTests(unittest.TestCase):
    """The CI job greps this suite's output for the skip report and fails on it; this is a
    source-level second guard, parsed with `ast` so it can describe what it forbids."""

    def test_this_module_defines_no_skip_decorator_or_skipTest_call(self):
        with open(__file__, "r", encoding="utf-8") as f:
            tree = ast.parse(f.read())
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                for dec in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(dec).lower(), "%s carries a skip-shaped decorator" % node.name)
            if isinstance(node, ast.Call):
                target = node.func
                name = getattr(target, "attr", None) or getattr(target, "id", None)
                self.assertNotEqual(name, "skipTest", "a skipTest(...) call was found in this module")


if __name__ == "__main__":
    unittest.main()
