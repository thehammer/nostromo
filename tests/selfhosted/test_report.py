"""`scripts/ci_runner_report.py`: the macOS runner report split by pool (self-hosted VMs vs
GitHub-hosted), used to judge each rollout stage of the self-hosted pool.

Pure functions are tested with small inline jobs; `main()` runs end to end against a fake GitHub
API that serves the JSON under tests/selfhosted/fixtures/report/ (21 runs, 27 jobs: the green
Python jobs of both pools, every kind of non-green Swift job, flake scenarios and a scheduled run).

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import importlib.util
import io
import json
import os
import re
import unittest
import urllib.error
import urllib.parse
from contextlib import redirect_stderr, redirect_stdout

import selfhosted_fakes as fk

SCRIPT = os.path.join(fk.REPO_ROOT, "scripts", "ci_runner_report.py")
REPORT_FIXTURES = os.path.join(fk.FIXTURES, "report")
NOW = 1796688000.0  # 2026-12-08T00:00:00Z

PY = "Python tooling tests (macOS-only set)"
SWIFT = "Swift tests (Mac app) (1/3)"
KIT = "Swift tests (NostromoKit)"

SELF = ["nostromo-macos-vm"]
HOSTED = ["macos-26"]


def load_report():
    spec = importlib.util.spec_from_file_location("ci_runner_report", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


report = load_report()


def load(name):
    with open(os.path.join(REPORT_FIXTURES, name), "r", encoding="utf-8") as f:
        return json.load(f)


class FakeApi(object):
    """`api(path) -> json` over the fixture files, with GitHub's page/per_page slicing."""

    def __init__(self, runs=None, jobs=None, annotations=None):
        self.runs = runs if runs is not None else load("runs.json")["workflow_runs"]
        if jobs is None:
            jobs = {r["id"]: load("jobs_%d.json" % r["id"])["jobs"] for r in self.runs}
        self.jobs = jobs
        self.annotations = annotations if annotations is not None else load("annotations.json")
        self.paths = []

    def __call__(self, path):
        self.paths.append(path)
        parts = urllib.parse.urlsplit(path)
        query = urllib.parse.parse_qs(parts.query)
        page = int((query.get("page") or ["1"])[0])
        size = int((query.get("per_page") or ["30"])[0])

        def sliced(items):
            return items[(page - 1) * size:page * size]

        m = re.match(r"^/repos/[^/]+/[^/]+/actions/workflows/[^/]+/runs$", parts.path)
        if m:
            return {"workflow_runs": sliced(self.runs)}
        m = re.match(r"^/repos/[^/]+/[^/]+/actions/runs/([0-9]+)/jobs$", parts.path)
        if m:
            return {"jobs": sliced(self.jobs.get(int(m.group(1)), []))}
        m = re.match(r"^/repos/[^/]+/[^/]+/check-runs/([0-9]+)/annotations$", parts.path)
        if m:
            return self.annotations.get(m.group(1), [])
        raise AssertionError("unmodelled API path %s" % path)

    def paths_matching(self, pattern):
        return [p for p in self.paths if re.search(pattern, p)]


def run_main(argv, api, now=NOW):
    out, err = io.StringIO(), io.StringIO()
    try:
        with redirect_stderr(err), redirect_stdout(io.StringIO()):
            code = report.main(argv, api=api, out=out, now=now)
    except SystemExit as exc:
        code = exc.code
    return code, out.getvalue(), err.getvalue()


def table_rows(text, pool):
    """{job name: [cells after the name]} of the `### <pool>` table."""
    section = text.split("### %s\n" % pool, 1)[1]
    section = re.split(r"\n### ", section, maxsplit=1)[0]
    rows = {}
    for line in section.splitlines():
        m = re.match(r"^\| `(.+?)` \| (.*) \|$", line)
        if m:
            rows[m.group(1)] = [c.strip() for c in m.group(2).split("|")]
    return rows


def job(jid, name=SWIFT, labels=SELF, conclusion="success", sha="a" * 40, run_id=1, attempt=1,
        runner="MINI1-s1-abcd", steps=True, created="2026-12-03T10:00:00Z", started="2026-12-03T10:01:00Z",
        completed="2026-12-03T10:21:00Z"):
    return {"id": jid, "name": name, "labels": labels, "conclusion": conclusion, "head_sha": sha,
            "run_id": run_id, "run_attempt": attempt, "runner_name": runner,
            "steps": [{"name": "Set up job"}] if steps else [], "created_at": created,
            "started_at": started, "completed_at": completed}


