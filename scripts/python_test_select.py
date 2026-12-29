#!/usr/bin/env python3
"""Run Python test suites, or list tests, filtered by platform (tests/python_platforms.py).

    python3 scripts/python_test_select.py run --platform linux|macos --suite <dir> [--pattern <file>]
    python3 scripts/python_test_select.py run-all --platform linux|macos --jobs N <dir>...
    python3 scripts/python_test_select.py plan --platform linux|macos --suite <dir>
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

`run --pattern <file>` does the same for one test file. The two suite-level checks (stale keys, and
keys but none selected on macos) are left out, because one file cannot answer them; `plan` makes them.

`plan` discovers the whole suite, applies the suite-level checks, and prints `plan: {json}` with the
selected count of each test file. A discovered test that does not come from a top-level file of the
suite (a sub-package) is an error: a per-file run would drop it.

`run-all` plans every suite (one process each), and stops there if a plan fails. It then runs each file
that has a selected test as its own `run --pattern` process, at most `--jobs` at once, and prints each
log whole, in plan order, then a summary. It exits 1 when a file's run fails, exceeds the per-file time
limit, prints no `selection:` line, or selects a different number of tests than the plan counted (so
running per file can never quietly run less than running per suite).

Standard library only; Python 3.9+.
"""

import argparse
import concurrent.futures
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))

# The slowest files on the ubuntu-24.04 runner, started first so that none is left to run alone at the
# end. This changes speed only: an entry that names no file is ignored.
HEAVY_FIRST = (
    "tests/ci_policy/test_ci_changes.py",
    "tests/ci_policy/test_testflight_script.py",
    "scripts/qa/tests/test_background_wake.py",
    "scripts/qa/tests/test_teri_fred_smoke.py",
    "tests/fake_mother/test_fake_mother_broker.py",
    "tests/ci_policy/test_python_test_select.py",
    "scripts/qa/tests/test_mother_crew.py",
    "scripts/qa/tests/test_mother_hold.py",
)
UNIT_TIMEOUT_S = 600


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


def discover(suite_dir, pattern="test*.py", loader=None):
    top = os.path.abspath(suite_dir)
    loader = loader or unittest.TestLoader()
    return list(iter_tests(loader.discover(start_dir=top, pattern=pattern, top_level_dir=top)))


class ModuleRecordingLoader(unittest.TestLoader):
    """Remembers which module each test was loaded from. A test's own `__module__` is not enough: a class
    imported from a helper or a sibling test file is loaded (and runs) once per importing file."""

    def __init__(self):
        super().__init__()
        self.loaded_from = {}

    def loadTestsFromModule(self, module, **kwargs):
        suite = super().loadTestsFromModule(module, **kwargs)
        for test in iter_tests(suite):
            self.loaded_from[id(test)] = module.__name__
        return suite

    def module_of(self, test):
        # A module that failed to import, or skipped itself, was never loaded: unittest puts a
        # placeholder in its place, whose method name is the module name.
        return self.loaded_from.get(id(test)) or test._testMethodName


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


def suite_problem(suite, platform, prefixes, tests, selected, stale):
    """Why the suite as a whole must fail before anything runs, or None."""
    if not tests:
        return "%s: no tests discovered" % suite
    if stale:
        return "python_platforms.MACOS_ONLY has keys for %s that match no test: %s" % (suite, ", ".join(stale))
    if platform == "macos" and prefixes and not selected:
        return "%s has macOS-only keys but none was selected" % suite
    return None


def cmd_run(args, registry):
    prefixes = keys_for_suite(registry, args.suite)
    sys.path.insert(0, os.path.abspath(args.suite))
    tests = discover(args.suite, args.pattern or "test*.py")
    selected, excluded, stale = select(tests, prefixes, args.platform)
    print("selection: suite=%s platform=%s selected=%d excluded=%d"
          % (args.suite, args.platform, len(selected), len(excluded)), flush=True)
    print("selection: suite=%s discovered=%d selected=%d left-to-the-other-platform=%d"
          % (args.suite, len(tests), len(selected), len(excluded)), flush=True)
    if args.pattern:
        problem = None if tests else "%s: no tests discovered in %s" % (args.suite, args.pattern)
    else:
        problem = suite_problem(args.suite, args.platform, prefixes, tests, selected, stale)
    if problem:
        print("::error::" + problem, file=sys.stderr)
        return 1
    if args.platform == "macos" and not prefixes:
        print("selection: suite=%s nothing macOS-only here" % args.suite, flush=True)
        return 0
    result = unittest.TextTestRunner(stream=sys.stderr, verbosity=2).run(unittest.TestSuite(selected))
    return 0 if result.wasSuccessful() else 1


def cmd_plan(args, registry):
    prefixes = keys_for_suite(registry, args.suite)
    sys.path.insert(0, os.path.abspath(args.suite))
    loader = ModuleRecordingLoader()
    tests = discover(args.suite, loader=loader)
    selected, _excluded, stale = select(tests, prefixes, args.platform)
    problem = suite_problem(args.suite, args.platform, prefixes, tests, selected, stale)
    if args.platform == "macos" and not prefixes:
        selected = []  # as in `run`: nothing runs, not even a module that fails to import
    chosen = {id(t) for t in selected}
    counts = {}
    for t in tests:
        module = loader.module_of(t)
        if not os.path.isfile(os.path.join(args.suite, module + ".py")):
            problem = problem or ("%s: %s is not a top-level test file of the suite, so a per-file run would drop it"
                                  % (args.suite, module))
        counts[module + ".py"] = counts.get(module + ".py", 0) + (id(t) in chosen)
    if problem:
        print("::error::" + problem, file=sys.stderr)
        return 1
    print("plan: " + json.dumps({"suite": args.suite, "units": list(counts.items())}), flush=True)
    return 0


