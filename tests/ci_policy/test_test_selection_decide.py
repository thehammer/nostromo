"""Which Mac test classes a pull request would run (`scripts/test_selection.py`), advisory only.

`decide(changes, class_map, now)` is a pure function of the pull request's changed files and the
class map the nightly publishes (which source files each test class executes), so it is tested as a
table: one row per rule of the decision. The rule that matters most is the default: selection is
DEFAULT-RUN-ALL. Only a change that is provably covered by the map (a modified `.swift` file under
macOS/Nostromo/ or macOS/NostromoTests/ that the map knows) narrows the run; a new or deleted file,
a project, package, CI or asset file, a Swift package source, an unmapped file, a missing, stale,
unreadable or wrongly versioned map, and any error inside the selector all run everything.

Also here:

  * the always-run set and its completeness guard: every test class declared in a file that reads
    repo files (the same scan `test_ci_changes.py` uses) must be in `_SOURCE_SCANNING_CLASSES`,
    because coverage cannot see a read of a file;
  * the `advise` command line (advice JSON, summary lines, markdown escaping, exit code 0 on every
    path), and `find-map` against a fake GitHub API.

The suite never skips (`python-tooling-linux` fails on any reported skip). Stdlib only.

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_test_selection_decide.py' -v
"""

import contextlib
import copy
import importlib
import io
import json
import os
import re
import sys
import tempfile
import unittest
import urllib.error
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest import mock
from urllib.parse import parse_qs, urlsplit

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = str(ROOT / "scripts")
TESTS_DIR = ROOT / "macOS" / "NostromoTests"


def ts():
    """The module under test, imported lazily so a missing implementation fails each test, not collection."""
    if SCRIPTS not in sys.path:
        sys.path.insert(0, SCRIPTS)
    return importlib.import_module("test_selection")


def mac_shards():
    if SCRIPTS not in sys.path:
        sys.path.insert(0, SCRIPTS)
    return importlib.import_module("mac_shards")


# ---------------------------------------------------------------------------
# Fixtures
# ---------------------------------------------------------------------------

NOW = datetime(2026, 12, 17, 12, 0, 0, tzinfo=timezone.utc)
COMMIT = "0123456789abcdef0123456789abcdef01234567"
HEAD_SHA = "a" * 40
MERGE_SHA = "b" * 40
BASE_SHA = "c" * 40

A = "macOS/Nostromo/A.swift"
B = "macOS/Nostromo/B.swift"
C = "macOS/Nostromo/C.swift"
COMMON = "macOS/Nostromo/Common.swift"
ALPHA_TEST_FILE = "macOS/NostromoTests/SelAlphaTests.swift"
KIT_FILE = "Shared/NostromoKit/Sources/X.swift"

GUARD1 = "ZRealNostromoGuardShard1Tests"
REVIEW = "ReviewPaneModelTests"
SCANNING = "RunCommandMenuTests"

# class -> (covered files, tests, seconds, shard). Class names are prefixed `Sel` so they can never
# collide with a real always-run class (a precondition test below proves that).
CLASS_SPECS = {
    "SelAlphaTests": ([A, ALPHA_TEST_FILE], 10, 1.0, 1),
    "SelBetaTests": ([B, COMMON], 30, 3.0, 2),
    "SelGammaTests": (["macOS/Nostromo/C.swift", COMMON], 20, 2.0, 3),
    GUARD1: (["macOS/Nostromo/Guard.swift"], 5, 0.5, 1),
    REVIEW: (["macOS/Nostromo/Review.swift"], 7, 0.7, 1),
    SCANNING: (["macOS/Nostromo/Menu.swift"], 3, 0.3, 3),
    "SelBigTests": (["macOS/Nostromo/Big.swift"], 100, 10.0, 2),
    # Files the map knows but that a selector must still refuse (rule 5 is what rejects them).
    "SelOddFilesTests": (
        [KIT_FILE, "macOS/Nostromo/Data.json", "macOS/NostromoExtras/A.swift", "macos/Nostromo/x.swift"],
        4,
        0.4,
        3,
    ),
}
ALL_CLASSES = sorted(CLASS_SPECS)
TOTAL_TESTS = 179
TOTAL_SECONDS = 17.9


def iso(moment):
    return moment.strftime("%Y-%m-%dT%H:%M:%SZ")


def make_map(specs=None, age=timedelta(hours=2), **overrides):
    """A class map in the shape the nightly publishes."""
    specs = CLASS_SPECS if specs is None else specs
    files = sorted({f for fl, *_ in specs.values() for f in fl})
    index = {f: i for i, f in enumerate(files)}
    classes = {
        name: {"files": sorted(index[f] for f in fl), "tests": tests, "seconds": seconds, "shard": shard}
        for name, (fl, tests, seconds, shard) in specs.items()
    }
    class_map = {
        "schema": 1,
        "commit": COMMIT,
        "run_id": 4242,
        "generated_at": iso(NOW - age),
        "full_suite_passed": True,
        "files": files,
        "classes": classes,
        "empty_classes": sorted(n for n, (fl, *_r) in specs.items() if not fl),
        "uncovered_files": [],
    }
    class_map.update(overrides)
    return class_map


def decide(changes, class_map=None, now=NOW, **kw):
    cmap = make_map() if class_map is None else class_map
    return ts().decide(list(changes), cmap, now, **kw)


def m(*paths):
    """Changes that all modify a file."""
    return [("M", p) for p in paths]


NOT_SWIFT = "not a Mac app or test Swift file: "


