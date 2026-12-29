"""`scripts/ci_rust_shards.py`: the plan, report and verdict behind the `Rust tests` shards.

The danger is a silent pass: a shard that ran nothing, a report nobody read, two shards running the
same slice, a hang that printed no verdict. Every rule of the verdict is here as one mutation of a set
of reports that passes. The logs are real `cargo nextest` output (`fixtures/nextest_*.txt`). The last part
reads and runs the steps of `.github/workflows/ci.yml` that call the script; `test_ci_dispatch.py` holds
the shape of the two jobs (names, needs, gates) and `test_nextest_pin.py` the `--partition` flag.

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_rust_shards.py' -v
"""

import copy
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import test_rust_test_hang_guard as hg

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "ci_rust_shards.py"
FIXTURES = Path(__file__).resolve().parent / "fixtures"
ANSI = re.compile(r"\x1b\[[0-9;]*m")
SHARDS = (1, 2, 3, 4)


def cli(*args, summary=None):
    # Without this a missing script (exit 2, no stdout) would satisfy every "must reject" test.
    assert SCRIPT.is_file(), "scripts/ci_rust_shards.py does not exist"
    env = dict(os.environ)
    env.pop("GITHUB_STEP_SUMMARY", None)  # never write into the real job's summary
    if summary:
        env["GITHUB_STEP_SUMMARY"] = str(summary)
    return subprocess.run(
        [sys.executable, "-I", str(SCRIPT)] + list(args),
        cwd=str(ROOT), env=env, capture_output=True, text=True, timeout=60,
    )


def fixture(name):
    return (FIXTURES / ("nextest_%s.txt" % name)).read_text(encoding="utf-8")


def fixture_line(name, *words):
    """The first line of a fixture that holds all of `words` once colour is removed."""
    return next(l for l in fixture(name).splitlines() if all(w in ANSI.sub("", l) for w in words))


def status_line(status="FAIL", seconds="0.003", test="a_failing_test"):
    """A real final-status line with its status, duration and test name swapped."""
    line = fixture_line("partitioned_failing", "FAIL", "a_failing_test")
    return line.replace("FAIL", status).replace("0.003s", seconds + "s").replace("a_failing_test", test)


def slow_line(status="SLOW", test="a_failing_test"):
    """A real `SLOW [> 60.000s]` progress line, for a test of the same binary as `status_line`."""
    line = fixture_line("partitioned_cut_off", "SLOW")
    return line.replace("SLOW", status).replace("zz_hang", "zz_fixture").replace("a_hanging_test", test)


def log_of(*lines, starting=None, summary=None):
    starting = starting or fixture_line("partitioned_failing", "Starting")
    summary = summary or fixture_line("partitioned_failing", "Summary")
    return "\n".join((starting,) + lines + (summary,)) + "\n"


def full(test):
    return "nostromo::zz_fixture " + test


class Case(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)

    def scratch(self):
        return Path(tempfile.mkdtemp(dir=str(self.tmp)))

    def report(self, log, shard=1, mode="partitioned", args="", partition=None, outcome="success"):
        """Run `report` on `log` (text, bytes, or None for no file); return the JSON it wrote."""
        where = self.scratch()
        if log is not None:
            (where / "test.log").write_bytes(log if isinstance(log, bytes) else log.encode("utf-8"))
        if partition is None:
            partition = "slice:%d/4" % shard if mode == "partitioned" else ""
        proc = cli(
            "report", "--shard", str(shard), "--mode=" + mode, "--args=" + args, "--partition=" + partition,
            "--log", str(where / "test.log"), "--test-outcome=" + outcome, "--out", str(where / "report.json"),
        )
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        return json.loads((where / "report.json").read_text(encoding="utf-8"))


