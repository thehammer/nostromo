"""`scripts/python_test_select.py` runs one Python suite, or lists tests, filtered by platform.

The PR checks run every suite minus the tests registered as macOS-only on Linux
(`make python-test-linux`) and only those tests on macOS (`make python-test-macos-only`). These tests
drive the script as a black box, in a subprocess, over throwaway fake suites and a throwaway registry
file (the script's hidden `--registry` option), and pin what each platform runs, what makes a run
fail, and what the output looks like (the `selection:` line, and the unittest `... ok` and `Ran N
tests` lines that scripts/ci_python_skips.py reads).

  * linux drops the registered tests (they are never run, never run-and-skipped); macos keeps only them;
  * a registry key that matches no test (a stale entry) fails the run on both platforms;
  * a module that fails to import is kept on both platforms: reported, and the run fails;
  * a whole-suite key (`<suite>::*`) registers every test of the suite;
  * on macos a suite with no keys is `nothing macOS-only here` and succeeds;
  * one suite per process: two suites that both have a module named alike never interfere.

The Linux PR check runs one process per test file, in parallel. The second half of this file pins that:
`run --pattern <file>`, `plan` (which files of a suite to run, and how many tests each) and `run-all`
(plan every suite, run the units, print each unit's log whole in plan order, on stdout). `run-all` must
never be quieter than the serial loop it replaces: every selected test runs once, and a unit that fails,
hangs, dies early or runs a different number of tests than planned fails the run.

Stdlib only.

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_python_test_select.py' -v
"""

import json
import os
import re
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
SELECT = os.path.join(REPO, "scripts", "python_test_select.py")
SKIP_CHECK = os.path.join(REPO, "scripts", "ci_python_skips.py")

SELECTION_RE = re.compile(
    r"^selection: suite=(?P<suite>\S+) platform=(?P<platform>linux|macos) selected=(?P<selected>\d+) excluded=(?P<excluded>\d+)$",
    re.M,
)

TEST_A = """
    import unittest
    import helper

    class Alpha(unittest.TestCase):
        def test_alpha_one(self):
            self.assertEqual(helper.VALUE, 1)

        def test_alpha_two(self):
            self.assertEqual(helper.VALUE, 1)

    class Beta(unittest.TestCase):
        def test_beta_one(self):
            self.assertTrue(True)
"""
TEST_B = """
    import unittest

    class Gamma(unittest.TestCase):
        def test_gamma_one(self):
            self.assertTrue(True)
"""
HELPER = "VALUE = 1\n"
BROKEN_IMPORT = """
    import a_module_that_does_not_exist_anywhere_xyz

    class Never(unittest.TestCase):
        def test_never(self):
            pass
"""


