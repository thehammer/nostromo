"""The registry of macOS-only Python tests (tests/python_platforms.py) is honest, and stays honest.

`make python-test-linux` runs every Python suite minus the tests registered in `MACOS_ONLY`;
`make python-test-macos-only` runs only those. A test that needs macOS but is not registered would run
on Linux and fail for an environmental reason, or worse pass vacuously. A registered test that no
longer exists would silently stop being run on macOS. A gate that skips the macOS job for a PR that
changes a file a registered test reads would let a broken macOS-only test merge. These tests close
each of those holes:

  * every `MACOS_ONLY` key resolves to at least one real test, has a reason, is well formed, and names
    a suite the Makefile runs (`RegistryHonestyTests`);
  * every test class in every suite that names a Darwin tool, compares the platform with Darwin or
    skips on a missing tool or the platform is either registered in `MACOS_ONLY` or explained in
    `NAMES_A_MACOS_TOOL_BUT_PORTABLE` with a reason (`DarwinToolsNeedRegistrationTests`);
  * the classifier's `_PYMAC_SUITES` equals the registry's suites, and no registered suite reads a
    repo path that the `pymac` gate treats as skippable (`PymacGateDriftTests`).

The scanners take source text, so the "bites" tests run them on snippets and prove each rule can fail.
Stdlib only.

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_python_platforms.py' -v
"""

import ast
import importlib.util
import os
import re
import subprocess
import sys
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
PLATFORMS_PATH = os.path.join(REPO, "tests", "python_platforms.py")
SELECT_PATH = os.path.join(REPO, "scripts", "python_test_select.py")
CI_CHANGES_PATH = os.path.join(REPO, "scripts", "ci_changes.py")
MAKEFILE_PATH = os.path.join(REPO, "Makefile")


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


PLATFORMS = _load("python_platforms_under_test", PLATFORMS_PATH)
CI_CHANGES = _load("ci_changes_under_test", CI_CHANGES_PATH)


def makefile_suites():
    """PY_FAST_SUITES + PY_SLOW_SUITES, read from the Makefile (the lists `python-test-*` iterate)."""
    with open(MAKEFILE_PATH, encoding="utf-8") as f:
        text = f.read()
    out = []
    for name in ("PY_FAST_SUITES", "PY_SLOW_SUITES"):
        m = re.search(r"^%s := (.*)$" % name, text, re.M)
        assert m, "no %s in the Makefile" % name
        out += m.group(1).split()
    return out


# ---------------------------------------------------------------------------
# Registry honesty: keys resolve
# ---------------------------------------------------------------------------

KEY_RE = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_./-]*[A-Za-z0-9_]::(\*|[A-Za-z_]\w*(\.[A-Za-z_]\w*){0,2})$")


def listed_ids(output):
    """`(ids, stale_lines)` from the output of `python_test_select.py list`: ids are `suite::unittest id`."""
    ids, stale = [], []
    for line in output.splitlines():
        if line.startswith("stale:"):
            stale.append(line)
        elif "::" in line:
            ids.append(line.strip())
    return ids, stale


def key_matches(key, listed_id):
    """Does `listed_id` (`suite::module.Class.method`) fall under registry `key`?"""
    key_suite, _, prefix = key.partition("::")
    id_suite, _, test_id = listed_id.partition("::")
    if key_suite != id_suite:
        return False
    return prefix == "*" or test_id == prefix or test_id.startswith(prefix + ".")


def keys_without_a_test(keys, ids):
    return [k for k in keys if not any(key_matches(k, i) for i in ids)]


class RegistryHonestyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1")
        done = subprocess.run(
            [sys.executable, SELECT_PATH, "list", "--platform", "macos"],
            cwd=REPO, env=env, capture_output=True, text=True, timeout=600,
        )
        cls.done = done
        cls.ids, cls.stale = listed_ids(done.stdout)

    def test_the_list_command_succeeds_and_reports_no_stale_key(self):
        self.assertEqual(self.stale, [], self.done.stdout)
        self.assertEqual(self.done.returncode, 0, self.done.stderr[-2000:])
        self.assertTrue(self.ids, "the macOS list is empty")

    def test_every_registered_key_matches_at_least_one_listed_test(self):
        self.assertEqual(keys_without_a_test(PLATFORMS.MACOS_ONLY, self.ids), [])

    def test_every_listed_test_is_registered(self):
        for listed in self.ids:
            with self.subTest(test=listed):
                self.assertTrue(any(key_matches(k, listed) for k in PLATFORMS.MACOS_ONLY))

    def test_every_reason_says_why(self):
        for key, reason in PLATFORMS.MACOS_ONLY.items():
            with self.subTest(key=key):
                self.assertIsInstance(reason, str)
                self.assertGreater(len(reason.strip()), 10, "give a real reason")

    def test_every_key_is_well_formed(self):
        for key in PLATFORMS.MACOS_ONLY:
            with self.subTest(key=key):
                self.assertRegex(key, KEY_RE)
                self.assertNotIn("/::", key, "no trailing slash on the suite dir")

    def test_every_registered_suite_is_one_the_makefile_runs_and_exists(self):
        suites = makefile_suites()
        for key in PLATFORMS.MACOS_ONLY:
            suite = key.partition("::")[0]
            with self.subTest(key=key):
                self.assertIn(suite, suites)
                self.assertTrue(os.path.isdir(os.path.join(REPO, suite)), suite)

    def test_the_suite_that_runs_these_tests_is_not_registered(self):
        # tests/ci_policy runs this file: registering it would make `list` run it recursively.
        for key in PLATFORMS.MACOS_ONLY:
            self.assertNotEqual(key.partition("::")[0], "tests/ci_policy")