class ConstantsTests(unittest.TestCase):
    def test_four_shards_forty_binaries_ten_seconds(self):
        self.assertTrue(SCRIPT.is_file(), "scripts/ci_rust_shards.py does not exist")
        spec = importlib.util.spec_from_file_location("ci_rust_shards", str(SCRIPT))
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        self.assertEqual(
            (module.SHARD_COUNT, module.SINGLE_MAX_TEST_BINARIES, module.SLOW_SECONDS), (4, 40, 10))


def binaries(count):
    return " ".join("--test t_%02d" % i for i in range(count))


class PlanTests(Case):
    def plan(self, shard, selection, shards=4):
        return cli("plan", "--shard", str(shard), "--shards", str(shards), "--args=" + selection)

    def assertPlan(self, selection, shard, mode, partition, run, doc):
        proc = self.plan(shard, selection)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(
            proc.stdout.splitlines(),
            ["mode=" + mode, "partition=" + partition, "run=" + run, "doc=" + doc])

    def test_the_full_suite_the_lib_and_more_than_forty_binaries_are_sliced_across_all_shards(self):
        for selection in ("", "--lib", "--test a --lib --bins", binaries(41)):
            for shard in SHARDS:
                with self.subTest(selection=selection[:30], shard=shard):
                    self.assertPlan(selection, shard, "partitioned", "slice:%d/4" % shard, "true",
                                    "true" if shard == 1 else "false")

    def test_a_small_selection_runs_whole_on_shard_one_and_the_others_idle(self):
        for selection in ("--test a_1", "--bins", "--bins --test a --test B_2", binaries(40)):
            for shard in SHARDS:
                with self.subTest(selection=selection[:30], shard=shard):
                    if shard == 1:
                        self.assertPlan(selection, shard, "single", "", "true", "true")
                    else:
                        self.assertPlan(selection, shard, "idle", "", "false", "false")

    def test_a_selection_that_is_not_plain_cargo_target_flags_is_refused_without_output(self):
        for selection in ("; rm -rf x", "--test a; rm -rf x", "--test a\nrun=false", "--test a\n",
                          "--test a-b", "--test", "--tests a", "--lib  --bins", " --lib", "--lib ",
                          "--test=a", "$(id)", " "):
            with self.subTest(selection=selection):
                proc = self.plan(1, selection)
                self.assertNotEqual(proc.returncode, 0, proc.stdout)
                self.assertEqual(proc.stdout, "")

    def test_a_shard_outside_the_four_or_another_shard_count_is_refused_without_output(self):
        for shard, shards in ((0, 4), (-1, 4), (5, 4), ("x", 4), (1, 3), (1, 5), (1, 1), (1, 0)):
            with self.subTest(shard=shard, shards=shards):
                proc = self.plan(shard, "", shards)
                self.assertNotEqual(proc.returncode, 0, proc.stdout)
                self.assertEqual(proc.stdout, "")


