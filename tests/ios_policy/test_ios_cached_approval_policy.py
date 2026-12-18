"""A cached satellite approval count is never live: a source rule no Kit test can see.

`DaemonStore.hydrateFromCache` must keep hosted `approval_pending` frames out of the live
`approvalCounts` and the `needsYou` approvals producer (a count the phone missed the end of would
otherwise show "Waiting for approval" for good). The rule is a plain function over source text
returning violations (empty == pass), with a "bites" test on a mutated copy of the real file.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
DAEMON_STORE = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit", "Store",
                            "DaemonStore.swift")


def _read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def _function_body(src, signature):
    start = src.find(signature)
    if start < 0:
        return None
    brace = src.index("{", start)
    depth = 0
    for i in range(brace, len(src)):
        depth += {"{": 1, "}": -1}.get(src[i], 0)
        if depth == 0:
            return src[brace:i + 1]
    return None


def hydrate_violations(src):
    body = _function_body(src, "private func hydrateFromCache()")
    if body is None:
        return ["hydrateFromCache not found"]
    found = []
    if re.search(r"\bapprovalCounts\s*(\[|=)", body.replace("cachedApprovalCounts", "")):
        found.append("hydrateFromCache assigns approvalCounts")
    if "refreshNeedsYouApprovals" in body:
        found.append("hydrateFromCache calls refreshNeedsYouApprovals")
    if "cachedApprovalCounts" not in body or "approvalPending" not in body:
        found.append("hydrateFromCache does not divert approval frames to cachedApprovalCounts")
    return found


class CachedApprovalPolicyTests(unittest.TestCase):
    def test_the_real_store_passes(self):
        self.assertEqual(hydrate_violations(_read(DAEMON_STORE)), [])

    def test_bites_when_hydrate_assigns_live_counts(self):
        src = _read(DAEMON_STORE)
        mutated = src.replace("cachedApprovalCounts[host, default: [:]][tag] = count",
                              "approvalCounts[host, default: [:]][tag] = count")
        self.assertNotEqual(src, mutated)
        self.assertTrue(hydrate_violations(mutated))

    def test_bites_when_hydrate_refreshes_needs_you(self):
        src = _read(DAEMON_STORE)
        mutated = src.replace("cachedApprovalCounts[host, default: [:]][tag] = count",
                              "refreshNeedsYouApprovals(host: host, tag: tag, count: count)")
        self.assertNotEqual(src, mutated)
        self.assertTrue(hydrate_violations(mutated))


class SuiteNeverSkipsTests(unittest.TestCase):
    def test_this_module_defines_no_skip_decorator_or_skipTest_call(self):
        tree = ast.parse(_read(__file__))
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                for dec in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(dec).lower())
            if isinstance(node, ast.Call):
                name = getattr(node.func, "attr", None) or getattr(node.func, "id", None)
                self.assertNotEqual(name, "skipTest")


if __name__ == "__main__":
    unittest.main()
