"""`make python-test` is split into fast and slow suite lists. Nothing may drop out of the split."""
import os
import re
import tempfile
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))

# The suites `make python-test` ran before it was split. Adding a suite is fine; removing one is not.
ORIGINAL = {
    "tests/transcript_load", "tests/doctor", "tests/doctor_preflight", "tests/ios_policy", "tests/fake_mother",
    "tests/fake_claude_perm", "tests/mother_contract", "tests/mother_policy", "tests/hit_test_policy",
    "tests/app_control", "tests/qa_instance", "tests/launch_smoke", "tests/ci_policy", "tests/operator_pin",
    "tests/ci_remote", "tests/mac_shards", "scripts/qa/tests", "scripts/tracker/tests", "tests/gates",
    "tests/restart_guard",
}


def _makefile():
    with open(os.path.join(REPO, "Makefile")) as f:
        return f.read()


def _list(name):
    m = re.search(rf"^{name} := (.*)$", _makefile(), re.M)
    assert m, f"no {name} in the Makefile"
    return m.group(1).split()


SUITE_LISTS = ["$(PY_FAST_SUITES)", "$(PY_SLOW_SUITES)"]
LINUX_RECIPE = ("python3 scripts/python_test_select.py run-all --platform linux --jobs $(PY_JOBS) "
                "$(PY_FAST_SUITES) $(PY_SLOW_SUITES)")


def _recipe(makefile_text, target):
    """The recipe lines of `target`, tabs kept, or None."""
    m = re.search(r"^%s:\n((?:\t.*\n)+)" % re.escape(target), makefile_text, re.M)
    return None if m is None else m.group(1).splitlines()


def selector_recipe_problems(makefile_text, target, platform):
    """What is wrong with the `target` recipe: it must run every suite of both lists through the platform
    selector (`scripts/python_test_select.py`) and fail when a suite fails. Linux is one `run-all` command
    (parallel, one process per test file); macOS is a serial `set -e` loop over `run`. Empty list when right."""
    lines = _recipe(makefile_text, target)
    if lines is None:
        return ["no `%s` recipe" % target]
    problems = []
    if len(lines) != 1:
        problems.append("the recipe has %d lines, expected exactly one" % len(lines))
    if platform == "linux":
        if lines[0] != "\t" + LINUX_RECIPE:
            problems.append("the recipe is %r, expected %r" % (lines[0].strip(), LINUX_RECIPE))
        return problems
    body = " ".join(lines)
    loop = re.search(r"for d in (.*?); do (.*?); done", body)
    if loop is None:
        return problems + ["the recipe is not a `for d in ...; do ...; done` loop"]
    if loop.group(1).split() != SUITE_LISTS:
        problems.append("the loop iterates %r, expected exactly $(PY_FAST_SUITES) $(PY_SLOW_SUITES)" % loop.group(1))
    want = "python3 scripts/python_test_select.py run --platform %s --suite $$d" % platform
    if loop.group(2).strip() != want:
        problems.append("the loop body is %r, expected %r" % (loop.group(2).strip(), want))
    if not re.match(r"\s*set -e;", body):
        problems.append("the recipe does not `set -e`: a failing suite would not fail the target")
    return problems


def py_jobs_default_problems(makefile_text):
    """`PY_JOBS ?= <positive integer>`: the Linux recipe needs a number when the caller passes none."""
    found = re.findall(r"^PY_JOBS[ \t]*\?=[ \t]*(.*?)[ \t]*$", makefile_text, re.M)
    if len(found) == 1 and re.fullmatch(r"[1-9]\d*", found[0]):
        return []
    return ["expected one `PY_JOBS ?= <positive integer>`, found %r" % found]


