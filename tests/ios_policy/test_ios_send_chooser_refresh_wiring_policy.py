"""The "Send this screen" chooser refreshes the session lists when it opens, so the app must wire it.

`ScreenshotOfferStore.refreshLists` is a hook the app sets; unset it is a no-op closure, and the chooser
then opens on whatever lists the phone happened to hold (stale rows, or "no session running" for a
session that is running). Nothing in the Kit's tests can see the app's wiring, so this reads the source:

`iOS/Nostromo/NostromoApp.swift` assigns `offers.refreshLists = { [store] in store.refreshSessionListsNow() }`
(whitespace, the capture list and `self.` may vary; comments are ignored), and every such assignment
actually calls `refreshSessionListsNow()` on the store, not a different function and not nothing.

The check is a function over source text returning violations, with a "bites" test on mutated text.
This suite never skips.
"""

import ast
import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
APP = os.path.join(REPO_ROOT, "iOS", "Nostromo", "NostromoApp.swift")

ASSIGNMENT = re.compile(r"\b(?:self\.)?offers\.refreshLists\s*=\s*")
CALL = re.compile(r"\b(?:self\.)?store\s*\??\s*\.\s*refreshSessionListsNow\s*\(\s*\)")


def _read(path):
    with open(path, "r", encoding="utf-8") as f:
        return f.read()


def code_of(source):
    """The source without `//` line comments and `/* */` block comments (strings are not special-cased)."""
    source = re.sub(r"/\*.*?\*/", "", source, flags=re.S)
    return "\n".join(re.sub(r"(?<!:)//.*$", "", line) for line in source.splitlines())


def _closure_body(code, start):
    """The text inside the `{ ... }` that starts at `start` (after whitespace), or None when none does."""
    i = start
    while i < len(code) and code[i] in " \t\r\n":
        i += 1
    if i >= len(code) or code[i] != "{":
        return None
    depth = 0
    for j in range(i, len(code)):
        if code[j] == "{":
            depth += 1
        elif code[j] == "}":
            depth -= 1
            if depth == 0:
                return code[i + 1:j]
    return None


def refresh_wiring_violations(text):
    code = code_of(text)
    found = list(ASSIGNMENT.finditer(code))
    if not found:
        return ["NostromoApp.swift never assigns offers.refreshLists: the chooser would open on stale lists"]
    out = []
    for m in found:
        body = _closure_body(code, m.end())
        if body is None:
            out.append("offers.refreshLists is not assigned a closure")
        elif not CALL.search(body):
            out.append("offers.refreshLists does not call store.refreshSessionListsNow(): %r" % " ".join(body.split()))
    return out


class SendChooserRefreshWiringPolicyTests(unittest.TestCase):
    def test_the_app_asks_the_store_to_refresh_the_lists_when_the_chooser_opens(self):
        self.assertEqual(refresh_wiring_violations(_read(APP)), [])

    def test_the_scan_sees_the_real_assignment(self):
        self.assertTrue(ASSIGNMENT.search(code_of(_read(APP))))


class SendChooserRefreshWiringBitesTests(unittest.TestCase):
    GOOD = "offers.refreshLists = { [store] in store.refreshSessionListsNow() }"

    def test_accepts_the_real_wiring_and_its_harmless_variants(self):
        for text in (
            self.GOOD,
            "offers.refreshLists = {[store] in store.refreshSessionListsNow()}",
            "offers.refreshLists = { [weak store] in store?.refreshSessionListsNow() }",
            "offers.refreshLists = { [store] in\n    store.refreshSessionListsNow()\n}",
            "self.offers.refreshLists = { self.store.refreshSessionListsNow() }",
            "// offers.refreshLists = { }\n" + self.GOOD,
        ):
            self.assertEqual(refresh_wiring_violations(text), [], text)

    def test_bites_when_the_hook_is_removed(self):
        real = _read(APP)
        mutated = re.sub(r"[^\n]*offers\.refreshLists\s*=[^\n]*\n", "", real)
        self.assertNotEqual(mutated, real)
        self.assertTrue(refresh_wiring_violations(mutated))

    def test_bites_when_the_hook_is_assigned_an_empty_closure(self):
        for empty in ("{ }", "{}", "{ _ in }", "{ [store] in }"):
            self.assertTrue(refresh_wiring_violations("offers.refreshLists = %s" % empty), empty)

    def test_bites_when_the_hook_calls_a_different_function(self):
        for other in ("store.requestSessionLists()", "store.refreshSessionListsNowAndThen()",
                      "store.selectScope(.all)", "other.refreshSessionListsNow()"):
            text = "offers.refreshLists = { [store] in %s }" % other
            self.assertTrue(refresh_wiring_violations(text), other)

    def test_bites_when_only_a_comment_holds_the_call(self):
        self.assertTrue(refresh_wiring_violations("offers.refreshLists = { /* store.refreshSessionListsNow() */ }"))
        self.assertTrue(refresh_wiring_violations("// " + self.GOOD))

    def test_bites_on_the_real_file_with_the_call_swapped(self):
        real = _read(APP)
        mutated = real.replace("store.refreshSessionListsNow()", "store.requestSessionLists()")
        self.assertNotEqual(mutated, real)
        self.assertTrue(refresh_wiring_violations(mutated))

    def test_bites_on_the_real_file_with_an_emptied_hook(self):
        real = _read(APP)
        mutated = re.sub(r"(offers\.refreshLists\s*=\s*)\{[^\n]*\}", r"\1{ }", real)
        self.assertNotEqual(mutated, real)
        self.assertTrue(refresh_wiring_violations(mutated))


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