class Workspace:
    """A temp directory holding fake suites and a registry file."""

    def __init__(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = self._tmp.name
        self.registry = os.path.join(self.root, "registry.py")

    def cleanup(self):
        self._tmp.cleanup()

    def suite(self, name, files):
        path = os.path.join(self.root, name)
        os.makedirs(path, exist_ok=True)
        for filename, body in files.items():
            with open(os.path.join(path, filename), "w", encoding="utf-8") as f:
                f.write(textwrap.dedent(body).lstrip("\n"))
        return path

    def register(self, suite, *keys, whole_registry=None):
        """Write the registry: each key is the suffix after `<suite>::` (e.g. `test_a.Alpha`)."""
        registry = dict(whole_registry or {})
        for key in keys:
            registry["%s::%s" % (suite, key)] = "a reason that says why this needs macOS"
        with open(self.registry, "w", encoding="utf-8") as f:
            f.write("MACOS_ONLY = %r\nNAMES_A_MACOS_TOOL_BUT_PORTABLE = {}\n" % (registry,))

    def run(self, platform, suite, *extra, command="run"):
        argv = [sys.executable, SELECT, command, "--platform", platform]
        if command in ("run", "plan"):
            argv += ["--suite", suite]
        argv += list(extra) + ["--registry", self.registry]
        return self._invoke(argv, REPO)

    def plan(self, platform, suite):
        return self.run(platform, suite, command="plan")

    def run_all(self, platform, *suites, jobs=2, extra=(), cwd=REPO):
        argv = [sys.executable, SELECT, "run-all", "--platform", platform, "--jobs=%s" % jobs,
                "--registry", self.registry] + list(extra) + list(suites)
        return self._invoke(argv, cwd)

    def _invoke(self, argv, cwd):
        return subprocess.run(
            argv, cwd=cwd, capture_output=True, text=True, timeout=120,
            env=dict(os.environ, PYTHONDONTWRITEBYTECODE="1"),
        )


def selection(result):
    m = SELECTION_RE.search(result.stdout)
    assert m, "no selection line in stdout: %r" % result.stdout
    return m.group("platform"), int(m.group("selected")), int(m.group("excluded"))


def test_lines(result):
    """The `<test> ... <status>` lines of the unittest verbosity-2 report."""
    return re.findall(r"^(test_\w+) \([^)]*\) \.\.\. (\w+)", result.stderr, re.M)


class SelectTestCase(unittest.TestCase):
    def setUp(self):
        self.ws = Workspace()
        self.addCleanup(self.ws.cleanup)
        self.suite = self.ws.suite("suite_a", {"test_a.py": TEST_A, "test_b.py": TEST_B, "helper.py": HELPER})


class LinuxExcludesRegisteredTests(SelectTestCase):
    def test_linux_runs_every_test_but_the_registered_one(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one")
        result = self.ws.run("linux", self.suite)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            sorted(test_lines(result)),
            [("test_alpha_two", "ok"), ("test_beta_one", "ok"), ("test_gamma_one", "ok")])
        self.assertEqual(selection(result), ("linux", 3, 1))

    def test_a_registered_class_or_module_is_excluded_as_a_whole(self):
        for key, remaining in (("test_a.Alpha", ["test_beta_one", "test_gamma_one"]),
                               ("test_a", ["test_gamma_one"]),
                               ("test_b", ["test_alpha_one", "test_alpha_two", "test_beta_one"])):
            with self.subTest(key=key):
                self.ws.register(self.suite, key)
                result = self.ws.run("linux", self.suite)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(sorted(n for n, _ in test_lines(result)), remaining)

    def test_a_registered_test_is_excluded_not_run_and_skipped(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one")
        result = self.ws.run("linux", self.suite)
        self.assertNotIn("test_alpha_one", result.stderr)
        self.assertNotIn("skipped", result.stderr)
        self.assertNotIn("skipped", result.stdout)

    def test_a_failing_registered_test_does_not_fail_the_linux_run(self):
        suite = self.ws.suite("suite_fail", {"test_f.py": """
            import unittest

            class Mac(unittest.TestCase):
                def test_needs_macos(self):
                    self.fail("only passes on macOS")

            class Portable(unittest.TestCase):
                def test_everywhere(self):
                    pass
        """})
        self.ws.register(suite, "test_f.Mac")
        linux = self.ws.run("linux", suite)
        self.assertEqual(linux.returncode, 0, linux.stderr)
        self.assertEqual(test_lines(linux), [("test_everywhere", "ok")])
        macos = self.ws.run("macos", suite)
        self.assertEqual(macos.returncode, 1)
        self.assertEqual(test_lines(macos), [("test_needs_macos", "FAIL")])

    def test_a_failing_unregistered_test_fails_the_linux_run(self):
        suite = self.ws.suite("suite_fail2", {"test_f.py": """
            import unittest

            class Portable(unittest.TestCase):
                def test_broken(self):
                    self.fail("really broken")
        """})
        self.ws.register("some/other/suite", "test_x")  # keys for another suite only
        result = self.ws.run("linux", suite)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(test_lines(result), [("test_broken", "FAIL")])


class MacosKeepsOnlyRegisteredTests(SelectTestCase):
    def test_macos_runs_only_the_registered_test(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one")
        result = self.ws.run("macos", self.suite)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(test_lines(result), [("test_alpha_one", "ok")])
        self.assertEqual(selection(result), ("macos", 1, 3))

    def test_macos_runs_every_registered_test_of_a_class_or_module(self):
        for key, wanted in (("test_a.Alpha", ["test_alpha_one", "test_alpha_two"]),
                            ("test_b", ["test_gamma_one"])):
            with self.subTest(key=key):
                self.ws.register(self.suite, key)
                result = self.ws.run("macos", self.suite)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(sorted(n for n, _ in test_lines(result)), wanted)

    def test_linux_and_macos_together_run_every_test_exactly_once(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one", "test_b")
        linux, macos = self.ws.run("linux", self.suite), self.ws.run("macos", self.suite)
        names = [n for n, _ in test_lines(linux)] + [n for n, _ in test_lines(macos)]
        self.assertEqual(sorted(names), ["test_alpha_one", "test_alpha_two", "test_beta_one", "test_gamma_one"])

    def test_a_suite_with_no_keys_has_nothing_macos_only_and_succeeds(self):
        self.ws.register("some/other/suite", "test_x")
        result = self.ws.run("macos", self.suite)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("nothing macOS-only here", result.stdout)
        self.assertEqual(test_lines(result), [])
        self.assertNotRegex(result.stderr, r"Ran \d+ tests?")


class DiscoveredNothingTests(SelectTestCase):
    """A suite that discovers zero tests fails on both platforms; decided before the platform filter."""

    def test_an_empty_suite_directory_fails_on_both_platforms(self):
        empty = self.ws.suite("suite_empty", {})
        self.ws.register(empty)
        for platform in ("linux", "macos"):
            with self.subTest(platform=platform):
                result = self.ws.run(platform, empty)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("suite_empty: no tests discovered", result.stderr)

    def test_a_module_that_defines_no_test_fails_on_both_platforms(self):
        bare = self.ws.suite("suite_bare", {"test_x.py": "import unittest\n\nVALUE = 1\n"})
        self.ws.register(bare)
        for platform in ("linux", "macos"):
            with self.subTest(platform=platform):
                result = self.ws.run(platform, bare)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("no tests discovered", result.stderr)

    def test_a_suite_whose_only_tests_are_registered_passes_on_both_platforms(self):
        only = self.ws.suite("suite_only", {"test_b.py": TEST_B})
        self.ws.register(only, "test_b")
        linux, macos = self.ws.run("linux", only), self.ws.run("macos", only)
        self.assertEqual(linux.returncode, 0, linux.stdout + linux.stderr)
        self.assertEqual(macos.returncode, 0, macos.stdout + macos.stderr)
        self.assertEqual(selection(linux), ("linux", 0, 1))
        self.assertEqual(selection(macos), ("macos", 1, 0))
        self.assertIn("discovered=1 selected=0 left-to-the-other-platform=1", linux.stdout)
        self.assertIn("discovered=1 selected=1 left-to-the-other-platform=0", macos.stdout)

    def test_an_import_error_in_the_only_module_still_fails_the_linux_run(self):
        broken = self.ws.suite("suite_broken", {"test_x.py": BROKEN_IMPORT})
        self.ws.register(broken)
        result = self.ws.run("linux", broken)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertNotIn("no tests discovered", result.stderr)
        self.assertIn("discovered=1 selected=1", result.stdout)

    def test_an_import_error_counts_as_discovered_on_macos_when_the_suite_has_keys(self):
        # (a macOS run of a suite with no key never runs anything: `nothing macOS-only here`)
        broken = self.ws.suite("suite_broken", {"test_x.py": BROKEN_IMPORT, "test_b.py": TEST_B})
        self.ws.register(broken, "test_b")
        result = self.ws.run("macos", broken)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("discovered=2 selected=2", result.stdout)


class StaleKeysTests(SelectTestCase):
    def test_a_key_matching_no_test_fails_the_run_on_both_platforms(self):
        for key in ("test_a.Gone", "test_a.Alpha.test_missing", "test_nowhere", "test_a.Alph"):
            for platform in ("linux", "macos"):
                with self.subTest(key=key, platform=platform):
                    self.ws.register(self.suite, "test_a.Alpha.test_alpha_one", key)
                    result = self.ws.run(platform, self.suite)
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn("::error::", result.stderr)
                    self.assertIn(key, result.stderr)
                    self.assertEqual(test_lines(result), [], "a stale registry must stop the run before it runs anything")

    def test_a_stale_key_fails_even_when_every_other_test_would_pass(self):
        self.ws.register(self.suite, "test_a.Gone")
        self.assertEqual(self.ws.run("linux", self.suite).returncode, 1)

    def test_keys_of_another_suite_are_not_stale_for_this_one(self):
        self.ws.register("some/other/suite", "test_not_here")
        self.assertEqual(self.ws.run("linux", self.suite).returncode, 0)

    def test_list_reports_a_stale_key_and_exits_one(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one", "test_a.Gone")
        result = self.ws.run("macos", self.suite, command="list")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("stale: %s::test_a.Gone" % self.suite, result.stdout)


class ImportFailuresTests(SelectTestCase):
    def setUp(self):
        super().setUp()
        self.broken = self.ws.suite("suite_broken", {
            "test_ok.py": TEST_B,
            "test_broken.py": BROKEN_IMPORT,
        })

    def test_a_module_that_fails_to_import_is_reported_and_fails_the_linux_run(self):
        self.ws.register(self.broken, "test_ok.Gamma.test_gamma_one")
        result = self.ws.run("linux", self.broken)
        self.assertEqual(result.returncode, 1)
        self.assertIn("test_broken", result.stderr)
        self.assertRegex(result.stderr, r"ModuleNotFoundError|ImportError")

    def test_a_module_that_fails_to_import_is_reported_and_fails_the_macos_run(self):
        self.ws.register(self.broken, "test_ok.Gamma.test_gamma_one")
        result = self.ws.run("macos", self.broken)
        self.assertEqual(result.returncode, 1)
        self.assertIn("test_broken", result.stderr)
        self.assertRegex(result.stderr, r"ModuleNotFoundError|ImportError")

    def test_the_import_failure_is_counted_as_selected_on_both_platforms(self):
        self.ws.register(self.broken, "test_ok.Gamma.test_gamma_one")
        for platform in ("linux", "macos"):
            with self.subTest(platform=platform):
                _, selected, _excluded = selection(self.ws.run(platform, self.broken))
                self.assertGreaterEqual(selected, 1)

    def test_the_other_tests_of_the_suite_still_run_beside_a_broken_module(self):
        self.ws.register("some/other/suite", "test_x")  # keys for another suite only
        result = self.ws.run("linux", self.broken)
        self.assertEqual(result.returncode, 1)
        self.assertIn(("test_gamma_one", "ok"), test_lines(result))


class WholeSuiteKeyTests(SelectTestCase):
    def test_a_whole_suite_key_registers_every_test_of_the_suite(self):
        self.ws.register(self.suite, "*")
        macos = self.ws.run("macos", self.suite)
        self.assertEqual(macos.returncode, 0, macos.stderr)
        self.assertEqual(sorted(n for n, _ in test_lines(macos)),
                         ["test_alpha_one", "test_alpha_two", "test_beta_one", "test_gamma_one"])
        self.assertEqual(selection(macos), ("macos", 4, 0))
        linux = self.ws.run("linux", self.suite)
        self.assertEqual(linux.returncode, 0, linux.stderr)
        self.assertEqual(test_lines(linux), [])
        self.assertEqual(selection(linux), ("linux", 0, 4))

    def test_a_whole_suite_key_does_not_register_another_suite(self):
        self.ws.suite("suite_c", {"test_c.py": TEST_B})
        self.ws.register(os.path.join(self.ws.root, "suite_c"), "*")
        result = self.ws.run("linux", self.suite)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(test_lines(result)), 4)

    def test_list_prints_every_registered_test_as_suite_double_colon_id(self):
        self.ws.register(self.suite, "test_a.Alpha")
        result = self.ws.run("macos", self.suite, command="list")
        self.assertEqual(result.returncode, 0, result.stderr)
        ids = sorted(result.stdout.split())
        self.assertEqual(ids, [
            "%s::test_a.Alpha.test_alpha_one" % self.suite,
            "%s::test_a.Alpha.test_alpha_two" % self.suite,
        ])


class OutputShapeTests(SelectTestCase):
    def test_the_selection_line_names_suite_platform_selected_and_excluded(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one")
        for platform, selected, excluded in (("linux", 3, 1), ("macos", 1, 3)):
            with self.subTest(platform=platform):
                result = self.ws.run(platform, self.suite)
                self.assertIn(
                    "selection: suite=%s platform=%s selected=%d excluded=%d" % (self.suite, platform, selected, excluded),
                    result.stdout.splitlines())

    def test_the_selection_line_comes_before_the_test_report(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one")
        result = self.ws.run("linux", self.suite)
        self.assertTrue(result.stdout.startswith("selection: "), result.stdout)

    def test_the_report_has_unittest_ok_lines_and_a_ran_n_tests_line(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one")
        result = self.ws.run("linux", self.suite)
        self.assertRegex(result.stderr, r"(?m)^test_alpha_two \(test_a\.Alpha\.test_alpha_two\) \.\.\. ok$")
        self.assertRegex(result.stderr, r"(?m)^Ran 3 tests in [0-9.]+s$")
        self.assertRegex(result.stderr, r"(?m)^OK$")

    def test_a_failing_run_reports_failed_and_exits_one(self):
        suite = self.ws.suite("suite_red", {"test_r.py": """
            import unittest

            class Red(unittest.TestCase):
                def test_red(self):
                    self.fail("no")
        """})
        self.ws.register("some/other/suite", "test_x")
        result = self.ws.run("linux", suite)
        self.assertEqual(result.returncode, 1)
        self.assertRegex(result.stderr, r"(?m)^FAILED \(failures=1\)$")
        self.assertRegex(result.stderr, r"test_red \(test_r\.Red\.test_red\) \.\.\. FAIL")

    def test_a_skip_inside_a_selected_test_is_reported_in_the_form_the_skip_guard_reads(self):
        suite = self.ws.suite("suite_skip", {"test_s.py": """
            import unittest

            class Skips(unittest.TestCase):
                def test_it_skips(self):
                    self.skipTest("because")
        """})
        self.ws.register("some/other/suite", "test_x")
        result = self.ws.run("linux", suite)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertRegex(result.stderr, r"(?m)^test_it_skips \(test_s\.Skips\.test_it_skips\) \.\.\. skipped 'because'$")
        self.assertRegex(result.stderr, r"\(skipped=1\)")

    def test_discovery_matches_unittest_discover_for_a_sibling_helper_module(self):
        # test_a imports `helper` from the suite directory, as `unittest discover -s <suite>` allows.
        self.ws.register("some/other/suite", "test_x")
        result = self.ws.run("linux", self.suite)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(("test_alpha_one", "ok"), test_lines(result))

    def test_a_trailing_slash_on_the_suite_still_finds_its_keys(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one")
        result = self.ws.run("linux", self.suite + "/")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("test_alpha_one", result.stderr)


class OneSuitePerProcessTests(unittest.TestCase):
    def setUp(self):
        self.ws = Workspace()
        self.addCleanup(self.ws.cleanup)
        self.first = self.ws.suite("first", {"test_dup.py": """
            import unittest

            class First(unittest.TestCase):
                def test_from_the_first_suite(self):
                    pass
        """})
        self.second = self.ws.suite("second", {"test_dup.py": """
            import unittest

            class Second(unittest.TestCase):
                def test_from_the_second_suite(self):
                    self.fail("the second suite's own content")
        """})
        self.ws.register("some/other/suite", "test_x")

    def test_two_suites_with_a_module_of_the_same_name_do_not_interfere_across_invocations(self):
        first = self.ws.run("linux", self.first)
        second = self.ws.run("linux", self.second)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(test_lines(first), [("test_from_the_first_suite", "ok")])
        self.assertEqual(second.returncode, 1)
        self.assertEqual(test_lines(second), [("test_from_the_second_suite", "FAIL")])
        # And in the other order: nothing is cached between processes.
        again = self.ws.run("linux", self.first)
        self.assertEqual(test_lines(again), [("test_from_the_first_suite", "ok")])

    def test_the_run_command_does_not_accept_two_suites(self):
        for extra in (["--suite", self.second], [self.second]):
            with self.subTest(extra=extra):
                argv = [sys.executable, SELECT, "run", "--platform", "linux", "--suite", self.first] + extra + [
                    "--registry", self.ws.registry]
                result = subprocess.run(argv, cwd=REPO, capture_output=True, text=True, timeout=120,
                                        env=dict(os.environ, PYTHONDONTWRITEBYTECODE="1"))
                ran = {name for name, _ in test_lines(result)}
                # Either the call is refused, or it ran exactly one suite: never both in one process.
                self.assertFalse(
                    {"test_from_the_first_suite", "test_from_the_second_suite"} <= ran,
                    "two suites ran in one process: %s" % result.stderr)
                if not ran:
                    self.assertNotEqual(result.returncode, 0)

    def test_the_run_command_requires_a_suite_and_a_platform(self):
        for argv in (["run", "--platform", "linux", "--registry", self.ws.registry],
                     ["run", "--suite", self.first, "--registry", self.ws.registry]):
            with self.subTest(argv=argv):
                result = subprocess.run([sys.executable, SELECT] + argv, cwd=REPO, capture_output=True, text=True,
                                        timeout=120, env=dict(os.environ, PYTHONDONTWRITEBYTECODE="1"))
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(test_lines(result), [])

    def test_an_unknown_platform_is_refused(self):
        result = subprocess.run(
            [sys.executable, SELECT, "run", "--platform", "windows", "--suite", self.first,
             "--registry", self.ws.registry],
            cwd=REPO, capture_output=True, text=True, timeout=120, env=dict(os.environ, PYTHONDONTWRITEBYTECODE="1"))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(test_lines(result), [])


# -- one process per test file ---------------------------------------------------------------------

FOUR_IDS = ["test_a.Alpha.test_alpha_one", "test_a.Alpha.test_alpha_two", "test_a.Beta.test_beta_one",
            "test_b.Gamma.test_gamma_one"]

# Writes this process's marker, then waits for the other file's: only two overlapping processes both pass.
MEETS_THE_OTHER_FILE = """
    import os, time, unittest

    class Meets(unittest.TestCase):
        def test_meets_the_other_file(self):
            with open({mine!r}, "w") as f:
                f.write(str(os.getpid()))
            deadline = time.time() + 30
            while not os.path.exists({theirs!r}):
                self.assertLess(time.time(), deadline, "the other unit never ran beside this one")
                time.sleep(0.05)
"""

# Fails when more than `limit` of these files are inside their test at the same time.
COUNTS_ITS_NEIGHBOURS = """
    import os, time, unittest

    class Busy(unittest.TestCase):
        def test_not_too_many_at_once(self):
            mine = os.path.join({running!r}, str(os.getpid()))
            open(mine, "w").close()
            try:
                for _ in range(20):
                    self.assertLessEqual(len(os.listdir({running!r})), {limit})
                    time.sleep(0.05)
            finally:
                os.remove(mine)
"""


def marking_test(marker):
    """A passing test that leaves proof on disk that it ran."""
    return """
        import unittest

        class Marks(unittest.TestCase):
            def test_marks(self):
                with open(%r, "a") as f:
                    f.write("ran")
    """ % marker


def unit(suite, filename):
    return "%s (%s)" % (suite, filename)


def sections(result):
    """`[(title, text)]` for each `=== title` block of a run-all report, in order."""
    parts = re.split(r"^=== (.+)$", result.stdout, flags=re.M)
    return list(zip(parts[1::2], parts[2::2]))


def unit_logs(result):
    return {title: text for title, text in sections(result) if title != "summary"}


def unit_order(result):
    return [title for title, _ in sections(result) if title != "summary"]


def summary(result):
    """`{unit: "ok" | "FAILED"}` from the `=== summary` block, whose unit lines also carry the seconds."""
    blocks = dict(sections(result))
    assert "summary" in blocks, "no `=== summary` block:\n%s\n%s" % (result.stdout, result.stderr)
    out = {}
    for line in blocks["summary"].splitlines():
        m = re.search(r"\S+ \(test\w*\.py\)", line)
        if m is None:
            continue
        rest = line.replace(m.group(0), "")
        status = re.findall(r"\b(ok|FAILED)\b", rest)
        assert len(status) == 1 and re.search(r"\d", rest), "bad summary line: %r" % line
        out[m.group(0)] = status[0]
    return out


def final_line(result):
    """`(platform, units, selected, jobs)` from the last line of the report."""
    last = (result.stdout.rstrip("\n").splitlines() or [""])[-1]
    m = re.fullmatch(r"run-all: platform=(\w+) units=(\d+) selected=(\d+) jobs=(\d+) wall=\d+(?:\.\d+)?s", last)
    assert m, "bad final line: %r (stderr: %r)" % (last, result.stderr)
    return m.group(1), int(m.group(2)), int(m.group(3)), int(m.group(4))


def ran_ids(text):
    """The ids of the `<name> (<id>) ... <status>` report lines, sorted, repeats kept."""
    return sorted(re.findall(r"^test_\w+ \(([^)]*)\) \.\.\. ", text, re.M))


def planned(result):
    lines = [line for line in result.stdout.splitlines() if line.startswith("plan: ")]
    assert len(lines) == 1, "expected one `plan:` line: %r / %r" % (result.stdout, result.stderr)
    return json.loads(lines[0][len("plan: "):])


class RunPatternTests(SelectTestCase):
    def test_a_pattern_runs_only_that_files_tests_minus_the_registered_ones(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one")
        result = self.ws.run("linux", self.suite, "--pattern", "test_a.py")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(ran_ids(result.stderr), ["test_a.Alpha.test_alpha_two", "test_a.Beta.test_beta_one"])
        self.assertEqual(selection(result), ("linux", 2, 1))

    def test_a_pattern_on_macos_runs_that_files_registered_tests(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one", "test_b")
        result = self.ws.run("macos", self.suite, "--pattern", "test_a.py")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(ran_ids(result.stderr), ["test_a.Alpha.test_alpha_one"])
        self.assertEqual(selection(result), ("macos", 1, 2))

    def test_a_key_belonging_to_another_file_does_not_fail_a_pattern_run(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one")
        for platform, ids, counts in (("linux", ["test_b.Gamma.test_gamma_one"], (1, 0)), ("macos", [], (0, 1))):
            with self.subTest(platform=platform):
                result = self.ws.run(platform, self.suite, "--pattern", "test_b.py")
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(ran_ids(result.stderr), ids)
                self.assertEqual(selection(result), (platform,) + counts)

    def test_a_pattern_that_discovers_nothing_fails(self):
        self.ws.register("some/other/suite", "test_x")
        result = self.ws.run("linux", self.suite, "--pattern", "test_nowhere.py")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("no tests discovered", result.stderr)


class PlanTests(SelectTestCase):
    def assert_plan_fails(self, suite, platform="linux"):
        result = self.ws.plan(platform, suite)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("::error::", result.stderr)
        self.assertNotRegex(result.stdout, r"(?m)^plan: ")
        return result.stderr

    def test_plan_names_every_test_file_with_its_selected_count_on_each_platform(self):
        self.ws.suite("suite_a", {"test_empty.py": "VALUE = 1\n"})  # no test: not a unit
        self.ws.register(self.suite, "test_b")
        for platform, units in (("linux", [["test_a.py", 3], ["test_b.py", 0]]),
                                ("macos", [["test_a.py", 0], ["test_b.py", 1]])):
            with self.subTest(platform=platform):
                result = self.ws.plan(platform, self.suite)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(planned(result), {"suite": self.suite, "units": units})

    def test_a_file_that_fails_to_import_is_a_unit_so_that_it_gets_run_and_fails(self):
        suite = self.ws.suite("suite_broken", {"test_broken.py": BROKEN_IMPORT, "test_ok.py": TEST_B})
        self.ws.register("some/other/suite", "test_x")
        result = self.ws.plan("linux", suite)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(planned(result)["units"], [["test_broken.py", 1], ["test_ok.py", 1]])

    def test_plan_fails_on_a_suite_with_no_tests(self):
        empty = self.ws.suite("suite_empty", {})
        self.ws.register("some/other/suite", "test_x")
        self.assertIn("no tests discovered", self.assert_plan_fails(empty))

    def test_plan_fails_on_a_stale_registry_key(self):
        self.ws.register(self.suite, "test_a.Gone")
        for platform in ("linux", "macos"):
            with self.subTest(platform=platform):
                self.assertIn("test_a.Gone", self.assert_plan_fails(self.suite, platform))

    def test_plan_fails_on_a_test_that_no_top_level_file_would_run(self):
        # `unittest discover` descends into packages; a run per top-level file would silently drop these.
        self.ws.suite("suite_a/pkg", {"__init__.py": "", "test_x.py": TEST_B})
        self.ws.register("some/other/suite", "test_x")
        self.assertIn("pkg.test_x", self.assert_plan_fails(self.suite))

    def test_a_class_imported_from_a_sibling_test_file_counts_for_both_files(self):
        suite = self.ws.suite("suite_shared", {
            "test_a.py": TEST_B,
            "test_b.py": """
                import unittest
                from test_a import Gamma

                class Own(unittest.TestCase):
                    def test_own(self):
                        pass
            """,
        })
        self.ws.register("some/other/suite", "test_x")
        plan = self.ws.plan("linux", suite)
        self.assertEqual(plan.returncode, 0, plan.stderr)
        self.assertEqual(planned(plan)["units"], [["test_a.py", 1], ["test_b.py", 2]])
        result = self.ws.run_all("linux", suite)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(ran_ids(result.stdout),
                         ["test_a.Gamma.test_gamma_one", "test_a.Gamma.test_gamma_one", "test_b.Own.test_own"])

    def test_a_class_defined_in_a_helper_module_counts_for_the_file_that_imports_it(self):
        suite = self.ws.suite("suite_base", {
            "cases.py": TEST_B,
            "test_uses.py": "from cases import Gamma\n",
        })
        self.ws.register("some/other/suite", "test_x")
        plan = self.ws.plan("linux", suite)
        self.assertEqual(plan.returncode, 0, plan.stderr)
        self.assertEqual(planned(plan)["units"], [["test_uses.py", 1]])
        result = self.ws.run_all("linux", suite)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(ran_ids(result.stdout), ["cases.Gamma.test_gamma_one"])


class RunAllTestCase(SelectTestCase):
    def setUp(self):
        super().setUp()
        self.ws.register("some/other/suite", "test_x")  # most tests register nothing of their own
        self.a, self.b = unit(self.suite, "test_a.py"), unit(self.suite, "test_b.py")

    def assert_passed(self, result):
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def assert_failed(self, result):
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)

    def assert_nothing_ran(self, result):
        self.assertNotRegex(result.stdout + result.stderr, r"Ran \d+ tests?")


class RunAllRunsEverythingOnceTests(RunAllTestCase):
    def test_every_test_of_every_file_runs_exactly_once(self):
        result = self.ws.run_all("linux", self.suite, jobs=2)
        self.assert_passed(result)
        self.assertEqual(ran_ids(result.stdout), FOUR_IDS)
        self.assertEqual(unit_order(result), [self.a, self.b])
        self.assertEqual(summary(result), {self.a: "ok", self.b: "ok"})
        self.assertEqual(final_line(result), ("linux", 2, 4, 2))

    def test_each_units_log_is_printed_whole_under_its_own_heading(self):
        result = self.ws.run_all("linux", self.suite)
        self.assert_passed(result)
        logs = unit_logs(result)
        self.assertEqual(ran_ids(logs[self.a]), FOUR_IDS[:3])
        self.assertEqual(ran_ids(logs[self.b]), FOUR_IDS[3:])
        for label, count in ((self.a, 3), (self.b, 1)):
            self.assertIn("selected=%d" % count, logs[label])
            self.assertRegex(logs[label], r"(?m)^Ran %d tests? in [0-9.]+s$" % count)

    def test_linux_and_macos_together_run_every_test_exactly_once(self):
        self.ws.register(self.suite, "test_a.Alpha.test_alpha_one", "test_b")
        linux, macos = self.ws.run_all("linux", self.suite), self.ws.run_all("macos", self.suite)
        self.assert_passed(linux)
        self.assert_passed(macos)
        self.assertEqual(sorted(ran_ids(linux.stdout) + ran_ids(macos.stdout)), FOUR_IDS)
        self.assertEqual(ran_ids(macos.stdout), [FOUR_IDS[0], FOUR_IDS[3]])

    def test_relative_suite_paths_and_their_registry_keys_work_as_make_passes_them(self):
        self.ws.register("suite_a", "test_a.Alpha.test_alpha_one")
        result = self.ws.run_all("linux", "suite_a", cwd=self.ws.root)
        self.assert_passed(result)
        self.assertEqual(ran_ids(result.stdout), FOUR_IDS[1:])
        self.assertEqual(unit_order(result), [unit("suite_a", "test_a.py"), unit("suite_a", "test_b.py")])

    def test_two_suites_with_a_module_of_the_same_name_each_run_their_own_content(self):
        suites = [self.ws.suite(name, {"test_dup.py": """
            import unittest

            class Own(unittest.TestCase):
                def test_of_%s(self):
                    pass
        """ % name}) for name in ("first", "second")]
        result = self.ws.run_all("linux", *suites)
        self.assert_passed(result)
        logs = unit_logs(result)
        for name, suite in zip(("first", "second"), suites):
            self.assertEqual(ran_ids(logs[unit(suite, "test_dup.py")]), ["test_dup.Own.test_of_%s" % name])

    def test_a_file_whose_tests_are_all_registered_is_not_run_on_linux(self):
        self.ws.register(self.suite, "test_b")
        result = self.ws.run_all("linux", self.suite)
        self.assert_passed(result)
        self.assertEqual(ran_ids(result.stdout), FOUR_IDS[:3])
        self.assertEqual(len(re.findall(r"(?m)^Ran \d+ tests?", result.stdout)), 1, result.stdout)

    def test_a_suite_with_nothing_for_this_platform_does_not_fail_the_others(self):
        other = self.ws.suite("suite_c", {"test_c.py": TEST_B})
        for platform, ids in (("linux", FOUR_IDS), ("macos", ["test_c.Gamma.test_gamma_one"])):
            with self.subTest(platform=platform):
                self.ws.register(other, "*")
                result = self.ws.run_all(platform, self.suite, other)
                self.assert_passed(result)
                self.assertEqual(ran_ids(result.stdout), ids)


class RunAllFailsLoudlyTests(RunAllTestCase):
    def test_a_failing_test_fails_the_run_and_the_other_file_still_runs_and_is_printed(self):
        suite = self.ws.suite("suite_red", {
            "test_a.py": """
                import unittest

                class Red(unittest.TestCase):
                    def test_red(self):
                        self.fail("the reason it is red")
            """,
            "test_b.py": TEST_B,
        })
        result = self.ws.run_all("linux", suite, jobs=1)
        self.assert_failed(result)
        logs = unit_logs(result)
        self.assertIn("the reason it is red", logs[unit(suite, "test_a.py")])
        self.assertEqual(ran_ids(logs[unit(suite, "test_b.py")]), ["test_b.Gamma.test_gamma_one"])
        self.assertEqual(summary(result), {unit(suite, "test_a.py"): "FAILED", unit(suite, "test_b.py"): "ok"})

    def test_a_file_that_fails_to_import_fails_the_run_and_the_other_file_still_runs(self):
        suite = self.ws.suite("suite_broken", {"test_broken.py": BROKEN_IMPORT, "test_ok.py": TEST_B})
        result = self.ws.run_all("linux", suite)
        self.assert_failed(result)
        logs = unit_logs(result)
        self.assertIn("a_module_that_does_not_exist_anywhere_xyz", logs[unit(suite, "test_broken.py")])
        self.assertEqual(ran_ids(logs[unit(suite, "test_ok.py")]), ["test_ok.Gamma.test_gamma_one"])
        self.assertEqual(summary(result),
                         {unit(suite, "test_broken.py"): "FAILED", unit(suite, "test_ok.py"): "ok"})

    def test_a_stale_key_in_any_suite_fails_before_any_unit_runs(self):
        marker = os.path.join(self.ws.root, "ran")
        good = self.ws.suite("suite_good", {"test_m.py": marking_test(marker)})
        self.ws.register(self.suite, "test_a.Gone")
        for suites in ((self.suite, good), (good, self.suite)):
            with self.subTest(stale_suite_is=suites.index(self.suite) + 1):
                result = self.ws.run_all("linux", *suites)
                self.assert_failed(result)
                self.assertIn("test_a.Gone", result.stdout + result.stderr)
                self.assert_nothing_ran(result)
                self.assertFalse(os.path.exists(marker), "a unit ran although planning failed")

    def test_a_suite_with_no_tests_fails_before_any_unit_runs(self):
        marker = os.path.join(self.ws.root, "ran")
        good = self.ws.suite("suite_good", {"test_m.py": marking_test(marker)})
        empty = self.ws.suite("suite_empty", {})
        for suites in ((empty,), (good, empty)):
            with self.subTest(suites=len(suites)):
                result = self.ws.run_all("linux", *suites)
                self.assert_failed(result)
                self.assertIn("no tests discovered", result.stdout + result.stderr)
                self.assert_nothing_ran(result)
                self.assertFalse(os.path.exists(marker), "a unit ran although planning failed")

    def test_a_unit_that_runs_fewer_tests_than_planned_fails_although_every_test_passes(self):
        # `Extra` exists only when test_a was imported first: under suite discovery, not on its own.
        self.ws.suite("suite_a", {"test_z.py": """
            import sys, unittest

            class Zed(unittest.TestCase):
                def test_always(self):
                    pass

            if "test_a" in sys.modules:
                class Extra(unittest.TestCase):
                    def test_only_under_suite_discovery(self):
                        pass
        """})
        z = unit(self.suite, "test_z.py")
        self.assertIn(["test_z.py", 2], planned(self.ws.plan("linux", self.suite))["units"])
        result = self.ws.run_all("linux", self.suite)
        self.assert_failed(result)
        self.assertNotRegex(result.stdout, r"\.\.\. (FAIL|ERROR)")
        self.assertEqual(summary(result), {self.a: "ok", self.b: "ok", z: "FAILED"})

    def test_a_unit_that_exits_zero_without_reporting_its_selection_fails(self):
        self.ws.suite("suite_a", {"test_z.py": """
            import os, sys, unittest

            if "test_a" not in sys.modules:
                os._exit(0)

            class Zed(unittest.TestCase):
                def test_always(self):
                    pass
        """})
        z = unit(self.suite, "test_z.py")
        result = self.ws.run_all("linux", self.suite)
        self.assert_failed(result)
        self.assertEqual(summary(result), {self.a: "ok", self.b: "ok", z: "FAILED"})

    def test_a_unit_that_hangs_is_stopped_and_every_log_is_still_printed(self):
        self.ws.suite("suite_a", {"test_z.py": """
            import sys, time, unittest

            class Hangs(unittest.TestCase):
                def test_hangs(self):
                    print("about to hang", file=sys.stderr, flush=True)
                    time.sleep(60)
        """})
        z = unit(self.suite, "test_z.py")
        started = time.monotonic()
        result = self.ws.run_all("linux", self.suite, extra=("--unit-timeout", "8"))
        self.assertLess(time.monotonic() - started, 55, "the hung unit was waited for, not stopped")
        self.assert_failed(result)
        logs = unit_logs(result)
        self.assertIn("about to hang", logs[z])
        self.assertEqual(ran_ids(logs[self.b]), FOUR_IDS[3:])
        self.assertEqual(summary(result), {self.a: "ok", self.b: "ok", z: "FAILED"})

    def test_the_timeout_holds_when_the_hung_unit_left_a_child_process_holding_its_output(self):
        flag = os.path.join(self.ws.root, "keep_waiting")  # the child leaves when the workspace is removed
        open(flag, "w").close()
        child = ("import os, time\nend = time.time() + 60\n"
                 "while os.path.exists(%r) and time.time() < end:\n    time.sleep(0.2)\n" % flag)
        suite = self.ws.suite("suite_child", {"test_z.py": """
            import subprocess, sys, unittest

            class Hangs(unittest.TestCase):
                def test_hangs_in_a_child(self):
                    subprocess.Popen([sys.executable, "-c", %r]).wait()
        """ % child})
        started = time.monotonic()
        result = self.ws.run_all("linux", suite, extra=("--unit-timeout", "8"))
        self.assertLess(time.monotonic() - started, 45, "run-all waited for the hung unit's child")
        self.assert_failed(result)
        self.assertEqual(summary(result), {unit(suite, "test_z.py"): "FAILED"})

    def test_jobs_below_one_is_refused(self):
        self.assert_passed(self.ws.run_all("linux", self.suite, jobs=1))
        for jobs in (0, -1):
            with self.subTest(jobs=jobs):
                result = self.ws.run_all("linux", self.suite, jobs=jobs)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("jobs", result.stderr)
                self.assert_nothing_ran(result)


class RunAllOutputForTheSkipCheckTests(RunAllTestCase):
    def skip_check(self, result):
        log = os.path.join(self.ws.root, "pytests.txt")
        with open(log, "w", encoding="utf-8") as f:
            f.write(result.stdout)
        return subprocess.run([sys.executable, SKIP_CHECK, "--log", log], capture_output=True, text=True, timeout=60)

    def test_a_run_without_skips_passes_the_skip_check(self):
        result = self.ws.run_all("linux", self.suite)
        self.assert_passed(result)
        self.assertRegex(result.stdout, r"(?m)^test_gamma_one \(test_b\.Gamma\.test_gamma_one\) \.\.\. ok$")
        self.assertRegex(result.stdout, r"(?m)^Ran 3 tests in [0-9.]+s$")
        check = self.skip_check(result)
        self.assertEqual(check.returncode, 0, check.stdout)

    def test_a_skip_that_is_not_allowlisted_still_reaches_the_skip_check(self):
        self.ws.suite("suite_a", {"test_s.py": """
            import unittest

            class Skips(unittest.TestCase):
                def test_it_skips(self):
                    self.skipTest("because")
        """})
        result = self.ws.run_all("linux", self.suite)
        self.assert_passed(result)
        self.assertRegex(result.stdout, r"(?m)^test_it_skips \(test_s\.Skips\.test_it_skips\) \.\.\. skipped 'because'$")
        self.assertIn("(skipped=1)", result.stdout)
        check = self.skip_check(result)
        self.assertEqual(check.returncode, 1, check.stdout)
        self.assertIn("test_it_skips", check.stdout)

    def test_a_file_that_skips_itself_at_import_is_run_and_its_skip_is_seen(self):
        self.ws.suite("suite_a", {"test_s.py": """
            import unittest

            raise unittest.SkipTest("the whole file")
        """})
        result = self.ws.run_all("linux", self.suite)
        self.assert_passed(result)
        self.assertIn("skipped 'the whole file'", unit_logs(result)[unit(self.suite, "test_s.py")])
        self.assertEqual(self.skip_check(result).returncode, 1)


class RunAllParallelTests(RunAllTestCase):
    def test_the_number_of_jobs_changes_neither_what_runs_nor_the_order_of_the_logs(self):
        def files(prefix, slow):
            return {name: """
                import time, unittest

                class %s(unittest.TestCase):
                    def test_one(self):
                        time.sleep(%s)
            """ % (prefix, 1.5 if name == slow else 0) for name in ("test_a.py", "test_b.py", "test_c.py")}

        # The first unit in plan order is the last to finish; the suites are given in reverse name order.
        later = self.ws.suite("zz_suite", files("Zed", "test_a.py"))
        earlier = self.ws.suite("aa_suite", files("Ay", None))
        order = [unit(s, f) for s in (later, earlier) for f in ("test_a.py", "test_b.py", "test_c.py")]
        ids = []
        for jobs in (1, 4):
            with self.subTest(jobs=jobs):
                result = self.ws.run_all("linux", later, earlier, jobs=jobs)
                self.assert_passed(result)
                self.assertEqual(unit_order(result), order)
                self.assertEqual(final_line(result), ("linux", 6, 6, jobs))
                ids.append(ran_ids(result.stdout))
        self.assertEqual([len(i) for i in ids], [6, 6])
        self.assertEqual(ids[0], ids[1])

    def test_two_units_run_at_the_same_time_in_separate_processes(self):
        one, two = os.path.join(self.ws.root, "one"), os.path.join(self.ws.root, "two")
        suite = self.ws.suite("suite_meet", {
            "test_one.py": MEETS_THE_OTHER_FILE.format(mine=one, theirs=two),
            "test_two.py": MEETS_THE_OTHER_FILE.format(mine=two, theirs=one),
        })
        result = self.ws.run_all("linux", suite, jobs=2)
        self.assert_passed(result)
        with open(one) as f, open(two) as g:
            self.assertNotEqual(f.read(), g.read(), "both units ran in one process")

    def test_no_more_units_run_at_once_than_jobs_allows(self):
        for jobs in (1, 2):
            with self.subTest(jobs=jobs):
                running = os.path.join(self.ws.root, "running%d" % jobs)
                os.makedirs(running)
                body = COUNTS_ITS_NEIGHBOURS.format(running=running, limit=jobs)
                suite = self.ws.suite("suite_busy%d" % jobs, {"test_%d.py" % n: body for n in range(4)})
                self.assert_passed(self.ws.run_all("linux", suite, jobs=jobs))


if __name__ == "__main__":
    unittest.main()