class RegistryHonestyBitesTests(unittest.TestCase):
    IDS = [
        "tests/a::test_x.Foo.test_one",
        "tests/a::test_x.Foo.test_two",
        "tests/b::test_y.Bar.test_three",
    ]

    def test_a_key_matching_nothing_is_reported(self):
        self.assertEqual(keys_without_a_test(["tests/a::test_x.Gone"], self.IDS), ["tests/a::test_x.Gone"])
        self.assertEqual(keys_without_a_test(["tests/a::test_x.Foo.test_missing"], self.IDS),
                         ["tests/a::test_x.Foo.test_missing"])
        self.assertEqual(keys_without_a_test(["tests/c::*"], self.IDS), ["tests/c::*"])

    def test_keys_at_every_granularity_match(self):
        for key in ("tests/a::*", "tests/a::test_x", "tests/a::test_x.Foo", "tests/a::test_x.Foo.test_two"):
            with self.subTest(key=key):
                self.assertEqual(keys_without_a_test([key], self.IDS), [])

    def test_a_prefix_is_a_whole_dotted_component(self):
        self.assertEqual(keys_without_a_test(["tests/a::test_x.Fo"], self.IDS), ["tests/a::test_x.Fo"])
        self.assertEqual(keys_without_a_test(["tests/a::test"], self.IDS), ["tests/a::test"])

    def test_a_key_does_not_match_another_suites_test(self):
        self.assertEqual(keys_without_a_test(["tests/a::test_y"], self.IDS), ["tests/a::test_y"])

    def test_the_list_parser_separates_stale_lines_from_ids(self):
        ids, stale = listed_ids("tests/a::test_x.Foo.test_one\nstale: tests/a::test_x.Gone\n")
        self.assertEqual(ids, ["tests/a::test_x.Foo.test_one"])
        self.assertEqual(stale, ["stale: tests/a::test_x.Gone"])

    def test_malformed_keys_are_rejected_by_the_key_pattern(self):
        for bad in ("tests/a", "tests/a::", "tests/a/::*", "::*", "tests/a::a.b.c.d", "tests/a::has space",
                    "tests/a::mod.*"):
            with self.subTest(key=bad):
                self.assertIsNone(KEY_RE.match(bad))
        for good in ("tests/a::*", "tests/a::test_x", "tests/a::test_x.Foo", "scripts/qa/tests::test_x.Foo.test_y"):
            with self.subTest(key=good):
                self.assertIsNotNone(KEY_RE.match(good))


# ---------------------------------------------------------------------------
# Darwin tools need registration
# ---------------------------------------------------------------------------

# Built from one string and a join so this module's own source never contains a tool as a string
# constant, which the scan below would flag in the suite that runs it.
# (The leading space keeps the whole constant from starting with a tool name.)
DARWIN_TOOLS = (" codesign lipo csrutil plutil osascript launchctl xcrun xcodebuild defaults sw_vers sysctl "
                "ioreg xattr ditto sample screencapture pbcopy security mdls").split()
DARWIN_COMMAND_FRAGMENTS = (
    " ".join(["stat", "-f"]),
    " ".join(["date", "-r"]),
    " ".join(["sed", "-i", "''"]),
    " ".join(["ps", "-o", "time="]),
)
SKIP_DECORATORS = ("skipUnless", "skipIf")


def _name_of(func):
    if isinstance(func, ast.Attribute):
        return func.attr
    if isinstance(func, ast.Name):
        return func.id
    return None


def _is_sys_platform(node):
    return (isinstance(node, ast.Attribute) and node.attr == "platform"
            and isinstance(node.value, ast.Name) and node.value.id == "sys")


def _is_platform_system_call(node):
    return (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "system"
            and isinstance(node.func.value, ast.Name) and node.func.value.id == "platform")


def _is_darwin_string(node):
    if isinstance(node, (ast.Tuple, ast.List, ast.Set)):
        return any(_is_darwin_string(e) for e in node.elts)
    return isinstance(node, ast.Constant) and isinstance(node.value, str) and node.value.lower() == "darwin"


def names_a_platform(node):
    """Does the expression read the platform (`sys.platform`, `platform.system()`)?"""
    return any(_is_sys_platform(n) or _is_platform_system_call(n) for n in ast.walk(node))


def calls_which(node):
    return any(isinstance(n, ast.Call) and _name_of(n.func) == "which" for n in ast.walk(node))


def is_darwin_comparison(node):
    if isinstance(node, ast.Compare):
        sides = [node.left] + list(node.comparators)
        return any(names_a_platform(s) for s in sides) and any(_is_darwin_string(s) for s in sides)
    if isinstance(node, ast.Call) and _name_of(node.func) == "startswith":
        return (names_a_platform(node.func) and any(_is_darwin_string(a) for a in node.args))
    return False


def _docstring_ids(tree):
    ids = set()
    for node in ast.walk(tree):
        if isinstance(node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)):
            body = node.body
            if (body and isinstance(body[0], ast.Expr) and isinstance(body[0].value, ast.Constant)
                    and isinstance(body[0].value.value, str)):
                ids.add(id(body[0].value))
    return ids


def _tool_in_string(value):
    for tool in DARWIN_TOOLS:
        if value == tool or value.startswith(tool + " ") or value.endswith("/" + tool):
            return "names the tool `%s`" % tool
    for fragment in DARWIN_COMMAND_FRAGMENTS:
        if fragment in value:
            return "uses the BSD command form `%s`" % fragment
    return None


