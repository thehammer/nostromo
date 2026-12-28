"""Shared reading of `main` runs (`scripts/ci_main_runs.py`): which runs count, and which is newest.

A "push run" and a "scheduled full run" are both `CI` runs of this repository's `main`; a scheduled
full run is a dispatch made by the dispatcher workflow's own token. Everything else (a person's
dispatch, a pull request, a fork, another workflow, another branch) is neither. Tested on run JSON
shaped as GitHub returns it, with a fake API. The fake and the builders here are reused by
`test_ci_push_base.py`, `test_ci_scheduled_full.py` and `test_ci_main_alert.py`.

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_main_runs.py' -v
"""

import copy
import importlib
import json
import sys
import unittest
from pathlib import Path
from unittest import mock
from urllib.parse import parse_qs, urlsplit

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = str(ROOT / "scripts")

REPO = "o/r"
BOT = "github-actions[bot]"


def load(name):
    """A module under test, imported lazily so a missing implementation fails each test, not collection."""
    if SCRIPTS not in sys.path:
        sys.path.insert(0, SCRIPTS)
    return importlib.import_module(name)


def mr():
    return load("ci_main_runs")


def sha(n):
    return "%040x" % (0xABC000 + n)


def run(run_id, event="push", conclusion="success", status="completed", head_sha=None, actor=None, **extra):
    """One workflow run, shaped as GitHub returns it (the fields that matter)."""
    actor = actor or (BOT if event == "workflow_dispatch" else "thehammer")
    base = {
        "id": run_id,
        "name": "CI",
        "run_attempt": 1,
        "workflow_id": 7,
        "path": ".github/workflows/ci.yml",
        "event": event,
        "status": status,
        "conclusion": conclusion if status == "completed" else None,
        "head_branch": "main",
        "head_sha": head_sha or sha(run_id),
        "html_url": "https://github.com/o/r/actions/runs/%d" % run_id,
        "created_at": "2026-12-27T00:00:00Z",
        "actor": {"login": actor},
        "triggering_actor": {"login": actor},
        "repository": {"full_name": REPO},
        "head_repository": {"full_name": REPO},
    }
    base.update(extra)
    return base


def full(run_id, **kw):
    """A scheduled full run."""
    return run(run_id, event="workflow_dispatch", **kw)


class RunsApi:
    """A fake GitHub API serving the workflow-runs list (newest first, filtered and paged)."""

    def __init__(self, runs=()):
        self.runs = list(runs)
        self.calls = []

    def __call__(self, method, path, body=None):
        self.calls.append((method, path, copy.deepcopy(body)))
        if method != "GET":
            return self.write(method, path, body)
        return self.read(path)

    def write(self, method, path, body):
        raise AssertionError("unexpected write: %s %s" % (method, path))

    def read(self, path):
        parts = urlsplit(path)
        workflows = "/repos/%s/actions/workflows/" % REPO
        if parts.path.startswith(workflows) and parts.path.endswith("/runs"):
            return self.list_runs(parse_qs(parts.query))
        raise AssertionError("unexpected API call: GET %s" % path)

    def list_runs(self, query):
        found = sorted(self.runs, key=lambda r: -r["id"])
        if "event" in query:
            found = [r for r in found if r["event"] == query["event"][0]]
        if "status" in query:
            wanted = query["status"][0]
            found = [r for r in found if wanted in (r["status"], r["conclusion"])]
        per_page = int(query.get("per_page", ["30"])[0])
        page = int(query.get("page", ["1"])[0])
        chunk = found[(page - 1) * per_page: page * per_page]
        return {"total_count": len(found), "workflow_runs": copy.deepcopy(chunk)}

    def writes(self):
        return [c for c in self.calls if c[0] != "GET"]

    def run_queries(self):
        return [
            parse_qs(urlsplit(p).query)
            for _m, p, _b in self.calls
            if "/workflows/" in p and urlsplit(p).path.endswith("/runs")
        ]


class PredicateTests(unittest.TestCase):
    def assert_kind(self, r, expected):
        mod = mr()
        self.assertIs(bool(mod.is_push_run(r)), expected == "push")
        self.assertIs(bool(mod.is_scheduled_full_run(r)), expected == "full")
        self.assertEqual(mod.kind_of(r), expected)

    def test_a_push_to_main_is_a_push_run(self):
        self.assert_kind(run(1), "push")

    def test_a_dispatch_by_the_actions_bot_on_main_is_a_scheduled_full_run(self):
        self.assert_kind(full(1), "full")

    def test_everything_else_is_neither(self):
        fork = {"full_name": "someone/r"}
        rows = {
            "a person's dispatch": full(1, actor="thehammer"),
            "a dispatch with no triggering actor": full(1, triggering_actor=None),
            "a dispatch re-run by a person": full(1, triggering_actor={"login": "thehammer"}),
            "a pull request run": run(1, event="pull_request"),
            "a schedule event": run(1, event="schedule"),
            "a fork push": run(1, head_repository=fork),
            "a fork dispatch": full(1, head_repository=fork),
            "a deleted head repository": run(1, head_repository=None),
            "no repository names at all": run(1, repository={}, head_repository={}),
            "another workflow": run(1, path=".github/workflows/deep-fuzz.yml"),
            "another workflow, dispatched by the bot": full(1, path=".github/workflows/ci-scheduled-full.yml"),
            "another branch": run(1, head_branch="ci/x"),
            "a dispatch on another branch": full(1, head_branch="ci/x"),
        }
        for name, r in rows.items():
            with self.subTest(name):
                self.assert_kind(r, None)

    def test_the_workflow_is_addressed_by_its_file_name(self):
        self.assertEqual(mr().CI_WORKFLOW, "ci.yml")


