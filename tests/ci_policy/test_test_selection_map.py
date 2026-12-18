"""Turning per-class coverage profiles into the class map (`scripts/test_selection_map.py`).

Two commands, both tested with a fake command runner (`run(cmd) -> stdout`) so no Xcode tool runs:

  * `shard`: for each `<Class>.profraw` the Mac test recorder wrote, merge it and export llvm-cov's
    per-file summary, keep the files the class actually executed (covered lines or regions, inside
    the repo, outside the build directory), and write `{class: {files, tests, seconds}}` with the
    test counts and durations read from the shard's test log.
  * `merge`: combine the three shard files into the map the advisory reads. It is the publication
    gate: a map that cannot be trusted is not written at all (no output file), because a half map
    would let the selector skip tests it should run. It is also deterministic (same input, same
    bytes).

The suite never skips (`python-tooling-linux` fails on any reported skip). Stdlib only.

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_test_selection_map.py' -v
"""

import contextlib
import importlib
import io
import json
import os
import re
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = str(ROOT / "scripts")


def tsm():
    """The module under test, imported lazily so a missing implementation fails each test, not collection."""
    if SCRIPTS not in sys.path:
        sys.path.insert(0, SCRIPTS)
    return importlib.import_module("test_selection_map")


def run_main(argv, run):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            code = tsm().main(argv, run=run)
        except SystemExit as exit_:
            code = exit_.code if isinstance(exit_.code, int) else 1
    return code, out.getvalue(), err.getvalue()


# ---------------------------------------------------------------------------
# parse_class_test_counts
# ---------------------------------------------------------------------------

LOG = """\
Test Suite 'All tests' started at 2026-12-17 08:00:00.000.
Test Suite 'NostromoTests.xctest' started at 2026-12-17 08:00:00.001.
Test Suite 'FooTests' started at 2026-12-17 08:00:00.002.
Test Case '-[NostromoTests.FooTests testOne]' started.
Test Case '-[NostromoTests.FooTests testOne]' passed (0.001 seconds).
Test Case '-[NostromoTests.FooTests testTwo]' started.
Test Case '-[NostromoTests.FooTests testTwo]' failed (0.002 seconds).
Test Case '-[NostromoTests.FooTests testThree]' skipped (0.000 seconds).
Test Suite 'FooTests' failed at 2026-12-17 08:00:03.000.
\t Executed 3 tests, with 1 failures (0 unexpected) in 1.250 (1.260) seconds
Test Suite 'BarTests' started at 2026-12-17 08:00:03.001.
Test Case '-[NostromoTests.BarTests testA]' started.
Test Case '-[NostromoTests.BarTests testA]' passed (0.100 seconds).
Test Case '-[NostromoTests.BarTests testB]' passed (0.200 seconds).
Test Suite 'BarTests' passed at 2026-12-17 08:00:04.000.
\t Executed 2 tests, with 0 failures (0 unexpected) in 0.500 (0.510) seconds
Test Case '-[NostromoTests.OnlyCaseTests testZ]' passed (0.010 seconds).
Test Suite 'SuiteOnlyTests' passed at 2026-12-17 08:00:05.000.
\t Executed 0 tests, with 0 failures (0 unexpected) in 0.000 (0.001) seconds
Test Suite 'NostromoTests.xctest' failed at 2026-12-17 08:00:06.000.
\t Executed 6 tests, with 1 failures (0 unexpected) in 1.800 (1.810) seconds
Test Suite 'All tests' failed at 2026-12-17 08:00:06.001.
\t Executed 6 tests, with 1 failures (0 unexpected) in 1.800 (1.810) seconds
"""


class ParseCountsTests(unittest.TestCase):
    def test_counts_passed_failed_and_skipped_cases_per_class(self):
        counts = tsm().parse_class_test_counts(LOG)
        self.assertEqual(counts["FooTests"], 3)
        self.assertEqual(counts["BarTests"], 2)
        self.assertEqual(counts["OnlyCaseTests"], 1)

    def test_started_lines_and_suite_lines_are_not_counted(self):
        counts = tsm().parse_class_test_counts(LOG)
        self.assertNotIn("SuiteOnlyTests", counts)
        self.assertEqual(set(counts), {"FooTests", "BarTests", "OnlyCaseTests"})

    def test_a_log_with_no_cases_counts_nothing(self):
        self.assertEqual(tsm().parse_class_test_counts(""), {})
        self.assertEqual(tsm().parse_class_test_counts("build output\nwarning: x\n"), {})


