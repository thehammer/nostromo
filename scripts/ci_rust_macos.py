#!/usr/bin/env python3
"""Run the tests of the daemon's platform-specific Rust on macOS (the `rust-macos` job).

    python3 scripts/ci_rust_macos.py plan   # print the cargo commands, run nothing
    python3 scripts/ci_rust_macos.py run    # run them in order, stream the output, summarise

The job `Rust macOS (platform code)` in `.github/workflows/ci.yml` first type-checks every target
for macOS (`cargo clippy --all-targets -- -D warnings`), then runs this. Only the files that hold a
`target_os` / `target_vendor` cfg are tested, never the full suite (the full suite runs on Linux).
The list lives in one place, `scripts/ci_changes.py` (`_RUST_PLATFORM_FILES` and
`_RUST_MACOS_RUN_EXTRA`), which is also what gates the job on a pull request, so a file listed there
is gated AND run:

  * `src/**.rs` outside `src/bin/` -> a lib test filter (`src/ipc/orphans.rs` -> `ipc::orphans`;
    `mod.rs` is its directory, `src/data/keep_awake/macos.rs` -> `data::keep_awake::macos`, and a
    filter that is a prefix of another absorbs it);
  * `src/bin/<x>.rs` -> `cargo test --bin <x>`;
  * `tests/<x>.rs` -> `cargo test --test <x>`, except a file whose first non-comment line is
    `#![cfg(target_os = "linux")]` (it compiles to nothing on macOS) and the files in COMPILE_ONLY;
  * `tests/support/*.rs` are helpers and run nothing.

Compile-only files (compiled by the clippy step, not run): `src/terminal/session.rs` has no tests,
`tests/linux_startup.rs` is Linux-only, `tests/act_perri.rs`, `tests/perri_auto.rs` and `tests/ws_heartbeat.rs` are
in COMPILE_ONLY.

KNOWN_MACOS_FAILURES is a libtest `--skip` list of exact test names that fail on macOS today, each
with a reason and the owner it was reported to. It is empty unless a failure of a test that never ran
on any check forced an entry; a compile error or clippy warning can never be listed, and a test of
`tests/peer_code_identity_macos.rs` or `ipc::peer_verify` can never be listed (a policy test
enforces both). `run` prints every entry loudly.

Standard library only; Python 3.9+.
"""

import importlib.util
import os
import re
import subprocess
import sys

_HERE = os.path.dirname(os.path.abspath(__file__))

# File -> reason: compiled by the clippy step, never run on macOS.
COMPILE_ONLY = {
    "tests/act_perri.rs": "its silent-uplink test reads Linux ACK behaviour; its macOS branch only skips quickack",
    "tests/perri_auto.rs": "its one gated test starts the daemon in a Linux HOME; the rest has no platform code",
    "tests/ws_heartbeat.rs": "timing test of Linux ACK behaviour; its macOS branch only skips quickack",
}

# Exact libtest test name -> (reason, owner it was reported to). Empty unless a failure forced an entry.
KNOWN_MACOS_FAILURES = {}

# The integration test whose passing output is shown and counted (see `code_identity_report`).
CODE_IDENTITY_TEST = "peer_code_identity_macos"

# On a host that does not enforce the hardened runtime (GitHub's hosted macOS runners) this many tests
# of `tests/peer_code_identity_macos.rs` assert only the verifier's early refusal and print
# `NOT EXERCISED ...`. Which tests may do that is owned by PASSES_ON_BOTH in
# `tests/ci_policy/test_code_identity_host_modes.py` (the other tests must assert through the helper),
# so a change to that set shows up in that file's review. More lines than this fails the job.
CODE_IDENTITY_NOT_EXERCISED_MAX = 13

# The ONE line the helper (`tests/support/runtime_enforcement.rs`) writes per unexercised test.
NOT_EXERCISED_LINE = re.compile(r"NOT EXERCISED on this host \(hardened runtime not enforced\): ([A-Za-z0-9_:]+)")
TEST_RESULT_LINE = re.compile(r"test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;")

