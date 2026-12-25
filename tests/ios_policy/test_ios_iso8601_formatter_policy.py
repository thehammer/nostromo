"""ISO8601 formatter on the main thread (iPhone, iPad and the Kit): source rules.

Creating an `ISO8601DateFormatter` costs milliseconds, and a view body that parsed a timestamp per row
built two per call on the main thread, every redraw. All parsing now goes through
`ISO8601Timestamp` (cached formatters, a bounded memo). The Kit half (same answers as the old code, bound,
threads) is held by `ISO8601TimestampTests`. These scans pin the shape no Kit test can see:

  IS-1  the token `ISO8601DateFormatter(` appears in the iOS and Kit sources only in the helper file and
        in an explicit allow-list (path -> reason); a stale allow-list entry (file gone, or no longer
        constructing one) is itself a failure;
  IS-2  the helper builds its formatters once (`static let`), guards its memo with an `NSLock`, and
        bounds it (`cacheBound`, 512);
  IS-3  each rule bites: a mutated copy of a Kit file and of an iOS view that constructs a formatter
        again is a violation, and so is a stale allow-list entry;
  IS-4  the call sites route through the helper: `MergedQueue`, `NeedsYou`, `ServerMsg`
        (`JSONDecoder.nostromo`), `MotherQueueView` and `MotherJobDetailView` use
        `ISO8601Timestamp.parse`.

Every rule is a plain function over source text returning violations (empty == pass).

This suite must never report a skip; SuiteNeverSkipsTests guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
KIT_SOURCES = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources")
KIT_NAME = os.path.join("Shared", "NostromoKit", "Sources", "NostromoKit")

HELPER = "Shared/NostromoKit/Sources/NostromoKit/Wire/ISO8601Timestamp.swift"
SERVER_MSG = "Shared/NostromoKit/Sources/NostromoKit/Wire/ServerMsg.swift"
BENCHMARK = "Shared/NostromoKit/Sources/NostromoKit/Transcript/BenchmarkTranscript.swift"
MERGED_QUEUE = "Shared/NostromoKit/Sources/NostromoKit/Store/MergedQueue.swift"
NEEDS_YOU = "Shared/NostromoKit/Sources/NostromoKit/NeedsYou/NeedsYou.swift"
QUEUE_VIEW = "iOS/Nostromo/Views/MotherQueueView.swift"
JOB_DETAIL_VIEW = "iOS/Nostromo/Views/MotherJobDetailView.swift"

TOKEN = "ISO8601DateFormatter("

ALLOWED = {
    SERVER_MSG: "DaemonTimestamp's static fractional output formatter, built once",
    BENCHMARK: "the benchmark transcript's output formatter, built once",
}


def _read(path):
    with open(path, "r", encoding="utf-8") as f:
        return f.read()


def _abs(rel):
    return os.path.join(REPO_ROOT, *rel.split("/"))


def code_of(source):
    """The source without `//` comments (a `//` inside a string literal is kept)."""
    out = []
    for line in source.splitlines():
        in_string, i = False, 0
        while i < len(line):
            c = line[i]
            if c == "\\" and in_string:
                i += 2
                continue
            if c == '"':
                in_string = not in_string
            elif c == "/" and not in_string and line.startswith("//", i):
                line = line[:i]
                break
            i += 1
        out.append(line)
    return "\n".join(out)


def constructs_formatter(source):
    return TOKEN in code_of(source)


# --------------------------------------------------------------------------
# Rules
# --------------------------------------------------------------------------

def formatter_construction_violations(sources, allowed, helper=HELPER):
    """IS-1. `sources`: repo-relative path -> text. The token appears only in the helper and in `allowed`
    (path -> reason); every allow-list entry must exist and still construct a formatter."""
    out = []
    for path, text in sorted(sources.items()):
        if path == helper or path in allowed:
            continue
        if constructs_formatter(text):
            n = code_of(text).count(TOKEN)
            out.append(f"{path} constructs an ISO8601DateFormatter {n} time(s); use ISO8601Timestamp")
    for path, reason in sorted(allowed.items()):
        if not reason.strip():
            out.append(f"allow-list entry {path} has no reason")
        if path not in sources:
            out.append(f"stale allow-list entry {path}: file is missing")
        elif not constructs_formatter(sources[path]):
            out.append(f"stale allow-list entry {path}: it no longer constructs an ISO8601DateFormatter")
    return out


def helper_shape_violations(source):
    """IS-2. Formatters are `static let`, the memo is lock-guarded, and it is bounded at 512."""
    code = code_of(source)
    out = []
    declared = re.findall(r"\bstatic\s+let\s+\w+\s*:\s*ISO8601DateFormatter\b", code)
    if len(declared) < 2:
        out.append(f"{len(declared)} `static let ... : ISO8601DateFormatter` declarations, want at least 2")
    for m in re.finditer(r"ISO8601DateFormatter\(\)", code):
        line_start = code.rfind("\n", 0, m.start()) + 1
        # The construction must sit inside a static let's initialiser, never in a function body.
        opens = list(re.finditer(r"\bstatic\s+let\s+\w+\s*:\s*ISO8601DateFormatter\s*=\s*\{", code[:m.start()]))
        if not opens or "}()" in code[opens[-1].end():m.start()]:
            out.append(f"an ISO8601DateFormatter() at line {code.count(chr(10), 0, line_start) + 1} is not inside a static let")
    if "NSLock" not in code:
        out.append("the memo is not guarded by an NSLock")
    if not re.search(r"\bcacheBound\b", code):
        out.append("no `cacheBound`")
    elif not re.search(r"\bcacheBound\s*(?::\s*Int\s*)?=\s*512\b", code):
        out.append("`cacheBound` is not 512")
    return out


def call_site_violations(source, path):
    """IS-4. The file parses through `ISO8601Timestamp.parse`."""
    if "ISO8601Timestamp.parse" not in code_of(source):
        return [f"{path} does not use ISO8601Timestamp.parse"]
    return []


# --------------------------------------------------------------------------
# The real tree
# --------------------------------------------------------------------------

def _swift_files(root):
    found = {}
    for base, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs
                   if not d.endswith("Tests") and not d.endswith(".xcassets")
                   and d not in ("Tests", ".build", "build", "DerivedData", ".git")]
        for name in files:
            if name.endswith(".swift"):
                path = os.path.join(base, name)
                found[os.path.relpath(path, REPO_ROOT).replace(os.sep, "/")] = _read(path)
    return found


SOURCES = {}
SOURCES.update(_swift_files(os.path.join(REPO_ROOT, "iOS")))
SOURCES.update(_swift_files(KIT_SOURCES))


def _text(rel):
    return SOURCES[rel] if rel in SOURCES else _read(_abs(rel))


def _with(sources, path, text):
    out = dict(sources)
    assert out[path] != text
    out[path] = text
    return out


def _with_a_formatter(text):
    """`text` with a per-call formatter appended (works whatever the file looks like now)."""
    out = text + "\nlet iso8601Scratch = ISO8601DateFormatter()\n"
    assert out != text
    return out


class RealTreeTests(unittest.TestCase):
    def test_no_per_call_formatter_outside_the_helper_and_the_allow_list(self):
        self.assertEqual(formatter_construction_violations(SOURCES, ALLOWED), [])

    def test_the_helper_builds_its_formatters_once_and_bounds_its_memo(self):
        self.assertEqual(helper_shape_violations(_text(HELPER)), [])

    def test_the_call_sites_route_through_the_helper(self):
        for rel in (MERGED_QUEUE, NEEDS_YOU, SERVER_MSG, QUEUE_VIEW, JOB_DETAIL_VIEW):
            self.assertEqual(call_site_violations(_text(rel), rel), [], rel)

    def test_the_scan_reads_the_real_tree(self):
        for rel in (HELPER, SERVER_MSG, BENCHMARK, MERGED_QUEUE, QUEUE_VIEW):
            self.assertIn(rel, SOURCES)
        self.assertGreater(len(SOURCES), 50)
        self.assertFalse([p for p in SOURCES if "/Tests/" in p or ".build/" in p])


# --------------------------------------------------------------------------
# Each rule bites
# --------------------------------------------------------------------------

class BiteTests(unittest.TestCase):
    def test_bites_when_a_kit_file_builds_a_formatter_again(self):
        bad = _with_a_formatter(_text(MERGED_QUEUE))
        self.assertNotEqual(bad, _text(MERGED_QUEUE))
        violations = formatter_construction_violations(_with(SOURCES, MERGED_QUEUE, bad), ALLOWED)
        self.assertTrue([v for v in violations if MERGED_QUEUE in v], violations)

    def test_bites_when_an_ios_view_builds_a_formatter_again(self):
        bad = _with_a_formatter(_text(QUEUE_VIEW))
        self.assertNotEqual(bad, _text(QUEUE_VIEW))
        violations = formatter_construction_violations(_with(SOURCES, QUEUE_VIEW, bad), ALLOWED)
        self.assertTrue([v for v in violations if QUEUE_VIEW in v], violations)

    def test_a_formatter_in_a_comment_is_not_a_violation(self):
        text = _text(MERGED_QUEUE) + "\n// was ISO8601DateFormatter() per call\n"
        self.assertEqual(formatter_construction_violations(_with(SOURCES, MERGED_QUEUE, text), ALLOWED),
                         formatter_construction_violations(SOURCES, ALLOWED))

    def test_bites_on_a_stale_allow_list_entry_whose_file_is_gone(self):
        violations = formatter_construction_violations(
            {"a/Kept.swift": "let f = ISO8601DateFormatter()"},
            {"a/Kept.swift": "kept", "a/Gone.swift": "gone"}, helper="a/Helper.swift")
        self.assertEqual(len(violations), 1, violations)
        self.assertIn("a/Gone.swift", violations[0])

    def test_bites_on_a_stale_allow_list_entry_that_no_longer_constructs_one(self):
        violations = formatter_construction_violations(
            {"a/Clean.swift": "let f = ISO8601Timestamp.parse(s)"},
            {"a/Clean.swift": "was allowed"}, helper="a/Helper.swift")
        self.assertEqual(len(violations), 1, violations)
        self.assertIn("a/Clean.swift", violations[0])

    def test_the_helper_itself_and_an_allowed_file_are_not_violations(self):
        violations = formatter_construction_violations(
            {"a/Helper.swift": "static let f = ISO8601DateFormatter()", "a/Ok.swift": "let f = ISO8601DateFormatter()"},
            {"a/Ok.swift": "output formatter"}, helper="a/Helper.swift")
        self.assertEqual(violations, [])

    def test_bites_when_the_helper_formatters_stop_being_static_let(self):
        text = _text(HELPER)
        bad = text.replace("static let fractional", "static var fractional")
        self.assertNotEqual(bad, text)
        self.assertTrue(helper_shape_violations(bad))

    def test_bites_when_the_helper_builds_a_formatter_per_call(self):
        text = _text(HELPER)
        bad = text.replace("let parsed = ", "let scratch = ISO8601DateFormatter(); _ = scratch\n        let parsed = ", 1)
        self.assertNotEqual(bad, text)
        self.assertTrue(helper_shape_violations(bad))

    def test_bites_when_the_helper_drops_its_lock(self):
        text = _text(HELPER)
        bad = text.replace("NSLock", "Lockish")
        self.assertNotEqual(bad, text)
        self.assertTrue(helper_shape_violations(bad))

    def test_bites_when_the_helper_loses_or_changes_its_bound(self):
        text = _text(HELPER)
        for bad in (text.replace("cacheBound", "limit"), re.sub(r"(cacheBound\s*=\s*)512", r"\g<1>5000", text)):
            self.assertNotEqual(bad, text)
            self.assertTrue(helper_shape_violations(bad))

    def test_bites_when_a_call_site_stops_using_the_helper(self):
        for rel in (MERGED_QUEUE, NEEDS_YOU, SERVER_MSG, QUEUE_VIEW, JOB_DETAIL_VIEW):
            text = _text(rel)
            bad = text.replace("ISO8601Timestamp.parse", "SomethingElse.parse")
            self.assertNotEqual(bad, text, rel)
            self.assertTrue(call_site_violations(bad, rel), rel)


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