class ReportTests(Case):
    def test_each_real_log_yields_its_counts_failures_and_hangs(self):
        table = {
            # fixture: (listed, run, summary_found, failed, hung)
            "partitioned_green": (173, 44, True, [], []),
            "partitioned_failing": (26, 6, True, [full("a_failing_test"), full("an_exiting_test")], []),
            "partitioned_aborted": (26, 6, True, [full("an_aborting_test")], []),
            "partitioned_cut_off": (21, None, False, [], ["nostromo::zz_hang a_hanging_test"]),
            "single": (19, 19, True, [], []),
            "slow": (4439, 103, True, [], []),
        }
        for name, expected in table.items():
            with self.subTest(fixture=name):
                r = self.report(fixture(name))
                self.assertEqual(
                    (r["listed"], r["run"], r["summary_found"], r["failed"], r["hung"]), expected)
                self.assertEqual(r["slow"], [])

    def test_the_report_carries_what_the_step_was_told(self):
        r = self.report(fixture("partitioned_green"), shard=3, args="--lib --test a", outcome="failure")
        self.assertEqual(
            (r["shard"], r["mode"], r["args"], r["partition"], r["test_outcome"]),
            (3, "partitioned", "--lib --test a", "slice:3/4", "failure"))

    def test_an_idle_shard_reports_only_who_it_is(self):
        r = self.report(None, shard=2, mode="idle", args="--test a", outcome="skipped")
        self.assertEqual(r, {"shard": 2, "mode": "idle", "args": "--test a"})

    def test_colour_makes_no_difference(self):
        for name in ("partitioned_failing", "partitioned_cut_off"):
            with self.subTest(fixture=name):
                self.assertEqual(self.report(ANSI.sub("", fixture(name))), self.report(fixture(name)))

    def test_no_log_or_no_mode_still_writes_a_report_that_claims_nothing(self):
        for name, log, mode in (("no file", None, "partitioned"), ("empty", "", "partitioned"),
                                ("never planned", None, "")):
            with self.subTest(name):
                r = self.report(log, mode=mode, outcome="")
                self.assertEqual(
                    (r["mode"], r["listed"], r["run"], r["summary_found"], r["failed"], r["hung"]),
                    (mode, None, None, False, [], []))

    def test_bytes_that_are_not_utf8_in_test_output_do_not_lose_the_counts(self):
        r = self.report(b"\xff\xfe junk\n" + fixture("partitioned_green").encode("utf-8"))
        self.assertEqual((r["listed"], r["run"]), (173, 44))

    def test_an_interrupted_run_counts_the_tests_that_ran(self):
        summary = fixture_line("partitioned_failing", "Summary").replace(
            "6\x1b[0m tests run", "5/10\x1b[0m tests run")
        self.assertIn("5/10", summary)
        self.assertEqual(self.report(log_of(summary=summary))["run"], 5)

    def test_one_test_is_counted_although_nextest_drops_the_plural(self):
        r = self.report(log_of(
            starting="    Starting 1 test across 1 binary (1 test skipped)",
            summary="     Summary [   0.006s] 1 test run: 1 passed, 1 skipped"))
        self.assertEqual((r["listed"], r["run"], r["summary_found"]), (2, 1, True))

    def test_every_status_that_is_not_a_pass_is_a_failure(self):
        for status in ("FAIL", "SIGABRT", "SIGSEGV", "SIGKILL", "TIMEOUT", "LEAK-FAIL"):
            with self.subTest(status=status):
                self.assertEqual(self.report(log_of(status_line(status)))["failed"], [full("a_failing_test")])

    def test_a_pass_a_leak_or_a_skip_is_not_a_failure(self):
        for status in ("PASS", "LEAK", "SKIP"):
            with self.subTest(status=status):
                r = self.report(log_of(slow_line(), status_line(status)))
                self.assertEqual((r["failed"], r["hung"]), ([], []))

    def test_a_slow_test_is_hung_until_it_has_a_final_status(self):
        name = full("a_failing_test")
        table = {
            "slow only": ([slow_line(), slow_line()], [], [name]),
            "being terminated": ([slow_line(), slow_line("TERMINATING")], [], [name]),
            "then timed out": ([slow_line(), slow_line("TERMINATING"), status_line("TIMEOUT")], [name], []),
            "another test passed": ([slow_line(), status_line("PASS", test="other")], [], [name]),
        }
        for case, (lines, failed, hung) in table.items():
            with self.subTest(case):
                r = self.report(log_of(*lines))
                self.assertEqual((r["failed"], r["hung"]), (failed, hung))

    def test_tests_of_ten_seconds_or_more_are_listed_once_longest_first(self):
        long_failure = status_line("FAIL", "75.500", "long_failure")
        r = self.report(log_of(
            status_line("PASS", "9.999", "just_under"),
            status_line("PASS", "10.000", "on_the_line"),
            status_line("LEAK", "12.250", "leaky"),
            long_failure,
            long_failure,  # nextest prints failures again after the summary
        ))
        self.assertEqual(r["slow"], [
            {"name": full("long_failure"), "seconds": 75.5},
            {"name": full("leaky"), "seconds": 12.25},
            {"name": full("on_the_line"), "seconds": 10.0},
        ])