def _skips_on_a_guard(node):
    """A skipUnless/skipIf decorator, or an `if` whose test is a platform or `which` check and whose body
    skips, expressed on this node alone (decorators are handled by the caller)."""
    if isinstance(node, ast.If) and (names_a_platform(node.test) or calls_which(node.test)):
        for n in ast.walk(ast.Module(body=node.body, type_ignores=[])):
            if isinstance(n, ast.Call) and _name_of(n.func) == "skipTest":
                return "skips with skipTest behind a platform or which() check"
            if isinstance(n, ast.Raise) and n.exc is not None:
                exc = n.exc.func if isinstance(n.exc, ast.Call) else n.exc
                if _name_of(exc) == "SkipTest":
                    return "raises SkipTest behind a platform or which() check"
    return None


def _decorator_findings(decorators):
    out = []
    for dec in decorators:
        if isinstance(dec, ast.Call) and _name_of(dec.func) in SKIP_DECORATORS and dec.args:
            if names_a_platform(dec.args[0]) or calls_which(dec.args[0]):
                out.append("is decorated %s on a platform or which() check" % _name_of(dec.func))
    return out


def findings_in(nodes, skip_ids):
    """Descriptions of everything in `nodes` (statements, decorators included by the caller) that ties the
    code to a macOS tool or to the platform."""
    out = []
    for top in nodes:
        for n in ast.walk(top):
            if isinstance(n, ast.Constant) and isinstance(n.value, str) and id(n) not in skip_ids:
                why = _tool_in_string(n.value)
                if why:
                    out.append("a string constant %s (%r)" % (why, n.value[:60]))
            elif is_darwin_comparison(n):
                out.append("compares the platform with darwin")
            else:
                why = _skips_on_a_guard(n)
                if why:
                    out.append(why)
            if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                out.extend(_decorator_findings(n.decorator_list))
    return out


MODULE_LEVEL = "<module level>"


def scan_source(source):
    """`{class name (or MODULE_LEVEL): {method name or None: [description, ...]}}` for every class (and the
    module-level code) of `source` that is tied to a macOS tool or the platform. Methods are the functions
    directly in the class body; class attributes and decorators are `None`."""
    tree = ast.parse(source)
    skip_ids = _docstring_ids(tree)
    result = {}

    def add(owner, method, descriptions):
        if descriptions:
            result.setdefault(owner, {}).setdefault(method, []).extend(descriptions)

    module_nodes = []
    for node in tree.body:
        if isinstance(node, ast.ClassDef):
            add(node.name, None, _decorator_findings(node.decorator_list))
            add(node.name, None, findings_in(node.decorator_list, skip_ids))
            for item in node.body:
                if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    add(node.name, item.name, _decorator_findings(item.decorator_list))
                    add(node.name, item.name, findings_in(item.decorator_list, skip_ids))
                    add(node.name, item.name, findings_in(item.body, skip_ids))
                else:
                    add(node.name, None, findings_in([item], skip_ids))
        elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            add(MODULE_LEVEL, None, _decorator_findings(node.decorator_list))
            module_nodes.append(node)
        else:
            module_nodes.append(node)
    add(MODULE_LEVEL, None, findings_in(module_nodes, skip_ids))
    return result


def iter_test_modules(suite_dir):
    """`(module id, path)` of the test modules `unittest discover -s suite_dir` would load: `test*.py` in the
    start directory and in every sub-package (a directory with `__init__.py`)."""
    def walk(directory, prefix):
        for name in sorted(os.listdir(directory)):
            path = os.path.join(directory, name)
            if os.path.isfile(path) and re.fullmatch(r"test.*\.py", name):
                yield prefix + name[:-3], path
            elif os.path.isdir(path) and os.path.isfile(os.path.join(path, "__init__.py")) and name != "__pycache__":
                yield from walk(path, prefix + name + ".")
    return list(walk(suite_dir, ""))


def coverage_gaps(suite, module, scan, macos_keys, portable_keys):
    """The `suite::module.Class` entries of `scan` that are neither registered in `macos_keys` nor explained in
    `portable_keys`."""
    gaps = []
    prefixes = [k.partition("::")[2] for k in macos_keys if k.partition("::")[0] == suite]
    for owner, methods in sorted(scan.items()):
        if owner == MODULE_LEVEL:
            label = "%s::%s" % (suite, module)
            registered = any(p in ("*", module) for p in prefixes)
            explained = label in portable_keys
        else:
            label = "%s::%s.%s" % (suite, module, owner)
            registered = any(p in ("*", module, "%s.%s" % (module, owner)) for p in prefixes)
            if not registered and None not in methods and all(
                    "%s.%s.%s" % (module, owner, m) in prefixes for m in methods):
                registered = True  # every flagged method is itself registered
            explained = label in portable_keys or ("%s::%s" % (suite, module)) in portable_keys
        if not (registered or explained):
            gaps.append(label)
    return gaps


def scan_suites(suites):
    """`{(suite, module): scan}` for every test module of `suites` that has at least one finding."""
    out = {}
    for suite in suites:
        for module, path in iter_test_modules(os.path.join(REPO, suite)):
            with open(path, encoding="utf-8") as f:
                scan = scan_source(f.read())
            if scan:
                out[(suite, module)] = scan
    return out


_SCAN = None


def real_scan():
    global _SCAN
    if _SCAN is None:
        _SCAN = scan_suites(makefile_suites())
    return _SCAN


def flagged_labels(scan_by_module):
    labels = set()
    for (suite, module), scan in scan_by_module.items():
        for owner in scan:
            labels.add("%s::%s" % (suite, module) if owner == MODULE_LEVEL else "%s::%s.%s" % (suite, module, owner))
    return labels


