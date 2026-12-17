"""Behavioural tests for `scripts/mac_shards.py` (Mac test sharding).

Pure functions are tested directly; the CLI through `main(argv)` with temp
configs and temp test directories. The real config is checked against the real
macOS/NostromoTests sources.

Run with:
    python3 -m unittest discover -s tests/mac_shards -v
"""

import copy
import importlib.util
import json
import os
import random
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
SCRIPT = os.path.join(REPO_ROOT, "scripts", "mac_shards.py")
REAL_CONFIG = os.path.join(REPO_ROOT, "macOS", "ci", "mac-shards.json")
REAL_TESTS_DIR = os.path.join(REPO_ROOT, "macOS", "NostromoTests")

_spec = importlib.util.spec_from_file_location("mac_shards", SCRIPT)
ms = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ms)

LOG = """\
Test Suite 'All tests' started at 2026-11-07 10:00:00.000.
Test Suite 'NostromoTests.xctest' started at 2026-11-07 10:00:00.001.
Test Suite 'AlphaTests' started at 2026-11-07 10:00:00.002.
Test Case '-[NostromoTests.AlphaTests testOne]' started.
Test Case '-[NostromoTests.AlphaTests testOne]' passed (0.500 seconds).
Test Suite 'AlphaTests' passed at 2026-11-07 10:00:03.000.
\t Executed 3 tests, with 0 failures (0 unexpected) in 1.0 (1.1) seconds
Test Suite 'BetaTests' started at 2026-11-07 10:00:03.001.
Test Suite 'BetaTests' failed at 2026-11-07 10:00:08.000.
\t Executed 12 tests, with 1 test skipped and 2 failures (2 unexpected) in 4.5 (4.75) seconds
Test Suite 'NostromoTests.xctest' passed at 2026-11-07 10:23:00.000.
\t Executed 7704 tests, with 5 tests skipped and 0 failures (0 unexpected) in 1412.386 (1419.333) seconds
Test Suite 'All tests' passed at 2026-11-07 10:23:00.001.
\t Executed 7704 tests, with 5 tests skipped and 0 failures (0 unexpected) in 1412.386 (1419.333) seconds
"""


def run_main(argv):
    """Run the CLI as a real process (exit code, stdout, stderr)."""
    p = subprocess.run([sys.executable, SCRIPT] + list(argv), capture_output=True, text=True)
    return p.returncode, p.stdout, p.stderr


class ParserTests(unittest.TestCase):
    def test_per_class_durations_come_from_the_class_suite_summary(self):
        d = ms.parse_class_durations(LOG)
        self.assertEqual(set(d), {"AlphaTests", "BetaTests"})
        self.assertAlmostEqual(d["AlphaTests"], 1.1)
        self.assertAlmostEqual(d["BetaTests"], 4.75)

    def test_bundle_and_all_tests_suites_are_ignored(self):
        d = ms.parse_class_durations(LOG)
        self.assertNotIn("All tests", d)
        self.assertNotIn("NostromoTests.xctest", d)
        self.assertFalse(any("xctest" in k or " " in k for k in d))

    def test_log_without_suites_yields_no_durations(self):
        self.assertEqual(ms.parse_class_durations("nothing useful\n"), {})

    def test_executed_is_the_last_total_line(self):
        self.assertEqual(ms.parse_executed(LOG), (7704, 0))

    def test_executed_reports_failures_from_the_last_line(self):
        log = "\t Executed 10 tests, with 0 failures (0 unexpected) in 1.0 (1.0) seconds\n" \
              "\t Executed 20 tests, with 3 failures (3 unexpected) in 2.0 (2.0) seconds\n"
        self.assertEqual(ms.parse_executed(log), (20, 3))

    def test_executed_handles_singular_forms(self):
        log = "\t Executed 1 test, with 1 failure (1 unexpected) in 0.1 (0.1) seconds\n"
        self.assertEqual(ms.parse_executed(log), (1, 1))

    def test_executed_is_none_when_no_summary_present(self):
        self.assertIsNone(ms.parse_executed("build failed\n"))

    def test_total_seconds_is_the_last_wall_clock_figure(self):
        self.assertAlmostEqual(ms.parse_total_seconds(LOG), 1419.333)

    def test_total_seconds_none_without_summary(self):
        self.assertIsNone(ms.parse_total_seconds("nope\n"))


