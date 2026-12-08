"""NostromoKit builds for watchOS without forking the logic the watch shares with the phone.

Source scan only (the watchOS compile itself is `make kit-build-watchos`). Three properties:
  (a) Package.swift lists .watchOS and links every HudsonSwiftUI / A2UI product on iOS and macOS only
      (`Hudson` itself is Foundation-only and builds for watchOS, so it is linked everywhere);
  (b) every Kit file importing HudsonSwiftUI or A2UI is guarded by a matching `#if canImport(...)`, either
      around the whole file or directly around the import;
  (c) no watchOS conditional appears inside the logic the watch must share exactly (Act/, Approvals/,
      Store/MergedQueue.swift, Store/TabBadges.swift, NeedsYou/), except the one existing
      DeviceActStore line and the one ActSession line that skips an API watchOS does not have.

Each check is a function over text returning violations (empty == pass), with a "bites" test over a
synthetic string. This suite must never report a skip; SuiteNeverSkipsTests guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
KIT = os.path.join(REPO_ROOT, "Shared", "NostromoKit")
SOURCES = os.path.join(KIT, "Sources", "NostromoKit")

CONDITION = "condition: .when(platforms: [.iOS, .macOS])"
SHARED_LOGIC = ["Act/", "Approvals/", "Store/MergedQueue.swift", "Store/TabBadges.swift", "NeedsYou/"]
# Each is one `!os(watchOS)` around an API that does not exist on watchOS, never around logic:
# DeviceActStore (pre-existing) and ActSession's `touchIDAuthenticationAllowableReuseDuration`.
ALLOWED_WATCHOS = {"Act/DeviceActStore.swift": 1, "Act/ActSession.swift": 1}

HUDSON_MODULES = {"HudsonSwiftUI"}
A2UI_MODULES = {"A2UISwiftCore", "A2UISwiftUI", "BasicCatalog", "BasicCatalogSwiftUI", "A2UICore", "A2UIJSON"}

IMPORT_RE = re.compile(r"^import (\w+)\s*$")
GUARD_RE = re.compile(r"^#if canImport\((\w+)\)\s*$")


def package_violations(text):
    out = []
    if ".watchOS(" not in text:
        out.append("Package.swift has no .watchOS platform")
    for line in text.splitlines():
        m = re.search(r'\.product\(name: "(\w+)", package: "(hudson|A2UI)"', line)
        if m and m.group(1) != "Hudson" and CONDITION not in line:
            out.append(f"{m.group(1)} is not limited to iOS and macOS")
    if 'package: "hudson"' not in text:
        out.append("no hudson product found (the scan is not reading the right file)")
    return out


def _guard_for(module):
    if module in HUDSON_MODULES:
        return "HudsonSwiftUI"
    if module in A2UI_MODULES:
        return "A2UISwiftUI"
    return None


def import_guard_violations(text):
    """Every Hudson/A2UI import must sit inside a matching file-level or import-level guard."""
    lines = text.splitlines()
    nonblank = [l for l in lines if l.strip()]
    whole_file = None
    first_import = next((i for i, l in enumerate(lines) if IMPORT_RE.match(l)), None)
    if first_import is not None:
        for i in range(first_import - 1, -1, -1):
            if lines[i].strip() == "" or lines[i].startswith("//"):
                continue
            g = GUARD_RE.match(lines[i])
            if g and nonblank and nonblank[-1].strip() == "#endif":
                whole_file = g.group(1)
            break
    out = []
    for i, l in enumerate(lines):
        m = IMPORT_RE.match(l)
        want = _guard_for(m.group(1)) if m else None
        if not want:
            continue
        prev = GUARD_RE.match(lines[i - 1]) if i > 0 else None
        direct_name = prev.group(1) if prev else None
        if whole_file != want and direct_name != want:
            out.append(f"line {i + 1}: import {m.group(1)} is not inside #if canImport({want})")
    return out


def shared_logic_violations(rel, text):
    n = len(re.findall(r"^\s*#if\b.*\bos\(watchOS\)", text, re.M))
    allowed = ALLOWED_WATCHOS.get(rel, 0)
    return [f"{rel}: {n} watchOS conditional(s), {allowed} allowed"] if n > allowed else []


def _kit_files():
    for base, _, names in os.walk(SOURCES):
        for name in names:
            if name.endswith(".swift"):
                full = os.path.join(base, name)
                yield os.path.relpath(full, SOURCES).replace(os.sep, "/"), full


def _read(path):
    with open(path, encoding="utf-8") as fh:
        return fh.read()


class KitWatchosPolicyTests(unittest.TestCase):
    def test_package_lists_watchos_and_limits_display_dependencies(self):
        self.assertEqual(package_violations(_read(os.path.join(KIT, "Package.swift"))), [])

    def test_every_hudson_or_a2ui_import_is_guarded(self):
        seen = 0
        bad = []
        for rel, full in _kit_files():
            text = _read(full)
            if any(IMPORT_RE.match(l) and _guard_for(IMPORT_RE.match(l).group(1)) for l in text.splitlines()):
                seen += 1
                bad += [f"{rel}: {v}" for v in import_guard_violations(text)]
        self.assertGreater(seen, 0, "found no Hudson/A2UI importers: the scan is not reading the sources")
        self.assertEqual(bad, [])

    def test_no_watchos_conditional_in_shared_logic(self):
        scanned = 0
        bad = []
        for rel, full in _kit_files():
            if any(rel == s or (s.endswith("/") and rel.startswith(s)) for s in SHARED_LOGIC):
                scanned += 1
                bad += shared_logic_violations(rel, _read(full))
        self.assertGreater(scanned, 0)
        self.assertEqual(bad, [])


class BitesTests(unittest.TestCase):
    PKG_OK = (
        ".watchOS(.v10),\n"
        '.product(name: "Hudson", package: "hudson"),\n'
        '.product(name: "HudsonSwiftUI", package: "hudson", ' + CONDITION + "),\n"
        '.product(name: "A2UISwiftUI", package: "A2UI", ' + CONDITION + "),\n"
    )

    def test_package_check_passes_on_good_text(self):
        self.assertEqual(package_violations(self.PKG_OK), [])

    def test_package_check_bites_without_watchos(self):
        self.assertTrue(package_violations(self.PKG_OK.replace(".watchOS(.v10),\n", "")))

    def test_package_check_bites_on_unconditional_product(self):
        bad = self.PKG_OK.replace(", " + CONDITION, "", 1)
        self.assertTrue(package_violations(bad))
        self.assertTrue(package_violations(self.PKG_OK.replace('"A2UISwiftUI", package: "A2UI", ' + CONDITION, '"A2UISwiftUI", package: "A2UI"')))

    def test_import_guard_accepts_whole_file_guard(self):
        src = "// header\n#if canImport(HudsonSwiftUI)\n\nimport Foundation\nimport HudsonSwiftUI\n\nlet x = 1\n\n#endif\n"
        self.assertEqual(import_guard_violations(src), [])

    def test_import_guard_accepts_import_level_guard(self):
        src = "import Foundation\n#if canImport(HudsonSwiftUI)\nimport HudsonSwiftUI\n#endif\nlet x = 1\n"
        self.assertEqual(import_guard_violations(src), [])

    def test_import_guard_does_not_ask_for_a_guard_on_core_hudson(self):
        self.assertEqual(import_guard_violations("import Foundation\nimport Hudson\nlet x = 1\n"), [])

    def test_import_guard_bites_on_unguarded_import(self):
        self.assertTrue(import_guard_violations("import Foundation\nimport HudsonSwiftUI\nlet x = 1\n"))

    def test_import_guard_bites_on_wrong_module_guard(self):
        src = "#if canImport(HudsonSwiftUI)\nimport Foundation\nimport A2UISwiftUI\n#endif\n"
        self.assertTrue(import_guard_violations(src))

    def test_import_guard_bites_when_guard_does_not_cover_the_file(self):
        src = "#if canImport(HudsonSwiftUI)\nimport HudsonSwiftUI\n#endif\nimport A2UICore\nlet x = 1\n"
        self.assertTrue(import_guard_violations(src))

    def test_shared_logic_check_bites_on_watchos_conditional(self):
        src = "struct S {\n#if os(watchOS)\n  let a = 1\n#endif\n}\n"
        self.assertTrue(shared_logic_violations("Act/ActProof.swift", src))

    def test_shared_logic_check_bites_on_negated_watchos_conditional(self):
        src = "#if canImport(UIKit) && !os(watchOS)\nlet a = 1\n#endif\n"
        self.assertTrue(shared_logic_violations("Approvals/ApprovalBidi.swift", src))

    def test_shared_logic_check_allows_the_existing_device_act_store_line(self):
        src = "#if !os(watchOS)\nlet a = 1\n#endif\n"
        self.assertEqual(shared_logic_violations("Act/DeviceActStore.swift", src), [])
        self.assertTrue(shared_logic_violations("Act/DeviceActStore.swift", src + src))

    def test_shared_logic_check_passes_on_clean_text(self):
        self.assertEqual(shared_logic_violations("Act/ActProof.swift", "struct S {}\n"), [])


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