class NewestGreenTests(unittest.TestCase):
    def green(self, runs, kind="push", **kw):
        api = RunsApi(runs)
        found = mr().newest_green(api, REPO, kind, **kw)
        return (found and found["id"]), api

    def test_it_returns_the_newest_successful_run_skipping_failed_cancelled_and_unfinished_ones(self):
        runs = [
            run(1), run(2), run(3, conclusion="failure"), run(4, conclusion="cancelled"),
            run(5, status="in_progress"), run(6, status="queued"), run(7, conclusion="skipped"),
        ]
        self.assertEqual(self.green(runs)[0], 2)

    def test_it_returns_none_when_nothing_is_green(self):
        self.assertIsNone(self.green([run(1, conclusion="failure")])[0])
        self.assertIsNone(self.green([])[0])

    def test_each_kind_only_counts_its_own_runs(self):
        runs = [full(1), run(2), full(3, actor="thehammer"), run(4, event="pull_request"),
                run(5, head_repository={"full_name": "x/r"})]
        self.assertEqual(self.green(runs, "push")[0], 2)
        self.assertEqual(self.green(runs, "full")[0], 1)

    def test_before_id_looks_only_at_older_runs(self):
        runs = [run(1), run(2), run(3)]
        self.assertEqual(self.green(runs, before_id=3)[0], 2)
        self.assertIsNone(self.green(runs, before_id=1)[0])

    def test_the_query_asks_for_the_ci_workflow_runs_of_main_for_that_event(self):
        for kind, event in (("push", "push"), ("full", "workflow_dispatch")):
            with self.subTest(kind):
                _, api = self.green([], kind)
                ((method, path, _),) = api.calls
                self.assertEqual(method, "GET")
                self.assertEqual(urlsplit(path).path, "/repos/o/r/actions/workflows/ci.yml/runs")
                query = parse_qs(urlsplit(path).query)
                self.assertEqual(
                    [query["event"], query["branch"], query["per_page"], query["page"]],
                    [[event], ["main"], ["100"], ["1"]],
                )

    def test_a_green_run_on_the_second_page_is_found(self):
        runs = [run(1)] + [run(i, conclusion="failure") for i in range(2, 102)]
        found, api = self.green(runs)
        self.assertEqual(found, 1)
        self.assertEqual([q["page"] for q in api.run_queries()], [["1"], ["2"]])

    def test_it_stops_at_two_pages_by_default(self):
        runs = [run(1)] + [run(i, conclusion="failure") for i in range(2, 202)]
        found, api = self.green(runs)
        self.assertIsNone(found)
        self.assertEqual(len(api.run_queries()), 2)

    def test_it_stops_at_the_first_match(self):
        _, api = self.green([run(i) for i in range(1, 251)])
        self.assertEqual(len(api.run_queries()), 1)


class ActiveAndFinishedTests(unittest.TestCase):
    def test_full_runs_active_lists_scheduled_full_runs_that_have_not_finished(self):
        states = ("queued", "in_progress", "waiting", "requested", "pending")
        runs = [full(i + 1, status=s) for i, s in enumerate(states)]
        runs += [full(10), full(11, conclusion="failure"), full(12, status="queued", actor="thehammer"),
                 run(13, status="in_progress")]
        found = mr().full_runs_active(RunsApi(runs), REPO)
        self.assertEqual(sorted(r["id"] for r in found), [1, 2, 3, 4, 5])

    def test_full_runs_active_is_empty_when_all_are_finished(self):
        self.assertEqual(list(mr().full_runs_active(RunsApi([full(1)]), REPO)), [])

    def test_newest_finished_skips_cancelled_and_unfinished_runs_but_counts_failures(self):
        runs = [full(1), full(2, conclusion="failure"), full(3, conclusion="cancelled"),
                full(4, status="in_progress"), full(5, actor="thehammer"), run(6)]
        self.assertEqual(mr().newest_finished(RunsApi(runs), REPO, "full")["id"], 2)

    def test_newest_finished_is_none_without_a_finished_run(self):
        self.assertIsNone(mr().newest_finished(RunsApi([full(1, conclusion="cancelled")]), REPO, "full"))


class ApiTests(unittest.TestCase):
    """`api(token)` against a fake `urlopen`; nothing goes on the network."""

    def call(self, payload, *args):
        seen = []

        class Resp:
            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

            def read(self):
                return payload

        def fake_urlopen(req, *a, **kw):
            seen.append(req)
            return Resp()

        mod = mr()
        with mock.patch("urllib.request.urlopen", fake_urlopen):
            result = mod.api("tok")(*args)
        (req,) = seen
        return result, req

    def test_a_get_is_authenticated_and_parsed(self):
        result, req = self.call(b'{"a": 1}', "GET", "/repos/o/r/x?y=1")
        self.assertEqual(result, {"a": 1})
        self.assertEqual(req.full_url, "https://api.github.com/repos/o/r/x?y=1")
        self.assertEqual(req.get_method(), "GET")
        headers = {k.lower(): v for k, v in req.header_items()}
        self.assertEqual(headers["authorization"], "Bearer tok")
        self.assertEqual(headers["accept"], "application/vnd.github+json")
        self.assertEqual(headers["x-github-api-version"], "2022-11-28")

    def test_a_post_sends_its_body_as_json_and_an_empty_reply_is_none(self):
        body = {"ref": "main", "inputs": {"only": "all"}}
        result, req = self.call(b"", "POST", "/repos/o/r/d", body)
        self.assertIsNone(result)
        self.assertEqual(req.get_method(), "POST")
        self.assertEqual(json.loads(req.data.decode()), body)


if __name__ == "__main__":
    unittest.main()