class BalanceTests(unittest.TestCase):
    WEIGHTS = {
        "A": 120.0, "B": 100.0, "C": 90.0, "D": 80.0, "E": 70.0, "F": 60.0,
        "G": 55.0, "H": 50.0, "I": 40.0, "J": 30.0, "K": 20.0, "L": 15.0,
        "M": 10.0, "N": 5.0,
    }

    def test_every_class_lands_in_exactly_one_of_three_bins(self):
        bins = ms.balance(self.WEIGHTS)
        self.assertEqual(len(bins), 3)
        flat = [c for b in bins for c in b]
        self.assertEqual(sorted(flat), sorted(self.WEIGHTS))

    def test_three_bins_are_within_15_percent_of_each_other(self):
        bins = ms.balance(self.WEIGHTS)
        loads = [sum(self.WEIGHTS[c] for c in b) for b in bins]
        self.assertLessEqual((max(loads) - min(loads)) / max(loads), 0.15, loads)

    def test_a_head_start_gives_that_bin_less_test_time(self):
        weights = {"A": 100.0, "B": 100.0, "C": 100.0, "D": 100.0, "E": 100.0, "F": 100.0}
        even = [sum(weights[c] for c in b) for b in ms.balance(weights)]
        self.assertEqual(even, [200.0, 200.0, 200.0])
        skewed = ms.balance(weights, head_start=[150.0, 0.0, 0.0])
        loads = [sum(weights[c] for c in b) for b in skewed]
        self.assertEqual(loads, [100.0, 300.0, 200.0])  # 100+150 head start vs 300 and 200: wall 250/300/200 -> greedy
        self.assertLess(loads[0], even[0])

    def test_pinned_classes_never_land_in_the_last_bin(self):
        weights = {"A": 500.0, "B": 400.0, "C": 1.0, "D": 1.0}
        bins = ms.balance(weights, pinned=frozenset({"A", "B", "C", "D"}))
        self.assertEqual(bins[2], [])

    def test_balance_is_deterministic_regardless_of_input_order(self):
        first = ms.balance(self.WEIGHTS)
        reordered = dict(reversed(list(self.WEIGHTS.items())))
        self.assertEqual(first, ms.balance(reordered))
        self.assertEqual(first, ms.balance(dict(self.WEIGHTS)))

    def test_ties_are_broken_by_class_name(self):
        weights = {n: 1.0 for n in "FEDCBA"}
        self.assertEqual(ms.balance(weights), [["A", "D"], ["B", "E"], ["C", "F"]])

    def test_empty_input_gives_three_empty_bins(self):
        self.assertEqual(ms.balance({}), [[], [], []])

    def test_bins_are_sorted_lists(self):
        for b in ms.balance(self.WEIGHTS):
            self.assertEqual(b, sorted(b))


class ArgBuilderTests(unittest.TestCase):
    CONFIG = {
        "shards": [
            {"classes": ["BTests", "ATests"]},
            {"classes": ["CTests"]},
            {"catch_all": True},
        ],
        "expected_min_executed": 1,
    }

    def test_listed_shards_only_run_their_classes(self):
        self.assertEqual(
            ms.xcodebuild_args(self.CONFIG, 1),
            ["-only-testing:NostromoTests/ATests", "-only-testing:NostromoTests/BTests"],
        )
        self.assertEqual(ms.xcodebuild_args(self.CONFIG, 2), ["-only-testing:NostromoTests/CTests"])

    def test_catch_all_skips_every_listed_class_and_nothing_else(self):
        self.assertEqual(
            ms.xcodebuild_args(self.CONFIG, 3),
            [
                "-skip-testing:NostromoTests/ATests",
                "-skip-testing:NostromoTests/BTests",
                "-skip-testing:NostromoTests/CTests",
            ],
        )

    def test_out_of_range_shard_is_rejected(self):
        for bad in (0, 4, -1):
            with self.subTest(shard=bad), self.assertRaises(ms.ConfigError):
                ms.xcodebuild_args(self.CONFIG, bad)