# (name, changes, expected mode, a reason that must be listed or None)
RUN_ALL_ROWS = [
    # -- rule 2 ----------------------------------------------------------------------------------
    ("an empty change list runs everything", [], "no changed files"),
    # -- rule 4: only a plain modification narrows -------------------------------------------------
    ("an added Mac app file runs everything", [("A", "macOS/Nostromo/New.swift")], "new or deleted file: macOS/Nostromo/New.swift"),
    ("a deleted Mac app file runs everything", [("D", A)], "new or deleted file: " + A),
    ("a deleted Mac test file runs everything", [("D", ALPHA_TEST_FILE)], "new or deleted file: " + ALPHA_TEST_FILE),
    ("an added file that the map already lists still runs everything", [("A", B)], "new or deleted file: " + B),
    ("a type change runs everything", [("T", A)], "new or deleted file: " + A),
    ("a new Mac file beside docs runs everything", [("M", "docs/ci.md"), ("A", "macOS/Nostromo/New.swift")], "new or deleted file: macOS/Nostromo/New.swift"),
    # -- rule 5: only Mac app and Mac test Swift files -------------------------------------------
    ("a Swift package source runs everything even when the map lists it", m(KIT_FILE), NOT_SWIFT + KIT_FILE),
    ("the project file runs everything", m("macOS/Nostromo.xcodeproj/project.pbxproj"), NOT_SWIFT + "macOS/Nostromo.xcodeproj/project.pbxproj"),
    ("the package manifest runs everything", m("Shared/NostromoKit/Package.swift"), NOT_SWIFT + "Shared/NostromoKit/Package.swift"),
    ("the package lockfile runs everything", m("Shared/NostromoKit/Package.resolved"), NOT_SWIFT + "Shared/NostromoKit/Package.resolved"),
    ("the shard assignment runs everything", m("macOS/ci/mac-shards.json"), NOT_SWIFT + "macOS/ci/mac-shards.json"),
    ("the Makefile runs everything", m("Makefile"), NOT_SWIFT + "Makefile"),
    ("the shard script runs everything", m("scripts/mac_shards.py"), NOT_SWIFT + "scripts/mac_shards.py"),
    ("the CI workflow runs everything", m(".github/workflows/ci.yml"), NOT_SWIFT + ".github/workflows/ci.yml"),
    ("an asset catalog file runs everything", m("macOS/Nostromo/Assets.xcassets/Contents.json"), NOT_SWIFT + "macOS/Nostromo/Assets.xcassets/Contents.json"),
    ("the Info.plist runs everything", m("macOS/Nostromo/Info.plist"), NOT_SWIFT + "macOS/Nostromo/Info.plist"),
    ("an entitlements file runs everything", m("macOS/Nostromo/Nostromo.entitlements"), NOT_SWIFT + "macOS/Nostromo/Nostromo.entitlements"),
    ("a test fixture runs everything", m("tests/fixtures/standup/x.json"), NOT_SWIFT + "tests/fixtures/standup/x.json"),
    ("a lowercase-macos lookalike path runs everything even when the map lists it", m("macos/Nostromo/x.swift"), NOT_SWIFT + "macos/Nostromo/x.swift"),
    ("a sibling directory that only starts with the app directory's name runs everything", m("macOS/NostromoExtras/A.swift"), NOT_SWIFT + "macOS/NostromoExtras/A.swift"),
    ("a non-Swift file under the app directory runs everything even when the map lists it", m("macOS/Nostromo/Data.json"), NOT_SWIFT + "macOS/Nostromo/Data.json"),
    ("the iOS app's Perri view is not provably irrelevant to the Mac tests", m("iOS/Nostromo/Views/PerriView.swift"), NOT_SWIFT + "iOS/Nostromo/Views/PerriView.swift"),
    ("a root document nothing proves irrelevant runs everything", m("README.md"), NOT_SWIFT + "README.md"),
    ("one covered file beside a project-file change runs everything", m(A, "macOS/Nostromo.xcodeproj/project.pbxproj"), NOT_SWIFT + "macOS/Nostromo.xcodeproj/project.pbxproj"),
    # -- rule 6: the map must know the file ------------------------------------------------------
    ("an unmapped Mac app file runs everything", m("macOS/Nostromo/Z.swift"), "unmapped: macOS/Nostromo/Z.swift"),
    ("an unmapped Mac test file runs everything", m("macOS/NostromoTests/BrandNewTests.swift"), "unmapped: macOS/NostromoTests/BrandNewTests.swift"),
    ("one unmapped file beside a mapped one runs everything", m(A, "macOS/Nostromo/Z.swift"), "unmapped: macOS/Nostromo/Z.swift"),
]

MAC_GATE_OFF_ROWS = [
    ("an iOS-only view change reaches no Mac test", m("iOS/Nostromo/Views/X.swift")),
    ("a docs-only change reaches no Mac test", m("docs/ci.md")),
    ("several docs and an iOS view reach no Mac test", m("docs/a.md", "docs/b/c.md", "iOS/Nostromo/Views/X.swift")),
    ("an added docs file reaches no Mac test", [("A", "docs/new.md")]),
    ("a deleted docs file reaches no Mac test", [("D", "docs/old.md")]),
    ("a Rust source change reaches no Mac test", m("src/main.rs")),
]


def check_invariants(testcase, decision, class_map):
    mod = ts()
    testcase.assertIsInstance(decision, mod.Decision)
    testcase.assertIn(decision.mode, ("select", "run_all", "mac_gate_off"))
    testcase.assertIsInstance(decision.reasons, list)
    testcase.assertTrue(all(isinstance(r, str) for r in decision.reasons))
    testcase.assertIsInstance(decision.selected, list)
    testcase.assertIsInstance(decision.skipped, list)
    testcase.assertEqual(decision.selected, sorted(decision.selected))
    testcase.assertEqual(decision.skipped, sorted(decision.skipped))
    testcase.assertFalse(set(decision.selected) & set(decision.skipped))
    if isinstance(class_map, dict) and decision.total_classes:
        testcase.assertEqual(sorted(decision.selected + decision.skipped), sorted(class_map["classes"]))
        testcase.assertEqual(decision.total_classes, len(class_map["classes"]))


# ---------------------------------------------------------------------------
# The decision table
# ---------------------------------------------------------------------------

class PreconditionTests(unittest.TestCase):
    """The fixture's assumptions, so a table that passes is not passing on a wrong premise."""

    def test_no_fixture_class_is_a_real_always_run_class_by_accident(self):
        always = ts().ALWAYS_RUN
        for name in CLASS_SPECS:
            if name.startswith("Sel"):
                self.assertNotIn(name, always)

    def test_the_fixture_map_totals_are_the_ones_the_table_assumes(self):
        cmap = make_map()
        self.assertEqual(sum(c["tests"] for c in cmap["classes"].values()), TOTAL_TESTS)
        self.assertAlmostEqual(sum(c["seconds"] for c in cmap["classes"].values()), TOTAL_SECONDS)

    def test_the_fixture_map_has_the_always_run_classes_the_select_tests_expect(self):
        always = ts().ALWAYS_RUN
        for name in (GUARD1, REVIEW, SCANNING):
            self.assertIn(name, always)
            self.assertIn(name, make_map()["classes"])