def good_partitioned():
    return {
        k: {"shard": k, "mode": "partitioned", "args": "", "partition": "slice:%d/4" % k, "listed": 173,
            "run": 44, "summary_found": True, "test_outcome": "success", "failed": [], "hung": [], "slow": []}
        for k in SHARDS
    }


def good_single():
    reports = {k: {"shard": k, "mode": "idle", "args": "--test a"} for k in SHARDS}
    reports[1] = dict(good_partitioned()[1], mode="single", args="--test a", partition="", listed=19, run=19)
    return reports


def changed(reports, number, /, **values):
    reports = copy.deepcopy(reports)
    reports[number].update(values)
    return reports


class Aggregated(Case):
    def aggregate(self, reports, code="true", result="success", extra=None, summary=None):
        """`reports` is {name: report} (None: no directory at all); `extra` is {file name: bytes}."""
        directory = self.scratch() / "reports"
        if reports is not None:
            directory.mkdir()
            for name, report in reports.items():
                sub = directory / ("shard-%s" % name)  # one artifact, one directory
                sub.mkdir()
                (sub / "report.json").write_text(json.dumps(report))
            for name, data in (extra or {}).items():
                (directory / name).write_bytes(data)
        proc = cli("aggregate", "--code=" + code, "--shards-result=" + result, "--reports", str(directory),
                   summary=summary)
        proc.output = proc.stdout + proc.stderr
        self.assertNotIn("Traceback", proc.output)
        self.assertIn(proc.returncode, (0, 1), proc.output)
        return proc

    def assertPasses(self, reports, **kw):
        proc = self.aggregate(reports, **kw)
        self.assertEqual(proc.returncode, 0, proc.output)

    def assertFails(self, reports, **kw):
        proc = self.aggregate(reports, **kw)
        self.assertEqual(proc.returncode, 1, proc.output)
        return proc.output

    def errors(self, output):
        return [l for l in output.splitlines() if l.startswith("::error::")]