def stale_portable_entries(portable, scan_by_module, suites_root=REPO):
    """Entries of the portable table that name no module, no class, or nothing that was flagged."""
    flagged = flagged_labels(scan_by_module)
    flagged_modules = {label.partition("::")[0] + "::" + label.partition("::")[2].split(".")[0] for label in flagged}
    stale = []
    for key in portable:
        suite, _, rest = key.partition("::")
        module, _, owner = rest.partition(".")
        if not os.path.isfile(os.path.join(suites_root, suite, *module.split(".")) + ".py"):
            stale.append("%s: no such module" % key)
        elif owner and key not in flagged:
            stale.append("%s: that class was not flagged by the scan" % key)
        elif not owner and key not in flagged_modules:
            stale.append("%s: nothing in that module was flagged by the scan" % key)
    return stale


class DarwinToolsNeedRegistrationTests(unittest.TestCase):
    def test_every_flagged_class_is_registered_or_explained(self):
        gaps = []
        for (suite, module), scan in sorted(real_scan().items()):
            gaps += coverage_gaps(suite, module, scan, PLATFORMS.MACOS_ONLY, PLATFORMS.NAMES_A_MACOS_TOOL_BUT_PORTABLE)
        self.assertEqual(
            gaps, [],
            "these test classes name a macOS tool, the Darwin platform or a skip on a missing tool, and are neither in "
            "MACOS_ONLY nor in NAMES_A_MACOS_TOOL_BUT_PORTABLE (tests/python_platforms.py): register them if the "
            "real tool must run, or explain why it never does",
        )

    def test_no_portable_entry_is_stale(self):
        self.assertEqual(stale_portable_entries(PLATFORMS.NAMES_A_MACOS_TOOL_BUT_PORTABLE, real_scan()), [])

    def test_every_portable_reason_says_why(self):
        for key, reason in PLATFORMS.NAMES_A_MACOS_TOOL_BUT_PORTABLE.items():
            with self.subTest(key=key):
                self.assertIsInstance(reason, str)
                self.assertGreater(len(reason.strip()), 10, "give a real reason")
                self.assertRegex(key, r"^[A-Za-z0-9_./-]+::[A-Za-z_]\w*(\.[A-Za-z_]\w*)?$")

    def test_no_key_is_in_both_tables_with_the_same_scope(self):
        # A class that really runs the tool must not be waved through as portable at the same time.
        for key in PLATFORMS.NAMES_A_MACOS_TOOL_BUT_PORTABLE:
            self.assertNotIn(key, PLATFORMS.MACOS_ONLY)

    def test_the_scan_sees_the_tests_that_are_registered(self):
        # Vacuity guard: the scan must flag the very classes the registry says need macOS.
        flagged = flagged_labels(real_scan())
        self.assertIn("tests/transcript_load::test_transcript_load_tooling.PsTimeSecondsAwkTests", flagged)
        self.assertIn("tests/restart_guard::test_restart_guard.MakefileWiringTests", flagged)


def build_snippet(*lines):
    return "\n".join(lines) + "\n"


# Snippets for the bites. Strings that would trip this module's own scan are assembled, not written out.
CODESIGN_CALL = "subprocess.run([%r, '--verify', 'x.app'])" % ("code" + "sign")
RUNS_CODESIGN = build_snippet(
    "import subprocess",
    "import unittest",
    "",
    "class SigningTests(unittest.TestCase):",
    "    def test_signature_is_valid(self):",
    "        " + CODESIGN_CALL,
    "",
)
SKIP_ON_NON_DARWIN = build_snippet(
    "import sys",
    "import unittest",
    "",
    "@unittest.skipUnless(sys.platform == %r, 'macOS only')" % "darwin",
    "class MacOnlyTests(unittest.TestCase):",
    "    def test_it(self):",
    "        self.assertTrue(True)",
    "",
)
PORTABLE = build_snippet(
    "import unittest",
    "",
    "class PlainTests(unittest.TestCase):",
    "    def test_it(self):",
    "        self.assertEqual(1 + 1, 2)",
    "",
)


