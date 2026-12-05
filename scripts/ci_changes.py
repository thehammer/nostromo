#!/usr/bin/env python3
"""Decide which PR-check job groups a pull request's changed paths can affect.

    git diff -z --name-only --no-renames HEAD^1 HEAD | python3 scripts/ci_changes.py
    # prints exactly four lines, in this order:
    #   mac=true|false  kit=true|false  ios=true|false  code=true|false

Used by the `changes` job in `.github/workflows/ci.yml`. Four independent gates:

  * `mac` gates the Mac app shards (and their aggregate `Swift tests (Mac app)`).
  * `kit` gates `Swift tests (NostromoKit)`.
  * `ios` gates `iOS simulator build`.
  * `code` gates the Rust jobs (fmt, clippy, tests) and `Python tooling tests`.

A gated job is skipped only when its output is `false`.

Default-run by construction: a path is skippable only if it matches the short
allow-lists below, and a gate runs its jobs when ANY changed path is not
skippable for it. An unknown path, a malformed path or an empty list all mean
"run". Any internal error prints all four as `true`. Adding a new top-level
directory therefore never silently skips the Mac compile gate or the Rust tests.

Paths that no Swift group reads (all of mac, kit and ios are `false` when ALL
changed paths are in this set):
  * `docs/**` and `.claude/**`
  * `src/**`, `build.rs`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`
  * `tests/**/*.rs` outside `tests/fixtures/` (Swift tests read the fixtures)

Per-group app-area rules, on top of that list (prefix matching is case-sensitive
and needs the slash: `ios/x`, `iOSX/y`, `macOSfoo` and a bare `iOS` are unknown):
  * `mac` skips `iOS/**`, except the files a Mac test reads by path
    (`_MAC_READS_FROM_IOS`).
  * `kit` skips `macOS/**` and `iOS/**`, except the files a Kit test reads by path
    (`_KIT_READS_FROM_APPS`).
  * `ios` skips `macOS/**` (`_IOS_READS_FROM_MAC` is empty).
`Shared/**` is never skippable: it is compiled into every target. Neither Xcode
project references anything outside its own directory except
`../Shared/NostromoKit`, and the iOS hosted tests read no repo files.

The one cross-area read that cannot be a carve-out is the quota-gate scan over
`iOS/**/*.swift`; it was ported to `tests/ios_policy/test_ios_no_quota_gate_wire_verb.py`
(Python, runs for every change), so an iOS-only change does not need the Mac shards.

Truth table (changed paths -> mac kit ios code):
  macOS/Nostromo/UI/X.swift + docs/a.md          T F F T
  iOS/Nostromo/Views/ActGrantSheet.swift         F F T T
  macOS/Nostromo/A.swift + iOS/Nostromo/B.swift  T F T T
  Shared/NostromoKit/Sources/.../Wire.swift      T T T T
  src/lib.rs (Rust only)                         F F F T
  docs/ci.md (docs only)                         F F F F
  iOS/Nostromo/Views/PerriView.swift             T F T T   (Mac test reads it)
  macOS/Nostromo/UI/MotherJobGrouping.swift      T T F T   (Kit test reads it)
  empty list, malformed paths                    T T T T

Paths that cannot be read by a Rust or Python test (`code=false` when ALL
changed paths are in this set):
  * `docs/**` and `.claude/**`, EXCEPT the docs the Rust tests read
    (`docs/terminal.md`, `docs/mcp/tools.md`: tests/terminal_agent_guide_docs.rs
    and tests/terminal_staging_tools.rs; `docs/mcp/panes.md`: tests/pane_own_focus.rs), which stay non-skippable.
Nothing else: not `README.md`, not `scripts/`, not tests, not workflows.

`tests/ci_policy/test_ci_changes.py` scans the Swift sources and the Rust and
Python tests and fails if one starts reading a path an allow-list skips for the
reading file's own group, so the lists cannot drift out from under the tests.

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

# A Swift test in one area that reads a file of another area by path keeps that exact file
# non-skippable for the reading group. tests/ci_policy/test_ci_changes.py (drift guard) fails if a
# new cross-area read appears.
_MAC_READS_FROM_IOS = frozenset(("iOS/Nostromo/Views/PerriView.swift",))  # PaneContentViewForEachIdentityTests
_KIT_READS_FROM_APPS = frozenset(("macOS/Nostromo/UI/MotherJobGrouping.swift",))  # QueueStateGroupsTests
_IOS_READS_FROM_MAC = frozenset()

# Not read by any Rust or Python test.
_CODE_SKIPPABLE_PREFIXES = ("docs/", ".claude/")
# Docs that Rust tests read (include/read_to_string of these paths): never skippable.
_CODE_READ_DOCS = frozenset(("docs/terminal.md", "docs/mcp/tools.md", "docs/mcp/panes.md"))


def parse_nul_separated(data):
    """Split `git diff -z --name-only` output into paths."""
    text = data.decode("utf-8", errors="surrogateescape")
    return [p for p in text.split("\0") if p != ""]


def mac_jobs_needed(paths):
    """True unless every path is provably irrelevant to the Mac shards."""
    return _needed(paths, _mac_skippable)


def kit_jobs_needed(paths):
    """True unless every path is provably irrelevant to the NostromoKit tests."""
    return _needed(paths, _kit_skippable)


def ios_jobs_needed(paths):
    """True unless every path is provably irrelevant to the iOS simulator build."""
    return _needed(paths, _ios_skippable)


def swift_jobs_needed(paths):
    """True unless every path is provably irrelevant to every Swift job."""
    return mac_jobs_needed(paths) or kit_jobs_needed(paths) or ios_jobs_needed(paths)


def code_jobs_needed(paths):
    """True unless every path is provably irrelevant to the Rust and Python jobs."""
    if not paths:
        return True
    return not all(_code_skippable(p) for p in paths)


def _needed(paths, skippable):
    if not paths:
        return True
    return not all(skippable(p) for p in paths)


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


def _mac_skippable(path):
    if not _is_plain_repo_path(path):
        return False
    return _swift_skippable(path) or (
        path.startswith("iOS/") and path not in _MAC_READS_FROM_IOS
    )


def _kit_skippable(path):
    if not _is_plain_repo_path(path):
        return False
    return _swift_skippable(path) or (
        path.startswith(("macOS/", "iOS/")) and path not in _KIT_READS_FROM_APPS
    )


def _ios_skippable(path):
    if not _is_plain_repo_path(path):
        return False
    return _swift_skippable(path) or (
        path.startswith("macOS/") and path not in _IOS_READS_FROM_MAC
    )


def _code_skippable(path):
    if not _is_plain_repo_path(path):
        return False
    if path in _CODE_READ_DOCS:
        return False
    return path.startswith(_CODE_SKIPPABLE_PREFIXES)


def main():
    try:
        paths = parse_nul_separated(sys.stdin.buffer.read())
        mac = mac_jobs_needed(paths)
        kit = kit_jobs_needed(paths)
        ios = ios_jobs_needed(paths)
        code = code_jobs_needed(paths)
    except Exception:  # fail safe: run everything
        mac = kit = ios = code = True
    for name, value in (("mac", mac), ("kit", kit), ("ios", ios), ("code", code)):
        print("%s=%s" % (name, "true" if value else "false"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