class TempProject(unittest.TestCase):
    """Helpers: a temp tests dir with known classes and a writable config."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.tmp = self._tmp.name
        self.tests_dir = os.path.join(self.tmp, "NostromoTests")
        os.makedirs(os.path.join(self.tests_dir, "Sub"))
        self.write_swift("A.swift", "final class ATests: XCTestCase {\n func testA1() {}\n func testA2() {}\n}\n")
        self.write_swift("Sub/B.swift", "class BTests: XCTestCase {\n    func testB() throws {}\n    func helper() {}\n}\n")
        self.write_swift("C.swift", "@MainActor\nfinal class CTests: XCTestCase {\n func testC() {}\n}\n")
        self.write_swift("D.swift", "final class DTests: XCTestCase {\n func testD() {}\n}\n")
        self.config_path = os.path.join(self.tmp, "cfg.json")

    def write_swift(self, rel, text):
        with open(os.path.join(self.tests_dir, rel), "w") as f:
            f.write(text)

    def write_config(self, shards, floor=10, **extra):
        cfg = {"shards": shards, "expected_min_executed": floor}
        cfg.update(extra)
        with open(self.config_path, "w") as f:
            json.dump(cfg, f)

    def good_config(self):
        self.write_config([{"classes": ["ATests"]}, {"classes": ["BTests"]}, {"catch_all": True}])

    def cli(self, *argv):
        return run_main(["--config", self.config_path, "--tests-dir", self.tests_dir] + list(argv))


class DiscoverClassesTests(TempProject):
    def test_finds_classes_in_nested_dirs_with_test_method_counts(self):
        self.assertEqual(
            ms.discover_classes(self.tests_dir),
            {"ATests": 2, "BTests": 1, "CTests": 1, "DTests": 1},
        )

    def test_ignores_non_swift_files(self):
        with open(os.path.join(self.tests_dir, "notes.txt"), "w") as f:
            f.write("final class GhostTests: XCTestCase {}\n")
        self.assertNotIn("GhostTests", ms.discover_classes(self.tests_dir))

    def test_class_without_tests_is_still_discovered(self):
        self.write_swift("E.swift", "final class ETests: XCTestCase {}\n")
        self.assertEqual(ms.discover_classes(self.tests_dir)["ETests"], 0)


class ConfigTests(TempProject):
    def test_valid_config_loads(self):
        self.good_config()
        cfg = ms.load_config(self.config_path)
        self.assertEqual(cfg["expected_min_executed"], 10)

    def test_wrong_shard_count_is_an_error(self):
        for shards in (
            [{"classes": ["ATests"]}, {"catch_all": True}],
            [{"classes": ["ATests"]}, {"classes": ["BTests"]}, {"classes": ["CTests"]}, {"catch_all": True}],
        ):
            with self.subTest(n=len(shards)):
                self.write_config(shards)
                with self.assertRaises(ms.ConfigError):
                    ms.load_config(self.config_path)

    def test_catch_all_must_be_the_last_shard_and_only_it(self):
        self.write_config([{"catch_all": True}, {"classes": ["BTests"]}, {"classes": ["CTests"]}])
        with self.assertRaises(ms.ConfigError):
            ms.load_config(self.config_path)

    def test_a_listed_shard_with_no_classes_is_an_error(self):
        self.write_config([{"classes": []}, {"classes": ["BTests"]}, {"catch_all": True}])
        with self.assertRaises(ms.ConfigError):
            ms.load_config(self.config_path)

    def test_class_listed_in_two_shards_is_an_error_naming_it(self):
        self.write_config([{"classes": ["ATests", "BTests"]}, {"classes": ["BTests"]}, {"catch_all": True}])
        with self.assertRaises(ms.ConfigError) as cm:
            ms.load_config(self.config_path)
        self.assertIn("BTests", str(cm.exception))

    def test_class_duplicated_within_one_shard_is_an_error(self):
        self.write_config([{"classes": ["ATests", "ATests"]}, {"classes": ["BTests"]}, {"catch_all": True}])
        with self.assertRaises(ms.ConfigError):
            ms.load_config(self.config_path)

    def test_floor_must_be_an_integer(self):
        self.write_config([{"classes": ["ATests"]}, {"classes": ["BTests"]}, {"catch_all": True}], floor="many")
        with self.assertRaises(ms.ConfigError):
            ms.load_config(self.config_path)


class CliTests(TempProject):
    def test_validate_ok_for_good_config(self):
        self.good_config()
        code, out, _ = self.cli("validate")
        self.assertEqual(code, 0)
        self.assertIn("ok", out)

    def test_validate_fails_when_a_listed_class_does_not_exist(self):
        self.write_config([{"classes": ["ATests", "NoSuchTests"]}, {"classes": ["BTests"]}, {"catch_all": True}])
        code, _, err = self.cli("validate")
        self.assertEqual(code, 1)
        self.assertIn("NoSuchTests", err)

    def test_validate_fails_on_duplicate_class_config(self):
        self.write_config([{"classes": ["ATests"]}, {"classes": ["ATests"]}, {"catch_all": True}])
        self.assertEqual(self.cli("validate")[0], 1)

    def test_validate_fails_on_wrong_shard_count(self):
        self.write_config([{"classes": ["ATests"]}, {"catch_all": True}])
        self.assertEqual(self.cli("validate")[0], 1)

    def test_validate_fails_on_missing_config_file(self):
        os.remove(self.config_path) if os.path.exists(self.config_path) else None
        self.assertEqual(self.cli("validate")[0], 1)

    def test_args_subcommand_prints_xcodebuild_arguments(self):
        self.good_config()
        code, out, _ = self.cli("args", "--shard", "1")
        self.assertEqual(code, 0)
        self.assertEqual(out.split(), ["-only-testing:NostromoTests/ATests"])
        code, out, _ = self.cli("args", "--shard", "3")
        self.assertEqual(code, 0)
        self.assertEqual(
            out.split(),
            ["-skip-testing:NostromoTests/ATests", "-skip-testing:NostromoTests/BTests"],
        )

    def test_args_fails_for_nonexistent_class(self):
        self.write_config([{"classes": ["Ghost"]}, {"classes": ["BTests"]}, {"catch_all": True}])
        code, out, _ = self.cli("args", "--shard", "1")
        self.assertEqual(code, 1)
        self.assertEqual(out.strip(), "")

    def test_args_rejects_out_of_range_shard(self):
        self.good_config()
        self.assertEqual(self.cli("args", "--shard", "4")[0], 1)

    def test_a_new_unlisted_class_runs_in_the_catch_all_only(self):
        self.good_config()
        _, out3, _ = self.cli("args", "--shard", "3")
        self.assertNotIn("DTests", out3)  # unlisted classes are not skipped, so shard 3 runs them
        for shard in ("1", "2"):
            _, out, _ = self.cli("args", "--shard", shard)
            self.assertNotIn("DTests", out)

    def test_report_writes_json_with_executed_failures_and_classes(self):
        self.good_config()
        log = os.path.join(self.tmp, "x.log")
        out_path = os.path.join(self.tmp, "shard-1.json")
        with open(log, "w") as f:
            f.write(LOG)
        code, _, _ = self.cli("report", "--shard", "1", "--log", log, "--out", out_path)
        self.assertEqual(code, 0)
        with open(out_path) as f:
            report = json.load(f)
        self.assertEqual(report["shard"], 1)
        self.assertEqual(report["executed"], 7704)
        self.assertEqual(report["failures"], 0)
        self.assertAlmostEqual(report["seconds"], 1419.333)
        self.assertEqual(report["classes_run"], ["-only-testing:NostromoTests/ATests"])

    def test_report_for_log_without_summary_has_zero_executed_and_null_failures(self):
        self.good_config()
        log = os.path.join(self.tmp, "x.log")
        out_path = os.path.join(self.tmp, "shard-2.json")
        with open(log, "w") as f:
            f.write("xcodebuild: error: build failed\n")
        code, _, _ = self.cli("report", "--shard", "2", "--log", log, "--out", out_path)
        self.assertEqual(code, 0)
        with open(out_path) as f:
            report = json.load(f)
        self.assertEqual(report["executed"], 0)
        self.assertIsNone(report["failures"])
        self.assertEqual(report["shard"], 2)

    def test_report_fails_when_log_is_missing(self):
        self.good_config()
        code, _, _ = self.cli("report", "--shard", "1", "--log", os.path.join(self.tmp, "none.log"),
                              "--out", os.path.join(self.tmp, "o.json"))
        self.assertEqual(code, 1)


class RegenerateTests(TempProject):
    def log_for(self, durations):
        lines = []
        for name, secs in durations.items():
            lines.append("Test Suite '%s' passed at 2026-11-07 10:00:00.000.\n" % name)
            lines.append("\t Executed 2 tests, with 0 failures (0 unexpected) in %s (%s) seconds\n" % (secs, secs))
        lines.append("\t Executed 1000 tests, with 0 failures (0 unexpected) in 9.0 (9.0) seconds\n")
        path = os.path.join(self.tmp, "full.log")
        with open(path, "w") as f:
            f.writelines(lines)
        return path

    def test_regenerate_from_log_prints_a_config_that_validates(self):
        log = self.log_for({"ATests": 30.0, "BTests": 20.0, "CTests": 10.0})
        code, out, _ = self.cli("regenerate", "--log", log)
        self.assertEqual(code, 0)
        cfg = json.loads(out)
        self.assertEqual(len(cfg["shards"]), 3)
        self.assertTrue(cfg["shards"][2]["catch_all"])
        self.assertEqual(cfg["expected_min_executed"], 970)
        with open(self.config_path, "w") as f:
            f.write(out)
        self.assertEqual(self.cli("validate")[0], 0)

    def test_classes_missing_from_the_log_are_left_for_the_catch_all(self):
        log = self.log_for({"ATests": 30.0, "BTests": 20.0, "CTests": 10.0})
        _, out, _ = self.cli("regenerate", "--log", log)
        listed = [c for s in json.loads(out)["shards"][:2] for c in s["classes"]]
        self.assertNotIn("DTests", listed)

    def test_regenerate_without_write_leaves_config_untouched_and_with_write_replaces_it(self):
        self.good_config()
        before = open(self.config_path).read()
        log = self.log_for({"ATests": 30.0, "BTests": 20.0, "CTests": 10.0})
        self.cli("regenerate", "--log", log)
        self.assertEqual(open(self.config_path).read(), before)
        code, _, _ = self.cli("regenerate", "--log", log, "--write", "--floor", "123")
        self.assertEqual(code, 0)
        self.assertEqual(json.load(open(self.config_path))["expected_min_executed"], 123)

    def test_regenerate_from_source_uses_test_method_counts(self):
        code, out, _ = self.cli("regenerate", "--from-source")
        self.assertEqual(code, 0)
        cfg = json.loads(out)
        listed = [c for s in cfg["shards"][:2] for c in s["classes"]]
        self.assertTrue(listed)
        self.assertTrue(set(listed) <= {"ATests", "BTests", "CTests", "DTests"})
        self.assertTrue(cfg["shards"][2]["catch_all"])

    def test_regenerate_needs_a_source(self):
        self.assertEqual(self.cli("regenerate")[0], 1)

    def test_regenerate_fails_on_log_without_class_durations(self):
        path = os.path.join(self.tmp, "empty.log")
        open(path, "w").write("nothing\n")
        self.assertEqual(self.cli("regenerate", "--log", path)[0], 1)

GUARD3 = "ZRealNostromoGuardShard3Tests"


def cfg3(s1, s2, floor=100, balanced_from="run 1"):
    return {
        "shards": [{"classes": list(s1)}, {"classes": list(s2)}, {"catch_all": True}],
        "balanced_from": balanced_from,
        "expected_min_executed": floor,
    }


def class_loads(config, weights, head_start=(0.0, 0.0, 0.0)):
    """(shard 1, shard 2, catch-all) seconds, by the definition of the rebalance: head start plus the
    weights of the classes a shard runs; the catch-all runs every weighed class nobody lists."""
    listed = [set(config["shards"][0]["classes"]), set(config["shards"][1]["classes"])]
    return (
        head_start[0] + sum(weights.get(c, 0.0) for c in listed[0]),
        head_start[1] + sum(weights.get(c, 0.0) for c in listed[1]),
        head_start[2] + sum(w for c, w in weights.items() if c not in listed[0] | listed[1]),
    )


class MoveFromCatchAllTests(unittest.TestCase):
    """`move_from_catch_all`: an incremental rebalance that only ever moves catch-all classes into the
    listed shards, so most of a green run's cache and timing history stays valid."""

    def move(self, config, weights, head_start=None):
        return ms.move_from_catch_all(config, weights, head_start)

    def listed(self, config):
        return config["shards"][0]["classes"], config["shards"][1]["classes"]

    def test_a_class_moves_into_the_lightest_listed_shard_when_it_fits(self):
        config = cfg3(["A"], ["B"])
        weights = {"A": 100.0, "B": 50.0, "C": 80.0, "D": 30.0, "E": 20.0}
        # C (80) would make shard 2 130 against a 50-second catch-all: skipped. D (30) fits: 80 <= 100.
        # E (20) then fits nowhere: 100 <= 80 is false.
        new = self.move(config, weights)
        self.assertEqual(self.listed(new), (["A"], ["B", "D"]))

    def test_the_longest_class_goes_first_and_later_classes_see_the_new_loads(self):
        config = cfg3(["A"], ["B"])
        weights = {"A": 10.0, "B": 10.0, "C": 40.0, "D": 30.0, GUARD3: 100.0}
        new = self.move(config, weights)
        self.assertEqual(self.listed(new), (["A", "C"], ["B", "D"]))

    def test_a_move_that_exactly_balances_target_and_catch_all_is_allowed(self):
        config = cfg3(["A"], ["B"])
        weights = {"A": 10.0, "B": 10.0, "C": 20.0, GUARD3: 30.0}  # 10 + 20 <= 50 - 20
        self.assertEqual(self.listed(self.move(config, weights)), (["A", "C"], ["B"]))

    def test_a_move_that_would_make_the_target_heavier_than_the_catch_all_is_refused(self):
        config = cfg3(["A"], ["B"])
        weights = {"A": 10.0, "B": 10.0, "C": 20.0, GUARD3: 29.0}  # 30 <= 29 is false
        self.assertEqual(self.listed(self.move(config, weights)), (["A"], ["B"]))

    def test_classes_listed_in_shards_1_and_2_never_move_or_disappear(self):
        config = cfg3(["Heavy1", "Light1"], ["Heavy2"])
        weights = {"Heavy1": 900.0, "Light1": 1.0, "Heavy2": 5.0, "C": 3.0, GUARD3: 400.0}
        s1, s2 = self.listed(self.move(config, weights))
        self.assertTrue({"Heavy1", "Light1"} <= set(s1))
        self.assertIn("Heavy2", s2)
        self.assertNotIn("Heavy1", s2)
        self.assertNotIn("Heavy2", s1)

    def test_listed_classes_without_a_weight_stay_listed(self):
        config = cfg3(["A", "NoTimingYet"], ["B"])
        new = self.move(config, {"A": 10.0, "B": 10.0, "C": 5.0, GUARD3: 100.0})
        self.assertIn("NoTimingYet", self.listed(new)[0])

    def test_a_catch_all_class_with_no_weight_stays_in_the_catch_all(self):
        config = cfg3(["A"], ["B"])
        new = self.move(config, {"A": 10.0, "B": 10.0, "C": 5.0, GUARD3: 100.0})
        everything = set(self.listed(new)[0]) | set(self.listed(new)[1])
        self.assertNotIn("NeverTimed", everything)

    def test_a_class_with_zero_weight_never_moves(self):
        config = cfg3(["A"], ["B"])
        new = self.move(config, {"A": 10.0, "B": 10.0, "Free": 0.0, "C": 5.0, GUARD3: 100.0})
        self.assertNotIn("Free", self.listed(new)[0] + self.listed(new)[1])

    def test_each_shards_real_nostromo_guard_stays_where_it_is(self):
        config = cfg3(["A", "ZRealNostromoGuardShard1Tests"], ["B", "ZRealNostromoGuardShard2Tests"])
        weights = {
            "A": 1.0, "B": 1.0, "ZRealNostromoGuardShard1Tests": 1.0, "ZRealNostromoGuardShard2Tests": 1.0,
            GUARD3: 500.0, "ZRealNostromoGuardExtraTests": 400.0, "Other": 5.0,
        }
        new = self.move(config, weights)
        s1, s2 = self.listed(new)
        self.assertNotIn(GUARD3, s1 + s2)
        self.assertNotIn("ZRealNostromoGuardExtraTests", s1 + s2)
        self.assertIn("ZRealNostromoGuardShard1Tests", s1)
        self.assertIn("ZRealNostromoGuardShard2Tests", s2)
        self.assertIn("Other", s1 + s2, "the guard exclusion must not stop other classes moving")

    def test_ties_between_classes_go_by_name_and_ties_between_shards_to_the_lower_shard(self):
        config = cfg3(["A"], ["B"])
        weights = {"A": 10.0, "B": 10.0, "Y": 5.0, "X": 5.0, GUARD3: 1000.0}
        s1, s2 = self.listed(self.move(config, weights))
        self.assertEqual((s1, s2), (["A", "X"], ["B", "Y"]))

    def test_a_head_start_on_shard_1_steers_moves_to_the_other_shard(self):
        config = cfg3(["A"], ["B"])
        weights = {"A": 10.0, "B": 10.0, "C": 20.0, "D": 20.0, GUARD3: 100.0}
        self.assertEqual(self.listed(self.move(config, weights)), (["A", "C"], ["B", "D"]))
        steered = self.move(config, weights, head_start=[50.0, 0.0, 0.0])
        self.assertEqual(self.listed(steered), (["A"], ["B", "C", "D"]))

    def test_a_head_start_on_the_catch_all_makes_room_for_moves(self):
        config = cfg3(["A"], ["B"])
        weights = {"A": 10.0, "B": 10.0, "C": 20.0, GUARD3: 5.0}
        self.assertEqual(self.listed(self.move(config, weights)), (["A"], ["B"]))
        roomy = self.move(config, weights, head_start=[0.0, 0.0, 100.0])
        self.assertEqual(self.listed(roomy), (["A", "C"], ["B"]))

    def test_the_result_keeps_the_shape_and_every_other_key(self):
        config = cfg3(["B", "A"], ["D", "C"], floor=1234, balanced_from="run 9")
        config["note"] = "kept"
        new = self.move(config, {"A": 1.0, "B": 1.0, "C": 1.0, "D": 1.0, "E": 1.0, "F": 1.0, GUARD3: 100.0})
        self.assertEqual(new["expected_min_executed"], 1234)
        self.assertEqual(new["balanced_from"], "run 9")
        self.assertEqual(new["note"], "kept")
        self.assertEqual(new["shards"][2], {"catch_all": True})
        self.assertEqual(len(new["shards"]), 3)

    def test_the_lists_in_the_result_are_sorted(self):
        config = cfg3(["B", "A"], ["D", "C"])
        new = self.move(config, {"A": 1.0, "B": 1.0, "C": 1.0, "D": 1.0, "Z": 2.0, "Y": 2.0, GUARD3: 100.0})
        for shard in new["shards"][:2]:
            self.assertEqual(shard["classes"], sorted(shard["classes"]))

    def test_the_input_config_is_not_mutated(self):
        config = cfg3(["B", "A"], ["D", "C"])
        before = copy.deepcopy(config)
        weights = {"A": 1.0, "B": 1.0, "C": 1.0, "D": 1.0, "Z": 2.0, GUARD3: 100.0}
        weights_before = dict(weights)
        head = [1.0, 2.0, 3.0]
        self.move(config, weights, head)
        self.assertEqual(config, before)
        self.assertEqual(weights, weights_before)
        self.assertEqual(head, [1.0, 2.0, 3.0])

    def test_the_result_does_not_depend_on_dict_order(self):
        config = cfg3(["A"], ["B"])
        weights = {"A": 10.0, "B": 10.0, "C": 7.0, "D": 7.0, "E": 7.0, "F": 3.0, GUARD3: 200.0}
        first = self.move(config, weights)
        reordered = dict(reversed(list(weights.items())))
        self.assertEqual(first, self.move(config, reordered))

    def test_running_it_again_on_its_own_result_changes_nothing(self):
        config = cfg3(["A"], ["B"])
        weights = {"A": 10.0, "B": 12.0, "C": 40.0, "D": 25.0, "E": 8.0, "F": 3.0, GUARD3: 60.0}
        once = self.move(config, weights)
        self.assertEqual(self.move(once, weights), once)

    def test_nothing_unlisted_means_nothing_moves(self):
        config = cfg3(["A"], ["B"])
        self.assertEqual(self.move(config, {"A": 5.0, "B": 5.0}), config)

    def test_random_inputs_keep_the_invariants(self):
        rnd = random.Random(20261216)
        for case in range(60):
            names = ["C%02d" % i for i in range(rnd.randint(4, 24))] + [GUARD3, "ZRealNostromoGuardShard1Tests"]
            rnd.shuffle(names)
            weights = {n: float(rnd.choice([0, 1, 2, 5, 9, 14, 30, 61, 120])) for n in names if rnd.random() < 0.85}
            s1 = sorted(rnd.sample(names, rnd.randint(1, 4)))
            s2 = sorted(n for n in rnd.sample(names, rnd.randint(1, 4)) if n not in s1) or ["Solo"]
            config = cfg3(s1, s2)
            head = [float(rnd.choice([0, 0, 40, 90])), 0.0, float(rnd.choice([0, 0, 25]))]
            with self.subTest(case=case):
                new = self.move(config, weights, head)
                n1, n2 = self.listed(new)
                self.assertLessEqual(set(s1), set(n1))
                self.assertLessEqual(set(s2), set(n2))
                self.assertEqual(len(n1 + n2), len(set(n1 + n2)), "a class is listed twice")
                moved = (set(n1) | set(n2)) - set(s1) - set(s2)
                for c in moved:
                    self.assertIn(c, weights)
                    self.assertGreater(weights[c], 0)
                    self.assertFalse(c.startswith("ZRealNostromoGuard"), c)
                self.assertEqual(n1, sorted(n1))
                self.assertEqual(n2, sorted(n2))
                self.assertLessEqual(max(class_loads(new, weights, head)), max(class_loads(config, weights, head)))


