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
`tests/linux_startup.rs` is Linux-only, `tests/ws_heartbeat.rs` is in COMPILE_ONLY.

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
    "tests/ws_heartbeat.rs": "timing test of Linux ACK behaviour; its macOS branch only skips quickack",
}

# Exact libtest test name -> (reason, owner it was reported to). Empty unless a failure forced an entry.
KNOWN_MACOS_FAILURES = {}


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
    if tests:
        flags = [a for name in sorted(tests) for a in ("--test", name)]
        commands.append(["cargo", "test", "--no-fail-fast", *flags, *(["--", *skips] if skips else [])])
    return commands


def run(commands, stream=sys.stdout):
    """Run each command in order, streaming its output; exit status 1 if any failed."""
    for name, (reason, owner) in sorted(KNOWN_MACOS_FAILURES.items()):
        print("::warning::KNOWN macOS failure skipped: %s (%s; reported to %s)" % (name, reason, owner), file=stream)
    results, failed = [], []
    for command in commands:
        print("ran: " + " ".join(command), file=stream, flush=True)
        proc = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
        for line in proc.stdout:
            stream.write(line)
            if line.startswith("test result:"):
                results.append((command, line.strip()))
        stream.flush()
        if proc.wait() != 0:
            failed.append(command)
    print("\n== summary ==", file=stream)
    for command, result in results:
        print("%s\n    %s" % (" ".join(command), result), file=stream)
    for command in failed:
        print("::error::failed: " + " ".join(command), file=stream)
    return 1 if failed else 0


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
