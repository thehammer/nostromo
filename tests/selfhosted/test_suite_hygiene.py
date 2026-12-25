"""Guards on this suite itself: it must never reach a real host tool, never sleep for real, never
skip, and stay Python 3.9 compatible.

The PR checks fail on a skip report, so a test that cannot run must FAIL, not skip.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import ast
import glob
import os
import shutil
import subprocess
import unittest

import selfhosted_fakes as fk

SKIP_NAMES = {"skip", "skipIf", "skipUnless", "skipTest", "SkipTest", "expectedFailure"}


def suite_sources():
    return sorted(glob.glob(os.path.join(fk.HERE, "*.py")))


def parse(path):
    with open(path, "r", encoding="utf-8") as f:
        return ast.parse(f.read(), filename=path)


class StubBinTests(fk.HarnessCase):
    def test_every_host_tool_on_the_path_is_a_stub_during_the_suite(self):
        for tool in fk.STUB_TOOLS:
            with self.subTest(tool=tool):
                self.assertEqual(os.path.dirname(shutil.which(tool)), fk.stub_bin_dir())

    def test_running_a_stub_leaves_a_marker_that_would_fail_the_test(self):
        p = subprocess.run(["tart", "list"], stdin=subprocess.DEVNULL, capture_output=True, text=True,
                           timeout=30)
        self.assertEqual(p.returncode, 99)
        self.assertEqual(len(fk.stub_calls()), 1)
        fk.clear_stub_calls()  # this test provoked it on purpose


class SuiteNeverSkipsTests(unittest.TestCase):
    """Second guard next to the CI job's grep of the skip report, parsed with `ast` so this check
    can name what it forbids without matching itself."""

    def test_no_module_of_this_suite_skips_anything(self):
        for path in suite_sources():
            tree = parse(path)
            for node in ast.walk(tree):
                if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                    for dec in node.decorator_list:
                        names = {getattr(n, "attr", None) or getattr(n, "id", None) for n in ast.walk(dec)}
                        self.assertFalse(names & SKIP_NAMES, "%s: %s is decorated to skip" % (path, node.name))
                if isinstance(node, (ast.Call, ast.Raise)):
                    target = node.func if isinstance(node, ast.Call) else node.exc
                    target = target.func if isinstance(target, ast.Call) else target
                    name = getattr(target, "attr", None) or getattr(target, "id", None)
                    self.assertNotIn(name, SKIP_NAMES, "%s skips at line %d" % (path, node.lineno))

    def test_no_module_of_this_suite_sleeps_for_real(self):
        for path in suite_sources():
            for node in ast.walk(parse(path)):
                if isinstance(node, ast.Call) and getattr(node.func, "attr", None) == "sleep":
                    owner = getattr(node.func.value, "id", None)
                    self.assertNotEqual(owner, "time", "%s calls time.sleep at line %d" % (path, node.lineno))

    def test_this_suite_is_python_3_9_syntax(self):
        for path in suite_sources():
            with open(path, "r", encoding="utf-8") as f:
                try:
                    ast.parse(f.read(), filename=path, feature_version=(3, 9))
                except SyntaxError as exc:
                    self.fail("%s is not valid Python 3.9: %s" % (path, exc))


if __name__ == "__main__":
    unittest.main()