class RebalanceCliTests(TempProject):
    """`mac_shards.py rebalance --log LOG [--log LOG ...]`: the incremental rebalance from real run logs."""

    def setUp(self):
        super().setUp()
        self.write_swift("Z.swift", "final class %s: XCTestCase {\n func testGuard() {}\n}\n" % GUARD3)
        self.n_logs = 0

    def log_for(self, durations, executed=1000):
        self.n_logs += 1
        lines = []
        for name, secs in durations.items():
            lines.append("Test Suite '%s' passed at 2026-11-07 10:00:00.000.\n" % name)
            lines.append("\t Executed 2 tests, with 0 failures (0 unexpected) in %s (%s) seconds\n" % (secs, secs))
        lines.append("\t Executed %d tests, with 0 failures (0 unexpected) in 9.0 (9.0) seconds\n" % executed)
        path = os.path.join(self.tmp, "run%d.log" % self.n_logs)
        with open(path, "w") as f:
            f.writelines(lines)
        return path

    def config_with(self, s1, s2, floor=10):
        self.write_config([{"classes": s1}, {"classes": s2}, {"catch_all": True}], floor=floor, balanced_from="old run")

    def listed(self, out):
        cfg = json.loads(out)
        return cfg["shards"][0]["classes"], cfg["shards"][1]["classes"]

    def weights(self, **kw):
        base = {"ATests": 10.0, "BTests": 10.0, "CTests": 40.0, "DTests": 30.0, GUARD3: 100.0}
        base.update(kw)
        return base

    def test_it_prints_a_config_with_catch_all_classes_moved_into_the_listed_shards(self):
        self.config_with(["ATests"], ["BTests"])
        code, out, _ = self.cli("rebalance", "--log", self.log_for(self.weights()))
        self.assertEqual(code, 0)
        self.assertEqual(self.listed(out), (["ATests", "CTests"], ["BTests", "DTests"]))
        cfg = json.loads(out)
        self.assertEqual(cfg["shards"][2], {"catch_all": True})

    def test_the_guard_class_stays_in_the_catch_all(self):
        self.config_with(["ATests"], ["BTests"])
        _, out, _ = self.cli("rebalance", "--log", self.log_for(self.weights()))
        self.assertNotIn(GUARD3, sum(self.listed(out), []))

    def test_the_floor_is_unchanged_whatever_the_log_executed(self):
        self.config_with(["ATests"], ["BTests"], floor=4321)
        _, out, _ = self.cli("rebalance", "--log", self.log_for(self.weights(), executed=9999))
        self.assertEqual(json.loads(out)["expected_min_executed"], 4321)

    def test_the_printed_config_validates_against_the_tests_dir(self):
        self.config_with(["ATests"], ["BTests"])
        _, out, _ = self.cli("rebalance", "--log", self.log_for(self.weights()))
        with open(self.config_path, "w") as f:
            f.write(out)
        self.assertEqual(self.cli("validate")[0], 0)

    def test_classes_in_the_log_but_not_in_the_sources_are_never_listed(self):
        self.config_with(["ATests"], ["BTests"])
        log = self.log_for(self.weights(GhostTests=500.0))
        code, out, _ = self.cli("rebalance", "--log", log)
        self.assertEqual(code, 0)
        self.assertNotIn("GhostTests", sum(self.listed(out), []))
        with open(self.config_path, "w") as f:
            f.write(out)
        self.assertEqual(self.cli("validate")[0], 0)

    def test_per_class_weights_are_the_mean_across_the_logs_the_class_appears_in(self):
        self.config_with(["ATests"], ["BTests"])
        base = {"ATests": 10.0, "BTests": 10.0, GUARD3: 50.0}
        # CTests: 10 and 70 -> mean 40, which fits exactly (10 + 40 <= 50); 70 alone or 80 summed would not.
        logs = [self.log_for(dict(base, CTests=10.0)), self.log_for(dict(base, CTests=70.0))]
        _, out, _ = self.cli("rebalance", "--log", logs[0], "--log", logs[1])
        self.assertIn("CTests", sum(self.listed(out), []))

    def test_a_class_in_only_one_log_is_weighed_by_that_log_alone(self):
        self.config_with(["ATests"], ["BTests"])
        base = {"ATests": 10.0, "BTests": 10.0, GUARD3: 50.0}
        # CTests is 60 where it appears: 10 + 60 > 50, so it stays. Averaged over both logs (30) it would move.
        logs = [self.log_for(dict(base, CTests=60.0)), self.log_for(base)]
        _, out, _ = self.cli("rebalance", "--log", logs[0], "--log", logs[1])
        self.assertNotIn("CTests", sum(self.listed(out), []))

    def test_the_shard_1_handicap_steers_moves_away_from_shard_1(self):
        self.config_with(["ATests"], ["BTests"])
        weights = {"ATests": 10.0, "BTests": 10.0, "CTests": 20.0, "DTests": 20.0, GUARD3: 100.0}
        log = self.log_for(weights)
        _, plain, _ = self.cli("rebalance", "--log", log)
        self.assertEqual(self.listed(plain), (["ATests", "CTests"], ["BTests", "DTests"]))
        _, steered, _ = self.cli("rebalance", "--log", log, "--shard1-handicap", "50")
        self.assertEqual(self.listed(steered), (["ATests"], ["BTests", "CTests", "DTests"]))

    def test_balanced_from_records_the_label(self):
        self.config_with(["ATests"], ["BTests"])
        _, out, _ = self.cli("rebalance", "--log", self.log_for(self.weights()), "--balanced-from", "run 77")
        self.assertEqual(json.loads(out)["balanced_from"], "run 77")

    def test_without_write_the_config_file_is_untouched_and_with_write_it_is_replaced(self):
        self.config_with(["ATests"], ["BTests"])
        before = open(self.config_path).read()
        log = self.log_for(self.weights())
        code, out, _ = self.cli("rebalance", "--log", log)
        self.assertEqual(code, 0)
        self.assertEqual(open(self.config_path).read(), before)
        code, out, _ = self.cli("rebalance", "--log", log, "--write")
        self.assertEqual(code, 0)
        written = json.load(open(self.config_path))
        self.assertEqual(written["shards"][0]["classes"], ["ATests", "CTests"])
        self.assertEqual(written["expected_min_executed"], 10)
        self.assertEqual(self.cli("validate")[0], 0)

    def test_the_before_and_after_loads_go_to_stderr_not_stdout(self):
        self.config_with(["ATests"], ["BTests"])
        code, out, err = self.cli("rebalance", "--log", self.log_for(self.weights()))
        self.assertEqual(code, 0)
        json.loads(out)  # stdout is only the config
        self.assertTrue(err.strip(), "the before/after loads are reported on stderr")

    def test_a_log_without_class_durations_is_an_error_and_prints_no_config(self):
        self.config_with(["ATests"], ["BTests"])
        path = os.path.join(self.tmp, "empty.log")
        open(path, "w").write("nothing\n")
        code, out, _ = self.cli("rebalance", "--log", path)
        self.assertEqual(code, 1)
        self.assertEqual(out.strip(), "")

    def test_a_missing_log_file_is_an_error(self):
        self.config_with(["ATests"], ["BTests"])
        self.assertEqual(self.cli("rebalance", "--log", os.path.join(self.tmp, "none.log"))[0], 1)

    def test_a_log_without_durations_among_good_ones_is_skipped(self):
        self.config_with(["ATests"], ["BTests"])
        path = os.path.join(self.tmp, "empty.log")
        open(path, "w").write("nothing\n")
        code, _, _ = self.cli("rebalance", "--log", self.log_for(self.weights()), "--log", path)
        self.assertEqual(code, 0, "a log that adds no class does not stop the others being used")

    def test_rebalance_needs_at_least_one_log(self):
        self.config_with(["ATests"], ["BTests"])
        code, _, err = self.cli("rebalance")
        self.assertNotEqual(code, 0)
        self.assertIn("--log", err)
        self.assertNotIn("invalid choice", err)

    def test_a_config_that_does_not_validate_is_an_error(self):
        self.write_config([{"classes": ["ATests", "NoSuchTests"]}, {"classes": ["BTests"]}, {"catch_all": True}])
        code, out, _ = self.cli("rebalance", "--log", self.log_for(self.weights()))
        self.assertEqual(code, 1)
        self.assertEqual(out.strip(), "")