class PythonTestSelectorRecipeTests(unittest.TestCase):
    """`python-test-linux` and `python-test-macos-only` run every suite of both lists through the selector."""

    TARGETS = {"python-test-linux": "linux", "python-test-macos-only": "macos"}

    def test_each_selector_recipe_runs_both_suite_lists_through_the_selector(self):
        for target, platform in self.TARGETS.items():
            with self.subTest(target=target):
                self.assertEqual(selector_recipe_problems(_makefile(), target, platform), [])

    def test_each_selector_target_is_phony(self):
        phony = re.search(r"^\.PHONY:(.*)$", _makefile(), re.M).group(1).split()
        for target in self.TARGETS:
            self.assertIn(target, phony)

    def test_the_two_targets_use_their_own_platform_and_the_same_suites(self):
        for target, platform in self.TARGETS.items():
            with self.subTest(target=target):
                body = " ".join(_recipe(_makefile(), target))
                self.assertEqual(re.findall(r"\$\(PY_\w*SUITES\)", body), SUITE_LISTS)
                self.assertEqual(re.findall(r"--platform (\w+)", body), [platform])

    def test_the_makefile_gives_py_jobs_a_positive_default(self):
        self.assertEqual(py_jobs_default_problems(_makefile()), [])

    def test_the_py_jobs_check_bites(self):
        for bad in ("", "PY_JOBS ?= 0\n", "PY_JOBS ?=\n", "PY_JOBS := 4\n", "PY_JOBS ?= $(shell nproc)\n"):
            with self.subTest(text=bad):
                self.assertTrue(py_jobs_default_problems(bad))
        self.assertEqual(py_jobs_default_problems("PY_JOBS ?= 12\n"), [])

    def assert_each_mutation_bites(self, target, mutations):
        """`mutations` maps a name to a function of the recipe text; each result must be reported."""
        text = _makefile()
        platform = self.TARGETS[target]
        self.assertEqual(selector_recipe_problems(text, target, platform), [])
        head, sep0, tail = text.partition("\n%s:\n" % target)
        self.assertTrue(tail, "no %s recipe" % target)
        recipe, sep, rest = tail.partition("\n\n")
        for name, mutate in mutations.items():
            with self.subTest(target=target, mutation=name):
                changed = mutate(recipe)
                self.assertNotEqual(changed, recipe, "the mutation did nothing")
                self.assertTrue(selector_recipe_problems(head + sep0 + changed + sep + rest, target, platform))

    def test_the_linux_check_bites(self):
        def swap(old, new):
            return lambda recipe: recipe.replace(old, new, 1)

        def loop(command):
            return lambda recipe: "\tset -e; for d in $(PY_FAST_SUITES) $(PY_SLOW_SUITES); do %s; done" % command

        self.assert_each_mutation_bites("python-test-linux", {
            "slow list dropped": swap(" $(PY_SLOW_SUITES)", ""),
            "fast list dropped": swap(" $(PY_FAST_SUITES)", ""),
            "wrong platform": swap("--platform linux", "--platform macos"),
            "no --jobs": swap(" --jobs $(PY_JOBS)", ""),
            "the old serial loop": loop("python3 scripts/python_test_select.py run --platform linux --suite $$d"),
            "plain unittest discover": loop("python3 -m unittest discover -s $$d -v"),
            "make ignores the exit status": swap("\t", "\t-"),
            "a second line": lambda recipe: recipe + "\n\ttrue",
        })

    def test_the_macos_check_bites(self):
        def swap(old, new):
            return lambda recipe: recipe.replace(old, new, 1)

        run = "python3 scripts/python_test_select.py run --platform macos --suite $$d"
        self.assert_each_mutation_bites("python-test-macos-only", {
            "slow list dropped": swap("$(PY_FAST_SUITES) $(PY_SLOW_SUITES);", "$(PY_FAST_SUITES);"),
            "fast list dropped": swap("$(PY_FAST_SUITES) $(PY_SLOW_SUITES);", "$(PY_SLOW_SUITES);"),
            "wrong platform": swap("--platform macos", "--platform linux"),
            "no suite argument": swap(" --suite $$d", ""),
            "no set -e": swap("set -e; ", ""),
            "serial recipe instead": swap(run, "python3 -m unittest discover -s $$d -v"),
        })

    def test_a_missing_recipe_is_reported(self):
        for target, platform in self.TARGETS.items():
            self.assertTrue(selector_recipe_problems("all:\n\ttrue\n", target, platform))


class PythonTestSplitTests(unittest.TestCase):
    def test_every_original_suite_is_in_exactly_one_list(self):
        fast, slow = _list("PY_FAST_SUITES"), _list("PY_SLOW_SUITES")
        self.assertEqual(set(fast) & set(slow), set(), "a suite is in both lists")
        self.assertEqual(len(fast), len(set(fast)))
        self.assertEqual(len(slow), len(set(slow)))
        self.assertLessEqual(ORIGINAL, set(fast) | set(slow), "a suite fell out of the split")

    def test_python_test_recipe_and_the_two_lists_name_the_same_suites(self):
        m = re.search(r"^python-test:\n((?:\t.*\n)+)", _makefile(), re.M)
        self.assertIsNotNone(m, "no python-test recipe")
        recipe = re.findall(r"^\tpython3 -m unittest discover -s (\S+) -v$", m.group(1), re.M)
        self.assertEqual(len(recipe), len(m.group(1).strip().splitlines()), "an unexpected line in the recipe")
        self.assertEqual(sorted(recipe), sorted(_list("PY_FAST_SUITES") + _list("PY_SLOW_SUITES")))

    def test_every_listed_suite_exists(self):
        for d in _list("PY_FAST_SUITES") + _list("PY_SLOW_SUITES"):
            self.assertTrue(os.path.isdir(os.path.join(REPO, d)), d)


# Directories that hold a `test*.py` file but are deliberately not Python suites: "<repo-relative dir>": why.
# Empty today: a scan of tests/ and scripts/ found only the suites listed in the Makefile (the Rust
# integration tests are tests/*.rs files, not directories with test*.py). Add an entry, with a reason, rather
# than leaving a real suite unlisted.
NOT_A_SUITE = {
    "scripts": "scripts/test_selection.py, test_selection_map.py and test_selection_outcomes.py are CI scripts "
               "named after test selection, not tests; their tests are in tests/ci_policy",
}