class AggregateTests(Aggregated):
    def test_good_reports_pass_sliced_or_run_whole_on_one_shard(self):
        self.assertPasses(good_partitioned())
        self.assertPasses(good_single())

    def test_the_classifier_and_the_shard_jobs_result_decide_what_is_required(self):
        for code in ("true", "false", "", "garbage"):
            for result in ("success", "failure", "cancelled", "skipped", ""):
                with self.subTest(code=code, result=result):
                    ok = (code == "false" and result in ("success", "skipped")) or (
                        code == "true" and result == "success")
                    proc = self.aggregate(good_partitioned(), code=code, result=result)
                    self.assertEqual(proc.returncode, 0 if ok else 1, proc.output)

    def test_no_code_change_needs_no_reports(self):
        self.assertPasses(None, code="false", result="skipped")
        self.assertPasses(None, code="false", result="success")

    def test_each_shard_without_a_report_is_named(self):
        for name, reports, missing in (
            ("no directory", None, SHARDS),
            ("empty directory", {}, SHARDS),
            ("shard 3 lost", {k: r for k, r in good_partitioned().items() if k != 3}, (3,)),
            ("idle shard lost", {k: r for k, r in good_single().items() if k != 4}, (4,)),
        ):
            with self.subTest(name):
                output = self.assertFails(reports)
                for k in missing:
                    self.assertIn("shard %d uploaded no report" % k, output)

    def test_a_duplicate_stray_or_unreadable_report_fails_beside_four_good_ones(self):
        good = good_partitioned()
        for name, data in (
            ("duplicate", json.dumps(good[2]).encode()),
            ("shard 5", json.dumps(dict(good[2], shard=5, partition="slice:5/4")).encode()),
            ("shard 0", json.dumps(dict(good[2], shard=0, partition="slice:0/4")).encode()),
            ("truncated", b'{"shard": 2, '),
            ("not utf-8", b"\xff\xfe"),
            ("empty", b""),
            ("a list", b"[]"),
            ("null", b"null"),
            ("no shard", b"{}"),
        ):
            with self.subTest(name):
                self.assertFails(good, extra={"extra.json": data})

    def test_a_shard_that_did_not_verifiably_pass_fails_the_check(self):
        table = [
            ("shard", "2"), ("shard", 2.0), ("shard", None),
            ("run", 0), ("run", -1), ("run", None), ("run", "5"), ("run", True), ("run", 44.0),
            ("listed", 174), ("listed", None), ("listed", "173"),
            ("summary_found", False), ("summary_found", "true"), ("summary_found", 1),
            ("test_outcome", "failure"), ("test_outcome", "skipped"), ("test_outcome", "cancelled"),
            ("test_outcome", ""), ("test_outcome", None),
            ("failed", [full("x")]), ("failed", None), ("failed", ""), ("failed", {}), ("failed", 0),
            ("hung", [full("x")]), ("hung", None), ("hung", ""), ("hung", {}), ("hung", 0),
        ]
        for key, value in table:
            with self.subTest(key=key, value=value):
                self.assertFails(changed(good_partitioned(), 2, **{key: value}))

    def test_a_missing_key_fails(self):
        for key in ("shard", "mode", "args", "partition", "listed", "run", "summary_found",
                    "test_outcome", "failed", "hung"):
            with self.subTest(key=key):
                reports = good_partitioned()
                del reports[2][key]
                self.assertFails(reports)

    def test_shards_agreeing_on_a_value_that_is_no_value_still_fail(self):
        for key, value in (("listed", None), ("listed", "173"), ("args", None), ("args", 7)):
            with self.subTest(key=key, value=value):
                self.assertFails({k: dict(r, **{key: value}) for k, r in good_partitioned().items()})
        for key in ("listed", "args"):
            with self.subTest(missing=key):
                reports = good_partitioned()
                for report in reports.values():
                    del report[key]
                self.assertFails(reports)

    def test_the_shards_must_have_planned_the_same_complete_run(self):
        sliced, single = good_partitioned(), good_single()
        idle = {k: dict(single[2], shard=k) for k in SHARDS}
        table = {
            "two shards ran one slice": changed(sliced, 2, partition="slice:1/4"),
            "sliced three ways": changed(sliced, 2, partition="slice:2/3"),
            "no slice": changed(sliced, 2, partition=""),
            "hash slice": changed(sliced, 2, partition="hash:2/4"),
            "unknown mode": {k: dict(r, mode="bogus") for k, r in sliced.items()},
            "never planned": {k: dict(r, mode="") for k, r in sliced.items()},
            "one shard selected other tests": changed(sliced, 4, args="--lib"),
            "an idle shard selected other tests": changed(single, 4, args="--test b"),
            "one of four slices idle": {**sliced, 4: {"shard": 4, "mode": "idle", "args": ""}},
            "one slice, rest idle": {**idle, 1: dict(sliced[1], args="--test a")},
            "everybody idle": idle,
            "single beside slices": changed(sliced, 1, mode="single", partition=""),
            "single on a slice": changed(single, 1, partition="slice:1/4"),
            "single on shard 2": {**idle, 2: dict(single[1], shard=2)},
            "all four single": {k: dict(single[1], shard=k) for k in SHARDS},
        }
        for name, reports in table.items():
            with self.subTest(name):
                self.assertFails(reports)

    def test_the_one_shard_of_a_small_selection_is_held_to_the_same_rules(self):
        for key, value in (("run", 0), ("summary_found", False), ("test_outcome", "failure"),
                           ("failed", [full("x")]), ("hung", [full("x")])):
            with self.subTest(key=key):
                self.assertFails(changed(good_single(), 1, **{key: value}))

    def test_every_failed_and_hung_test_is_annotated_with_its_shard(self):
        reports = changed(good_partitioned(), 2, failed=[full("first"), full("second")])
        reports = changed(reports, 3, hung=[full("stuck")])
        errors = self.errors(self.assertFails(reports))
        for test, shard in (("first", 2), ("second", 2), ("stuck", 3)):
            with self.subTest(test=test):
                lines = [l for l in errors if full(test) in l]
                self.assertEqual(len(lines), 1, errors)
                self.assertIn("shard %d" % shard, lines[0])

    def test_every_reason_is_printed_not_only_the_first(self):
        reports = changed(good_partitioned(), 3, failed=[full("broke")])
        del reports[2]
        output = self.assertFails(reports, result="failure")
        self.assertIn("shard 2 uploaded no report", output)
        self.assertIn(full("broke"), output)
        self.assertIn("failure", output)

    def test_an_odd_slow_list_never_crashes_the_verdict(self):
        for slow in (None, "x", [1], [{}], [{"name": "n", "seconds": "12"}]):
            with self.subTest(slow=slow):
                self.aggregate(changed(good_partitioned(), 2, slow=slow), summary=self.tmp / "summary.md")