class RealConfigTests(unittest.TestCase):
    def test_real_config_loads(self):
        cfg = ms.load_config(REAL_CONFIG)
        self.assertGreater(cfg["expected_min_executed"], 0)

    def test_real_config_validates_against_real_test_sources(self):
        code, _, err = run_main(["validate"])
        self.assertEqual(code, 0, err)

    def test_every_listed_class_exists_in_nostromo_tests(self):
        known = ms.discover_classes(REAL_TESTS_DIR)
        self.assertTrue(known)
        cfg = ms.load_config(REAL_CONFIG)
        self.assertEqual(ms.validate_config(cfg, known), [])

    def test_no_class_is_listed_twice_in_the_real_config(self):
        with open(REAL_CONFIG) as f:
            cfg = json.load(f)
        listed = [c for s in cfg["shards"] for c in s.get("classes", [])]
        self.assertEqual(len(listed), len(set(listed)))

    def test_real_config_shards_1_and_2_only_and_3_skips_exactly_their_union(self):
        cfg = ms.load_config(REAL_CONFIG)
        a1, a2, a3 = (ms.xcodebuild_args(cfg, n) for n in (1, 2, 3))
        self.assertTrue(all(a.startswith("-only-testing:NostromoTests/") for a in a1 + a2))
        self.assertTrue(all(a.startswith("-skip-testing:NostromoTests/") for a in a3))
        union = {a.split("/", 1)[1] for a in a1 + a2}
        self.assertEqual({a.split("/", 1)[1] for a in a3}, union)
        self.assertFalse(set(a1) & set(a2))


if __name__ == "__main__":
    unittest.main()
