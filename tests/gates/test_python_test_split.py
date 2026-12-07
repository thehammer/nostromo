"""`make python-test` is split into fast and slow suite lists. Nothing may drop out of the split."""
import os
import re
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


def selector_recipe_problems(makefile_text, target, platform):
    """What is wrong with the `target` recipe: it must run every suite of both lists, through the platform
    selector (`scripts/python_test_select.py run --platform <platform> --suite $$d`), stopping at the first
    failing suite. Empty list when it is right."""
    m = re.search(r"^%s:\n((?:\t.*\n)+)" % re.escape(target), makefile_text, re.M)
    if m is None:
        return ["no `%s` recipe" % target]
    lines = m.group(1).splitlines()
    problems = []
    if len(lines) != 1:
        problems.append("the recipe has %d lines, expected exactly one loop" % len(lines))
    body = " ".join(lines)
    loop = re.search(r"for d in (.*?); do (.*?); done", body)
    if loop is None:
        return problems + ["the recipe is not a `for d in ...; do ...; done` loop"]
    if loop.group(1).split() != ["$(PY_FAST_SUITES)", "$(PY_SLOW_SUITES)"]:
        problems.append("the loop iterates %r, expected exactly $(PY_FAST_SUITES) $(PY_SLOW_SUITES)" % loop.group(1))
    want = "python3 scripts/python_test_select.py run --platform %s --suite $$d" % platform
    if loop.group(2).strip() != want:
        problems.append("the loop body is %r, expected %r" % (loop.group(2).strip(), want))
    if not re.match(r"\s*set -e;", body):
        problems.append("the recipe does not `set -e`: a failing suite would not fail the target")
    return problems


class PythonTestSelectorRecipeTests(unittest.TestCase):
    """`python-test-linux` and `python-test-macos-only` run every suite of both lists through the selector."""

    TARGETS = {"python-test-linux": "linux", "python-test-macos-only": "macos"}

    def test_each_selector_recipe_iterates_both_suite_lists_through_the_selector(self):
        for target, platform in self.TARGETS.items():
            with self.subTest(target=target):
                self.assertEqual(selector_recipe_problems(_makefile(), target, platform), [])

    def test_each_selector_target_is_phony(self):
        phony = re.search(r"^\.PHONY:(.*)$", _makefile(), re.M).group(1).split()
        for target in self.TARGETS:
            self.assertIn(target, phony)

    def test_the_two_targets_use_different_platforms_and_the_same_suites(self):
        text = _makefile()
        bodies = {t: re.search(r"^%s:\n((?:\t.*\n)+)" % t, text, re.M).group(1) for t in self.TARGETS}
        self.assertEqual(
            bodies["python-test-linux"].replace("--platform linux", "--platform macos"),
            bodies["python-test-macos-only"])

    def test_the_check_bites_when_a_suite_list_is_dropped_or_the_platform_is_wrong(self):
        text = _makefile()
        for target, platform in self.TARGETS.items():
            other = "macos" if platform == "linux" else "linux"
            mutations = {
                "slow list dropped": ("$(PY_FAST_SUITES) $(PY_SLOW_SUITES);", "$(PY_FAST_SUITES);"),
                "fast list dropped": ("$(PY_FAST_SUITES) $(PY_SLOW_SUITES);", "$(PY_SLOW_SUITES);"),
                "wrong platform": ("--platform %s" % platform, "--platform %s" % other),
                "no suite argument": (" --suite $$d", ""),
                "no set -e": ("set -e; ", ""),
                "serial recipe instead": ("python3 scripts/python_test_select.py run --platform %s --suite $$d" % platform,
                                          "python3 -m unittest discover -s $$d -v"),
            }
            for name, (old, new) in mutations.items():
                with self.subTest(target=target, mutation=name):
                    head, _, tail = text.partition("\n%s:\n" % target)
                    self.assertTrue(tail, "no %s recipe" % target)
                    recipe, sep, rest = tail.partition("\n\n")
                    self.assertIn(old, recipe)
                    mutated = head + "\n%s:\n" % target + recipe.replace(old, new, 1) + sep + rest
                    self.assertTrue(selector_recipe_problems(mutated, target, platform))

    def test_a_missing_recipe_is_reported(self):
        self.assertTrue(selector_recipe_problems("all:\n\ttrue\n", "python-test-linux", "linux"))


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


if __name__ == "__main__":
    unittest.main()