class StepSummaryTests(Aggregated):
    def reports(self):
        """Distinct run counts, and 40 slow tests spread so the top 30 spans all four shards."""
        reports = good_partitioned()
        for k in SHARDS:
            reports[k]["run"] = 1000 + 111 * k
            reports[k]["slow"] = [{"name": full("t%02d_end" % i), "seconds": 100.0 - i}
                                  for i in range(k - 1, 40, 4)]
        return reports

    def test_it_appends_the_mode_each_run_count_and_the_thirty_slowest_tests(self):
        summary = self.tmp / "summary.md"
        summary.write_text("earlier step\n")
        self.assertPasses(self.reports(), summary=summary)
        text = summary.read_text()
        self.assertTrue(text.startswith("earlier step\n"), text)
        for wanted in ["partitioned", "1111", "1222", "1333", "1444"] + ["t%02d_end" % i for i in range(30)]:
            self.assertIn(wanted, text)
        for i in range(30, 40):
            self.assertNotIn("t%02d_end" % i, text)
        self.assertLess(text.index("t00_end"), text.index("t29_end"))

    def test_it_is_written_when_the_verdict_is_failure_too(self):
        summary = self.tmp / "summary.md"
        self.assertFails(changed(self.reports(), 2, test_outcome="failure"), summary=summary)
        text = summary.read_text()
        for wanted in ("partitioned", "1222", "t00_end"):
            self.assertIn(wanted, text)


class ReportToVerdictTests(Aggregated):
    def sliced(self):
        return {k: self.report(fixture("partitioned_green"), shard=k) for k in SHARDS}

    def test_reports_of_real_green_runs_pass(self):
        self.assertPasses(self.sliced())
        single = {k: self.report(None, shard=k, mode="idle", args="--test a", outcome="skipped")
                  for k in SHARDS[1:]}
        single[1] = self.report(fixture("single"), mode="single", args="--test a")
        self.assertPasses(single)

    def test_a_failing_test_in_one_shard_fails_the_check_and_is_named_with_it(self):
        reports = self.sliced()
        reports[3] = self.report(fixture("partitioned_failing"), shard=3, outcome="failure")
        errors = self.errors(self.assertFails(reports, result="failure"))
        self.assertTrue(
            any(full("a_failing_test") in l and "shard 3" in l for l in errors), errors)

    def test_a_killed_shard_fails_the_check_and_names_the_hung_test(self):
        reports = self.sliced()
        reports[2] = self.report(fixture("partitioned_cut_off"), shard=2, outcome="cancelled")
        errors = self.errors(self.assertFails(reports, result="failure"))
        self.assertTrue(any("a_hanging_test" in l and "shard 2" in l for l in errors), errors)


# ----------------------------------------------------------------------------------- the workflow

CI_YML = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")


