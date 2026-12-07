#!/usr/bin/env python3
"""Run one Python test suite, or list tests, filtered by platform (tests/python_platforms.py).

    python3 scripts/python_test_select.py run --platform linux|macos --suite <dir>
    python3 scripts/python_test_select.py list --platform macos

`run` discovers exactly as `python3 -m unittest discover -s <dir>` does (start dir is the top
level, pattern `test*.py`), then filters by the MACOS_ONLY registry:

  * linux: drops the registered macOS-only tests (they are EXCLUDED, never run-and-skipped);
  * macos: keeps only those tests.

Import failures (`unittest.loader._FailedTest`) are always kept, so a broken import is loud on
both platforms. It prints `selection: suite=<dir> platform=<p> selected=<n> excluded=<m>`, then
runs the selection with TextTestRunner(verbosity=2) on stderr, so the output has the same
`... ok` / `... skipped '...'` / `Ran N tests` / `(skipped=N)` lines scripts/ci_python_skips.py reads.

Exit code 1 when: the suite discovers no test at all (decided on what was discovered, before the
platform filter, as `unittest discover` does on 3.12+; a broken pattern or a moved directory must not
turn a whole suite into a green nothing); the run failed; a registry key for the suite matches no discovered test (a stale
entry, checked on both platforms); or, on macos, the suite has keys but none was selected. A suite
with no keys on macos prints `nothing macOS-only here` and exits 0; a suite whose every discovered test
is registered runs nothing on linux and exits 0 (a second `selection:` line shows discovered, selected
and left-to-the-other-platform). One process per suite: module
names such as `test_ci_dispatch` are imported by sibling suites, so suites are never mixed.

Standard library only; Python 3.9+.
"""

import argparse
import importlib.util
import os
import sys
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))


def load_registry(path=None):
    path = path or os.path.join(REPO, "tests", "python_platforms.py")
    spec = importlib.util.spec_from_file_location("python_platforms", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.MACOS_ONLY


def keys_for_suite(registry, suite):
    """The id prefixes registered for `suite` (`*` means the whole suite)."""
    suite = suite.rstrip("/")
    out = []
    for key in registry:
        key_suite, _, prefix = key.partition("::")
        if key_suite == suite:
            out.append(prefix)
    return out


def iter_tests(suite):
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from iter_tests(item)
        else:
            yield item


def matches(test_id, prefix):
    return prefix == "*" or test_id == prefix or test_id.startswith(prefix + ".")


def discover(suite_dir):
    top = os.path.abspath(suite_dir)
    return list(iter_tests(unittest.TestLoader().discover(start_dir=top, top_level_dir=top)))


def select(tests, prefixes, platform):
    """Returns (selected, excluded, stale_prefixes)."""
    stale = [p for p in prefixes if not any(matches(t.id(), p) for t in tests)]
    selected, excluded = [], []
    for t in tests:
        if type(t).__name__ == "_FailedTest":
            selected.append(t)
            continue
        registered = any(matches(t.id(), p) for p in prefixes)
        keep = registered if platform == "macos" else not registered
        (selected if keep else excluded).append(t)
    return selected, excluded, stale


def cmd_run(args, registry):
    prefixes = keys_for_suite(registry, args.suite)
    sys.path.insert(0, os.path.abspath(args.suite))
    tests = discover(args.suite)
    selected, excluded, stale = select(tests, prefixes, args.platform)
    print("selection: suite=%s platform=%s selected=%d excluded=%d"
          % (args.suite, args.platform, len(selected), len(excluded)), flush=True)
    print("selection: suite=%s discovered=%d selected=%d left-to-the-other-platform=%d"
          % (args.suite, len(tests), len(selected), len(excluded)), flush=True)
    if not tests:
        print("::error::%s: no tests discovered" % args.suite, file=sys.stderr)
        return 1
    if stale:
        print("::error::python_platforms.MACOS_ONLY has keys for %s that match no test: %s"
              % (args.suite, ", ".join(stale)), file=sys.stderr)
        return 1
    if args.platform == "macos" and not prefixes:
        print("selection: suite=%s nothing macOS-only here" % args.suite, flush=True)
        return 0
    if args.platform == "macos" and not selected:
        print("::error::%s has macOS-only keys but none was selected" % args.suite, file=sys.stderr)
        return 1
    result = unittest.TextTestRunner(stream=sys.stderr, verbosity=2).run(unittest.TestSuite(selected))
    return 0 if result.wasSuccessful() else 1


def cmd_list(args, registry):
    suites = sorted({k.partition("::")[0] for k in registry})
    status = 0
    for suite in suites:
        sys.path.insert(0, os.path.join(REPO, suite))
        try:
            tests = discover(os.path.join(REPO, suite))
        finally:
            sys.path.pop(0)
        selected, _excluded, stale = select(tests, keys_for_suite(registry, suite), args.platform)
        for t in selected:
            print("%s::%s" % (suite, t.id()))
        for p in stale:
            print("stale: %s::%s" % (suite, p))
            status = 1
    return status


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="cmd", required=True)
    run = sub.add_parser("run")
    run.add_argument("--platform", choices=("linux", "macos"), required=True)
    run.add_argument("--suite", required=True)
    lst = sub.add_parser("list")
    lst.add_argument("--platform", choices=("linux", "macos"), required=True)
    for p in (run, lst):
        p.add_argument("--registry", help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    registry = load_registry(args.registry)
    return cmd_run(args, registry) if args.cmd == "run" else cmd_list(args, registry)


if __name__ == "__main__":
    sys.exit(main())