class DecideTableTests(unittest.TestCase):
    def test_every_run_all_row_runs_everything_and_says_why(self):
        for name, changes, reason in RUN_ALL_ROWS:
            with self.subTest(name):
                cmap = make_map()
                d = decide(changes, cmap)
                check_invariants(self, d, cmap)
                self.assertEqual(d.mode, "run_all", "%s -> %r %r" % (name, d.mode, d.reasons))
                self.assertIn(reason, d.reasons)
                self.assertEqual(d.selected, ALL_CLASSES)
                self.assertEqual(d.skipped, [])
                self.assertEqual(d.total_classes, len(ALL_CLASSES))
                self.assertEqual(d.selected_tests, TOTAL_TESTS)
                self.assertEqual(d.total_tests, TOTAL_TESTS)
                self.assertAlmostEqual(d.selected_seconds, TOTAL_SECONDS)
                self.assertAlmostEqual(d.total_seconds, TOTAL_SECONDS)

    def test_every_mac_gate_off_row_skips_every_class(self):
        for name, changes in MAC_GATE_OFF_ROWS:
            with self.subTest(name):
                cmap = make_map()
                d = decide(changes, cmap)
                check_invariants(self, d, cmap)
                self.assertEqual(d.mode, "mac_gate_off", "%s -> %r %r" % (name, d.mode, d.reasons))
                self.assertEqual(d.selected, [])
                self.assertEqual(d.skipped, ALL_CLASSES)
                self.assertEqual(d.total_classes, len(ALL_CLASSES))
                self.assertEqual(d.selected_tests, 0)
                self.assertEqual(d.total_tests, TOTAL_TESTS)
                self.assertEqual(d.selected_seconds, 0)

    def test_a_modified_covered_file_selects_the_classes_that_execute_it_plus_the_always_run_set(self):
        cmap = make_map()
        d = decide(m(A), cmap)
        check_invariants(self, d, cmap)
        self.assertEqual(d.mode, "select")
        self.assertEqual(d.selected, sorted(["SelAlphaTests", GUARD1, REVIEW, SCANNING]))
        self.assertEqual(d.skipped, ["SelBetaTests", "SelBigTests", "SelGammaTests", "SelOddFilesTests"])
        self.assertEqual(d.reasons, [A])
        self.assertEqual((d.total_classes, d.selected_tests, d.total_tests), (8, 25, TOTAL_TESTS))
        self.assertAlmostEqual(d.selected_seconds, 1.0 + 0.5 + 0.7 + 0.3)
        self.assertAlmostEqual(d.total_seconds, TOTAL_SECONDS)

    def test_a_modified_test_file_selects_the_class_that_executes_it(self):
        d = decide(m(ALPHA_TEST_FILE))
        self.assertEqual(d.mode, "select")
        self.assertIn("SelAlphaTests", d.selected)
        self.assertNotIn("SelBetaTests", d.selected)

    def test_a_file_executed_by_two_classes_selects_both(self):
        d = decide(m(COMMON))
        self.assertEqual(d.mode, "select")
        self.assertIn("SelBetaTests", d.selected)
        self.assertIn("SelGammaTests", d.selected)
        self.assertNotIn("SelAlphaTests", d.selected)
        self.assertNotIn("SelBigTests", d.selected)

    def test_several_changed_files_select_the_union_and_list_the_paths_sorted(self):
        d = decide(m(C, A))
        self.assertEqual(d.mode, "select")
        for name in ("SelAlphaTests", "SelGammaTests"):
            self.assertIn(name, d.selected)
        self.assertNotIn("SelBetaTests", d.selected)
        self.assertEqual(d.reasons, [A, C])

    def test_every_select_includes_the_guard_a_pinned_review_class_and_a_source_scanning_class(self):
        for changes in (m(A), m(B), m(ALPHA_TEST_FILE), m(COMMON), m("macOS/Nostromo/Big.swift")):
            with self.subTest(changes):
                d = decide(changes)
                self.assertEqual(d.mode, "select")
                for name in (GUARD1, REVIEW, SCANNING):
                    self.assertIn(name, d.selected)

    def test_always_run_classes_that_the_map_does_not_have_are_not_invented(self):
        specs = {"SelAlphaTests": ([A], 10, 1.0, 1), "SelBetaTests": ([B], 30, 3.0, 2)}
        d = decide(m(A), make_map(specs))
        self.assertEqual(d.mode, "select")
        self.assertEqual(d.selected, ["SelAlphaTests"])
        self.assertEqual(d.skipped, ["SelBetaTests"])
        self.assertEqual(d.total_classes, 2)

    def test_skippable_paths_beside_a_covered_file_are_dropped_and_the_rest_decides(self):
        d = decide([("M", "docs/ci.md"), ("M", A), ("A", "docs/new.md"), ("M", "iOS/Nostromo/Views/X.swift")])
        self.assertEqual(d.mode, "select")
        self.assertEqual(d.reasons, [A])
        self.assertIn("SelAlphaTests", d.selected)

    def test_the_order_of_the_changes_does_not_matter(self):
        one = decide(m(A, C))
        two = decide(m(C, A))
        self.assertEqual(tuple(one), tuple(two))

    def test_decide_does_not_mutate_its_inputs(self):
        cmap = make_map()
        changes = [("M", A), ("M", "docs/x.md")]
        before = copy.deepcopy((cmap, changes))
        decide(changes, cmap)
        decide([("A", "macOS/Nostromo/New.swift")], cmap)
        self.assertEqual((cmap, changes), before)

    def test_the_table_has_both_select_and_run_all_outcomes(self):
        # Without both, a decide that always answered one way would pass the table.
        self.assertEqual(decide(m(A)).mode, "select")
        self.assertEqual(decide(m("macOS/Nostromo/Z.swift")).mode, "run_all")
        self.assertEqual(decide(m("docs/ci.md")).mode, "mac_gate_off")

    def test_decision_fields_are_the_documented_ones_in_order(self):
        self.assertEqual(
            ts().Decision._fields,
            (
                "mode",
                "reasons",
                "selected",
                "skipped",
                "total_classes",
                "selected_tests",
                "total_tests",
                "selected_seconds",
                "total_seconds",
            ),
        )

    def test_the_schema_constant_is_one(self):
        self.assertEqual(ts().SCHEMA, 1)


class DecideMapTrustTests(unittest.TestCase):
    """Rule 1: a map that is missing, unreadable, wrongly versioned or old selects nothing."""

    def test_no_map_runs_everything_with_zero_totals(self):
        d = ts().decide(m(A), None, NOW)
        self.assertEqual(d.mode, "run_all")
        self.assertEqual(d.reasons, ["no map"])
        self.assertEqual((d.selected, d.skipped, d.total_classes), ([], [], 0))
        self.assertEqual((d.selected_tests, d.total_tests), (0, 0))

    def test_an_unreadable_map_runs_everything(self):
        good = make_map()
        broken = [
            ("a list", []),
            ("a string", "not a map"),
            ("a number", 7),
            ("no files key", {k: v for k, v in good.items() if k != "files"}),
            ("no classes key", {k: v for k, v in good.items() if k != "classes"}),
            ("no generated_at key", {k: v for k, v in good.items() if k != "generated_at"}),
            ("classes is a list", dict(good, classes=[])),
            ("files is a string", dict(good, files="macOS/Nostromo/A.swift")),
            ("generated_at is a number", dict(good, generated_at=12345)),
            ("generated_at is not a date", dict(good, generated_at="yesterday")),
        ]
        for name, bad in broken:
            with self.subTest(name):
                d = ts().decide(m(A), bad, NOW)
                self.assertEqual(d.mode, "run_all")
                self.assertEqual(d.reasons, ["map unreadable"])
                self.assertEqual((d.selected, d.skipped, d.total_classes), ([], [], 0))

    def test_a_map_with_no_schema_key_runs_everything(self):
        # Missing key (unreadable) or schema "None" (unsupported): either way nothing is trusted.
        good = make_map()
        d = ts().decide(m(A), {k: v for k, v in good.items() if k != "schema"}, NOW)
        self.assertEqual(d.mode, "run_all")
        self.assertIn(d.reasons, (["map unreadable"], ["map schema unsupported"]))

    def test_an_unsupported_schema_runs_everything(self):
        for schema in (2, 0, 99):
            with self.subTest(schema):
                d = ts().decide(m(A), make_map(schema=schema), NOW)
                self.assertEqual(d.mode, "run_all")
                self.assertEqual(d.reasons, ["map schema unsupported"])

    def test_a_map_exactly_48_hours_old_is_not_stale(self):
        d = decide(m(A), make_map(age=timedelta(hours=48)))
        self.assertEqual(d.mode, "select")

    def test_a_map_47_hours_old_selects(self):
        d = decide(m(A), make_map(age=timedelta(hours=47)))
        self.assertEqual(d.mode, "select")

    def test_a_map_49_hours_old_runs_everything(self):
        d = decide(m(A), make_map(age=timedelta(hours=49)))
        self.assertEqual(d.mode, "run_all")
        self.assertEqual(d.reasons, ["map stale (49h)"])

    def test_staleness_reports_whole_hours_rounded_down(self):
        d = decide(m(A), make_map(age=timedelta(hours=48, minutes=30)))
        self.assertEqual(d.mode, "run_all")
        self.assertEqual(d.reasons, ["map stale (48h)"])

    def test_the_age_limit_is_a_parameter(self):
        old = make_map(age=timedelta(hours=49))
        self.assertEqual(decide(m(A), old, max_age_hours=100).mode, "select")
        young = make_map(age=timedelta(hours=2))
        stale = decide(m(A), young, max_age_hours=1)
        self.assertEqual(stale.mode, "run_all")
        self.assertEqual(stale.reasons, ["map stale (2h)"])

    def test_a_stale_map_beats_a_change_that_would_have_selected(self):
        # The age check comes first: even a docs-only change on a stale map is not trusted to skip.
        d = decide(m("docs/ci.md"), make_map(age=timedelta(hours=60)))
        self.assertEqual(d.mode, "run_all")
        self.assertEqual(d.reasons, ["map stale (60h)"])


