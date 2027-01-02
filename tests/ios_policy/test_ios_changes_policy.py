"""Policy for the iPhone and iPad Changes tab: it reads the PR list and does nothing else.

Over the source text of `Shared/NostromoKit/Sources/NostromoKit/Changes/` and
`iOS/Nostromo/Views/ChangesView.swift`:

* the only `Client…(` message they construct is `ClientChangesWatch` ("I am looking");
* they name no merge, tell or acknowledge wire and not the Act client;
* they log nothing (`print`, `Logger`, `os_log`): the rows hold repository names and titles.

Each check is a plain function over `(path, source)` pairs returning violations (empty == pass),
with a "bites" test on synthetic input. This suite must never report a skip.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
CHANGES_KIT_DIR = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit", "Changes")
CHANGES_VIEW = os.path.join(REPO_ROOT, "iOS", "Nostromo", "Views", "ChangesView.swift")

MESSAGE = re.compile(r"\b(Client[A-Z]\w*)\s*(?:\.init\s*)?\(")
ALLOWED_MESSAGES = {"ClientChangesWatch"}
ACTING_NAMES = ("AuthoredPrMerge", "AuthoredPrNotify", "authored_pr_", "MarkHandled", "DeviceActClient")
LOGGING = re.compile(r"(?<![\w.])print\(|\bSwift\.print\(|\bLogger\(|\bos_log\b")


def _read(path):
    with open(path, "r", encoding="utf-8") as f:
        return f.read()


def _code(source):
    source = re.sub(r"/\*.*?\*/", "", source, flags=re.S)
    return re.sub(r"(?<!:)//[^\n]*", "", source)


def message_violations(files):
    return ["%s constructs %s" % (os.path.basename(path), name)
            for path, source in files
            for name in MESSAGE.findall(_code(source)) if name not in ALLOWED_MESSAGES]


def acting_name_violations(files):
    return ["%s names %s" % (os.path.basename(path), name)
            for path, source in files
            for name in ACTING_NAMES if name in _code(source)]


def logging_violations(files):
    return ["%s logs: %s" % (os.path.basename(path), found)
            for path, source in files
            for found in LOGGING.findall(_code(source))]


def _changes_files():
    paths = [CHANGES_VIEW] if os.path.isfile(CHANGES_VIEW) else []
    if os.path.isdir(CHANGES_KIT_DIR):
        for folder, _dirs, names in os.walk(CHANGES_KIT_DIR):
            paths.extend(os.path.join(folder, n) for n in names if n.endswith(".swift"))
    return [(p, _read(p)) for p in sorted(paths)]


class ChangesTabIsReadOnlyTests(unittest.TestCase):
    def test_the_tabs_view_and_kit_files_exist_so_the_checks_below_look_at_something(self):
        self.assertTrue(os.path.isfile(CHANGES_VIEW), "iOS/Nostromo/Views/ChangesView.swift is missing")
        self.assertTrue([p for p, _ in _changes_files() if p.startswith(CHANGES_KIT_DIR)],
                        "Sources/NostromoKit/Changes/ holds no Swift file")

    def test_the_only_message_they_construct_is_changes_watch(self):
        self.assertEqual(message_violations(_changes_files()), [])

    def test_they_name_no_way_to_act_on_a_pr(self):
        self.assertEqual(acting_name_violations(_changes_files()), [])

    def test_they_log_nothing(self):
        self.assertEqual(logging_violations(_changes_files()), [])


class ChangesPolicyBitesTests(unittest.TestCase):
    def test_bites_on_any_other_message(self):
        files = [("ChangesView.swift", "send(ClientChangesWatch(visible: true, refresh: false))\n"
                                       "send(ClientSessionList())\nsend(ClientMotherAction.init(jobId: j))")]
        self.assertEqual(len(message_violations(files)), 2)

    def test_bites_on_each_way_of_acting(self):
        for name in ACTING_NAMES:
            self.assertEqual(len(acting_name_violations([("A.swift", "let x = %sThing" % name)])), 1, name)

    def test_bites_on_each_way_of_logging(self):
        for line in ("print(row.title)", "Swift.print(row)", 'let log = Logger(subsystem: "a", category: "b")',
                     'os_log("%@", title)'):
            self.assertEqual(len(logging_violations([("A.swift", line)])), 1, line)

    def test_comments_and_look_alikes_do_not_bite(self):
        files = [("A.swift", "// print(x), ClientMotherAction(), DeviceActClient\n"
                             "/* os_log */\nblueprint(x)\nlet markHandled = true")]
        self.assertEqual(message_violations(files) + acting_name_violations(files) + logging_violations(files), [])


class SuiteNeverSkipsTests(unittest.TestCase):
    """Source-level guard (via ast) that this module defines no skip decorator and makes no skipTest call."""

    def test_this_module_defines_no_skip_decorator_or_skipTest_call(self):
        tree = ast.parse(_read(__file__))
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                for dec in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(dec).lower(), f"{node.name} has a skip decorator")
            if isinstance(node, ast.Call):
                name = getattr(node.func, "attr", None) or getattr(node.func, "id", None)
                self.assertNotEqual(name, "skipTest", "a skipTest(...) call was found")


if __name__ == "__main__":
    unittest.main()