def load(name):
    spec = importlib.util.spec_from_file_location(name, str(ROOT / "scripts" / (name + ".py")))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def shard_counts(ci_yml):
    """Everywhere ci.yml writes down how many Rust shards there are."""
    job = hg._job(ci_yml, "rust-test-shard")
    plan = hg._run_script(hg._step(job, "Plan this shard"))
    matrix = re.search(r"(?m)^        shard: \[(.*)\]$", job).group(1).split(",")
    return {
        "matrix": len(matrix),
        "name": [int(n) for n in re.findall(r"Rust tests shard \{0\}/(\d+)", re.search(r"(?m)^    name: .*$", job).group(0))],
        "plan --shards": int(re.search(r"--shards (\d+)", plan).group(1)),
        "accepted slices": [int(n) for n in re.search(r"slice:\[1-(\d+)\]/(\d+)", plan).groups()],
    }


class ShardCountTests(unittest.TestCase):
    def assert_all_agree(self, counts):
        flat = [n for c in counts.values() for n in (c if isinstance(c, list) else [c])]
        self.assertEqual(set(flat), {load("ci_rust_shards").SHARD_COUNT}, counts)

    def test_the_workflow_the_script_and_ci_remote_agree(self):
        self.assert_all_agree({**shard_counts(CI_YML), "ci_remote": load("ci_remote").RUST_SHARD_COUNT})

    def test_a_count_changed_in_one_place_is_noticed(self):
        job = hg._job(CI_YML, "rust-test-shard")
        for old, new in (("shard: [1, 2, 3, 4]", "shard: [1, 2, 3]"), ("--shards 4", "--shards 5"),
                         ("slice:[1-4]/4", "slice:[1-4]/5"), ("shard {0}/4'", "shard {0}/3'")):
            with self.subTest(old=old):
                self.assertIn(old, job)
                with self.assertRaises(AssertionError):
                    self.assert_all_agree(shard_counts(CI_YML.replace(job, job.replace(old, new, 1))))