def run_child(argv, log_path, timeout):
    """Run this script with `argv`, stdout and stderr together in `log_path`. Returns (problem or None, seconds)."""
    start = time.monotonic()
    problem = None
    with open(log_path, "wb") as log:
        try:
            code = subprocess.run([sys.executable, os.path.abspath(__file__)] + argv, stdin=subprocess.DEVNULL,
                                  stdout=log, stderr=subprocess.STDOUT, timeout=timeout).returncode
            if code != 0:
                problem = "exit status %d" % code
        except subprocess.TimeoutExpired:
            problem = "timed out after %g s" % timeout
    return problem, time.monotonic() - start


def read_log(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read()


def print_log(title, text):
    print("=== " + title)
    sys.stdout.write(text if not text or text.endswith("\n") else text + "\n")
    sys.stdout.flush()


def cmd_run_all(args):
    start = time.monotonic()
    common = ["--platform", args.platform] + (["--registry", args.registry] if args.registry else [])

    def plan_suite(suite, log):
        problem, _ = run_child(["plan", "--suite", suite] + common, log, args.unit_timeout)
        text = read_log(log)
        plans = re.findall(r"^plan: (\{.*\})$", text, re.M)
        if not problem and len(plans) != 1:
            problem = "printed %d `plan:` lines, expected 1" % len(plans)
        return problem, text, [] if problem else json.loads(plans[0])["units"]

    def run_unit(suite, filename, expected, log):
        problem, seconds = run_child(["run", "--suite", suite, "--pattern", filename] + common, log, args.unit_timeout)
        if not problem:
            line = re.search(r"^selection: suite=%s platform=%s selected=(\d+) " % (re.escape(suite), args.platform),
                             read_log(log), re.M)
            if line is None:
                problem = "no `selection:` line"
            elif int(line.group(1)) != expected:
                problem = "selected %s tests, but the suite's plan has %d" % (line.group(1), expected)
        return problem, seconds

    with tempfile.TemporaryDirectory(prefix="python-tests-") as tmp, \
            concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
        planning = [pool.submit(plan_suite, s, os.path.join(tmp, "plan-%d.log" % i)) for i, s in enumerate(args.suites)]
        units, planned_ok = [], True
        for suite, future in zip(args.suites, planning):
            problem, text, files = future.result()
            if problem:
                planned_ok = False
                print_log("%s (plan)" % suite, text)
                print("::error::%s: the plan failed: %s" % (suite, problem), flush=True)
            units += [(suite, filename, count) for filename, count in files if count]
        if not planned_ok:
            return 1

        def weight(index):
            path = "%s/%s" % units[index][:2]
            return HEAVY_FIRST.index(path) if path in HEAVY_FIRST else len(HEAVY_FIRST)

        logs = [os.path.join(tmp, "unit-%d.log" % i) for i in range(len(units))]
        running = {i: pool.submit(run_unit, *units[i], logs[i]) for i in sorted(range(len(units)), key=weight)}
        results = []
        for i, (suite, filename, _count) in enumerate(units):
            results.append(running[i].result())
            print_log("%s (%s)" % (suite, filename), read_log(logs[i]))

    print("=== summary")
    for (suite, filename, _count), (problem, seconds) in zip(units, results):
        print("%6.1fs  %s  %s (%s)%s" % (seconds, "FAILED" if problem else "ok", suite, filename,
                                         ": " + problem if problem else ""))
    print("run-all: platform=%s units=%d selected=%d jobs=%d wall=%.1fs"
          % (args.platform, len(units), sum(u[2] for u in units), args.jobs, time.monotonic() - start), flush=True)
    return 1 if any(problem for problem, _ in results) else 0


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


def positive_int(text):
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError("must be at least 1")
    return value


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="cmd", required=True)
    run = sub.add_parser("run")
    run.add_argument("--suite", required=True)
    run.add_argument("--pattern", help="run only this test file of the suite")
    plan = sub.add_parser("plan")
    plan.add_argument("--suite", required=True)
    run_all = sub.add_parser("run-all")
    run_all.add_argument("--jobs", type=positive_int, required=True)
    run_all.add_argument("--unit-timeout", type=float, default=UNIT_TIMEOUT_S, help=argparse.SUPPRESS)
    run_all.add_argument("suites", nargs="+", metavar="suite")
    lst = sub.add_parser("list")
    for p in (run, plan, run_all, lst):
        p.add_argument("--platform", choices=("linux", "macos"), required=True)
        p.add_argument("--registry", help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    if args.cmd == "run-all":
        return cmd_run_all(args)
    command = {"run": cmd_run, "plan": cmd_plan, "list": cmd_list}[args.cmd]
    return command(args, load_registry(args.registry))


if __name__ == "__main__":
    sys.exit(main())