class PoolOfTests(unittest.TestCase):
    def test_the_label_decides_the_pool(self):
        cases = [
            (["nostromo-macos-vm"], "self-hosted"),
            (["self-hosted", "macOS", "nostromo-macos-vm"], "self-hosted"),
            (["macos-26"], "hosted"),
            (["macos-15-xlarge"], "hosted"),
            (["macos-latest"], "hosted"),
            (["ubuntu-24.04"], None),
            (["ubuntu-latest", "x64"], None),
            ([], None),
        ]
        for labels, pool in cases:
            with self.subTest(labels=labels):
                self.assertEqual(report.pool_of({"labels": labels}), pool)

    def test_a_job_without_labels_is_in_no_pool(self):
        self.assertIsNone(report.pool_of({}))


class PercentileTests(unittest.TestCase):
    def test_linear_interpolation_between_closest_ranks(self):
        self.assertAlmostEqual(report.percentile([1, 2, 3, 4], 50), 2.5)
        self.assertAlmostEqual(report.percentile([1, 2, 3, 4], 90), 3.7)
        self.assertAlmostEqual(report.percentile([10, 20], 90), 19.0)
        self.assertAlmostEqual(report.percentile([1, 3, 5, 11], 50), 4.0)
        self.assertAlmostEqual(report.percentile([1, 3, 5, 11], 90), 9.2)

    def test_the_input_need_not_be_sorted_and_is_not_modified(self):
        values = [50, 20, 40, 30]
        self.assertAlmostEqual(report.percentile(values, 50), 35.0)
        self.assertEqual(values, [50, 20, 40, 30])

    def test_edges(self):
        self.assertIsNone(report.percentile([], 50))
        self.assertEqual(report.percentile([7], 50), 7)
        self.assertEqual(report.percentile([7], 90), 7)
        self.assertEqual(report.percentile([1, 2, 3], 0), 1)
        self.assertEqual(report.percentile([1, 2, 3], 100), 3)


class ClassifyTests(unittest.TestCase):
    def kind(self, messages=(), **fields):
        return report.classify(job(1, **fields), list(messages))

    def test_a_successful_job_is_green_and_a_skipped_one_is_skipped(self):
        self.assertEqual(self.kind(conclusion="success"), "green")
        self.assertEqual(self.kind(conclusion="skipped"), "skipped")

    def test_a_test_or_build_failure_is_a_failure(self):
        self.assertEqual(self.kind(["Process completed with exit code 1."], conclusion="failure"), "failure")

    def test_a_lost_runner_is_lost_however_the_job_ended(self):
        self.assertEqual(self.kind(["The self-hosted runner: X lost communication with the server."],
                                   conclusion="failure"), "lost")
        self.assertEqual(self.kind(["The runner has received a shutdown signal."], conclusion="cancelled"), "lost")
        self.assertEqual(self.kind(["The job was not acquired by Runner of type self-hosted even after "
                                    "multiple attempts"], conclusion="failure"), "lost")

    def test_a_cancelled_job_with_no_runner_and_no_steps_is_lost(self):
        self.assertEqual(self.kind(conclusion="cancelled", runner=None, steps=False), "lost")

    def test_a_cancelled_job_that_did_run_is_not_lost(self):
        self.assertNotEqual(self.kind(conclusion="cancelled"), "lost")

    def test_a_job_cancelled_by_a_newer_push_is_superseded_even_without_a_runner(self):
        msg = "Canceling since a higher priority waiting request for 'CI-refs/heads/x' exists"
        self.assertEqual(self.kind([msg], conclusion="cancelled", runner=None, steps=False), "superseded")
        self.assertEqual(self.kind([msg], conclusion="cancelled"), "superseded")

    def test_step_timeouts(self):
        self.assertEqual(self.kind(conclusion="timed_out"), "timeout")
        self.assertEqual(self.kind(["The job running on runner X has exceeded the maximum execution time of "
                                    "90 minutes."], conclusion="failure"), "timeout")


class SummarizeTests(unittest.TestCase):
    def test_linux_jobs_and_skipped_jobs_are_left_out(self):
        rows = report.summarize([job(1, labels=["ubuntu-24.04"]), job(2, conclusion="skipped"),
                                 job(3)], {})
        self.assertEqual(list(rows), [("self-hosted", SWIFT)])
        self.assertEqual(rows[("self-hosted", SWIFT)]["jobs"], 1)