class StepRunTests(Case):
    """The real `run:` text of the steps, in bash, with the outputs of one step fed to the next."""

    SMALL = "--test graph_client --test zz_fixture"

    def step(self, job, name, cwd=ROOT, shell=("bash", "-e"), **env):
        step = hg._step(hg._job(CI_YML, job), name)
        script = hg._step_key(step, "run")
        script = hg._run_script(step) if script == "|" else script
        output = self.tmp / "github_output"
        output.write_text("")
        done = subprocess.run(
            list(shell) + ["-c", script], cwd=str(cwd), capture_output=True, text=True, timeout=60,
            env={"PATH": os.environ["PATH"], "RUNNER_TEMP": str(self.tmp), "GITHUB_OUTPUT": str(output), **env},
        )
        return done, dict(l.split("=", 1) for l in output.read_text().splitlines())

    def setUp(self):
        super().setUp()
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)

    def plan(self, shard, args):
        done, out = self.step("rust-test-shard", "Plan this shard", SHARD=str(shard), ARGS=args)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        return out

    def test_the_plan_step_publishes_each_mode(self):
        on, off = "true", "false"
        many = " ".join("--test t%d" % n for n in range(41))
        for args, shard, mode, partition, run, doc in (
            ("", 1, "partitioned", "slice:1/4", on, on),
            ("", 4, "partitioned", "slice:4/4", on, off),
            ("--lib --bins", 2, "partitioned", "slice:2/4", on, off),
            (many, 3, "partitioned", "slice:3/4", on, off),
            (self.SMALL, 1, "single", "", on, on),
            (self.SMALL, 2, "idle", "", off, off),
        ):
            with self.subTest(args=args[:20], shard=shard):
                self.assertEqual(self.plan(shard, args),
                                 {"mode": mode, "partition": partition, "run": run, "doc": doc})

    def test_the_plan_step_fails_and_publishes_nothing_on_anything_unexpected(self):
        (self.tmp / "scripts").mkdir()
        good = "mode=partitioned\npartition=slice:1/4\nrun=true\ndoc=true"
        for label, stub in (
            ("a crash", "raise SystemExit(1)"),
            ("a failure after a good answer", "print(%r); raise SystemExit(1)" % good),
            ("no output", ""),
            ("another partition", "print(%r)" % good.replace("slice", "count")),
            ("an unknown mode", "print(%r)" % good.replace("partitioned", "all")),
            ("an extra line", "print(%r)" % (good + "\nargs=")),
        ):
            with self.subTest(label=label):
                (self.tmp / "scripts" / "ci_rust_shards.py").write_text(stub + "\n")
                done, out = self.step("rust-test-shard", "Plan this shard", cwd=self.tmp, SHARD="1", ARGS="")
                self.assertNotEqual(done.returncode, 0)
                self.assertEqual(out, {})

    def run_test_step(self, args, partition, status=0):
        """The arguments nextest gets, and the step's exit status."""
        fake = self.tmp / "bin"
        fake.mkdir(exist_ok=True)
        (fake / "cargo").write_text('#!/bin/sh\nfor a in "$@"; do echo "[$a]"; done\nexit %d\n' % status)
        (fake / "cargo").chmod(0o755)
        done, _ = self.step("rust-test-shard", "Test", shell=("bash", "-e", "-o", "pipefail"),
                            PATH="%s:%s" % (fake, os.environ["PATH"]), RUST_TEST_ARGS=args, RUST_TEST_PARTITION=partition)
        return re.findall(r"\[(.*)\]", done.stdout), done.returncode

    def test_the_test_step_passes_the_slice_only_when_there_is_one(self):
        base = ["nextest", "run", "--no-fail-fast"]
        self.assertEqual(self.run_test_step("", "slice:3/4"), (base + ["--partition", "slice:3/4"], 0))
        self.assertEqual(self.run_test_step(self.SMALL, ""), (base + self.SMALL.split(), 0))

    def test_the_test_step_fails_when_nextest_does(self):
        self.assertEqual(self.run_test_step("", "slice:1/4", status=100)[1], 100)

    def verdict(self, args, logs, outcome="success", result="success"):
        """Plan and report four shards with the workflow's own steps, then run its aggregate step."""
        reports = self.tmp / "rust-shard-reports"
        reports.mkdir(exist_ok=True)
        for shard in SHARDS:
            plan = self.plan(shard, args)
            if plan["run"] == "true":
                (self.tmp / "nextest.log").write_text(fixture(logs[shard]), encoding="utf-8")
            done, _ = self.step("rust-test-shard", "Write shard report", SHARD=str(shard), MODE=plan["mode"], ARGS=args,
                                PARTITION=plan["partition"], TEST_OUTCOME=outcome if plan["run"] == "true" else "skipped")
            self.assertEqual(done.returncode, 0, done.stderr)
            (self.tmp / ("rust-shard-%d.json" % shard)).rename(reports / ("rust-shard-%d.json" % shard))
        (self.tmp / "scripts").mkdir(exist_ok=True)
        (self.tmp / "scripts" / SCRIPT.name).write_bytes(SCRIPT.read_bytes())
        return self.step("rust-test", "Every Rust test shard must have run and passed", cwd=self.tmp,
                         CODE="true", SHARDS=result)[0]

    def test_the_steps_together_pass_a_partitioned_and_a_single_run(self):
        for args, logs in (("", dict.fromkeys(SHARDS, "partitioned_green")), (self.SMALL, {1: "single"})):
            with self.subTest(args=args):
                done = self.verdict(args, logs)
                self.assertEqual(done.returncode, 0, done.stdout + done.stderr)

    def test_the_steps_together_fail_and_name_the_failing_test(self):
        logs = {1: "partitioned_failing", 2: "partitioned_aborted", 3: "partitioned_failing", 4: "partitioned_aborted"}
        done = self.verdict("", logs, outcome="failure", result="failure")
        self.assertEqual(done.returncode, 1)
        self.assertRegex(done.stdout, r"(?m)^::error::.*shard 2.*nostromo::zz_fixture an_aborting_test$")


if __name__ == "__main__":
    unittest.main()