# ---------------------------------------------------------------------------
# shard
# ---------------------------------------------------------------------------

def cov(path, lines=0, regions=0):
    return {
        "filename": path,
        "summary": {
            "lines": {"count": 10, "covered": lines},
            "regions": {"count": 5, "covered": regions},
            "functions": {"count": 2, "covered": 0},
        },
    }


def export_json(*files):
    return json.dumps(
        {"data": [{"files": list(files), "totals": {}}], "type": "llvm.coverage.json.export", "version": "2.0.1"}
    )


class FakeRun:
    """Stands in for `run(cmd) -> stdout`: creates the profdata a real merge would, serves exports by class."""

    def __init__(self, exports, fail_on=()):
        self.exports = dict(exports)
        self.fail_on = set(fail_on)
        self.calls = []
        self.class_by_profdata = {}
        self.profdata_files = []

    def __call__(self, cmd):
        cmd = list(cmd)
        self.calls.append(cmd)
        if cmd[:3] == ["xcrun", "llvm-profdata", "merge"]:
            profraw = cmd[cmd.index("-sparse") + 1]
            profdata = cmd[cmd.index("-o") + 1]
            cls = os.path.basename(profraw)[: -len(".profraw")]
            if cls in self.fail_on:
                raise RuntimeError("profdata merge failed for " + cls)
            self.class_by_profdata[profdata] = cls
            with open(profdata, "wb") as handle:
                handle.write(b"profdata")
            self.profdata_files.append(profdata)
            return ""
        if cmd[:3] == ["xcrun", "llvm-cov", "export"]:
            profdata = cmd[cmd.index("-instr-profile") + 1]
            cls = self.class_by_profdata[profdata]
            if cls in self.fail_on or cls not in self.exports:
                raise RuntimeError("llvm-cov export failed for " + cls)
            return self.exports[cls]
        raise AssertionError("unexpected command: %r" % (cmd,))

    def classes_touched(self):
        return {os.path.basename(c[c.index("-sparse") + 1])[:-8] for c in self.calls if "-sparse" in c}


class ShardTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        base = Path(self._tmp.name)
        self.repo = base / "repo"
        self.build = self.repo / "macOS" / "build"
        self.profraw = base / "profraw"
        self.out = base / "out" / "shard-2.json"
        self.log = base / "mac-test-full.log"
        binary_dir = self.build / "Build" / "Products" / "Debug" / "NostromoTests.xctest" / "Contents" / "MacOS"
        binary_dir.mkdir(parents=True)
        self.binary = binary_dir / "NostromoTests"
        self.binary.write_bytes(b"\x00")
        self.profraw.mkdir()
        self.log.write_text(LOG, encoding="utf-8")
        self.real_repo = os.path.realpath(str(self.repo))
        self.real_build = os.path.realpath(str(self.build))
        self.sibling = self.real_repo + "-sibling"

    def r(self, rel):
        return os.path.join(self.real_repo, rel)

    def touch_profraw(self, *names):
        for name in names:
            (self.profraw / (name + ".profraw")).write_bytes(b"raw")

    def default_exports(self):
        return {
            "FooTests": export_json(
                cov(self.r("macOS/Nostromo/B.swift"), lines=4),
                cov(self.r("macOS/Nostromo/A.swift"), lines=3),
                cov(self.r("macOS/Nostromo/Untouched.swift"), lines=0, regions=0),
                cov(self.r("Shared/NostromoKit/Sources/K.swift"), lines=0, regions=2),
                cov("/Applications/Xcode.app/Contents/Developer/Platforms/MacOSX.platform/Developer/XCTest.swift", lines=9),
                cov(os.path.join(self.real_build, "SourcePackages", "checkouts", "pkg", "Sources", "P.swift"), lines=8),
                cov(self.sibling + "/Elsewhere.swift", lines=7),
            ),
            "BarTests": export_json(cov(self.r("macOS/Nostromo/Untouched.swift"), lines=0)),
            "OnlyCaseTests": export_json(cov(self.r("macOS/NostromoTests/OnlyCaseTests.swift"), regions=1)),
            "GhostTests": export_json(cov(self.r("macOS/Nostromo/Ghost.swift"), lines=1)),
        }

    def shard(self, fake, extra=()):
        argv = [
            "shard", "--shard", "2",
            "--profraw-dir", str(self.profraw), "--build-dir", str(self.build),
            "--log", str(self.log), "--repo-root", str(self.repo), "--out", str(self.out),
        ] + list(extra)
        code, out, err = run_main(argv, fake)
        data = json.loads(self.out.read_text(encoding="utf-8")) if self.out.exists() else None
        return code, err, data

    # -- file filtering ------------------------------------------------------------------------

    def test_only_files_the_class_executed_inside_the_repo_and_outside_the_build_are_kept(self):
        self.touch_profraw("FooTests")
        fake = FakeRun(self.default_exports())
        code, _err, data = self.shard(fake)
        self.assertEqual(code, 0)
        self.assertEqual(
            data["classes"]["FooTests"]["files"],
            ["Shared/NostromoKit/Sources/K.swift", "macOS/Nostromo/A.swift", "macOS/Nostromo/B.swift"],
        )

    def test_a_file_with_only_covered_regions_counts_as_executed(self):
        self.touch_profraw("OnlyCaseTests")
        _code, _err, data = self.shard(FakeRun(self.default_exports()))
        self.assertEqual(data["classes"]["OnlyCaseTests"]["files"], ["macOS/NostromoTests/OnlyCaseTests.swift"])

    def test_a_file_with_no_covered_lines_or_regions_is_not_kept(self):
        self.touch_profraw("FooTests", "BarTests")
        _code, _err, data = self.shard(FakeRun(self.default_exports()))
        for name in ("FooTests", "BarTests"):
            self.assertNotIn("macOS/Nostromo/Untouched.swift", data["classes"][name]["files"])

    def test_a_class_that_executed_no_repo_file_is_kept_with_an_empty_file_list(self):
        self.touch_profraw("BarTests")
        _code, _err, data = self.shard(FakeRun(self.default_exports()))
        self.assertEqual(data["classes"]["BarTests"]["files"], [])

    def test_paths_outside_the_repo_and_under_the_build_directory_are_dropped(self):
        self.touch_profraw("FooTests")
        _code, _err, data = self.shard(FakeRun(self.default_exports()))
        for path in data["classes"]["FooTests"]["files"]:
            self.assertFalse(os.path.isabs(path), path)
            self.assertFalse(path.startswith("macOS/build"), path)
            self.assertNotIn("Xcode.app", path)
            self.assertNotIn("sibling", path)

    # -- the commands and the profile files ----------------------------------------------------

    def test_each_profile_is_merged_sparse_and_exported_as_a_summary_against_the_test_binary(self):
        self.touch_profraw("FooTests")
        fake = FakeRun(self.default_exports())
        self.shard(fake)
        merge = [c for c in fake.calls if c[:3] == ["xcrun", "llvm-profdata", "merge"]]
        export = [c for c in fake.calls if c[:3] == ["xcrun", "llvm-cov", "export"]]
        self.assertEqual(len(merge), 1)
        self.assertEqual(len(export), 1)
        self.assertIn("-sparse", merge[0])
        self.assertTrue(merge[0][merge[0].index("-sparse") + 1].endswith("FooTests.profraw"))
        self.assertIn("-summary-only", export[0])
        self.assertIn("-instr-profile", export[0])
        binaries = [a for a in export[0] if a.endswith("NostromoTests.xctest/Contents/MacOS/NostromoTests")]
        self.assertEqual(len(binaries), 1)
        self.assertTrue(os.path.samefile(binaries[0], str(self.binary)))

    def test_every_processed_profile_and_merged_profdata_is_deleted(self):
        self.touch_profraw("FooTests", "BarTests", "OnlyCaseTests")
        fake = FakeRun(self.default_exports())
        code, _err, _data = self.shard(fake)
        self.assertEqual(code, 0)
        self.assertEqual(sorted(p.name for p in self.profraw.glob("*.profraw")), [])
        self.assertEqual(len(fake.profdata_files), 3)
        for profdata in fake.profdata_files:
            self.assertFalse(os.path.exists(profdata), profdata)

    def test_a_tail_profile_is_ignored(self):
        self.touch_profraw("FooTests", "_tail")
        fake = FakeRun(self.default_exports())
        _code, _err, data = self.shard(fake)
        self.assertEqual(fake.classes_touched(), {"FooTests"})
        self.assertEqual(set(data["classes"]), {"FooTests"})
        self.assertFalse(any("_tail" in " ".join(c) for c in fake.calls))

    def test_a_profile_whose_name_is_not_a_class_identifier_is_rejected_without_running_anything_for_it(self):
        self.touch_profraw("FooTests", "Bad Name", "Evil;touch x", "1Leading", "Dotted.Name", "$(id)")
        fake = FakeRun(self.default_exports())
        code, err, data = self.shard(fake)
        self.assertEqual(code, 0)
        self.assertEqual(fake.classes_touched(), {"FooTests"})
        self.assertEqual(set(data["classes"]), {"FooTests"})
        joined = "\n".join(" ".join(c) for c in fake.calls)
        for hostile in ("Bad Name", "Evil", "1Leading", "Dotted", "$(id)"):
            self.assertNotIn(hostile, joined)
        self.assertTrue(err.strip(), "a rejected profile is reported on stderr")

    def test_a_class_whose_commands_fail_is_left_out_and_the_rest_are_kept(self):
        self.touch_profraw("FooTests", "BrokenTests", "BarTests")
        exports = self.default_exports()
        exports["BrokenTests"] = export_json(cov(self.r("macOS/Nostromo/Broken.swift"), lines=1))
        fake = FakeRun(exports, fail_on={"BrokenTests"})
        code, err, data = self.shard(fake)
        self.assertEqual(code, 0)
        self.assertEqual(set(data["classes"]), {"FooTests", "BarTests"})
        self.assertTrue(err.strip(), "a failed class is reported on stderr")

    def test_a_class_whose_export_fails_after_a_good_merge_is_left_out(self):
        self.touch_profraw("FooTests", "NoExportTests")
        fake = FakeRun(self.default_exports())  # no export registered for NoExportTests -> raises
        code, _err, data = self.shard(fake)
        self.assertEqual(code, 0)
        self.assertEqual(set(data["classes"]), {"FooTests"})

    # -- the output ----------------------------------------------------------------------------

    def test_the_output_has_the_documented_shape_and_reads_counts_and_seconds_from_the_log(self):
        self.touch_profraw("FooTests", "BarTests", "GhostTests")
        code, _err, data = self.shard(FakeRun(self.default_exports()))
        self.assertEqual(code, 0)
        self.assertEqual(set(data), {"schema", "shard", "classes", "ran_classes"})
        self.assertEqual(data["schema"], 1)
        self.assertEqual(data["shard"], 2)
        foo = data["classes"]["FooTests"]
        self.assertEqual(set(foo), {"files", "tests", "seconds"})
        self.assertEqual(foo["tests"], 3)
        self.assertAlmostEqual(foo["seconds"], 1.26)
        bar = data["classes"]["BarTests"]
        self.assertEqual(bar["tests"], 2)
        self.assertAlmostEqual(bar["seconds"], 0.51)

    def test_a_class_that_is_not_in_the_log_gets_zero_tests_and_zero_seconds(self):
        self.touch_profraw("GhostTests")
        _code, _err, data = self.shard(FakeRun(self.default_exports()))
        ghost = data["classes"]["GhostTests"]
        self.assertEqual(ghost["tests"], 0)
        self.assertEqual(ghost["seconds"], 0.0)
        self.assertEqual(ghost["files"], ["macOS/Nostromo/Ghost.swift"])

    def test_ran_classes_lists_every_class_the_log_shows_running_sorted_without_the_roll_ups(self):
        self.touch_profraw("FooTests")
        _code, _err, data = self.shard(FakeRun(self.default_exports()))
        self.assertEqual(data["ran_classes"], ["BarTests", "FooTests", "OnlyCaseTests", "SuiteOnlyTests"])

    def test_the_output_is_the_same_with_parallel_jobs(self):
        self.touch_profraw("FooTests", "BarTests", "OnlyCaseTests", "GhostTests")
        code1, _e1, serial = self.shard(FakeRun(self.default_exports()))
        self.touch_profraw("FooTests", "BarTests", "OnlyCaseTests", "GhostTests")
        code2, _e2, parallel = self.shard(FakeRun(self.default_exports()), extra=["--jobs", "3"])
        self.assertEqual((code1, code2), (0, 0))
        self.assertEqual(serial, parallel)

    def test_the_file_lists_are_sorted(self):
        self.touch_profraw("FooTests")
        _code, _err, data = self.shard(FakeRun(self.default_exports()))
        files = data["classes"]["FooTests"]["files"]
        self.assertEqual(files, sorted(files))

    def test_an_empty_profile_directory_writes_an_empty_class_map(self):
        code, _err, data = self.shard(FakeRun({}))
        self.assertEqual(code, 0)
        self.assertEqual(data["classes"], {})
        self.assertEqual(data["ran_classes"], ["BarTests", "FooTests", "OnlyCaseTests", "SuiteOnlyTests"])


