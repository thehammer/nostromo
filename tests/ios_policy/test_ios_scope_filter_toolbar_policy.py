"""The "Show" scope filter lives in the navigation bar, not in a pinned row.

A pinned `.safeAreaInset(edge: .top) { HostScopePicker() }` with `.background(.bar)` painted over a
large navigation title and left a tall empty band. So:

1. No file under `iOS/Nostromo/Views` or `NostromoApp.swift` pins `HostScopePicker` in a `safeAreaInset`.
2. `HostScopePicker.swift` has no `.background(.bar)`.
3. Each tab that offers the filter (Queue's `MergedQueueList`, `FocusListView`, `PerriView`) places it
   inside a `.toolbar { ToolbarItem(...) { HostScopePicker() } }`.
4. The control's accessibility label "Which Macs to show" is still there.

Each check is a function over source text returning violations, with a "bites" test on mutated text.
This suite never skips.
"""

import ast
import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
APP_DIR = os.path.join(REPO_ROOT, "iOS", "Nostromo")
VIEWS = os.path.join(APP_DIR, "Views")
PICKER = os.path.join(VIEWS, "HostScopePicker.swift")
TAB_FILES = ("MergedQueueList.swift", "FocusListView.swift", "PerriView.swift")


def _read(path):
    with open(path, "r", encoding="utf-8") as f:
        return f.read()


def code_of(source):
    """The source without whole-line and trailing `//` comments (good enough for these scans)."""
    return "\n".join(re.sub(r"(?<!:)//.*$", "", line) for line in source.splitlines())


def _balanced_end(code, open_index):
    """Index just past the bracket group opening at `open_index` (len(code) if unbalanced)."""
    pairs = {"(": ")", "{": "}"}
    stack = []
    for i in range(open_index, len(code)):
        c = code[i]
        if c in pairs:
            stack.append(pairs[c])
        elif stack and c == stack[-1]:
            stack.pop()
            if not stack:
                return i + 1
    return len(code)


def _groups(code, head):
    """The text of each `head ... { ... }` group (head, its argument list if any, and the trailing closure)."""
    out = []
    for m in re.finditer(head, code):
        i = m.end()
        while i < len(code) and code[i] in " \t\n":
            i += 1
        j = m.end() - 1 if code[m.end() - 1] in "({" else i
        end = _balanced_end(code, j) if j < len(code) and code[j] in "({" else m.end()
        k = end
        while k < len(code) and code[k] in " \t\n":
            k += 1
        if k < len(code) and code[k] == "{":
            end = _balanced_end(code, k)
        out.append(code[m.start():end])
    return out


def pinned_picker_violations(sources):
    """`sources`: {name: text}. No `safeAreaInset` group names `HostScopePicker`."""
    out = []
    for name, text in sorted(sources.items()):
        for g in _groups(code_of(text), r"\.safeAreaInset\("):
            if "HostScopePicker" in g:
                out.append("%s pins HostScopePicker in a safeAreaInset" % name)
    return out


def picker_file_violations(text):
    code = code_of(text)
    out = []
    if re.search(r"\.background\(\s*\.bar\b", code):
        out.append("HostScopePicker.swift paints .background(.bar)")
    if '.accessibilityLabel("Which Macs to show")' not in code:
        out.append('HostScopePicker.swift lost the accessibility label "Which Macs to show"')
    return out


def toolbar_violations(name, text):
    """The file places `HostScopePicker()` inside a `.toolbar` group."""
    for g in _groups(code_of(text), r"\.toolbar\s*\{"):
        if re.search(r"\bHostScopePicker\(\)", g):
            return []
    return ["%s does not offer HostScopePicker inside a .toolbar" % name]


def view_sources():
    out = {}
    for base, _, files in os.walk(VIEWS):
        for f in files:
            if f.endswith(".swift"):
                out[os.path.relpath(os.path.join(base, f), REPO_ROOT)] = _read(os.path.join(base, f))
    app = os.path.join(APP_DIR, "NostromoApp.swift")
    out[os.path.relpath(app, REPO_ROOT)] = _read(app)
    return out


class ScopeFilterToolbarPolicyTests(unittest.TestCase):
    def test_the_picker_is_not_pinned_in_a_safe_area_inset(self):
        self.assertEqual(pinned_picker_violations(view_sources()), [])

    def test_the_picker_file_has_no_bar_background_and_keeps_its_label(self):
        self.assertEqual(picker_file_violations(_read(PICKER)), [])

    def test_each_tab_offers_the_filter_in_a_toolbar(self):
        for f in TAB_FILES:
            self.assertEqual(toolbar_violations(f, _read(os.path.join(VIEWS, f))), [], f)

    def test_the_scan_sees_the_picker_in_the_views(self):
        self.assertTrue(any("HostScopePicker()" in t for t in view_sources().values()))


class ScopeFilterToolbarBitesTests(unittest.TestCase):
    def test_bites_on_a_pinned_picker(self):
        for f in TAB_FILES:
            real = _read(os.path.join(VIEWS, f))
            mutated = real + "\n.safeAreaInset(edge: .top, spacing: 0) { HostScopePicker() }\n"
            self.assertTrue(pinned_picker_violations({f: mutated}), f)
        multi = ".safeAreaInset(edge: .top, spacing: 0) {\n VStack(spacing: 0) {\n HostScopePicker()\n }\n }"
        self.assertTrue(pinned_picker_violations({"x": multi}))

    def test_an_unrelated_inset_is_not_flagged(self):
        self.assertEqual(pinned_picker_violations({"x": ".safeAreaInset(edge: .top) { Banner() }"}), [])

    def test_bites_on_a_bar_background(self):
        mutated = _read(PICKER) + "\n    .background(.bar)\n"
        self.assertTrue(picker_file_violations(mutated))

    def test_bites_when_the_accessibility_label_goes(self):
        mutated = _read(PICKER).replace("Which Macs to show", "Show")
        self.assertTrue(picker_file_violations(mutated))

    def test_bites_when_a_tab_drops_the_toolbar_item(self):
        for f in TAB_FILES:
            real = _read(os.path.join(VIEWS, f))
            mutated = re.sub(r"\.toolbar\s*\{[^\n]*HostScopePicker\(\)[^\n]*\}", "", real)
            self.assertNotEqual(mutated, real, f)
            self.assertTrue(toolbar_violations(f, mutated), f)

    def test_bites_when_the_picker_is_outside_the_toolbar(self):
        real = _read(os.path.join(VIEWS, "PerriView.swift"))
        mutated = real.replace(".toolbar { ToolbarItem(placement: .topBarLeading) { HostScopePicker() } }",
                               ".toolbar { }\n        .overlay { HostScopePicker() }")
        self.assertTrue(toolbar_violations("PerriView.swift", mutated))


class SuiteNeverSkipsTests(unittest.TestCase):
    def test_this_module_defines_no_skip_decorator_or_skiptest_call(self):
        tree = ast.parse(_read(__file__))
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                for dec in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(dec).lower(), node.name)
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
                self.assertNotEqual(node.func.attr, "skipTest")


if __name__ == "__main__":
    unittest.main()