SKIPPED_DIRS = {"__pycache__", ".git", "node_modules", "target"}


def suite_roots(suites):
    """The top-level directories the suite lists live in (today `tests` and `scripts`). Roots are derived from
    the lists, not hard-coded, so a suite in a new top-level directory is scanned too; scanning a whole root
    (not just the directories of today's suites) is what finds a sibling suite added tomorrow."""
    return sorted({s.split("/", 1)[0] for s in suites})


def dirs_with_tests(repo, roots):
    """Repo-relative directories under `roots` that contain a `test*.py` file."""
    found = []
    for root in roots:
        for path, dirs, files in os.walk(os.path.join(repo, root)):
            dirs[:] = sorted(d for d in dirs if d not in SKIPPED_DIRS)
            if any(re.fullmatch(r"test.*\.py", f) for f in files):
                found.append(os.path.relpath(path, repo))
    return sorted(found)


def is_run(repo, directory, suites):
    """Is `directory` a listed suite, or inside one through packages (`__init__.py` at every level), which is
    all `unittest discover -s <suite>` descends into?"""
    path = directory
    while True:
        if path in suites:
            return True
        parent = os.path.dirname(path)
        if not parent or not os.path.isfile(os.path.join(repo, path, "__init__.py")):
            return False
        path = parent


def unlisted_suite_dirs(repo, suites, exclusions=NOT_A_SUITE):
    return [d for d in dirs_with_tests(repo, suite_roots(suites))
            if not is_run(repo, d, suites) and d not in exclusions]


class EverySuiteDirectoryIsRunTests(unittest.TestCase):
    """A directory of `test*.py` files that is in neither PY_FAST_SUITES nor PY_SLOW_SUITES runs on no runner."""

    def suites(self):
        return _list("PY_FAST_SUITES") + _list("PY_SLOW_SUITES")

    def test_every_directory_holding_test_files_is_listed_or_excluded_with_a_reason(self):
        self.assertEqual(
            unlisted_suite_dirs(REPO, self.suites()), [],
            "add the directory to PY_FAST_SUITES or PY_SLOW_SUITES in the Makefile (and to python-test), or to "
            "NOT_A_SUITE with a reason")

    def test_the_scan_sees_the_suites_so_it_is_not_vacuous(self):
        seen = dirs_with_tests(REPO, suite_roots(self.suites()))
        self.assertLessEqual(set(self.suites()), set(seen))
        self.assertEqual(suite_roots(self.suites()), ["scripts", "tests"])

    def test_every_exclusion_is_real_unlisted_and_has_a_reason(self):
        seen = dirs_with_tests(REPO, suite_roots(self.suites()))
        for directory, reason in NOT_A_SUITE.items():
            with self.subTest(directory=directory):
                self.assertIn(directory, seen)
                self.assertNotIn(directory, self.suites())
                self.assertGreater(len(reason.strip()), 10, "give a real reason")


class UnlistedSuiteBitesTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.repo = self._tmp.name

    def touch(self, *parts):
        path = os.path.join(self.repo, *parts)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        open(path, "w").close()

    def test_a_directory_of_tests_that_is_not_listed_is_reported(self):
        self.touch("tests", "listed", "test_a.py")
        self.touch("tests", "forgotten", "test_b.py")
        self.touch("scripts", "x", "tests", "test_c.py")
        self.assertEqual(unlisted_suite_dirs(self.repo, ["tests/listed", "scripts/y"]),
                         ["scripts/x/tests", "tests/forgotten"])

    def test_listing_or_excluding_it_clears_the_report(self):
        self.touch("tests", "listed", "test_a.py")
        self.touch("tests", "forgotten", "test_b.py")
        self.assertEqual(unlisted_suite_dirs(self.repo, ["tests/listed", "tests/forgotten"]), [])
        self.assertEqual(unlisted_suite_dirs(self.repo, ["tests/listed"], {"tests/forgotten": "a helper"}), [])

    def test_a_package_below_a_listed_suite_is_run_but_a_plain_subdirectory_is_not(self):
        self.touch("tests", "suite", "test_a.py")
        self.touch("tests", "suite", "pkg", "__init__.py")
        self.touch("tests", "suite", "pkg", "test_b.py")
        self.touch("tests", "suite", "loose", "test_c.py")
        self.assertEqual(unlisted_suite_dirs(self.repo, ["tests/suite"]), ["tests/suite/loose"])

    def test_directories_without_test_files_and_build_output_are_ignored(self):
        self.touch("tests", "helpers", "util.py")
        self.touch("tests", "listed", "test_a.py")
        self.touch("tests", "listed", "__pycache__", "test_a.py")
        self.touch("tests", "target", "test_x.py")
        self.assertEqual(unlisted_suite_dirs(self.repo, ["tests/listed"]), [])


if __name__ == "__main__":
    unittest.main()