# ---------------------------------------------------------------------------
# merge
# ---------------------------------------------------------------------------

NOW_ISO = "2026-12-17T12:00:00Z"
COMMIT = "0123456789abcdef0123456789abcdef01234567"
KIT = "Shared/NostromoKit/Sources/K.swift"
KIT2 = "Shared/NostromoKit/Sources/Sub/L.swift"
APP_A = "macOS/Nostromo/A.swift"
APP_B = "macOS/Nostromo/B.swift"
APP_C = "macOS/Nostromo/C.swift"
TEST_FILE = "macOS/NostromoTests/ATests.swift"

# shard -> {class: (files, tests, seconds)}; nine classes in all.
SHARDS = {
    1: {"ATests": ([APP_A, TEST_FILE, KIT], 4, 1.5), "ZRealNostromoGuardShard1Tests": ([APP_C], 1, 0.25)},
    2: {"BTests": ([APP_B, KIT2], 6, 2.0), "EmptyTests": ([], 2, 0.5), "MidTests": ([APP_A], 3, 0.75)},
    3: {
        "CTests": ([APP_C], 5, 1.0),
        "DTests": ([KIT, APP_B], 7, 3.0),
        "ETests": ([APP_A], 2, 0.5),
        "FTests": ([APP_A, APP_B, APP_C], 1, 0.1),
    },
}