class FlakeTests(unittest.TestCase):
    def flakes(self, jobs, annotations=None):
        return report.flakes(jobs, annotations or {})

    def test_a_failure_then_green_on_a_later_attempt_of_the_same_commit_is_a_flake(self):
        result = self.flakes([job(1, conclusion="failure", attempt=1), job(2, attempt=2)],
                             {1: ["Process completed with exit code 1."]})
        self.assertEqual(result["self-hosted"], (1, 1))
        self.assertEqual(result["hosted"], (0, 0))

    def test_a_lost_runner_then_green_is_not_a_flake_and_is_not_a_failure_either(self):
        result = self.flakes([job(1, conclusion="failure", attempt=1), job(2, attempt=2)],
                             {1: ["The job was not acquired by Runner of type self-hosted"]})
        self.assertEqual(result["self-hosted"], (0, 0))

    def test_a_timeout_then_green_is_not_a_flake(self):
        result = self.flakes([job(1, conclusion="timed_out", attempt=1), job(2, attempt=2)])
        self.assertEqual(result["self-hosted"], (0, 0))

    def test_a_failure_that_never_goes_green_counts_as_a_failure_but_not_a_flake(self):
        result = self.flakes([job(1, conclusion="failure", attempt=1), job(2, conclusion="failure", attempt=2)],
                             {1: ["exit code 1"], 2: ["exit code 1"]})
        self.assertEqual(result["self-hosted"], (0, 1))

    def test_green_before_the_failure_does_not_make_it_a_flake(self):
        result = self.flakes([job(1, attempt=1), job(2, conclusion="failure", attempt=2)],
                             {2: ["exit code 1"]})
        self.assertEqual(result["self-hosted"], (0, 1))

    def test_a_green_run_of_a_different_commit_or_job_is_not_a_re_run(self):
        result = self.flakes([job(1, conclusion="failure", sha="a" * 40), job(2, sha="b" * 40),
                              job(3, name="Other job", attempt=2, sha="a" * 40)], {1: ["exit code 1"]})
        self.assertEqual(result["self-hosted"], (0, 1))

    def test_the_flake_belongs_to_the_pool_of_the_failure(self):
        result = self.flakes([job(1, conclusion="failure", attempt=1, labels=SELF),
                              job(2, attempt=2, labels=HOSTED, runner="GitHub Actions 3")],
                             {1: ["exit code 1"]})
        self.assertEqual(result["self-hosted"], (1, 1))
        self.assertEqual(result["hosted"], (0, 0))

    def test_attempts_are_ordered_by_run_and_attempt_not_by_list_position(self):
        result = self.flakes([job(2, attempt=2), job(1, conclusion="failure", attempt=1)], {1: ["exit code 1"]})
        self.assertEqual(result["self-hosted"], (1, 1))


class ReportEndToEndTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.api = FakeApi()
        cls.code, cls.out, cls.err = run_main(["--repo", "acme/widgets", "--since", "7"], cls.api)

    def test_it_succeeds_and_prints_one_table_per_pool(self):
        self.assertEqual(self.code, 0, self.err)
        self.assertIn("### self-hosted\n", self.out)
        self.assertIn("### hosted\n", self.out)
        self.assertLess(self.out.index("### self-hosted"), self.out.index("### hosted"))

    def test_jobs_are_split_between_the_pools_and_linux_jobs_are_excluded(self):
        self.assertEqual(sorted(table_rows(self.out, "self-hosted")), sorted([PY, SWIFT, KIT]))
        self.assertEqual(sorted(table_rows(self.out, "hosted")), sorted([PY, KIT]))
        self.assertNotIn("Rust tests", self.out)

    def test_queue_wait_and_green_run_time_percentiles_per_pool(self):
        own = table_rows(self.out, "self-hosted")[PY]
        self.assertEqual(own[0], "4")
        self.assertEqual(own[1], "4.0 / 9.2", "queue wait p50 / p90 in minutes (waits 1, 3, 5, 11)")
        self.assertEqual(own[2], "35.0 / 47.0", "green run time p50 / p90 (20, 30, 40, 50)")
        hosted = table_rows(self.out, "hosted")[PY]
        self.assertEqual(hosted[0], "2")
        self.assertEqual(hosted[1], "6.0 / 7.6")
        self.assertEqual(hosted[2], "30.0 / 34.0")

    def test_runner_minutes_sum_every_job_that_ran_including_failures_and_timeouts(self):
        self.assertEqual(table_rows(self.out, "self-hosted")[PY][3], "140")
        self.assertEqual(table_rows(self.out, "hosted")[PY][3], "60")
        self.assertEqual(table_rows(self.out, "self-hosted")[SWIFT][3], "125", "20 + 10 + 90 + 5; unstarted jobs add 0")

    def test_each_outcome_is_counted_in_its_own_column(self):
        # cells: jobs, queue, run, minutes, green, failure, timeout, lost, superseded
        swift = table_rows(self.out, "self-hosted")[SWIFT]
        self.assertEqual(swift[0], "6", "the skipped job is not counted")
        self.assertEqual(swift[4:9], ["1", "1", "1", "2", "1"])

    def test_lost_runners_include_the_annotation_and_the_cancelled_job_with_no_runner(self):
        self.assertEqual(table_rows(self.out, "self-hosted")[SWIFT][7], "2")

    def test_a_job_with_no_green_run_shows_a_dash_for_its_green_run_time(self):
        api = FakeApi(runs=[{"id": 1, "event": "push", "head_sha": "a" * 40}],
                      jobs={1: [job(1, conclusion="failure", sha="a" * 40)]},
                      annotations={"1": [{"message": "exit code 1"}]})
        _code, out, _err = run_main(["--repo", "acme/widgets"], api)
        self.assertEqual(table_rows(out, "self-hosted")[SWIFT][2], "- / -")

    def test_flake_rate_is_reported_per_pool(self):
        self.assertIn("Flake rate (self-hosted): 2 of 4", self.out)
        self.assertIn("(50%)", self.out)
        self.assertIn("Flake rate (hosted): 1 of 3", self.out)
        self.assertIn("(33%)", self.out)

    def test_the_scheduled_run_is_ignored(self):
        self.assertEqual(table_rows(self.out, "self-hosted")[SWIFT][0], "6")

    def test_it_asks_for_completed_runs_of_the_window_and_every_attempt_of_every_job(self):
        runs = self.api.paths_matching(r"/actions/workflows/ci\.yml/runs")
        self.assertTrue(runs)
        query = urllib.parse.parse_qs(urllib.parse.urlsplit(runs[0]).query)
        self.assertEqual(query["status"], ["completed"])
        self.assertEqual(query["created"], [">=2026-12-01T00:00:00Z"])
        jobs = self.api.paths_matching(r"/actions/runs/[0-9]+/jobs")
        self.assertTrue(jobs)
        for path in jobs:
            self.assertIn("filter=all", path)

    def test_annotations_are_fetched_only_for_non_green_macos_jobs(self):
        asked = sorted(int(re.search(r"check-runs/([0-9]+)/", p).group(1))
                       for p in self.api.paths_matching(r"/check-runs/"))
        self.assertTrue(asked)
        green_skipped_linux_or_scheduled = {1011, 1021, 1031, 1041, 1051, 1061, 1071, 1131, 1132, 1142, 1152,
                                            1162, 1192, 1201}
        self.assertFalse(green_skipped_linux_or_scheduled & set(asked), asked)
        self.assertIn(1081, asked)


class ReportOptionsTests(unittest.TestCase):
    def test_the_workflow_and_window_are_configurable(self):
        api = FakeApi()
        code, _out, err = run_main(["--repo", "acme/widgets", "--since", "2", "--workflow", "nightly.yml"], api)
        self.assertEqual(code, 0, err)
        first = api.paths[0]
        self.assertIn("/actions/workflows/nightly.yml/runs", first)
        query = urllib.parse.parse_qs(urllib.parse.urlsplit(first).query)
        self.assertEqual(query["created"], [">=2026-12-06T00:00:00Z"])

    def test_with_no_runs_both_tables_say_so_and_flake_rates_are_not_available(self):
        code, out, _err = run_main(["--repo", "acme/widgets"], FakeApi(runs=[], jobs={}, annotations={}))
        self.assertEqual(code, 0)
        self.assertEqual(out.count("(no jobs)"), 2)
        self.assertEqual(out.count("n/a"), 2)

    def test_jobs_beyond_the_first_page_are_counted(self):
        jobs = [job(i, run_id=1, sha="a" * 40, name="Job %d" % (i % 3)) for i in range(1, 251)]
        api = FakeApi(runs=[{"id": 1, "event": "push", "head_sha": "a" * 40}], jobs={1: jobs}, annotations={})
        _code, out, _err = run_main(["--repo", "acme/widgets"], api)
        total = sum(int(cells[0]) for cells in table_rows(out, "self-hosted").values())
        self.assertEqual(total, 250)

    def test_an_invalid_repo_is_rejected_before_any_request(self):
        api = FakeApi()
        code, _out, _err = run_main(["--repo", "not-a-repo"], api)
        self.assertEqual(code, 2)
        self.assertEqual(api.paths, [])

    def test_a_repo_is_required(self):
        code, _out, _err = run_main([], FakeApi())
        self.assertEqual(code, 2)

    def test_a_network_failure_is_one_error_line_and_exit_one(self):
        def api(_path):
            raise urllib.error.URLError("network is unreachable")

        code, out, err = run_main(["--repo", "acme/widgets"], api)
        self.assertEqual(code, 1)
        self.assertEqual(len(err.strip().splitlines()), 1, err)
        self.assertEqual(out, "")


if __name__ == "__main__":
    unittest.main()
