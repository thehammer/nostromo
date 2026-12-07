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

Stdlib only.

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_python_test_select.py' -v
"""

import os
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
SELECT = os.path.join(REPO, "scripts", "python_test_select.py")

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
        if command == "run":
            argv += ["--suite", suite]
        argv += list(extra) + ["--registry", self.registry]
        return subprocess.run(
            argv, cwd=REPO, capture_output=True, text=True, timeout=120,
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


if __name__ == "__main__":
    unittest.main()