class DarwinScannerBitesTests(unittest.TestCase):
    def gaps(self, source, macos=(), portable=()):
        return coverage_gaps("tests/x", "test_mod", scan_source(source), dict.fromkeys(macos, "r"), dict.fromkeys(portable, "r"))

    def test_a_class_that_runs_a_darwin_tool_and_is_not_registered_fails(self):
        self.assertEqual(self.gaps(RUNS_CODESIGN), ["tests/x::test_mod.SigningTests"])

    def test_the_same_class_registered_at_any_granularity_passes(self):
        for key in ("tests/x::*", "tests/x::test_mod", "tests/x::test_mod.SigningTests",
                    "tests/x::test_mod.SigningTests.test_signature_is_valid"):
            with self.subTest(key=key):
                self.assertEqual(self.gaps(RUNS_CODESIGN, macos=[key]), [])

    def test_a_registration_for_another_suite_or_class_does_not_cover_it(self):
        for key in ("tests/y::*", "tests/x::test_other", "tests/x::test_mod.Other",
                    "tests/x::test_mod.SigningTests.test_other"):
            with self.subTest(key=key):
                self.assertTrue(self.gaps(RUNS_CODESIGN, macos=[key]))

    def test_the_same_class_explained_as_portable_passes(self):
        for key in ("tests/x::test_mod.SigningTests", "tests/x::test_mod"):
            with self.subTest(key=key):
                self.assertEqual(self.gaps(RUNS_CODESIGN, portable=[key]), [])

    def test_a_skip_unless_darwin_class_that_is_not_registered_fails(self):
        self.assertEqual(self.gaps(SKIP_ON_NON_DARWIN), ["tests/x::test_mod.MacOnlyTests"])
        self.assertEqual(self.gaps(SKIP_ON_NON_DARWIN, macos=["tests/x::test_mod.MacOnlyTests"]), [])

    def test_a_portable_class_is_not_flagged(self):
        self.assertEqual(scan_source(PORTABLE), {})

    def test_a_method_registered_alone_covers_only_a_class_whose_flagged_code_is_in_that_method(self):
        key = "tests/x::test_mod.SigningTests.test_signature_is_valid"
        self.assertEqual(self.gaps(RUNS_CODESIGN, macos=[key]), [])
        two = RUNS_CODESIGN + build_snippet(
            "    def test_other(self):",
            "        " + CODESIGN_CALL,
            "",
        )
        self.assertTrue(self.gaps(two, macos=[key]))
        self.assertEqual(
            self.gaps(two, macos=[key, "tests/x::test_mod.SigningTests.test_other"]), [])

    def test_every_tool_is_recognised_in_each_of_the_three_shapes(self):
        for tool in DARWIN_TOOLS:
            for literal in (tool, tool + " --flag", "/usr/bin/" + tool):
                with self.subTest(tool=tool, literal=literal):
                    source = build_snippet("class T:", "    X = %r" % literal)
                    self.assertIn("T", scan_source(source))

    def test_a_tool_name_inside_a_longer_word_or_sentence_is_not_flagged(self):
        for literal in ("codesigned", "the lipo diet", "defaultsx", "securityx run", "path/to/codesign-notes"):
            with self.subTest(literal=literal):
                self.assertEqual(scan_source(build_snippet("class T:", "    X = %r" % literal)), {})

    def test_the_bsd_command_forms_are_recognised(self):
        for fragment in DARWIN_COMMAND_FRAGMENTS:
            with self.subTest(fragment=fragment):
                source = build_snippet("class T:", "    CMD = %r" % ("run " + fragment + " now"))
                self.assertIn("T", scan_source(source))

    def test_platform_comparisons_with_darwin_are_recognised(self):
        for expr in ("sys.platform == %r" % "darwin", "platform.system() != %r" % "Darwin",
                     "%r == sys.platform" % "darwin", "sys.platform.startswith(%r)" % "darwin",
                     "sys.platform in (%r,)" % "darwin"):
            with self.subTest(expr=expr):
                source = build_snippet("import sys, platform", "class T:", "    def test_x(self):", "        return " + expr)
                self.assertIn("T", scan_source(source))

    def test_a_platform_comparison_with_another_platform_is_not_flagged(self):
        source = build_snippet("import sys", "class T:", "    def test_x(self):", "        return sys.platform == %r" % "linux")
        self.assertEqual(scan_source(source), {})

    def test_skips_guarded_by_which_or_the_platform_are_recognised(self):
        shapes = (
            ["@unittest.skipUnless(shutil.which(%r), 'needs it')" % "tool", "class T:", "    pass"],
            ["class T:", "    @unittest.skipIf(shutil.which(%r) is None, 'needs it')" % "tool", "    def test_x(self):", "        pass"],
            ["class T:", "    def test_x(self):", "        if not shutil.which(%r):" % "tool", "            self.skipTest('needs it')"],
            ["class T:", "    def test_x(self):", "        if sys.platform != %r:" % "linux",
             "            raise unittest.SkipTest('x')"],
        )
        for lines in shapes:
            with self.subTest(lines=lines[0]):
                self.assertTrue(scan_source(build_snippet("import shutil, sys, unittest", *lines)))

    def test_a_skip_that_is_not_guarded_by_which_or_the_platform_is_not_flagged(self):
        source = build_snippet(
            "import unittest",
            "class T(unittest.TestCase):",
            "    @unittest.skipIf(False, 'never')",
            "    def test_x(self):",
            "        if 1 > 2:",
            "            self.skipTest('never')",
        )
        self.assertEqual(scan_source(source), {})

    def test_a_docstring_that_starts_with_a_tool_word_is_not_a_use_of_the_tool(self):
        source = build_snippet("class T:", '    """security notes for the suite."""', "    def test_x(self):", '        """sample of the thing."""')
        self.assertEqual(scan_source(source), {})

    def test_module_level_code_is_flagged_as_the_module(self):
        source = build_snippet("import sys", "TOOLS = [%r]" % ("code" + "sign"))
        self.assertEqual(list(scan_source(source)), [MODULE_LEVEL])
        self.assertEqual(coverage_gaps("tests/x", "test_mod", scan_source(source), {}, {}), ["tests/x::test_mod"])
        self.assertEqual(coverage_gaps("tests/x", "test_mod", scan_source(source), {}, {"tests/x::test_mod": "r"}), [])

    def test_a_stale_portable_entry_is_reported(self):
        scan = {("tests/ci_policy", "test_python_platforms"): scan_source(RUNS_CODESIGN)}
        good = {"tests/ci_policy::test_python_platforms.SigningTests": "r"}
        self.assertEqual(stale_portable_entries(good, scan), [])
        for key in ("tests/ci_policy::test_python_platforms.Gone", "tests/ci_policy::test_missing_module.SigningTests",
                    "tests/ci_policy::test_python_platforms.Other"):
            with self.subTest(key=key):
                self.assertTrue(stale_portable_entries({key: "r"}, scan))
        self.assertTrue(stale_portable_entries({"tests/ci_policy::test_swift_runner_choice": "r"}, scan))


