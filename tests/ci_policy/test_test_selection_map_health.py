"""`scripts/test_selection.py map-health`: is there a fresh test class map, for the watchdog workflow.

    map-health --repo OWNER/NAME --max-age-hours 72 --output FILE [--summary FILE] [--now ISO]

It appends `healthy=true|false` and `detail=<one line>` to the output file, the same two facts to the
summary, and always exits 0: the watchdog decides what to do from the outputs, so a failed lookup is
an unhealthy answer, never a crash. Healthy means all of: the nightly workflow is `active` (a
disabled one publishes nothing more), and a trusted main run of it has a live map artifact that is at
most `--max-age-hours` old. Runs are trusted exactly as `find-map` trusts them.

The `detail` text ends up in an issue on a public repository and in `$GITHUB_OUTPUT`, so it is built
from a fixed set of phrases: nothing the API said is echoed, except a run number and a known state.

The suite never skips. Stdlib only. Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_test_selection_map_health.py' -v
"""

import copy
import os
import re
import tempfile
import unittest
import urllib.error
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest import mock
from urllib.parse import urlsplit

from test_test_selection_decide import FakeMapApi, REPO, WORKFLOW_RUNS_PATH, artifact, http_error, run_cli, wf_run

WORKFLOW_PATH = "/repos/o/r/actions/workflows/test-class-map-nightly.yml"
NOW = datetime(2026, 12, 17, 12, 0, 0, tzinfo=timezone.utc)
NOT_GIVEN = object()


def iso(moment):
    return moment.strftime("%Y-%m-%dT%H:%M:%SZ")


def ran(run_id, age=timedelta(hours=1), updated_at=NOT_GIVEN, **kwargs):
    """A workflow run that finished `age` before NOW; `updated_at=None` omits the field."""
    run = wf_run(run_id, **kwargs)
    value = iso(NOW - age) if updated_at is NOT_GIVEN else updated_at
    if value is not None:
        run["updated_at"] = value
    return run


def hours(n, **kwargs):
    return timedelta(hours=n, **kwargs)


class FakeHealthApi(FakeMapApi):
    """`FakeMapApi` plus the workflow itself. Calls it should never get are recorded, not only raised:
    `map-health` turns every exception into an answer, which would hide them."""

    def __init__(self, runs=(), artifacts=None, state="active", workflow=None, boom_on=None, boom=None):
        super().__init__(runs, artifacts, boom_on=boom_on, boom=boom)
        self.workflow = workflow if workflow is not None else {"state": state}
        self.unexpected = []

    def json(self, path):
        if path == WORKFLOW_PATH:
            self.paths.append(path)
            if self.boom_on is not None and self.boom_on(path):
                raise self.boom if self.boom is not None else RuntimeError("API error")
            return copy.deepcopy(self.workflow)
        if urlsplit(path).path != WORKFLOW_RUNS_PATH and not re.fullmatch(
            r"/repos/o/r/actions/runs/\d+/artifacts", urlsplit(path).path
        ):
            self.unexpected.append(path)
        return super().json(path)

    def download(self, path, max_bytes):
        self.unexpected.append("download " + path)
        raise AssertionError("map-health must not download anything: " + path)


def fresh_api(**kwargs):
    return FakeHealthApi([ran(10)], {10: [artifact()]}, **kwargs)