class DecideSelectorErrorTests(unittest.TestCase):
    def test_a_malformed_change_entry_runs_everything_instead_of_raising(self):
        for name, changes in [
            ("a one-element entry", [("M",)]),
            ("an entry that is not a pair", [None]),
        ]:
            with self.subTest(name):
                d = ts().decide(changes, make_map(), NOW)
                self.assertEqual(d.mode, "run_all")
                self.assertEqual(d.reasons, ["selector error"])

    def test_a_change_entry_with_no_path_runs_everything(self):
        d = ts().decide([("M", None)], make_map(), NOW)
        self.assertEqual(d.mode, "run_all")

    def test_a_selector_error_with_no_map_has_zero_totals(self):
        d = ts().decide([("M",)], None, NOW)
        self.assertEqual(d.mode, "run_all")
        self.assertEqual(d.total_classes, 0)


# ---------------------------------------------------------------------------
# percent() and headline()
# ---------------------------------------------------------------------------

class PercentAndHeadlineTests(unittest.TestCase):
    def test_the_percentage_comes_from_tests_not_classes(self):
        # 4 of 8 classes, but only 25 of 179 tests: a class-based figure would read 50.0%.
        d = decide(m(A))
        self.assertAlmostEqual(ts().percent(d), 100.0 * 25 / 179)
        self.assertEqual(
            ts().headline(d),
            "Test selection (advisory): would run 4 of 8 classes (14.0% of tests); skipped 4.",
        )

    def test_a_heavy_class_moves_the_percentage_much_more_than_a_light_one(self):
        light = decide(m(A))
        heavy = decide(m("macOS/Nostromo/Big.swift"))
        self.assertEqual(
            ts().headline(heavy),
            "Test selection (advisory): would run 4 of 8 classes (64.2% of tests); skipped 4.",
        )
        self.assertGreater(ts().percent(heavy), ts().percent(light))
        # Both selected four classes; the percentages differ only because the tests do.
        self.assertEqual(len(light.selected), len(heavy.selected))

    def test_run_all_is_one_hundred_percent(self):
        d = decide(m("macOS/Nostromo/Z.swift"))
        self.assertEqual(ts().percent(d), 100.0)
        self.assertEqual(
            ts().headline(d),
            "Test selection (advisory): would run 8 of 8 classes (100.0% of tests); skipped 0.",
        )

    def test_run_all_without_a_map_is_still_one_hundred_percent(self):
        d = ts().decide(m(A), None, NOW)
        self.assertEqual(ts().percent(d), 100.0)
        self.assertEqual(
            ts().headline(d),
            "Test selection (advisory): would run 0 of 0 classes (100.0% of tests); skipped 0.",
        )

    def test_mac_gate_off_is_zero_percent(self):
        d = decide(m("docs/ci.md"))
        self.assertEqual(ts().percent(d), 0.0)
        self.assertEqual(
            ts().headline(d),
            "Test selection (advisory): would run 0 of 8 classes (0.0% of tests); skipped 8.",
        )

    def test_a_map_with_no_tests_does_not_divide_by_zero(self):
        specs = {"SelAlphaTests": ([A], 0, 0.0, 1), "SelBetaTests": ([B], 0, 0.0, 2)}
        d = decide(m(A), make_map(specs))
        self.assertEqual(d.mode, "select")
        self.assertEqual(ts().percent(d), 0.0)
        self.assertEqual(
            ts().headline(d),
            "Test selection (advisory): would run 1 of 2 classes (0.0% of tests); skipped 1.",
        )


# ---------------------------------------------------------------------------
# The always-run set
# ---------------------------------------------------------------------------

def declared_classes(text):
    pattern = mac_shards()._CLASS_DECL
    return {mt.group(1) for mt in (pattern.match(line) for line in text.splitlines()) if mt}


def derive_source_scanning_classes(root=TESTS_DIR):
    """Every class declared in a Mac test file that reads repo files (the scan `test_ci_changes` uses)."""
    import test_ci_changes as scan

    names = set()
    for dirpath, _dirnames, filenames in os.walk(str(root)):
        for filename in sorted(filenames):
            if not filename.endswith(".swift"):
                continue
            with open(os.path.join(dirpath, filename), encoding="utf-8", errors="replace") as handle:
                text = handle.read()
            if scan.find_repo_relative_reads(text) or scan.fixture_keys_read(text):
                names |= declared_classes(text)
    return names


def missing_from(constant, derived):
    return sorted(set(derived) - set(constant))