# ---------------------------------------------------------------------------
# Drift guards between the registry and the `pymac` gate
# ---------------------------------------------------------------------------

def suites_of_registry(registry):
    return {key.split("::")[0] for key in registry}


def suites_mismatch(pymac_suites, registry):
    """`(only in the classifier, only in the registry)`."""
    want = suites_of_registry(registry)
    return sorted(set(pymac_suites) - want), sorted(want - set(pymac_suites))


def top_level_entries(root=REPO):
    return set(os.listdir(root))


def _is_directory_like(value):
    last = value.rstrip("/").rsplit("/", 1)[-1]
    return value.endswith("/") or "." not in last


def path_like_constants(source, entries):
    """Every string constant (docstrings excluded) whose first path segment is a repo top-level entry or
    `Makefile`, as the candidate paths a test might read."""
    tree = ast.parse(source)
    skip_ids = _docstring_ids(tree)
    out = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, str) and id(node) not in skip_ids:
            value = node.value.strip()
            first = value.split("/", 1)[0]
            if value and "\n" not in value and (first in entries or first == "Makefile"):
                out.append(node.value.strip())
    return out


def unsafe_reads(source, entries, pymac_fn):
    """Literals of `source` naming a repo path the `pymac` gate would skip (so a change to that path would not
    run the macOS-only tests that read it). A directory-like value is also tried with a file under it."""
    bad = []
    for value in path_like_constants(source, entries):
        candidates = [value] + ([value.rstrip("/") + "/x"] if _is_directory_like(value) else [])
        if not all(pymac_fn([c]) for c in candidates):
            bad.append(value)
    return bad


# Reads of paths the `pymac` gate skips that are nevertheless fine: (module path, literal) -> why.
# Module paths are repo-relative. Filled from the first run of `test_no_registered_suite_reads_a_path_the_gate_skips`.
PYMAC_READ_EXEMPT = {}


def registered_suite_modules():
    """`[(repo-relative path, source)]` of every Python file under a suite that holds a MACOS_ONLY key."""
    out = []
    for suite in sorted(suites_of_registry(PLATFORMS.MACOS_ONLY)):
        for root, dirs, files in os.walk(os.path.join(REPO, suite)):
            dirs[:] = sorted(d for d in dirs if d != "__pycache__")
            for name in sorted(files):
                if name.endswith(".py"):
                    path = os.path.join(root, name)
                    with open(path, encoding="utf-8") as f:
                        out.append((os.path.relpath(path, REPO), f.read()))
    return out


class PymacGateDriftTests(unittest.TestCase):
    def test_the_classifiers_suite_list_equals_the_registrys_suites(self):
        self.assertEqual(suites_mismatch(CI_CHANGES._PYMAC_SUITES, PLATFORMS.MACOS_ONLY), ([], []))
        self.assertEqual(set(CI_CHANGES._PYMAC_SUITES), {key.split("::")[0] for key in PLATFORMS.MACOS_ONLY})

    def test_no_registered_suite_reads_a_path_the_gate_skips(self):
        entries = top_level_entries()
        found = {}
        for rel, source in registered_suite_modules():
            for literal in unsafe_reads(source, entries, CI_CHANGES.pymac_jobs_needed):
                found[(rel, literal)] = True
        unexplained = sorted(k for k in found if k not in PYMAC_READ_EXEMPT)
        self.assertEqual(
            unexplained, [],
            "a file in a macOS-only suite names a repo path the `pymac` gate skips: a change to that path would not run "
            "the macOS-only tests. Either make scripts/ci_changes.py treat it as needing the job, or (if the test never "
            "reads it) add (module, literal) to PYMAC_READ_EXEMPT with the reason",
        )

    def test_no_exemption_is_stale(self):
        entries = top_level_entries()
        live = set()
        for rel, source in registered_suite_modules():
            for literal in unsafe_reads(source, entries, CI_CHANGES.pymac_jobs_needed):
                live.add((rel, literal))
        self.assertEqual(sorted(k for k in PYMAC_READ_EXEMPT if k not in live), [])
        for key, reason in PYMAC_READ_EXEMPT.items():
            with self.subTest(key=key):
                self.assertGreater(len(reason.strip()), 10, "give a real reason")

    def test_the_guard_scans_real_modules_and_finds_the_paths_they_read(self):
        # Vacuity guard: it must see the repo paths the registered suites do read.
        entries = top_level_entries()
        seen = set()
        for _rel, source in registered_suite_modules():
            seen.update(path_like_constants(source, entries))
        self.assertTrue(any(p.startswith("scripts/") for p in seen), sorted(seen)[:20])
        self.assertIn("Makefile", seen)