# What git says is tracked under macOS/Nostromo and Shared (NUL separated).
TRACKED = [
    APP_A,
    APP_B,
    APP_C,
    "macOS/Nostromo/Uncovered.swift",
    "macOS/Nostromo/Assets.xcassets/Contents.json",
    "macOS/Nostromo/Info.plist",
    KIT,
    KIT2,
    "Shared/NostromoKit/Sources/Unc.swift",
    "Shared/NostromoKit/Tests/KTests.swift",
    "Shared/NostromoKit/Package.swift",
    "Shared/Other/Sources/O.swift",
]
EXPECTED_UNCOVERED = [
    "Shared/NostromoKit/Sources/Unc.swift",
    "Shared/Other/Sources/O.swift",
    "macOS/Nostromo/Uncovered.swift",
]


def shard_doc(number, classes, extra_ran=(), schema=1):
    return {
        "schema": schema,
        "shard": number,
        "classes": {
            name: {"files": sorted(files), "tests": tests, "seconds": seconds}
            for name, (files, tests, seconds) in classes.items()
        },
        "ran_classes": sorted(list(classes) + list(extra_ran)),
    }


class FakeGit:
    def __init__(self, tracked=TRACKED):
        self.tracked = list(tracked)
        self.calls = []

    def __call__(self, cmd):
        self.calls.append(list(cmd))
        if list(cmd[:1]) == ["git"]:
            return "".join(p + "\0" for p in self.tracked)
        raise AssertionError("unexpected command: %r" % (cmd,))


class MergeTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.base = Path(self._tmp.name)
        self.shards = self.base / "shards"
        self.out = self.base / "map" / "class-map.json"
        self.summary = self.base / "summary.md"

    def write_shards(self, directory=None, docs=None, reverse=False):
        directory = Path(directory or self.shards)
        docs = docs if docs is not None else {n: shard_doc(n, c) for n, c in SHARDS.items()}
        order = sorted(docs, reverse=reverse)
        for number in order:
            if docs[number] is None:
                continue
            target = directory / ("test-class-map-shard-%d" % number)
            target.mkdir(parents=True, exist_ok=True)
            text = json.dumps(docs[number], indent=None if reverse else 2, sort_keys=not reverse)
            (target / ("shard-%d.json" % number)).write_text(text, encoding="utf-8")
        return directory

    def merge(self, git=None, directory=None, out=None, extra=(), tests_passed="success", now=NOW_ISO):
        git = git or FakeGit()
        argv = [
            "merge", "--in", str(directory or self.shards), "--out", str(out or self.out),
            "--commit", COMMIT, "--run-id", "9001", "--tests-passed", tests_passed,
            "--repo-root", str(self.base / "repo"),
        ]
        if now is not None:
            argv += ["--now", now]
        argv += list(extra)
        code, _out, err = run_main(argv, git)
        return code, err, git

    def merged(self, **kw):
        code, err, _git = self.merge(**kw)
        self.assertEqual(code, 0, err)
        return json.loads(self.out.read_text(encoding="utf-8"))

    def assert_refused(self, **kw):
        code, err, _git = self.merge(**kw)
        self.assertEqual(code, 1, err)
        self.assertFalse(self.out.exists(), "a refused merge must not leave a map behind")

    # -- the good path -------------------------------------------------------------------------

    def test_a_good_merge_has_the_documented_shape(self):
        self.write_shards()
        data = self.merged()
        self.assertEqual(
            set(data),
            {"schema", "commit", "run_id", "generated_at", "full_suite_passed", "files", "classes", "empty_classes", "uncovered_files"},
        )
        self.assertEqual(data["schema"], 1)
        self.assertEqual(data["commit"], COMMIT)
        self.assertIs(type(data["run_id"]), int)
        self.assertEqual(data["run_id"], 9001)
        self.assertEqual(data["generated_at"], NOW_ISO)
        self.assertIs(data["full_suite_passed"], True)

    def test_files_are_the_sorted_union_and_classes_point_at_them_by_sorted_index(self):
        self.write_shards()
        data = self.merged()
        union = sorted({f for classes in SHARDS.values() for files, _t, _s in classes.values() for f in files})
        self.assertEqual(data["files"], union)
        self.assertEqual(sorted(data["classes"]), sorted(c for classes in SHARDS.values() for c in classes))
        for number, classes in SHARDS.items():
            for name, (files, tests, seconds) in classes.items():
                entry = data["classes"][name]
                self.assertEqual(entry["files"], sorted(entry["files"]))
                self.assertEqual([data["files"][i] for i in entry["files"]], sorted(files), name)
                self.assertEqual(entry["tests"], tests)
                self.assertAlmostEqual(entry["seconds"], seconds)
                self.assertEqual(entry["shard"], number)

    def test_a_class_with_no_files_is_kept_and_listed_as_empty(self):
        self.write_shards()
        data = self.merged()
        self.assertEqual(data["classes"]["EmptyTests"]["files"], [])
        self.assertEqual(data["empty_classes"], ["EmptyTests"])

    def test_uncovered_files_are_the_tracked_app_and_package_sources_no_class_executed(self):
        self.write_shards()
        data = self.merged()
        self.assertEqual(data["uncovered_files"], EXPECTED_UNCOVERED)

    def test_the_tracked_files_come_from_git_ls_files_in_the_repo_root(self):
        self.write_shards()
        _code, _err, git = self.merge()
        self.assertEqual(
            git.calls,
            [["git", "-C", str(self.base / "repo"), "ls-files", "-z", "--", "macOS/Nostromo", "Shared"]],
        )

    def test_full_suite_passed_follows_the_tests_result(self):
        self.write_shards()
        for result, expected in [("success", True), ("failure", False), ("cancelled", False), ("skipped", False), ("", False)]:
            with self.subTest(result):
                self.assertIs(self.merged(tests_passed=result)["full_suite_passed"], expected)

    def test_a_failed_test_run_still_publishes_a_map(self):
        self.write_shards()
        code, _err, _git = self.merge(tests_passed="failure")
        self.assertEqual(code, 0)
        self.assertTrue(self.out.exists())

    def test_generated_at_defaults_to_the_current_utc_time_in_the_documented_format(self):
        self.write_shards()
        data = self.merged(now=None)
        self.assertRegex(data["generated_at"], r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")

    def test_the_output_is_byte_identical_for_the_same_input(self):
        self.write_shards()
        self.merge()
        first = self.out.read_bytes()
        second_out = self.base / "second" / "class-map.json"
        code, _err, _git = self.merge(out=second_out)
        self.assertEqual(code, 0)
        self.assertEqual(first, second_out.read_bytes())

    def test_the_output_does_not_depend_on_the_order_or_key_order_of_the_inputs(self):
        self.write_shards()
        self.merge()
        first = self.out.read_bytes()
        other = self.base / "other-shards"
        self.write_shards(directory=other, reverse=True)
        second_out = self.base / "second" / "class-map.json"
        code, _err, _git = self.merge(directory=other, out=second_out)
        self.assertEqual(code, 0)
        self.assertEqual(first, second_out.read_bytes())

    def test_the_summary_is_appended_to_not_replaced(self):
        self.write_shards()
        self.summary.write_text("earlier step output\n", encoding="utf-8")
        code, _err, _git = self.merge(extra=["--summary", str(self.summary)])
        self.assertEqual(code, 0)
        text = self.summary.read_text(encoding="utf-8")
        self.assertTrue(text.startswith("earlier step output\n"))
        self.assertGreater(len(text), len("earlier step output\n"))

    def test_stray_json_files_that_are_not_shard_files_are_ignored(self):
        self.write_shards()
        (self.shards / "notes.json").write_text("{not json", encoding="utf-8")
        (self.shards / "test-class-map-shard-1" / "other.json").write_text("[]", encoding="utf-8")
        self.assertEqual(self.merged()["schema"], 1)

    def test_a_class_with_exactly_ninety_percent_mapped_is_accepted(self):
        # 9 mapped classes out of 10 that ran.
        docs = {n: shard_doc(n, c) for n, c in SHARDS.items()}
        docs[3] = shard_doc(3, SHARDS[3], extra_ran=["GhostTests"])
        self.write_shards(docs=docs)
        code, err, _git = self.merge()
        self.assertEqual(code, 0, err)

    # -- refusals: nothing is published --------------------------------------------------------

    def test_a_missing_shard_is_refused(self):
        for missing in (1, 2, 3):
            with self.subTest(missing):
                shutil_rmtree(self.shards)
                docs = {n: shard_doc(n, c) for n, c in SHARDS.items()}
                docs[missing] = None
                self.write_shards(docs=docs)
                self.assert_refused()

    def test_no_shard_files_at_all_is_refused(self):
        self.shards.mkdir()
        self.assert_refused()

    def test_a_missing_input_directory_is_refused(self):
        self.assert_refused(directory=self.base / "nowhere")

    def test_malformed_shard_files_are_refused(self):
        good = {n: shard_doc(n, c) for n, c in SHARDS.items()}
        cases = {
            "invalid json": lambda: (self.shards / "test-class-map-shard-2" / "shard-2.json").write_text("{nope", encoding="utf-8"),
            "an empty file": lambda: (self.shards / "test-class-map-shard-2" / "shard-2.json").write_text("", encoding="utf-8"),
            "a json list": lambda: (self.shards / "test-class-map-shard-2" / "shard-2.json").write_text("[]", encoding="utf-8"),
        }
        for name, corrupt in cases.items():
            with self.subTest(name):
                shutil_rmtree(self.shards)
                self.write_shards(docs=good)
                corrupt()
                self.assert_refused()

    def test_shard_files_with_the_wrong_schema_or_types_are_refused(self):
        def variant(mutate):
            docs = {n: shard_doc(n, c) for n, c in SHARDS.items()}
            mutate(docs[2])
            return docs

        cases = {
            "schema 2": lambda d: d.update(schema=2),
            "no schema": lambda d: d.pop("schema"),
            "classes is a list": lambda d: d.update(classes=[]),
            "tests is a string": lambda d: d["classes"]["BTests"].update(tests="6"),
            "tests is a float": lambda d: d["classes"]["BTests"].update(tests=6.5),
            "files is a string": lambda d: d["classes"]["BTests"].update(files=APP_B),
            "a file is a number": lambda d: d["classes"]["BTests"].update(files=[1]),
            "seconds is a string": lambda d: d["classes"]["BTests"].update(seconds="2"),
            "ran_classes is a string": lambda d: d.update(ran_classes="BTests"),
            "no ran_classes": lambda d: d.pop("ran_classes"),
        }
        for name, mutate in cases.items():
            with self.subTest(name):
                shutil_rmtree(self.shards)
                self.write_shards(docs=variant(mutate))
                self.assert_refused()

    def test_a_class_in_two_shards_is_refused(self):
        docs = {n: shard_doc(n, c) for n, c in SHARDS.items()}
        docs[3] = shard_doc(3, dict(SHARDS[3], ATests=([APP_A], 1, 0.1)))
        self.write_shards(docs=docs)
        self.assert_refused()

    def test_a_union_with_no_mac_app_file_is_refused(self):
        shards = {
            1: {"ATests": ([KIT], 4, 1.0)},
            2: {"BTests": ([KIT2, TEST_FILE], 6, 1.0)},
            3: {"CTests": ([KIT], 5, 1.0)},
        }
        self.write_shards(docs={n: shard_doc(n, c) for n, c in shards.items()})
        self.assert_refused()

    def test_a_union_with_no_nostromokit_source_file_is_refused(self):
        shards = {
            1: {"ATests": ([APP_A], 4, 1.0)},
            2: {"BTests": ([APP_B, TEST_FILE, "Shared/NostromoKit/Tests/KTests.swift"], 6, 1.0)},
            3: {"CTests": ([APP_C], 5, 1.0)},
        }
        self.write_shards(docs={n: shard_doc(n, c) for n, c in shards.items()})
        self.assert_refused()

    def test_a_map_where_fewer_than_ninety_percent_of_the_classes_that_ran_are_mapped_is_refused(self):
        # 9 mapped out of 11 that ran is 81.8 percent.
        docs = {n: shard_doc(n, c) for n, c in SHARDS.items()}
        docs[3] = shard_doc(3, SHARDS[3], extra_ran=["GhostOneTests", "GhostTwoTests"])
        self.write_shards(docs=docs)
        self.assert_refused()

    def test_an_output_larger_than_max_bytes_is_refused(self):
        self.write_shards()
        self.assert_refused(extra=["--max-bytes", "100"])

    def test_the_default_size_limit_lets_a_normal_map_through(self):
        self.write_shards()
        code, err, _git = self.merge()
        self.assertEqual(code, 0, err)
        self.assertLess(self.out.stat().st_size, 20 * 1024 * 1024)

    def test_a_refused_merge_does_not_overwrite_an_earlier_output(self):
        self.write_shards()
        self.merge()
        before = self.out.read_bytes()
        shutil_rmtree(self.shards)
        docs = {n: shard_doc(n, c) for n, c in SHARDS.items()}
        docs[1] = None
        self.write_shards(docs=docs)
        code, _err, _git = self.merge()
        self.assertEqual(code, 1)
        self.assertEqual(self.out.read_bytes(), before)


def shutil_rmtree(path):
    import shutil

    shutil.rmtree(str(path), ignore_errors=True)


class SuiteNeverSkipsTests(unittest.TestCase):
    def test_this_module_has_no_skip_decorator_or_skip_call(self):
        import ast

        with open(__file__, "r", encoding="utf-8") as handle:
            tree = ast.parse(handle.read())
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                for decorator in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(decorator).lower(), node.name)
            if isinstance(node, ast.Call):
                name = getattr(node.func, "attr", None) or getattr(node.func, "id", None)
                self.assertNotIn(name, ("skipTest", "skip", "skipIf", "skipUnless"))


if __name__ == "__main__":
    unittest.main()