class AlwaysRunSetTests(unittest.TestCase):
    def test_the_always_run_set_is_the_guards_the_pinned_review_classes_and_the_source_scanners(self):
        mod = ts()
        guards = {"ZRealNostromoGuardShard1Tests", "ZRealNostromoGuardShard2Tests", "ZRealNostromoGuardShard3Tests"}
        self.assertIsInstance(mod.ALWAYS_RUN, frozenset)
        self.assertEqual(mod.ALWAYS_RUN, frozenset(guards) | mac_shards().PINNED_TO_LISTED_SHARDS | mod._SOURCE_SCANNING_CLASSES)

    def test_the_derivation_finds_the_source_scanners_that_exist_today(self):
        derived = derive_source_scanning_classes()
        self.assertGreater(len(derived), 10)
        self.assertIn(SCANNING, derived)

    def test_every_class_in_a_file_that_reads_repo_files_is_in_the_constant(self):
        missing = missing_from(ts()._SOURCE_SCANNING_CLASSES, derive_source_scanning_classes())
        self.assertEqual(
            missing,
            [],
            "Test classes in Swift files that read repo files, but not in "
            "scripts/test_selection.py _SOURCE_SCANNING_CLASSES (coverage cannot see a file read, so "
            "selection would skip them wrongly): " + ", ".join(missing),
        )

    def test_the_completeness_check_bites_when_a_derived_name_is_missing(self):
        derived = derive_source_scanning_classes()
        victim = sorted(derived)[0]
        shrunk = frozenset(ts()._SOURCE_SCANNING_CLASSES - {victim})
        self.assertEqual(missing_from(shrunk, derived), [victim])

    def test_the_completeness_check_bites_on_a_planted_source_scanning_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            planted = Path(tmp) / "PlantedTests.swift"
            planted.write_text(
                "import XCTest\n"
                "final class PlantedScanTests: XCTestCase {\n"
                "    func testReads() throws {\n"
                '        let url = URL(fileURLWithPath: "tests/fixtures/standup/x.json")\n'
                "        _ = try Data(contentsOf: url)\n"
                "    }\n"
                "}\n"
                "final class PlantedHelperTests: XCTestCase {}\n",
                encoding="utf-8",
            )
            found = derive_source_scanning_classes(Path(tmp))
        self.assertEqual(found, {"PlantedScanTests", "PlantedHelperTests"})
        self.assertEqual(missing_from(ts()._SOURCE_SCANNING_CLASSES, found), ["PlantedHelperTests", "PlantedScanTests"])

    def test_without_the_always_run_set_a_select_would_be_unsafe_so_it_is_not_empty(self):
        mod = ts()
        self.assertGreaterEqual(len(mod.ALWAYS_RUN), 11)
        self.assertTrue(mac_shards().PINNED_TO_LISTED_SHARDS <= mod.ALWAYS_RUN)


# ---------------------------------------------------------------------------
# advise (command line)
# ---------------------------------------------------------------------------

ADVICE_KEYS = {
    "schema",
    "pr",
    "head_sha",
    "merge_sha",
    "base_sha",
    "map_run_id",
    "map_commit",
    "map_age_hours",
    "mode",
    "reasons",
    "selected",
    "skipped",
    "total_classes",
    "selected_tests",
    "total_tests",
    "selected_seconds",
    "total_seconds",
}

ESCAPABLE = "|<>`*_[]"
UNESCAPED = re.compile(r"(?<!\\)[" + re.escape(ESCAPABLE) + "]")


def nul(*tokens):
    return b"".join(t.encode("utf-8") + b"\0" for t in tokens)


def name_status(*pairs):
    return nul(*[tok for pair in pairs for tok in pair])


def run_cli(argv, **kwargs):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            code = ts().main(argv, **kwargs)
        except SystemExit as exit_:
            code = exit_.code if isinstance(exit_.code, int) else 1
    return code, out.getvalue(), err.getvalue()


class AdviseTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.dir = Path(self._tmp.name)
        self.map_path = self.dir / "map" / "class-map.json"
        self.changes_path = self.dir / "changes.bin"
        self.out_path = self.dir / "advice" / "nested" / "advice.json"
        self.summary_path = self.dir / "summary.md"

    def write_map(self, obj=None, raw=None):
        self.map_path.parent.mkdir(parents=True, exist_ok=True)
        if raw is not None:
            self.map_path.write_bytes(raw)
        else:
            self.map_path.write_text(json.dumps(make_map() if obj is None else obj), encoding="utf-8")

    def advise(self, changes=None, pr="7", extra=(), preexisting_summary="# existing\n"):
        if changes is not None:
            self.changes_path.write_bytes(changes)
        self.summary_path.write_text(preexisting_summary, encoding="utf-8")
        argv = [
            "advise",
            "--map", str(self.map_path),
            "--changes", str(self.changes_path),
            "--out", str(self.out_path),
            "--summary", str(self.summary_path),
            "--head-sha", HEAD_SHA,
            "--merge-sha", MERGE_SHA,
            "--base-sha", BASE_SHA,
            "--map-run-id", "4242",
            "--now", iso(NOW),
        ]
        if pr is not None:
            argv += ["--pr", pr]
        argv += list(extra)
        code, out, err = run_cli(argv)
        advice = json.loads(self.out_path.read_text(encoding="utf-8")) if self.out_path.exists() else None
        summary = self.summary_path.read_text(encoding="utf-8")
        return code, out, err, advice, summary

    @staticmethod
    def new_lines(summary, preexisting="# existing\n"):
        """The non-blank lines `advise` appended (blank lines between markdown paragraphs are allowed)."""
        assert summary.startswith(preexisting), "advise must append to the summary, not replace it"
        return [line for line in summary[len(preexisting):].splitlines() if line.strip()]

    # -- a select ------------------------------------------------------------------------------

    def test_a_select_reports_the_headline_the_paths_and_the_map(self):
        self.write_map()
        code, out, _err, advice, summary = self.advise(name_status(("M", A)))
        self.assertEqual(code, 0)
        headline = "Test selection (advisory): would run 4 of 8 classes (14.0% of tests); skipped 4."
        self.assertIn(headline, out.splitlines())
        lines = self.new_lines(summary)
        self.assertEqual(len(lines), 3, lines)
        self.assertEqual(lines[0], headline)
        self.assertEqual(lines[1], "selected by: " + A)
        self.assertRegex(lines[2], r"^map: [0-9.]+h old, commit 0123456789ab, run 4242$")

    def test_a_select_writes_the_advice_with_exactly_the_documented_keys(self):
        self.write_map()
        code, _out, _err, advice, _summary = self.advise(name_status(("M", A)))
        self.assertEqual(code, 0)
        self.assertEqual(set(advice), ADVICE_KEYS)
        self.assertEqual(advice["schema"], 1)
        self.assertEqual(advice["pr"], 7)
        self.assertEqual((advice["head_sha"], advice["merge_sha"], advice["base_sha"]), (HEAD_SHA, MERGE_SHA, BASE_SHA))
        self.assertEqual(advice["map_run_id"], 4242)
        self.assertEqual(advice["map_commit"], COMMIT)
        self.assertAlmostEqual(advice["map_age_hours"], 2.0, delta=0.1)
        self.assertEqual(advice["mode"], "select")
        self.assertEqual(advice["reasons"], [A])
        self.assertEqual(advice["selected"], sorted(["SelAlphaTests", GUARD1, REVIEW, SCANNING]))
        self.assertEqual(advice["skipped"], ["SelBetaTests", "SelBigTests", "SelGammaTests", "SelOddFilesTests"])
        self.assertEqual((advice["total_classes"], advice["selected_tests"], advice["total_tests"]), (8, 25, TOTAL_TESTS))
        self.assertAlmostEqual(advice["selected_seconds"], 2.5)
        self.assertAlmostEqual(advice["total_seconds"], TOTAL_SECONDS)

    def test_the_advice_directory_is_created_and_pr_and_map_run_id_may_be_absent(self):
        self.write_map()
        code, _out, _err, advice, _summary = self.advise(
            name_status(("M", A)), pr=None, extra=["--map-run-id", ""]
        )
        # argparse keeps the last value: the empty --map-run-id wins over the earlier "4242".
        self.assertEqual(code, 0)
        self.assertIsNone(advice["pr"])
        self.assertIsNone(advice["map_run_id"])
        self.assertEqual(set(advice), ADVICE_KEYS)

    def test_more_than_ten_changed_paths_are_abbreviated(self):
        files = ["macOS/Nostromo/F%02d.swift" % i for i in range(1, 13)]
        specs = {"SelWideTests": (files, 12, 1.0, 1), "SelOtherTests": ([B], 3, 1.0, 2)}
        self.write_map(make_map(specs))
        code, _out, _err, _advice, summary = self.advise(name_status(*[("M", f) for f in files]))
        self.assertEqual(code, 0)
        lines = self.new_lines(summary)
        self.assertEqual(lines[1], "selected by: " + ", ".join(files[:10]) + " (+2 more)")

    def test_a_mac_gate_off_change_says_no_changed_path_reaches_the_mac_tests(self):
        self.write_map()
        code, _out, _err, advice, summary = self.advise(name_status(("M", "docs/ci.md")))
        self.assertEqual(code, 0)
        self.assertEqual(advice["mode"], "mac_gate_off")
        lines = self.new_lines(summary)
        self.assertEqual(lines[0], "Test selection (advisory): would run 0 of 8 classes (0.0% of tests); skipped 8.")
        self.assertEqual(lines[1], "mac gate off: no changed path reaches the Mac tests")

    # -- a run_all -----------------------------------------------------------------------------

    def test_a_run_all_names_its_reason(self):
        self.write_map()
        for changes, reason in [
            (name_status(("M", "macOS/Nostromo/Z.swift")), "unmapped: macOS/Nostromo/Z.swift"),
            (name_status(("A", "macOS/Nostromo/New.swift")), "new or deleted file: macOS/Nostromo/New.swift"),
            (name_status(("M", "Makefile")), "not a Mac app or test Swift file: Makefile"),
        ]:
            with self.subTest(reason):
                code, out, _err, advice, summary = self.advise(changes)
                self.assertEqual(code, 0)
                headline = "Test selection (advisory): would run 8 of 8 classes (100.0% of tests); skipped 0."
                self.assertIn(headline, out.splitlines())
                lines = self.new_lines(summary)
                self.assertEqual(lines[0], headline)
                self.assertEqual(lines[1], "run all: " + reason)
                self.assertEqual(advice["mode"], "run_all")
                self.assertIn(reason, advice["reasons"])
                self.assertEqual(advice["selected"], ALL_CLASSES)
                self.assertEqual(advice["skipped"], [])

    def test_a_missing_map_runs_everything(self):
        code, out, _err, advice, summary = self.advise(name_status(("M", A)))
        self.assertEqual(code, 0)
        self.assertIn("Test selection (advisory): would run 0 of 0 classes (100.0% of tests); skipped 0.", out.splitlines())
        lines = self.new_lines(summary)
        self.assertEqual(lines[1], "run all: no map")
        self.assertEqual(lines[2], "map: none")
        self.assertEqual(advice["mode"], "run_all")
        self.assertEqual(advice["reasons"], ["no map"])
        self.assertIsNone(advice["map_commit"])
        self.assertIsNone(advice["map_age_hours"])
        self.assertEqual(advice["total_classes"], 0)
        self.assertEqual(set(advice), ADVICE_KEYS)

    def test_a_failed_map_lookup_runs_everything_as_a_selector_error_even_without_a_map_file(self):
        self.assertFalse(self.map_path.exists())
        code, out, _err, advice, summary = self.advise(name_status(("M", A)), extra=["--map-lookup", "error"])
        self.assertEqual(code, 0)
        self.assertIn("Test selection (advisory): would run 0 of 0 classes (100.0% of tests); skipped 0.", out.splitlines())
        lines = self.new_lines(summary)
        self.assertEqual(lines[1], "run all: selector error")
        self.assertEqual(lines[2], "map: none")
        self.assertEqual(advice["mode"], "run_all")
        self.assertEqual(advice["reasons"], ["selector error"])
        self.assertEqual(set(advice), ADVICE_KEYS)

    def test_any_other_map_lookup_value_changes_nothing_a_missing_map_is_still_no_map(self):
        for value in ("found", "none", "", "ERROR", "errors", "whatever"):
            with self.subTest(repr(value)):
                code, _out, _err, advice, summary = self.advise(name_status(("M", A)), extra=["--map-lookup", value])
                self.assertEqual(code, 0)
                self.assertEqual(self.new_lines(summary)[1], "run all: no map")
                self.assertEqual(advice["reasons"], ["no map"])

    def test_without_a_map_lookup_option_a_missing_map_is_no_map(self):
        _code, _out, _err, advice, summary = self.advise(name_status(("M", A)))
        self.assertEqual(self.new_lines(summary)[1], "run all: no map")
        self.assertEqual(advice["reasons"], ["no map"])

    def test_a_map_that_was_downloaded_is_used_when_the_lookup_did_not_fail(self):
        self.write_map()
        for value in ("found", "none", ""):
            with self.subTest(repr(value)):
                _code, _out, _err, advice, _summary = self.advise(name_status(("M", A)), extra=["--map-lookup", value])
                self.assertEqual(advice["mode"], "select")

    def test_a_corrupt_map_runs_everything(self):
        for name, raw in [("not json", b"{not json"), ("binary", b"\xff\xfe\x00\x01"), ("empty", b""), ("a json list", b"[1, 2]")]:
            with self.subTest(name):
                self.write_map(raw=raw)
                code, _out, _err, advice, summary = self.advise(name_status(("M", A)))
                self.assertEqual(code, 0)
                self.assertEqual(advice["mode"], "run_all")
                self.assertEqual(advice["reasons"], ["map unreadable"])
                lines = self.new_lines(summary)
                self.assertEqual(lines[1], "run all: map unreadable")
                self.assertEqual(lines[2], "map: none")

    def test_a_missing_changes_file_runs_everything(self):
        self.write_map()
        self.summary_path.write_text("# existing\n", encoding="utf-8")
        self.assertFalse(self.changes_path.exists())
        code, _out, _err, advice, _summary = self.advise(changes=None)
        self.assertEqual(code, 0)
        self.assertEqual(advice["mode"], "run_all")
        self.assertEqual(advice["reasons"], ["no changed files"])

    def test_an_empty_changes_file_runs_everything(self):
        self.write_map()
        code, _out, _err, advice, _summary = self.advise(b"")
        self.assertEqual(code, 0)
        self.assertEqual(advice["mode"], "run_all")

    def test_a_garbage_changes_file_runs_everything_and_still_exits_zero(self):
        self.write_map()
        garbage = [
            ("an odd token count", b"M\0" + A.encode() + b"\0D\0"),
            ("a two-letter status", b"MM\0" + A.encode() + b"\0"),
            ("a lowercase status", b"m\0" + A.encode() + b"\0"),
            ("a numeric status", b"1\0" + A.encode() + b"\0"),
            ("a status with a similarity score", b"R100\0" + A.encode() + b"\0"),
            ("a path that is not UTF-8", b"M\0macOS/Nostromo/\xff\xfe.swift\0"),
        ]
        for name, raw in garbage:
            with self.subTest(name):
                code, out, _err, advice, summary = self.advise(raw)
                self.assertEqual(code, 0)
                self.assertEqual(advice["mode"], "run_all")
                self.assertEqual(advice["reasons"], ["selector error"])
                headline = "Test selection (advisory): would run %d of %d classes (100.0%% of tests); skipped %d." % (
                    len(advice["selected"]),
                    advice["total_classes"],
                    len(advice["skipped"]),
                )
                self.assertIn(headline, out.splitlines())
                lines = self.new_lines(summary)
                self.assertEqual(lines[0], headline)
                self.assertEqual(lines[1], "run all: selector error")

    def test_a_stale_map_runs_everything_and_says_how_old_it_is(self):
        self.write_map(make_map(age=timedelta(hours=60)))
        code, _out, _err, advice, summary = self.advise(name_status(("M", A)))
        self.assertEqual(code, 0)
        self.assertEqual(advice["mode"], "run_all")
        self.assertEqual(advice["reasons"], ["map stale (60h)"])
        self.assertEqual(self.new_lines(summary)[1], "run all: map stale (60h)")

    # -- markdown ------------------------------------------------------------------------------

    def test_markdown_characters_in_a_selected_path_are_escaped_in_the_summary(self):
        tricky = "macOS/Nostromo/a_b|c.swift"
        self.write_map(make_map({"SelTrickyTests": ([tricky], 3, 1.0, 1), "SelOtherTests": ([B], 3, 1.0, 2)}))
        code, _out, _err, advice, summary = self.advise(name_status(("M", tricky)))
        self.assertEqual(code, 0)
        self.assertEqual(advice["reasons"], [tricky], "the advice JSON keeps the real path")
        lines = self.new_lines(summary)
        self.assertEqual(lines[1], "selected by: macOS/Nostromo/a\\_b\\|c.swift")
        self.assertIsNone(UNESCAPED.search(summary[len("# existing\n"):]), summary)

    def test_markdown_characters_in_a_run_all_reason_are_escaped_in_the_summary(self):
        self.write_map()
        nasty = "macOS/Nostromo/<img src=x>`a`*b*[c]_d|e.swift"
        code, _out, _err, advice, summary = self.advise(name_status(("M", nasty)))
        self.assertEqual(code, 0)
        self.assertIn("unmapped: " + nasty, advice["reasons"])
        appended = summary[len("# existing\n"):]
        self.assertIsNone(UNESCAPED.search(appended), appended)
        for ch in ESCAPABLE:
            self.assertIn("\\" + ch, appended)

    def test_advise_appends_to_an_existing_summary(self):
        self.write_map()
        _code, _out, _err, _advice, summary = self.advise(name_status(("M", A)), preexisting_summary="line one\nline two\n")
        self.assertTrue(summary.startswith("line one\nline two\n"))
        self.assertIn("Test selection (advisory)", summary)

    def test_advise_creates_the_summary_when_it_does_not_exist(self):
        self.write_map()
        self.changes_path.write_bytes(name_status(("M", A)))
        fresh = self.dir / "fresh-summary.md"
        code, _out, _err = run_cli(
            [
                "advise", "--map", str(self.map_path), "--changes", str(self.changes_path),
                "--out", str(self.out_path), "--summary", str(fresh), "--now", iso(NOW),
            ]
        )
        self.assertEqual(code, 0)
        self.assertIn("Test selection (advisory)", fresh.read_text(encoding="utf-8"))