class PymacDriftBitesTests(unittest.TestCase):
    ENTRIES = {"src", "scripts", "macOS", "docs", "tests", "Makefile", "bin"}

    def bad(self, literal):
        source = build_snippet("import unittest", "class T(unittest.TestCase):", "    def test_it(self):", "        read(%r)" % literal)
        return unsafe_reads(source, self.ENTRIES, CI_CHANGES.pymac_jobs_needed)

    def test_a_registered_test_reading_a_rust_source_fails(self):
        self.assertEqual(self.bad("src/x.rs"), ["src/x.rs"])

    def test_a_registered_test_reading_a_mac_app_source_fails(self):
        self.assertEqual(self.bad("macOS/Nostromo/X.swift"), ["macOS/Nostromo/X.swift"])

    def test_a_registered_test_reading_a_script_passes(self):
        self.assertEqual(self.bad("scripts/sign-operator-app.sh"), [])

    def test_the_makefile_and_the_registered_awk_script_pass(self):
        self.assertEqual(self.bad("Makefile"), [])
        self.assertEqual(self.bad("macOS/scripts/ps-time-seconds.awk"), [])

    def test_a_directory_like_value_is_also_tried_with_a_file_under_it(self):
        # `src` alone is not under `src/`, but the test would read files below it.
        self.assertEqual(self.bad("src"), ["src"])
        self.assertEqual(self.bad("docs/"), ["docs/"])
        self.assertEqual(self.bad("scripts"), [])

    def test_values_that_are_not_repo_paths_are_ignored(self):
        for literal in ("not a path", "/usr/bin/true", "srcs/x.rs", "./src/x.rs", "plain"):
            with self.subTest(literal=literal):
                self.assertEqual(self.bad(literal), [])

    def test_an_fstring_piece_and_a_join_argument_are_seen(self):
        source = build_snippet("import os", "p = os.path.join(root, %r)" % "docs/ci.md", "q = f'src/{name}.rs'")
        self.assertIn("docs/ci.md", unsafe_reads(source, self.ENTRIES, CI_CHANGES.pymac_jobs_needed))
        self.assertTrue(path_like_constants(source, self.ENTRIES))

    def test_docstrings_are_not_reads(self):
        source = build_snippet('"""src/x.rs is mentioned here."""', "class T:", '    """docs/ci.md too."""')
        self.assertEqual(unsafe_reads(source, self.ENTRIES, CI_CHANGES.pymac_jobs_needed), [])

    def test_the_suite_equality_check_can_fail(self):
        registry = {"tests/a::*": "r", "tests/b::x.Y": "r"}
        self.assertEqual(suites_mismatch(("tests/a", "tests/b"), registry), ([], []))
        self.assertEqual(suites_mismatch(("tests/a", "tests/b", "tests/c"), registry), (["tests/c"], []))
        self.assertEqual(suites_mismatch(("tests/a",), registry), ([], ["tests/b"]))


# ---------------------------------------------------------------------------
# Targets whose recipe differs by platform
# ---------------------------------------------------------------------------
#
# `ifeq ($(shell uname -s),Linux)` in the Makefile makes `install-daemon` and `uninstall-daemon` mean the
# -linux recipe on Linux and the darwin recipe on a Mac. A test that runs `make -n <such a target>` asserts a
# different recipe on each runner: left on the Linux job it checks only the Linux recipe, and the darwin recipe
# is then asserted nowhere. Such a test must be registered in MACOS_ONLY (it asserts the darwin recipe) or listed
# in ASSERTS_THE_LINUX_RECIPE with a reason.

MAKE_WORD = "ma" + "ke"  # not a literal: this module's own scan must not take itself for a make caller
TARGET_LINE_RE = re.compile(r"^([A-Za-z0-9_.][A-Za-z0-9_.-]*(?:[ \t]+[A-Za-z0-9_.][A-Za-z0-9_.-]*)*)[ \t]*:(?![=:])")
CONDITIONAL_RE = re.compile(r"^(ifeq|ifneq|ifdef|ifndef)\b")


def platform_dependent_targets(makefile_text):
    """Names of the targets defined or aliased inside an `if...` block whose condition reads `uname`
    (either branch, nested blocks included)."""
    targets = set()
    stack = []  # one bool per open conditional: does its condition read uname?
    for line in makefile_text.splitlines():
        if CONDITIONAL_RE.match(line):
            stack.append("uname" in line)
        elif re.match(r"^endif\b", line):
            if stack:
                stack.pop()
        elif any(stack):
            m = TARGET_LINE_RE.match(line)
            if m and not line.startswith("."):
                targets.update(m.group(1).split())
    return targets


def tests_naming_a_target(source, targets):
    """`{Class.method: sorted targets}` for the test methods of `source` that run `make` on one of `targets`: a
    string constant equal to a target in a module that also has the `make` constant (an argv), or a constant
    that is itself a `make ... <target>` command line."""
    tree = ast.parse(source)
    module_has_make = any(isinstance(n, ast.Constant) and n.value == MAKE_WORD for n in ast.walk(tree))
    found = {}
    for cls in tree.body:
        if not isinstance(cls, ast.ClassDef):
            continue
        for item in cls.body:
            if not isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            hit = set()
            for n in ast.walk(item):
                if isinstance(n, ast.Constant) and isinstance(n.value, str):
                    words = n.value.split()
                    if module_has_make and n.value in targets:
                        hit.add(n.value)
                    elif words[:1] == [MAKE_WORD]:
                        hit.update(w for w in words[1:] if w in targets)
            if hit:
                found["%s.%s" % (cls.name, item.name)] = sorted(hit)
    return found


def unregistered_platform_target_tests(suite, module, named, macos_keys, linux_keys):
    """The `suite::module.Class.method` entries of `named` that are neither registered macOS-only (at any
    granularity) nor listed as asserting the Linux recipe."""
    prefixes = [k.partition("::")[2] for k in macos_keys if k.partition("::")[0] == suite]
    out = []
    for name in sorted(named):
        test_id = "%s.%s" % (module, name)
        registered = any(p == "*" or test_id == p or test_id.startswith(p + ".") for p in prefixes)
        if not registered and "%s::%s" % (suite, test_id) not in linux_keys:
            out.append("%s::%s" % (suite, test_id))
    return out