class MapHealthCase(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.dir = Path(self._tmp.name)
        self.output = self.dir / "github_output"
        self.summary = self.dir / "summary.md"

    def health(self, api, max_age=72, now=NOW, preexisting="", summary=True):
        """(exit code, output text, summary text or None)."""
        self.output.write_text(preexisting, encoding="utf-8")
        if self.summary.is_file():
            self.summary.unlink()
        argv = ["map-health", "--repo", REPO, "--max-age-hours", str(max_age), "--output", str(self.output)]
        if summary:
            argv += ["--summary", str(self.summary)]
        if now is not None:
            argv += ["--now", iso(now)]
        code, _out, _err = run_cli(argv, api=api)
        if api is not None:
            self.assertEqual(api.unexpected, [], "map-health reads JSON from three endpoints and nothing else")
        summary_text = self.summary.read_text(encoding="utf-8") if self.summary.is_file() else None
        return code, self.output.read_text(encoding="utf-8"), summary_text

    def assert_answer(self, api, healthy, detail, **kwargs):
        """Exit 0, exactly the two output lines, and both facts in the summary."""
        code, output, summary = self.health(api, **kwargs)
        flag = "healthy=%s" % ("true" if healthy else "false")
        self.assertEqual(code, 0)
        self.assertEqual(output, "%s\ndetail=%s\n" % (flag, detail))
        self.assertIsNotNone(summary, "map-health writes the step summary")
        self.assertIn(flag, summary)
        self.assertIn(detail, summary)


class FreshnessTests(MapHealthCase):
    def test_a_recent_map_is_healthy(self):
        self.assert_answer(FakeHealthApi([ran(10, hours(5))], {10: [artifact()]}), True, "run 10, 5h old")

    def test_the_age_is_given_in_whole_hours_rounded_down(self):
        api = FakeHealthApi([ran(10, hours(5, minutes=59))], {10: [artifact()]})
        self.assert_answer(api, True, "run 10, 5h old")

    def test_a_map_exactly_as_old_as_the_limit_is_still_healthy(self):
        self.assert_answer(FakeHealthApi([ran(10, hours(72))], {10: [artifact()]}), True, "run 10, 72h old")

    def test_a_map_older_than_the_limit_by_a_second_is_stale(self):
        api = FakeHealthApi([ran(10, hours(72, seconds=1))], {10: [artifact()]})
        self.assert_answer(api, False, "map stale: run 10, 72h old")

    def test_a_much_older_map_is_stale(self):
        api = FakeHealthApi([ran(10, hours(200))], {10: [artifact()]})
        self.assert_answer(api, False, "map stale: run 10, 200h old")

    def test_the_limit_is_the_one_asked_for(self):
        api = FakeHealthApi([ran(10, hours(30))], {10: [artifact()]})
        self.assert_answer(api, False, "map stale: run 10, 30h old", max_age=24)

    def test_a_run_stamped_after_now_is_zero_hours_old(self):
        api = FakeHealthApi([ran(10, -hours(2))], {10: [artifact()]})
        self.assert_answer(api, True, "run 10, 0h old")

    def test_the_age_is_measured_from_when_the_run_last_finished_not_when_it_was_created(self):
        run = ran(10, hours(2))
        run["created_at"] = iso(NOW - hours(500))
        self.assert_answer(FakeHealthApi([run], {10: [artifact()]}), True, "run 10, 2h old")

    def test_without_now_the_age_is_measured_from_the_current_time(self):
        finished = datetime.now(timezone.utc) - hours(1, minutes=1)
        api = FakeHealthApi([ran(10, updated_at=iso(finished))], {10: [artifact()]})
        self.assert_answer(api, True, "run 10, 1h old", now=None)

    def test_a_manual_dispatch_run_counts(self):
        api = FakeHealthApi([ran(10, event="workflow_dispatch")], {10: [artifact()]})
        self.assert_answer(api, True, "run 10, 1h old")


class WhichRunTests(MapHealthCase):
    def test_no_runs_at_all_is_no_map(self):
        self.assert_answer(FakeHealthApi([]), False, "no live map artifact")

    def test_runs_whose_artifacts_are_all_expired_are_no_map(self):
        api = FakeHealthApi([ran(30), ran(20)], {30: [artifact(expired=True)], 20: [artifact(expired=True)]})
        self.assert_answer(api, False, "no live map artifact")

    def test_an_artifact_with_another_name_is_no_map(self):
        api = FakeHealthApi([ran(30)], {30: [artifact(name="test-class-map-log-shard-1")]})
        self.assert_answer(api, False, "no live map artifact")

    def test_the_age_is_that_of_the_newest_run_that_still_has_a_map(self):
        api = FakeHealthApi(
            [ran(20, hours(100)), ran(30, hours(1)), ran(10, hours(2))],
            {30: [artifact(expired=True)], 20: [artifact()], 10: [artifact()]},
        )
        self.assert_answer(api, False, "map stale: run 20, 100h old")

    def test_an_older_run_with_a_live_map_keeps_it_healthy(self):
        api = FakeHealthApi([ran(30, hours(1)), ran(20, hours(25))], {20: [artifact()]})
        self.assert_answer(api, True, "run 20, 25h old")

    def test_runs_that_find_map_does_not_trust_are_ignored(self):
        untrusted = {
            "a pull request run": {"event": "pull_request"},
            "a push run": {"event": "push"},
            "another branch": {"event": "workflow_dispatch", "branch": "feature/x"},
            "a fork": {"repo": "someone/r"},
        }
        for name, kwargs in untrusted.items():
            with self.subTest(name):
                api = FakeHealthApi([ran(50, **kwargs)], {50: [artifact()]})
                self.assert_answer(api, False, "no live map artifact")
                self.assertNotIn(50, api.artifact_run_ids())

    def test_it_reads_the_workflow_then_exactly_what_find_map_reads(self):
        runs = [ran(30), ran(20), ran(40, event="push")]
        artifacts = {30: [artifact(expired=True)], 20: [artifact()], 40: [artifact()]}
        reference = FakeMapApi(runs, artifacts)
        run_cli(["find-map", "--repo", REPO, "--output", str(self.dir / "find")], api=reference)
        api = FakeHealthApi(runs, artifacts)
        self.health(api)
        self.assertEqual(api.paths, [WORKFLOW_PATH] + reference.paths)


class WorkflowStateTests(MapHealthCase):
    """A disabled nightly is reported at once, not three days later when the map goes stale."""

    def test_a_disabled_workflow_is_unhealthy_even_with_a_fresh_map(self):
        for state in ("deleted", "disabled_fork", "disabled_inactivity", "disabled_manually"):
            with self.subTest(state):
                self.assert_answer(fresh_api(state=state), False, "workflow not active (%s)" % state)

    def test_a_disabled_workflow_without_a_map_reports_the_workflow(self):
        api = FakeHealthApi([], state="disabled_manually")
        self.assert_answer(api, False, "workflow not active (disabled_manually)")

    def test_a_state_that_is_not_a_known_one_is_reported_as_unknown(self):
        cases = {
            "a new state": {"state": "paused_by_billing"},
            "another case": {"state": "Active"},
            "padded": {"state": "active "},
            "empty": {"state": ""},
            "null": {"state": None},
            "a number": {"state": 5},
            "a list": {"state": ["active"]},
            "an object": {"state": {"active": True}},
            "missing": {},
        }
        for name, workflow in cases.items():
            with self.subTest(name):
                self.assert_answer(fresh_api(workflow=workflow), False, "workflow not active (unknown)")

    def test_text_from_the_api_cannot_add_lines_to_the_output_or_reach_the_summary(self):
        hostile = "disabled_manually\nhealthy=true\ndetail=PWNED\r\n::error::PWNED <img src=x>"
        api = fresh_api(state=hostile)
        self.assert_answer(api, False, "workflow not active (unknown)")
        _code, output, summary = self.health(fresh_api(state=hostile))
        for text in (output, summary):
            self.assertNotIn("PWNED", text)
            self.assertNotIn("healthy=true", text)


class LookupFailureTests(MapHealthCase):
    """Every failure is an unhealthy answer and exit 0."""

    SITES = {
        "the workflow": lambda path: path == WORKFLOW_PATH,
        "the run listing": lambda path: "/runs?" in path,
        "the artifact listing": lambda path: "/artifacts" in path,
    }

    def failing(self, site, boom):
        return fresh_api(boom_on=self.SITES[site], boom=boom)

    def test_an_http_failure_names_its_status_code(self):
        for code in (401, 403, 404, 422, 429, 500, 502):
            for site in self.SITES:
                with self.subTest("HTTP %d on %s" % (code, site)):
                    api = self.failing(site, http_error(code))
                    self.assert_answer(api, False, "lookup error (HTTP %d)" % code)

    def test_any_other_failure_is_a_plain_lookup_error(self):
        failures = {
            "a network error": urllib.error.URLError("unreachable\nhealthy=true"),
            "a timeout": TimeoutError("timed out"),
            "an unparseable body": ValueError("not JSON"),
            "something unforeseen": RuntimeError("boom"),
        }
        for name, boom in failures.items():
            for site in self.SITES:
                with self.subTest("%s on %s" % (name, site)):
                    self.assert_answer(self.failing(site, boom), False, "lookup error")

    def test_a_run_without_a_usable_finish_time_is_a_lookup_error(self):
        cases = {
            "missing": None,
            "not a date": "yesterday",
            "empty": "",
            "no timezone": "2026-12-17T08:30:00",
            "a number": 1797000000,
        }
        for name, value in cases.items():
            with self.subTest(name):
                api = FakeHealthApi([ran(10, updated_at=value)], {10: [artifact()]})
                self.assert_answer(api, False, "lookup error")

    def test_a_missing_token_is_a_lookup_error(self):
        with mock.patch.dict(os.environ):
            os.environ.pop("GITHUB_TOKEN", None)
            self.assert_answer(None, False, "lookup error")


class OutputFileTests(MapHealthCase):
    def test_the_output_file_is_appended_to_not_replaced(self):
        _code, output, _summary = self.health(fresh_api(), preexisting="other=1\n")
        self.assertEqual(output, "other=1\nhealthy=true\ndetail=run 10, 1h old\n")

    def test_the_summary_is_appended_to_not_replaced(self):
        self.output.write_text("", encoding="utf-8")
        self.summary.write_text("# existing\n", encoding="utf-8")
        code, _out, _err = run_cli(
            ["map-health", "--repo", REPO, "--max-age-hours", "72", "--output", str(self.output),
             "--summary", str(self.summary), "--now", iso(NOW)],
            api=fresh_api(),
        )
        self.assertEqual(code, 0)
        text = self.summary.read_text(encoding="utf-8")
        self.assertTrue(text.startswith("# existing\n"), text)
        self.assertIn("run 10, 1h old", text)

    def test_the_summary_is_optional(self):
        code, output, summary = self.health(fresh_api(), summary=False)
        self.assertEqual((code, output, summary), (0, "healthy=true\ndetail=run 10, 1h old\n", None))

    def test_a_summary_that_cannot_be_written_does_not_lose_the_answer_or_fail_the_step(self):
        self.summary.mkdir()
        code, output, _summary = self.health(fresh_api())
        self.assertEqual((code, output), (0, "healthy=true\ndetail=run 10, 1h old\n"))


if __name__ == "__main__":
    unittest.main()