# ---------------------------------------------------------------------------
# find-map (fake API)
# ---------------------------------------------------------------------------

REPO = "o/r"


def found(run_id):
    """What `find-map` writes for a map run it found."""
    return "run_id=%s\nlookup=found\n" % run_id


NONE = "run_id=\nlookup=none\n"  # no qualifying run or artifact, or the workflow is not on main yet (HTTP 404)
ERROR = "run_id=\nlookup=error\n"  # the lookup itself failed


def http_error(code):
    return urllib.error.HTTPError("https://api.github.com/x", code, "status %d" % code, {}, None)


WORKFLOW_RUNS_PATH = "/repos/o/r/actions/workflows/test-class-map-nightly.yml/runs"


def wf_run(run_id, event="schedule", branch="main", repo=REPO):
    return {"id": run_id, "event": event, "head_branch": branch, "head_repository": {"full_name": repo}}


def artifact(name="mac-test-class-map", expired=False, aid=1):
    return {"id": aid, "name": name, "expired": expired}


class FakeMapApi:
    """Answers the two paths `find-map` is specified to call; records every path."""

    def __init__(self, runs, artifacts=None, boom_on=None, boom=None):
        self.runs = list(runs)
        self.artifacts = dict(artifacts or {})
        self.boom_on = boom_on
        self.boom = boom  # the exception the `boom_on` paths raise (default: a RuntimeError)
        self.paths = []

    def json(self, path):
        self.paths.append(path)
        if self.boom_on is not None and self.boom_on(path):
            raise self.boom if self.boom is not None else RuntimeError("API error")
        parts = urlsplit(path)
        if parts.path == WORKFLOW_RUNS_PATH:
            return {"workflow_runs": copy.deepcopy(self.runs)}
        found = re.fullmatch(r"/repos/o/r/actions/runs/(\d+)/artifacts", parts.path)
        if found:
            wanted = parse_qs(parts.query).get("name", [None])[0]
            listed = self.artifacts.get(int(found.group(1)), [])
            return {"artifacts": [a for a in copy.deepcopy(listed) if wanted is None or a["name"] == wanted]}
        raise AssertionError("unexpected API call: " + path)

    def artifact_run_ids(self):
        return [int(re.search(r"/runs/(\d+)/artifacts", p).group(1)) for p in self.paths if "/artifacts" in p]


class FindMapTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.output = Path(self._tmp.name) / "github_output"

    def find(self, api, preexisting=""):
        self.output.write_text(preexisting, encoding="utf-8")
        code, _out, _err = run_cli(["find-map", "--repo", REPO, "--output", str(self.output)], api=api)
        return code, self.output.read_text(encoding="utf-8")

    def test_the_newest_run_with_a_live_artifact_wins(self):
        api = FakeMapApi(
            [wf_run(10), wf_run(30), wf_run(20)],
            {10: [artifact()], 20: [artifact()], 30: [artifact()]},
        )
        code, text = self.find(api)
        self.assertEqual(code, 0)
        self.assertEqual(text, found(30))

    def test_the_output_has_exactly_the_run_id_line_then_the_lookup_line(self):
        api = FakeMapApi([wf_run(10)], {10: [artifact()]})
        self.assertEqual(self.find(api)[1].splitlines(), ["run_id=10", "lookup=found"])

    def test_the_run_listing_asks_for_completed_main_runs(self):
        api = FakeMapApi([wf_run(10)], {10: [artifact()]})
        self.find(api)
        first = urlsplit(api.paths[0])
        self.assertEqual(first.path, WORKFLOW_RUNS_PATH)
        query = parse_qs(first.query)
        self.assertEqual(query.get("branch"), ["main"])
        self.assertEqual(query.get("status"), ["completed"])
        artifacts_query = parse_qs(urlsplit(api.paths[1]).query)
        self.assertEqual(artifacts_query.get("name"), ["mac-test-class-map"])

    def test_a_manual_dispatch_run_counts(self):
        api = FakeMapApi([wf_run(10, event="workflow_dispatch")], {10: [artifact()]})
        self.assertEqual(self.find(api)[1], found(10))

    def test_runs_of_other_events_are_ignored_and_never_asked_about(self):
        api = FakeMapApi(
            [wf_run(50, event="pull_request"), wf_run(40, event="push"), wf_run(10)],
            {50: [artifact()], 40: [artifact()], 10: [artifact()]},
        )
        self.assertEqual(self.find(api)[1], found(10))
        self.assertNotIn(50, api.artifact_run_ids())
        self.assertNotIn(40, api.artifact_run_ids())

    def test_runs_of_other_branches_are_ignored(self):
        api = FakeMapApi(
            [wf_run(50, event="workflow_dispatch", branch="feature/x"), wf_run(10)],
            {50: [artifact()], 10: [artifact()]},
        )
        self.assertEqual(self.find(api)[1], found(10))
        self.assertNotIn(50, api.artifact_run_ids())

    def test_runs_from_a_fork_are_ignored(self):
        api = FakeMapApi(
            [wf_run(50, repo="someone/r"), wf_run(10)],
            {50: [artifact()], 10: [artifact()]},
        )
        self.assertEqual(self.find(api)[1], found(10))
        self.assertNotIn(50, api.artifact_run_ids())

    def test_an_expired_artifact_falls_back_to_the_next_run(self):
        api = FakeMapApi([wf_run(30), wf_run(20)], {30: [artifact(expired=True)], 20: [artifact()]})
        self.assertEqual(self.find(api)[1], found(20))

    def test_an_artifact_with_another_name_does_not_count(self):
        api = FakeMapApi([wf_run(30), wf_run(20)], {30: [artifact(name="test-class-map-log-shard-1")], 20: [artifact()]})
        self.assertEqual(self.find(api)[1], found(20))

    def test_no_usable_run_reports_an_empty_run_id_and_a_none_lookup(self):
        api = FakeMapApi([wf_run(30, event="push"), wf_run(20, branch="x")], {})
        code, text = self.find(api)
        self.assertEqual(code, 0)
        self.assertEqual(text, NONE)

    def test_runs_whose_artifacts_are_all_expired_report_none(self):
        api = FakeMapApi([wf_run(30), wf_run(20)], {30: [artifact(expired=True)], 20: [artifact(expired=True)]})
        self.assertEqual(self.find(api), (0, NONE))

    def test_no_runs_at_all_reports_none(self):
        code, text = self.find(FakeMapApi([]))
        self.assertEqual((code, text), (0, NONE))

    def test_a_workflow_that_does_not_exist_on_main_yet_is_none_not_an_error(self):
        api = FakeMapApi([wf_run(10)], {10: [artifact()]}, boom_on=lambda p: "/workflows/" in p, boom=http_error(404))
        self.assertEqual(self.find(api), (0, NONE))

    def test_an_http_404_on_the_artifact_listing_is_none_too(self):
        api = FakeMapApi([wf_run(10)], {10: [artifact()]}, boom_on=lambda p: "/artifacts" in p, boom=http_error(404))
        self.assertEqual(self.find(api), (0, NONE))

    def test_an_api_error_reports_an_empty_run_id_an_error_lookup_and_exits_zero(self):
        api = FakeMapApi([wf_run(10)], {10: [artifact()]}, boom_on=lambda p: "/workflows/" in p)
        code, text = self.find(api)
        self.assertEqual((code, text), (0, ERROR))

    def test_an_api_error_on_the_artifact_listing_is_an_error_lookup_and_exits_zero(self):
        api = FakeMapApi([wf_run(10)], {10: [artifact()]}, boom_on=lambda p: "/artifacts" in p)
        code, text = self.find(api)
        self.assertEqual((code, text), (0, ERROR))

    def test_every_failure_other_than_a_404_is_an_error_lookup(self):
        failures = [
            ("HTTP 500", http_error(500)),
            ("HTTP 502", http_error(502)),
            ("HTTP 403 (rate limited)", http_error(403)),
            ("HTTP 401", http_error(401)),
            ("HTTP 422", http_error(422)),
            ("a network error", urllib.error.URLError("unreachable")),
            ("a timeout", TimeoutError("timed out")),
            ("an unparseable body", ValueError("not JSON")),
            ("an oversized body", ValueError("response over 1 bytes")),
        ]
        for name, boom in failures:
            for where in ("/workflows/", "/artifacts"):
                with self.subTest("%s on %s" % (name, where)):
                    api = FakeMapApi([wf_run(10)], {10: [artifact()]}, boom_on=lambda p, w=where: w in p, boom=boom)
                    self.assertEqual(self.find(api), (0, ERROR))

    def test_a_missing_token_is_an_error_lookup_and_exits_zero(self):
        self.output.write_text("", encoding="utf-8")
        with mock.patch.dict(os.environ):
            os.environ.pop("GITHUB_TOKEN", None)
            code, _out, _err = run_cli(["find-map", "--repo", REPO, "--output", str(self.output)])
        self.assertEqual(code, 0)
        self.assertEqual(self.output.read_text(encoding="utf-8"), ERROR)

    def test_the_output_file_is_appended_to_not_replaced(self):
        api = FakeMapApi([wf_run(10)], {10: [artifact()]})
        code, text = self.find(api, preexisting="other=1\n")
        self.assertEqual(code, 0)
        self.assertEqual(text, "other=1\n" + found(10))

    def test_the_output_file_is_appended_to_for_a_failed_lookup_too(self):
        api = FakeMapApi([wf_run(10)], {10: [artifact()]}, boom_on=lambda p: True)
        code, text = self.find(api, preexisting="other=1\n")
        self.assertEqual((code, text), (0, "other=1\n" + ERROR))


if __name__ == "__main__":
    unittest.main()
