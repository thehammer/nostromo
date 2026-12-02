#!/usr/bin/env python3
"""Decide which CI job groups a pull request's changed paths can affect.

    git diff -z --name-only --no-renames HEAD^1 HEAD | python3 scripts/ci_changes.py
    # prints exactly two lines:  swift=true|false  then  code=true|false

Used by the `changes` job in `.github/workflows/ci.yml`. Two independent gates:

  * `swift` gates the Swift jobs (Mac app tests + compile gate, NostromoKit tests,
    iOS simulator build). They are skipped only when this is `false`.
  * `code` gates the Rust jobs (fmt, clippy, tests) and `Python tooling tests`.
    They are skipped only when this is `false`.

Default-run by construction: a path is skippable only if it matches the short
allow-lists below, and a gate runs its jobs when ANY changed path is not
skippable for it. An unknown path, a malformed path or an empty list all mean
"run". Any internal error prints `swift=true` and `code=true`. Adding a new
top-level directory therefore never silently skips the Mac compile gate or the
Rust tests.

Paths that cannot be read by a Swift build or test (`swift=false` when ALL
changed paths are in this set):
  * `docs/**` and `.claude/**`
  * `src/**`, `build.rs`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`
  * `tests/**/*.rs` outside `tests/fixtures/` (Swift tests read the fixtures)

`src/**` became skippable once the Swift tests that read Rust sources were
ported into Rust tests (`tests/swift_rust_source_guards.rs`); the drift guard in
`tests/ci_policy/test_ci_changes.py` fails if a Swift source starts reading
`src/` again. `tests/fixtures/**` stays non-skippable: Swift tests read it.

Paths that cannot be read by a Rust or Python test (`code=false` when ALL
changed paths are in this set):
  * `docs/**` and `.claude/**`, EXCEPT the docs the Rust tests read
    (`docs/terminal.md`, `docs/mcp/tools.md`: tests/terminal_agent_guide_docs.rs
    and tests/terminal_staging_tools.rs; `docs/mcp/panes.md`: tests/pane_own_focus.rs), which stay non-skippable.
Nothing else: not `README.md`, not `scripts/`, not tests, not workflows.

`tests/ci_policy/test_ci_changes.py` scans the Swift sources and the Rust and
Python tests and fails if one starts reading a path an allow-list skips, so the
lists cannot drift out from under the tests.

Pass `--no-renames` to git: a rename is then two paths (old and new), so moving a
file out of `macOS/` into `docs/` still counts the deleted `macOS/` path.

Standard library only; Python 3.9+.
"""

import sys

# Not read by any Swift build or test.
_SWIFT_SKIPPABLE_PREFIXES = ("docs/", ".claude/", "src/")
_SWIFT_SKIPPABLE_FILES = frozenset(
    ("build.rs", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml")
)
_FIXTURES_PREFIX = "tests/fixtures/"

# Not read by any Rust or Python test.
_CODE_SKIPPABLE_PREFIXES = ("docs/", ".claude/")
# Docs that Rust tests read (include/read_to_string of these paths): never skippable.
_CODE_READ_DOCS = frozenset(("docs/terminal.md", "docs/mcp/tools.md", "docs/mcp/panes.md"))


def parse_nul_separated(data):
    """Split `git diff -z --name-only` output into paths."""
    text = data.decode("utf-8", errors="surrogateescape")
    return [p for p in text.split("\0") if p != ""]


def swift_jobs_needed(paths):
    """True unless every path is provably irrelevant to the Swift jobs."""
    if not paths:
        return True
    return not all(_swift_skippable(p) for p in paths)


def code_jobs_needed(paths):
    """True unless every path is provably irrelevant to the Rust and Python jobs."""
    if not paths:
        return True
    return not all(_code_skippable(p) for p in paths)


def _is_plain_repo_path(path):
    if not path or path.startswith("/") or "\\" in path:
        return False
    segments = path.split("/")
    # `.` and `..` segments, and empty ones (`docs//x`, leading `./`), mean the
    # path is not a plain repo-relative name: do not reason about it.
    return not any(s in ("", ".", "..") for s in segments)


def _swift_skippable(path):
    if not _is_plain_repo_path(path):
        return False
    if path in _SWIFT_SKIPPABLE_FILES:
        return True
    if path.startswith(_SWIFT_SKIPPABLE_PREFIXES):
        return True
    if path.startswith("tests/"):
        return path.endswith(".rs") and not path.startswith(_FIXTURES_PREFIX)
    return False


def _code_skippable(path):
    if not _is_plain_repo_path(path):
        return False
    if path in _CODE_READ_DOCS:
        return False
    return path.startswith(_CODE_SKIPPABLE_PREFIXES)


def main():
    try:
        paths = parse_nul_separated(sys.stdin.buffer.read())
        swift = swift_jobs_needed(paths)
        code = code_jobs_needed(paths)
    except Exception:  # fail safe: run everything
        swift = code = True
    print("swift=%s" % ("true" if swift else "false"))
    print("code=%s" % ("true" if code else "false"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