# GitHub sets RUNNER_ENVIRONMENT on every runner: `github-hosted` for its own, `self-hosted` otherwise
# (https://docs.github.com/en/actions/reference/workflows-and-actions/variables#default-environment-variables).
# A developer's Mac does not set it. On a hosted runner a count of 0 cannot be true today.
HOSTED_RUNNER_ENVIRONMENT = "github-hosted"
# Change to True, in a reviewed commit, the day GitHub's hosted macOS runners enforce the hardened runtime
# (the count of 0 is then expected there). There is deliberately no environment switch for this.
GITHUB_HOSTED_RUNNERS_ENFORCE_RUNTIME = False
HOSTED_ZERO_REASON = (
    "GitHub-hosted macOS runners do not enforce the hardened runtime, so NOT EXERCISED lines are expected; "
    "none were found: the message may have been reworded or its output lost "
    "(if GitHub now enforces the runtime, set GITHUB_HOSTED_RUNNERS_ENFORCE_RUNTIME = True in scripts/ci_rust_macos.py)"
)
DEMAND_VAR = "NOSTROMO_REQUIRE_RUNTIME_ENFORCED"
DEMAND_TEXT = "this host does not enforce the hardened runtime"


def _classifier():
    spec = importlib.util.spec_from_file_location("ci_changes", os.path.join(_HERE, "ci_changes.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _read_text(path):
    with open(os.path.join(_HERE, "..", path), encoding="utf-8", errors="replace") as f:
        return f.read()


def lib_filter(path):
    """`src/ipc/orphans.rs` -> `ipc::orphans`; `src/data/keep_awake/mod.rs` -> `data::keep_awake`."""
    stem = path[len("src/"):-len(".rs")]
    parts = stem.split("/")
    if parts[-1] == "mod":
        parts = parts[:-1]
    return "::".join(parts)


def is_linux_only(text):
    """True when the first non-comment line is `#![cfg(target_os = "linux")]`."""
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("//"):
            continue
        return re.fullmatch(r'#!\[cfg\(target_os\s*=\s*"linux"\)\]', stripped) is not None
    return False


def plan(files=None, extras=None, compile_only=None, known=None, read=None):
    """The cargo commands (each a list of arguments), derived from the classifier's constants."""
    if files is None or extras is None:
        module = _classifier()
        files = module._RUST_PLATFORM_FILES if files is None else files
        extras = module._RUST_MACOS_RUN_EXTRA if extras is None else extras
    compile_only = COMPILE_ONLY if compile_only is None else compile_only
    known = KNOWN_MACOS_FAILURES if known is None else known
    read = read or _read_text
    skips = []
    for name in sorted(known):
        skips += ["--skip", name]

    libs, bins, tests = set(), set(), set()
    for path in sorted(set(files) | set(extras)):
        if path.startswith("src/bin/") and path.endswith(".rs"):
            bins.add(os.path.basename(path)[:-len(".rs")])
        elif path.startswith("src/") and path.endswith(".rs"):
            libs.add(lib_filter(path))
        elif path.startswith("tests/support/") or "/" in path[len("tests/"):]:
            continue
        elif path.startswith("tests/") and path.endswith(".rs"):
            if path in compile_only or is_linux_only(read(path)):
                continue
            tests.add(os.path.basename(path)[:-len(".rs")])
    # A filter that is a prefix of another (`data::keep_awake` of `data::keep_awake::macos`) matches it.
    libs = sorted(f for f in libs if not any(o != f and f.startswith(o + "::") for o in libs))

    commands = []
    if libs:
        commands.append(["cargo", "test", "--lib", "--no-fail-fast", "--", *libs, *skips])
    for name in sorted(bins):
        commands.append(["cargo", "test", "--bin", name, "--no-fail-fast", *(["--", *skips] if skips else [])])
    # The code-identity binary has its own command so that its PASSING tests' output is shown
    # (`--show-output`): the NOT EXERCISED lines are what `code_identity_report` counts.
    if CODE_IDENTITY_TEST in tests:
        tests.discard(CODE_IDENTITY_TEST)
        commands.append(["cargo", "test", "--no-fail-fast", "--test", CODE_IDENTITY_TEST, "--",
                         "--show-output", *skips])
    if tests:
        flags = [a for name in sorted(tests) for a in ("--test", name)]
        commands.append(["cargo", "test", "--no-fail-fast", *flags, *(["--", *skips] if skips else [])])
    return commands


def code_identity_report(output, env=None):
    """Judge the combined output of the code-identity command: (ok, headline, names, problems).

    `env` is the process environment (a mapping); only RUNNER_ENVIRONMENT is read, to decide whether
    this is a GitHub-hosted runner, where a count of 0 is a failure."""
    env = {} if env is None else env
    names = []
    for line in output.splitlines():
        m = NOT_EXERCISED_LINE.fullmatch(line.strip())
        if m:
            names.append(m.group(1))
    problems = []
    if DEMAND_TEXT in output:
        problems.append("%s leaked into this job's environment (the tests ran in demand mode)" % DEMAND_VAR)
    results = TEST_RESULT_LINE.findall(output)
    total = 0
    if not results:
        problems.append("no `test result:` line from the code-identity tests")
    else:
        total = sum(int(p) + int(f) for p, f, _ in results)
        if any(int(f) for _, f, _ in results):
            problems.append("a code-identity test failed")
        if total == 0:
            problems.append("the code-identity binary ran 0 tests (its `test result:` total is 0)")
    if len(names) > CODE_IDENTITY_NOT_EXERCISED_MAX:
        problems.append("%d tests NOT EXERCISED, more than the bound %d" % (len(names), CODE_IDENTITY_NOT_EXERCISED_MAX))
    hosted = env.get("RUNNER_ENVIRONMENT") == HOSTED_RUNNER_ENVIRONMENT and not GITHUB_HOSTED_RUNNERS_ENFORCE_RUNTIME
    if hosted and not names:
        problems.append(HOSTED_ZERO_REASON)
    if names:
        headline = "code identity: %d of %d NOT EXERCISED on this host (hardened runtime not enforced)" % (len(names), total)
    else:
        headline = "code identity: all %d exercised (this host enforces the hardened runtime)" % total
    return (not problems, headline, names, problems)


def summary_markdown(headline, names):
    lines = ["### Code identity", "", headline, ""]
    lines += ["- `%s`" % n for n in names]
    if names:
        lines.append("")
    if names:
        lines += ["These properties are asserted not to be bypassed here but are not exercised; the real "
                  "verification is `make test-code-identity` on a Mac with System Integrity Protection on.", ""]
    return "\n".join(lines)


def command_environment():
    """The environment the cargo commands run in: demand mode is never on (it fails the tests on a
    host that does not enforce the hardened runtime, which is every hosted runner)."""
    env = dict(os.environ)
    env.pop(DEMAND_VAR, None)
    return env


def run(commands, stream=sys.stdout, summary_path=None):
    """Run each command in order, streaming its combined stdout+stderr; exit status 1 if any failed
    or the code-identity count is out of bounds."""
    if summary_path is None:
        summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    for name, (reason, owner) in sorted(KNOWN_MACOS_FAILURES.items()):
        print("::warning::KNOWN macOS failure skipped: %s (%s; reported to %s)" % (name, reason, owner), file=stream)
    results, failed, identity = [], [], None
    env = command_environment()
    for command in commands:
        print("ran: " + " ".join(command), file=stream, flush=True)
        proc = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                                errors="replace", env=env)
        captured = []
        for line in proc.stdout:
            stream.write(line)
            captured.append(line)
            if line.startswith("test result:"):
                results.append((command, line.strip()))
        stream.flush()
        if proc.wait() != 0:
            failed.append(command)
        if CODE_IDENTITY_TEST in command:
            identity = (command, code_identity_report("".join(captured), os.environ))
    print("\n== summary ==", file=stream)
    for command, result in results:
        print("%s\n    %s" % (" ".join(command), result), file=stream)
    for command in failed:
        print("::error::failed: " + " ".join(command), file=stream)
    count_failed = False
    if identity is not None:
        ok, headline, names, problems = identity[1]
        print(headline, file=stream)
        for name in names:
            print("    NOT EXERCISED: " + name, file=stream)
        for problem in problems:
            print("::error::code identity: " + problem, file=stream)
        count_failed = not ok
        if summary_path:
            with open(summary_path, "a", encoding="utf-8") as f:
                f.write(summary_markdown(headline, names))
    return 1 if failed or count_failed else 0


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if len(argv) != 1 or argv[0] not in ("plan", "run"):
        print("usage: ci_rust_macos.py plan|run", file=sys.stderr)
        return 2
    commands = plan()
    if argv[0] == "plan":
        for command in commands:
            print(" ".join(command))
        return 0
    return run(commands)


if __name__ == "__main__":
    sys.exit(main())