def real_platform_target_tests():
    """`[(suite, module, {Class.method: targets})]` over every test module of every suite the Makefile runs."""
    with open(MAKEFILE_PATH, encoding="utf-8") as f:
        targets = platform_dependent_targets(f.read())
    out = []
    for suite in makefile_suites():
        for module, path in iter_test_modules(os.path.join(REPO, suite)):
            with open(path, encoding="utf-8") as f:
                named = tests_naming_a_target(f.read(), targets)
            if named:
                out.append((suite, module, named))
    return out


class PlatformDependentTargetTests(unittest.TestCase):
    def test_the_makefile_has_the_platform_dependent_targets_this_guard_is_about(self):
        # Vacuity guard: if the parser stopped seeing them, the test below would pass on nothing.
        with open(MAKEFILE_PATH, encoding="utf-8") as f:
            targets = platform_dependent_targets(f.read())
        self.assertLessEqual({"install-daemon", "uninstall-daemon"}, targets)

    def test_every_test_that_runs_such_a_target_is_registered_macos_only_or_listed_as_linux(self):
        unregistered = []
        for suite, module, named in real_platform_target_tests():
            unregistered += unregistered_platform_target_tests(
                suite, module, named, PLATFORMS.MACOS_ONLY, PLATFORMS.ASSERTS_THE_LINUX_RECIPE)
        self.assertEqual(
            unregistered, [],
            "these tests run a make target whose recipe differs by platform, so on the Linux job they assert only the "
            "Linux recipe and the darwin recipe is asserted nowhere: register them in MACOS_ONLY (they assert the "
            "darwin recipe) or list them in ASSERTS_THE_LINUX_RECIPE with a reason (tests/python_platforms.py)")

    def test_the_guard_sees_the_registered_darwin_recipe_tests(self):
        seen = {"%s::%s.%s" % (suite, module, name)
                for suite, module, named in real_platform_target_tests() for name in named}
        self.assertIn("tests/restart_guard::test_restart_guard.MakefileWiringTests.test_install_daemon_runs_the_guard_after_the_build", seen)
        self.assertIn("tests/restart_guard::test_restart_guard.MakefileWiringTests.test_uninstall_daemon_runs_the_guard_before_anything_else", seen)

    def test_every_linux_recipe_entry_names_a_real_test_that_runs_such_a_target_and_gives_a_reason(self):
        seen = {"%s::%s.%s" % (suite, module, name)
                for suite, module, named in real_platform_target_tests() for name in named}
        for key, reason in PLATFORMS.ASSERTS_THE_LINUX_RECIPE.items():
            with self.subTest(key=key):
                self.assertIn(key, seen)
                self.assertGreater(len(reason.strip()), 10, "give a real reason")
                self.assertNotIn(key, PLATFORMS.MACOS_ONLY)


MAKEFILE_WITH_ALIASES = """\
all: build

ifeq ($(shell uname -s),Linux)
install-daemon: install-daemon-linux
uninstall-daemon: uninstall-daemon-linux
else
install-daemon: daemon
\t@echo darwin
endif

ifeq ($(origin X),undefined)
x-only: y
endif

plain:
\ttrue
"""
RUNS_MAKE_N = build_snippet(
    "import subprocess, unittest",
    "",
    "class WiringTests(unittest.TestCase):",
    "    def dry_run(self, target):",
    "        return subprocess.run([%r, '-n', target], capture_output=True, text=True).stdout" % MAKE_WORD,
    "",
    "    def test_aliased(self):",
    "        self.dry_run('install-daemon')",
    "",
    "    def test_same_everywhere(self):",
    "        self.dry_run('plain')",
    "",
    "    def test_shell_line(self):",
    "        run('%s -n uninstall-daemon')" % MAKE_WORD,
    "",
)


class PlatformDependentTargetBitesTests(unittest.TestCase):
    TARGETS = {"install-daemon", "uninstall-daemon"}

    def test_the_parser_finds_targets_in_either_branch_of_a_uname_block_only(self):
        self.assertEqual(platform_dependent_targets(MAKEFILE_WITH_ALIASES), self.TARGETS)

    def test_a_makefile_with_no_uname_block_has_none(self):
        self.assertEqual(platform_dependent_targets("a: b\n\ttrue\n"), set())

    def test_a_test_that_runs_make_on_an_aliased_target_is_found(self):
        named = tests_naming_a_target(RUNS_MAKE_N, self.TARGETS)
        self.assertEqual(named, {"WiringTests.test_aliased": ["install-daemon"],
                                 "WiringTests.test_shell_line": ["uninstall-daemon"]})

    def test_a_module_without_make_is_not_taken_for_a_make_caller(self):
        source = build_snippet("class T:", "    def test_x(self):", "        return 'install-daemon'")
        self.assertEqual(tests_naming_a_target(source, self.TARGETS), {})

    def test_an_unregistered_test_fails_and_either_registration_clears_it(self):
        named = tests_naming_a_target(RUNS_MAKE_N, self.TARGETS)
        def gaps(macos=(), linux=()):
            return unregistered_platform_target_tests(
                "tests/x", "test_mod", named, dict.fromkeys(macos, "r"), dict.fromkeys(linux, "r"))
        both = ["tests/x::test_mod.WiringTests.test_aliased", "tests/x::test_mod.WiringTests.test_shell_line"]
        self.assertEqual(gaps(), both)
        self.assertEqual(gaps(macos=["tests/x::test_mod.WiringTests"]), [])
        self.assertEqual(gaps(macos=["tests/x::*"]), [])
        self.assertEqual(gaps(macos=["tests/x::test_mod.WiringTests.test_aliased"]), both[1:])
        self.assertEqual(gaps(linux=both), [])
        self.assertEqual(gaps(macos=["tests/y::*"]), both, "another suite's key does not cover it")


if __name__ == "__main__":
    unittest.main()
