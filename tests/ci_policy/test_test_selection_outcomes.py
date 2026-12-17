"""The ledger of what test selection would have missed (`scripts/test_selection_outcomes.py`).

Selection is advisory today. Before it is allowed to skip anything, its advice is checked against
what the full suite then did: for every pull request head that got advice, the ledger records which
classes selection would have skipped and which Mac test classes then failed, at PR time (every CI
attempt) and on the merge commit on main. A false negative is a failing class that selection would
have skipped, that is not just flaky (it passed on a later attempt of the same shard job).

Tested with a fake GitHub API (`json(path)` and `download(path, max_bytes)`) and artifacts built in
memory with `zipfile`. The properties that matter:

  * a false negative is recorded exactly for a skipped, non-flaky failing class, per `pr` and
    `post-merge`; a run-all row never has one; a flaky class never is one;
  * a row from a fork's advisory run is recorded as untrusted and never counted or warned about;
  * a row is `pending` until its CI (and, for a merged pull request, the post-merge CI) is complete;
    final rows are never recomputed; the ledger is idempotent and keyed by (pr, head_sha);
  * every artifact is data: a hostile, oversized or schema-invalid advice is skipped without
    stopping the others, and a hostile name never reaches the summary;
  * the API token is never forwarded to the host a download redirects to.

The suite never skips (`python-tooling-linux` fails on any reported skip). Stdlib only.

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_test_selection_outcomes.py' -v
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
import urllib.request
import zipfile
from datetime import datetime, timedelta, timezone
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = str(ROOT / "scripts")


def tso():
    """The module under test, imported lazily so a missing implementation fails each test, not collection."""
    if SCRIPTS not in sys.path:
        sys.path.insert(0, SCRIPTS)
    return importlib.import_module("test_selection_outcomes")


# ---------------------------------------------------------------------------
# Fixtures
# ---------------------------------------------------------------------------

REPO = "o/r"
NOW_ISO = "2026-12-17T12:00:00Z"
CREATED = "2026-12-16T10:00:00Z"
SHA = "1" * 40
SHA_2 = "2" * 40
SHA_3 = "3" * 40
MERGE = "9" * 40
ALPHA, BETA, GAMMA = "SelAlphaTests", "SelBetaTests", "SelGammaTests"
HOSTILE = "x</td><script>"


def zip_bytes(name, payload, compression=zipfile.ZIP_DEFLATED):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", compression) as archive:
        archive.writestr(name, payload)
    return buffer.getvalue()


def advice(pr=7, head_sha=SHA, mode="select", selected=(ALPHA,), skipped=(BETA,), selected_tests=25, total_tests=100, **over):
    doc = {
        "schema": 1,
        "pr": pr,
        "head_sha": head_sha,
        "merge_sha": "8" * 40,
        "base_sha": "7" * 40,
        "map_run_id": 4242,
        "map_commit": "6" * 40,
        "map_age_hours": 3.0,
        "mode": mode,
        "reasons": ["macOS/Nostromo/A.swift"],
        "selected": list(selected),
        "skipped": list(skipped),
        "total_classes": len(selected) + len(skipped),
        "selected_tests": selected_tests,
        "total_tests": total_tests,
        "selected_seconds": 2.5,
        "total_seconds": 10.0,
    }
    doc.update(over)
    return doc


def pull(merged=False, state="open", head=SHA, merge_sha=None):
    return {"merged": merged, "merge_commit_sha": merge_sha, "head": {"sha": head}, "state": state}


def failing_log(*classes):
    lines = [
        "2026-12-17T08:00:00.0000000Z Test Suite 'Selected tests' started at 2026-12-17 08:00:00.000.",
        "2026-12-17T08:00:01.0000000Z Test Case '-[NostromoTests.PassingTests testOk]' passed (0.100 seconds).",
    ]
    for cls in classes:
        lines.append("2026-12-17T08:00:02.0000000Z Test Case '-[NostromoTests.%s testSomething]' started." % cls)
        lines.append("2026-12-17T08:00:03.0000000Z Test Case '-[NostromoTests.%s testSomething]' failed (0.100 seconds)." % cls)
        lines.append("2026-12-17T08:00:03.5000000Z Test Case '-[NostromoTests.%s testOther]' failed (0.100 seconds)." % cls)
    lines.append("2026-12-17T08:00:04.0000000Z ** TEST FAILED **")
    return "\n".join(lines) + "\n"


class FakeApi:
    """Answers the endpoints `main` is specified to use. Anything else is recorded in `unexpected` and raises."""

    def __init__(self, repo=REPO, boom_on=None):
        self.repo = repo
        self.boom_on = boom_on
        self.advisory_runs = []
        self.blobs = {}  # artifact id -> bytes or an Exception to raise on download
        self.advice_artifacts = {}  # run id -> artifact id
        self.pr_ci = {}
        self.push_ci = {}
        self.attempt_jobs = {}
        self.logs = {}
        self.pulls = {}
        self.ledger_runs = []
        self.ledger_artifacts = {}
        self.paths = []
        self.downloaded = []
        self.unexpected = []

    # -- building the scenario -------------------------------------------------------------------

    def add_advisory(self, run_id, doc, head_sha=SHA, created=CREATED, head_repo=REPO, raw=None):
        run = {
            "id": run_id,
            "head_sha": head_sha,
            "created_at": created,
            "event": "pull_request",
            "head_repository": None if head_repo is None else {"full_name": head_repo},
        }
        self.advisory_runs.append(run)
        artifact_id = 100000 + run_id
        self.advice_artifacts[run_id] = artifact_id
        self.blobs[artifact_id] = raw if raw is not None else zip_bytes("advice.json", json.dumps(doc))
        return run

    def add_ci(self, sha, attempts, kind="pr", run_id=None, status="completed", conclusion=None):
        """`attempts`: one dict per attempt, {shard number: (conclusion, [failing classes])}; a missing shard passed."""
        run_id = run_id or (5000 + len(self.pr_ci) + len(self.push_ci) + 1) * 10
        failed = any(c == "failure" for attempt in attempts for c, _ in attempt.values())
        run = {
            "id": run_id,
            "head_sha": sha,
            "event": "pull_request" if kind == "pr" else "push",
            "status": status,
            "conclusion": conclusion or ("failure" if failed else "success"),
            "run_attempt": len(attempts),
        }
        (self.pr_ci if kind == "pr" else self.push_ci).setdefault(sha, []).append(run)
        for number, attempt in enumerate(attempts, start=1):
            jobs = [{"id": run_id * 100 + number * 10 + 9, "name": "Rust tests", "status": "completed", "conclusion": "success"}]
            for shard in (1, 2, 3):
                conclusion_, classes = attempt.get(shard, ("success", []))
                job_id = run_id * 100 + number * 10 + shard
                jobs.append(
                    {"id": job_id, "name": "Mac tests shard %d/3" % shard, "status": "completed", "conclusion": conclusion_}
                )
                if conclusion_ == "failure":
                    self.logs[job_id] = failing_log(*classes)
            self.attempt_jobs[(run_id, number)] = jobs
        return run

    def set_previous_ledger(self, rows_or_text, run_id=900):
        text = rows_or_text if isinstance(rows_or_text, str) else "".join(json.dumps(r) + "\n" for r in rows_or_text)
        self.ledger_runs.append(
            {"id": run_id, "event": "schedule", "head_branch": "main", "head_repository": {"full_name": self.repo}}
        )
        artifact_id = 200000 + run_id
        self.ledger_artifacts[run_id] = [{"id": artifact_id, "name": "test-selection-ledger", "expired": False}]
        self.blobs[artifact_id] = zip_bytes("ledger.jsonl", text)

    # -- the API ---------------------------------------------------------------------------------

    def json(self, path):
        self.paths.append(path)
        if self.boom_on is not None and self.boom_on(path):
            raise RuntimeError("API error")
        parts = urlsplit(path)
        query = parse_qs(parts.query)
        base = "/repos/" + self.repo
        p = parts.path

        if p == base + "/actions/workflows/test-selection-outcomes.yml/runs":
            return {"workflow_runs": copy.deepcopy(self.ledger_runs)}
        if p == base + "/actions/workflows/test-selection-advisory.yml/runs":
            page = int(query.get("page", ["1"])[0])
            per_page = int(query.get("per_page", ["100"])[0])
            return {"workflow_runs": copy.deepcopy(self.advisory_runs[(page - 1) * per_page:page * per_page])}
        if p == base + "/actions/workflows/ci.yml/runs":
            sha = query["head_sha"][0]
            event = query["event"][0]
            table = {"pull_request": self.pr_ci, "push": self.push_ci}[event]
            return {"workflow_runs": copy.deepcopy(table.get(sha, []))}
        found = re.fullmatch(re.escape(base) + r"/actions/runs/(\d+)/artifacts", p)
        if found:
            run_id = int(found.group(1))
            wanted = query.get("name", [None])[0]
            if wanted == "test-selection-advice":
                aid = self.advice_artifacts.get(run_id)
                return {"artifacts": [] if aid is None else [{"id": aid, "name": wanted, "expired": False}]}
            if wanted == "test-selection-ledger":
                return {"artifacts": copy.deepcopy(self.ledger_artifacts.get(run_id, []))}
        found = re.fullmatch(re.escape(base) + r"/actions/runs/(\d+)/attempts/(\d+)/jobs", p)
        if found:
            return {"jobs": copy.deepcopy(self.attempt_jobs.get((int(found.group(1)), int(found.group(2))), []))}
        found = re.fullmatch(re.escape(base) + r"/pulls/(\d+)", p)
        if found:
            return copy.deepcopy(self.pulls.get(int(found.group(1)), pull()))
        self.unexpected.append(path)
        raise AssertionError("unexpected API call: " + path)

    def download(self, path, max_bytes):
        self.paths.append(path)
        self.downloaded.append(path)
        base = "/repos/" + self.repo
        found = re.fullmatch(re.escape(base) + r"/actions/artifacts/(\d+)/zip", urlsplit(path).path)
        if found:
            data = self.blobs[int(found.group(1))]
        else:
            found = re.fullmatch(re.escape(base) + r"/actions/jobs/(\d+)/logs", urlsplit(path).path)
            if not found:
                self.unexpected.append(path)
                raise AssertionError("unexpected download: " + path)
            data = self.logs[int(found.group(1))].encode("utf-8")
        if isinstance(data, Exception):
            raise data
        if len(data) > max_bytes:
            raise ValueError("download over %d bytes" % max_bytes)
        return data


class Result:
    def __init__(self, code, out, err, ledger_text, summary):
        self.code, self.out, self.err, self.ledger_text, self.summary = code, out, err, ledger_text, summary
        self.rows = [json.loads(line) for line in ledger_text.splitlines() if line.strip()]

    def row(self, pr, sha=SHA):
        found = [r for r in self.rows if r["pr"] == pr and r["head_sha"] == sha]
        assert len(found) == 1, "expected one row for (%r, %s), got %r" % (pr, sha[:7], self.rows)
        return found[0]

    def warnings(self):
        return [line for line in self.out.splitlines() if line.startswith("::warning::")]

    def table_cells(self):
        """The cells of every markdown table row in the summary."""
        return [[c.strip() for c in line.strip().strip("|").split("|")] for line in self.summary.splitlines() if line.lstrip().startswith("|")]


class OutcomesCase(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.dir = Path(self._tmp.name)

    def run_outcomes(self, api, days=14, extra=(), summary_text="", expect_clean_api=True):
        out_path = self.dir / "ledger" / "ledger.jsonl"
        summary = self.dir / "summary.md"
        summary.write_text(summary_text, encoding="utf-8")
        argv = [
            "--repo", REPO, "--days", str(days), "--out", str(out_path),
            "--summary", str(summary), "--now", NOW_ISO,
        ] + list(extra)
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                code = tso().main(argv, api=api)
            except SystemExit as exit_:
                code = exit_.code if isinstance(exit_.code, int) else 1
        if expect_clean_api:
            self.assertEqual(api.unexpected, [], "the script called an endpoint outside the specified set")
        text = out_path.read_text(encoding="utf-8") if out_path.exists() else ""
        return Result(code, out.getvalue(), err.getvalue(), text, summary.read_text(encoding="utf-8"))

    def scenario(self, selected=(ALPHA,), skipped=(BETA,), mode="select", pr=7, sha=SHA, run_id=501, head_repo=REPO, **advice_over):
        api = FakeApi()
        api.add_advisory(run_id, advice(pr=pr, head_sha=sha, mode=mode, selected=selected, skipped=skipped, **advice_over), head_sha=sha, head_repo=head_repo)
        return api


# ---------------------------------------------------------------------------
# False negatives
# ---------------------------------------------------------------------------

class FalseNegativeTests(OutcomesCase):
    def test_a_skipped_class_that_fails_at_pr_time_and_post_merge_is_a_false_negative_each_time(self):
        api = self.scenario()
        api.pulls[7] = pull(merged=True, state="closed", merge_sha=MERGE)
        api.add_ci(SHA, [{2: ("failure", [BETA])}])
        api.add_ci(MERGE, [{2: ("failure", [BETA])}], kind="push")
        result = self.run_outcomes(api)
        self.assertEqual(result.code, 0)
        row = result.row(7)
        self.assertEqual(
            sorted((fn["class"], fn["when"]) for fn in row["false_negatives"]),
            [(BETA, "post-merge"), (BETA, "pr")],
        )
        self.assertIn(BETA, row["pr_failures"])
        self.assertIn(BETA, row["post_merge_failures"])
        self.assertEqual(row["flaky"], [])
        self.assertEqual(row["status"], "final")
        self.assertIs(row["trusted"], True)

    def test_the_row_records_the_advice_it_judged(self):
        api = self.scenario(selected=(ALPHA, GAMMA), skipped=(BETA,), selected_tests=25, total_tests=100)
        api.add_ci(SHA, [{}])
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["head_sha"], SHA)
        self.assertEqual(row["advisory_run_id"], 501)
        self.assertEqual(row["advisory_created_at"], CREATED)
        self.assertEqual(row["mode"], "select")
        self.assertEqual(row["selected_count"], 2)
        self.assertEqual(row["total_classes"], 3)
        self.assertAlmostEqual(row["percent"], 25.0)
        self.assertEqual(row["skipped"], [BETA])
        self.assertEqual(row["pr_failures"], [])
        self.assertEqual(row["false_negatives"], [])

    def test_a_pr_time_false_negative_is_recorded_while_the_pull_request_is_still_open(self):
        api = self.scenario()
        api.add_ci(SHA, [{2: ("failure", [BETA])}])
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["false_negatives"], [{"class": BETA, "when": "pr"}])
        self.assertEqual(row["status"], "pending")

    def test_a_failing_class_that_selection_would_have_run_is_not_a_false_negative(self):
        api = self.scenario(selected=(ALPHA, BETA), skipped=(GAMMA,))
        api.add_ci(SHA, [{2: ("failure", [BETA])}])
        result = self.run_outcomes(api)
        row = result.row(7)
        self.assertEqual(row["false_negatives"], [])
        self.assertIn(BETA, row["pr_failures"])
        self.assertEqual(result.warnings(), [])

    def test_a_run_all_row_never_has_a_false_negative(self):
        api = self.scenario(mode="run_all", selected=(ALPHA, BETA, GAMMA), skipped=(), selected_tests=100)
        api.add_ci(SHA, [{2: ("failure", [BETA])}])
        result = self.run_outcomes(api)
        row = result.row(7)
        self.assertEqual(row["mode"], "run_all")
        self.assertEqual(row["false_negatives"], [])
        self.assertAlmostEqual(row["percent"], 100.0)
        self.assertEqual(result.warnings(), [])

    def test_a_mac_gate_off_row_counts_every_failing_class_as_skipped(self):
        api = self.scenario(mode="mac_gate_off", selected=(), skipped=(ALPHA, BETA), selected_tests=0)
        api.add_ci(SHA, [{1: ("failure", [ALPHA])}])
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["false_negatives"], [{"class": ALPHA, "when": "pr"}])

    def test_a_class_that_only_fails_post_merge_is_a_post_merge_false_negative(self):
        api = self.scenario()
        api.pulls[7] = pull(merged=True, state="closed", merge_sha=MERGE)
        api.add_ci(SHA, [{}])
        api.add_ci(MERGE, [{2: ("failure", [BETA])}], kind="push")
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["false_negatives"], [{"class": BETA, "when": "post-merge"}])
        self.assertEqual(row["pr_failures"], [])
        self.assertIn(BETA, row["post_merge_failures"])

    def test_a_failure_in_a_job_that_is_not_a_mac_test_shard_is_not_attributed_to_a_class(self):
        api = self.scenario()
        run = api.add_ci(SHA, [{}])
        jobs = api.attempt_jobs[(run["id"], 1)]
        rust = [j for j in jobs if j["name"] == "Rust tests"][0]
        rust["conclusion"] = "failure"
        api.logs[rust["id"]] = failing_log(BETA)
        jobs.append({"id": 777, "name": "Mac tests shard 1/3 (dispatch)", "status": "completed", "conclusion": "failure"})
        api.logs[777] = failing_log(BETA)
        result = self.run_outcomes(api)
        self.assertEqual(result.row(7)["false_negatives"], [])
        self.assertNotIn("/jobs/%d/logs" % rust["id"], " ".join(api.downloaded))
        self.assertNotIn("/jobs/777/logs", " ".join(api.downloaded))

    def test_the_failing_classes_are_read_from_timestamped_log_lines_only_for_failed_cases(self):
        api = self.scenario(selected=(), skipped=(ALPHA, BETA, GAMMA), mode="mac_gate_off", selected_tests=0)
        api.add_ci(SHA, [{2: ("failure", [BETA, GAMMA])}])
        row = self.run_outcomes(api).row(7)
        self.assertEqual(sorted(fn["class"] for fn in row["false_negatives"]), [BETA, GAMMA])
        self.assertNotIn("PassingTests", json.dumps(row))
        self.assertNotIn(ALPHA, [fn["class"] for fn in row["false_negatives"]])


class FlakyTests(OutcomesCase):
    def test_a_class_that_failed_then_passed_on_a_later_attempt_of_the_same_shard_is_flaky_not_a_false_negative(self):
        api = self.scenario()
        api.add_ci(SHA, [{2: ("failure", [BETA])}, {}])
        result = self.run_outcomes(api)
        row = result.row(7)
        self.assertEqual(row["flaky"], [BETA])
        self.assertEqual(row["false_negatives"], [])
        self.assertEqual(result.warnings(), [])

    def test_a_shard_that_fails_again_on_the_next_attempt_is_not_flaky(self):
        api = self.scenario(skipped=(BETA, GAMMA))
        api.add_ci(SHA, [{2: ("failure", [BETA])}, {2: ("failure", [GAMMA])}])
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["flaky"], [])
        self.assertEqual(sorted(fn["class"] for fn in row["false_negatives"]), [BETA, GAMMA])

    def test_a_different_shard_passing_later_does_not_clear_the_failure(self):
        # Shards 1 and 3 pass on attempt 2; shard 2, where Beta failed, fails again with another class.
        api = self.scenario(skipped=(BETA, GAMMA))
        api.add_ci(SHA, [{2: ("failure", [BETA])}, {2: ("failure", [GAMMA]), 1: ("success", []), 3: ("success", [])}])
        row = self.run_outcomes(api).row(7)
        self.assertNotIn(BETA, row["flaky"])
        self.assertIn({"class": BETA, "when": "pr"}, row["false_negatives"])

    def test_a_pass_on_an_earlier_attempt_does_not_make_a_later_failure_flaky(self):
        api = self.scenario()
        api.add_ci(SHA, [{}, {2: ("failure", [BETA])}])
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["flaky"], [])
        self.assertEqual(row["false_negatives"], [{"class": BETA, "when": "pr"}])

    def test_every_attempt_of_a_run_is_read(self):
        api = self.scenario()
        run = api.add_ci(SHA, [{2: ("failure", [BETA])}, {2: ("failure", [BETA])}, {}])
        self.run_outcomes(api)
        asked = [p for p in api.paths if "/attempts/" in p]
        for attempt in (1, 2, 3):
            self.assertTrue(any("/runs/%d/attempts/%d/jobs" % (run["id"], attempt) in p for p in asked), attempt)

    def test_a_post_merge_failure_that_passes_on_a_rerun_is_flaky(self):
        api = self.scenario()
        api.pulls[7] = pull(merged=True, state="closed", merge_sha=MERGE)
        api.add_ci(SHA, [{}])
        api.add_ci(MERGE, [{2: ("failure", [BETA])}, {}], kind="push")
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["flaky"], [BETA])
        self.assertEqual(row["false_negatives"], [])


# ---------------------------------------------------------------------------
# Trust
# ---------------------------------------------------------------------------

class TrustTests(OutcomesCase):
    def test_an_advisory_run_from_a_fork_is_untrusted_and_never_a_false_negative(self):
        api = self.scenario(head_repo="someone/r")
        api.add_ci(SHA, [{2: ("failure", [BETA])}])
        result = self.run_outcomes(api)
        self.assertEqual(result.code, 0)
        self.assertIs(result.row(7)["trusted"], False)
        self.assertEqual(result.warnings(), [])
        self.assertFalse(any(BETA in cells for cells in result.table_cells()), result.summary)

    def test_an_untrusted_row_does_not_appear_beside_a_trusted_one_in_the_counts_or_warnings(self):
        api = FakeApi()
        api.add_advisory(501, advice(pr=7, head_sha=SHA, selected=(ALPHA,), skipped=(BETA,)), head_sha=SHA)
        api.add_advisory(502, advice(pr=8, head_sha=SHA_2, selected=(ALPHA,), skipped=(GAMMA,)), head_sha=SHA_2, head_repo="someone/r")
        api.add_ci(SHA, [{2: ("failure", [BETA])}])
        api.add_ci(SHA_2, [{3: ("failure", [GAMMA])}])
        result = self.run_outcomes(api)
        self.assertIs(result.row(7)["trusted"], True)
        self.assertIs(result.row(8, SHA_2)["trusted"], False)
        warnings = " ".join(result.warnings())
        self.assertIn(BETA, warnings)
        self.assertNotIn(GAMMA, warnings)
        table = [cell for cells in result.table_cells() for cell in cells]
        self.assertIn(BETA, table)
        self.assertNotIn(GAMMA, table)

    def test_an_advisory_run_whose_fork_was_deleted_is_not_trusted(self):
        api = self.scenario(head_repo=None)
        api.add_ci(SHA, [{2: ("failure", [BETA])}])
        result = self.run_outcomes(api)
        self.assertEqual(result.code, 0)
        self.assertEqual(result.warnings(), [])
        for row in result.rows:
            self.assertIs(row["trusted"], False)

    def test_a_previous_ledger_is_only_taken_from_a_trusted_run_with_a_live_artifact(self):
        good = ledger_row(4, SHA_3, created="2026-12-12T10:00:00Z")
        poison = ledger_row(99, SHA_2)
        api = self.scenario()
        api.add_ci(SHA, [{}])

        def serve(run_id, run_overrides, rows, expired=False):
            run = {"id": run_id, "event": "schedule", "head_branch": "main", "head_repository": {"full_name": REPO}}
            run.update(run_overrides)
            api.ledger_runs.append(run)
            artifact_id = 200000 + run_id
            api.ledger_artifacts[run_id] = [{"id": artifact_id, "name": "test-selection-ledger", "expired": expired}]
            api.blobs[artifact_id] = zip_bytes("ledger.jsonl", "".join(json.dumps(r) + "\n" for r in rows))

        serve(960, {"event": "pull_request"}, [poison])
        serve(950, {"head_branch": "feature/x"}, [poison])
        serve(940, {"head_repository": {"full_name": "someone/r"}}, [poison])
        serve(930, {}, [poison], expired=True)
        serve(900, {}, [good])
        result = self.run_outcomes(api)
        self.assertEqual(sorted(r["pr"] for r in result.rows), [4, 7])
        listing = [p for p in api.paths if "test-selection-outcomes.yml/runs" in p][0]
        query = parse_qs(urlsplit(listing).query)
        self.assertEqual(query.get("branch"), ["main"])
        self.assertEqual(query.get("status"), ["success"])


def ledger_row(pr, sha, created="2026-12-10T10:00:00Z", status="final", **over):
    row = {
        "pr": pr,
        "head_sha": sha,
        "advisory_run_id": 400 + pr,
        "advisory_created_at": created,
        "trusted": True,
        "mode": "select",
        "selected_count": 1,
        "total_classes": 2,
        "percent": 25.0,
        "skipped": [BETA],
        "status": status,
        "pr_failures": [],
        "post_merge_failures": [],
        "flaky": [],
        "false_negatives": [],
    }
    row.update(over)
    return row


# ---------------------------------------------------------------------------
# Pending and final
# ---------------------------------------------------------------------------

class StatusTests(OutcomesCase):
    def test_a_head_with_no_ci_run_is_pending(self):
        row = self.run_outcomes(self.scenario()).row(7)
        self.assertEqual(row["status"], "pending")
        self.assertEqual(row["false_negatives"], [])
        self.assertEqual(row["pr_failures"], [])

    def test_a_head_with_a_ci_run_still_in_progress_is_pending(self):
        api = self.scenario()
        api.add_ci(SHA, [{2: ("failure", [BETA])}], status="in_progress", conclusion=None)
        self.assertEqual(self.run_outcomes(api).row(7)["status"], "pending")

    def test_one_incomplete_run_keeps_the_row_pending_even_beside_a_completed_one(self):
        api = self.scenario()
        api.add_ci(SHA, [{}], run_id=61000)
        api.add_ci(SHA, [{}], run_id=62000, status="in_progress", conclusion=None)
        self.assertEqual(self.run_outcomes(api).row(7)["status"], "pending")

    def test_a_pull_request_closed_without_merging_is_final_once_its_ci_is_complete(self):
        api = self.scenario()
        api.pulls[7] = pull(merged=False, state="closed")
        api.add_ci(SHA, [{}])
        self.assertEqual(self.run_outcomes(api).row(7)["status"], "final")

    def test_an_open_pull_request_is_pending_even_with_complete_ci(self):
        api = self.scenario()
        api.pulls[7] = pull(merged=False, state="open")
        api.add_ci(SHA, [{}])
        self.assertEqual(self.run_outcomes(api).row(7)["status"], "pending")

    def test_a_merged_pull_request_with_a_different_head_is_final_without_a_post_merge_lookup(self):
        api = self.scenario()
        api.pulls[7] = pull(merged=True, state="closed", head=SHA_2, merge_sha=MERGE)
        api.add_ci(SHA, [{}])
        result = self.run_outcomes(api)
        self.assertEqual(result.row(7)["status"], "final")
        self.assertFalse(any("event=push" in p for p in api.paths), api.paths)

    def test_a_merged_pull_request_whose_post_merge_run_is_missing_is_pending(self):
        api = self.scenario()
        api.pulls[7] = pull(merged=True, state="closed", merge_sha=MERGE)
        api.add_ci(SHA, [{}])
        self.assertEqual(self.run_outcomes(api).row(7)["status"], "pending")

    def test_a_merged_pull_request_whose_post_merge_run_is_incomplete_is_pending(self):
        api = self.scenario()
        api.pulls[7] = pull(merged=True, state="closed", merge_sha=MERGE)
        api.add_ci(SHA, [{}])
        api.add_ci(MERGE, [{}], kind="push", status="in_progress", conclusion=None)
        self.assertEqual(self.run_outcomes(api).row(7)["status"], "pending")

    def test_a_merged_pull_request_with_a_complete_post_merge_run_is_final(self):
        api = self.scenario()
        api.pulls[7] = pull(merged=True, state="closed", merge_sha=MERGE)
        api.add_ci(SHA, [{}])
        api.add_ci(MERGE, [{}], kind="push")
        self.assertEqual(self.run_outcomes(api).row(7)["status"], "final")


# ---------------------------------------------------------------------------
# The ledger: idempotent, keyed, bounded
# ---------------------------------------------------------------------------

class LedgerTests(OutcomesCase):
    def test_rerunning_with_the_previous_ledger_replaces_the_row_with_the_same_key_and_is_idempotent(self):
        first_api = self.scenario()
        first = self.run_outcomes(first_api)
        self.assertEqual(first.row(7)["status"], "pending")

        second_api = self.scenario()
        second_api.pulls[7] = pull(merged=False, state="closed")
        second_api.add_ci(SHA, [{2: ("failure", [BETA])}])
        second_api.set_previous_ledger(first.ledger_text)
        second = self.run_outcomes(second_api)
        self.assertEqual(len(second.rows), 1, second.rows)
        self.assertEqual(second.row(7)["status"], "final")
        self.assertEqual(second.row(7)["false_negatives"], [{"class": BETA, "when": "pr"}])

        third_api = self.scenario()
        third_api.pulls[7] = pull(merged=False, state="closed")
        third_api.add_ci(SHA, [{2: ("failure", [BETA])}])
        third_api.set_previous_ledger(second.ledger_text)
        third = self.run_outcomes(third_api)
        self.assertEqual(third.ledger_text, second.ledger_text)

    def test_a_pending_ledger_is_stable_when_nothing_changed(self):
        first = self.run_outcomes(self.scenario())
        again = self.scenario()
        again.set_previous_ledger(first.ledger_text)
        second = self.run_outcomes(again)
        self.assertEqual(second.ledger_text, first.ledger_text)
        self.assertEqual(len(second.rows), 1)

    def test_a_final_row_is_not_recomputed(self):
        kept = ledger_row(7, SHA, status="final", pr_failures=["Zed"], false_negatives=[{"class": "Zed", "when": "pr"}], skipped=["Zed"])
        api = self.scenario()  # the API now has no CI run at all, which would recompute to pending
        api.set_previous_ledger([kept])
        result = self.run_outcomes(api)
        self.assertEqual(result.rows, [kept])

    def test_previous_rows_outside_the_window_are_kept_and_rows_older_than_sixty_days_are_dropped(self):
        recent = ledger_row(4, SHA_2, created="2026-11-20T10:00:00Z")
        ancient = ledger_row(3, SHA_3, created="2026-09-01T10:00:00Z")
        api = self.scenario()
        api.set_previous_ledger([recent, ancient])
        result = self.run_outcomes(api)
        self.assertEqual(sorted(r["pr"] for r in result.rows), [4, 7])
        self.assertEqual(result.row(4, SHA_2), recent)

    def test_rows_are_sorted_by_pr_then_head_sha(self):
        api = FakeApi()
        for run_id, pr, sha in [(601, 9, SHA_3), (602, 3, SHA_2), (603, 3, SHA)]:
            api.add_advisory(run_id, advice(pr=pr, head_sha=sha), head_sha=sha)
        result = self.run_outcomes(api)
        self.assertEqual([(r["pr"], r["head_sha"]) for r in result.rows], [(3, SHA), (3, SHA_2), (9, SHA_3)])

    def test_two_heads_of_one_pull_request_are_two_rows(self):
        api = FakeApi()
        api.add_advisory(601, advice(pr=5, head_sha=SHA), head_sha=SHA)
        api.add_advisory(602, advice(pr=5, head_sha=SHA_2), head_sha=SHA_2)
        result = self.run_outcomes(api)
        self.assertEqual(len(result.rows), 2)

    def test_a_corrupt_previous_ledger_never_publishes_a_ledger_that_silently_lost_history(self):
        # Either the run fails (and publishes nothing) or it starts afresh and still reports its rows.
        api = self.scenario()
        api.ledger_runs.append({"id": 900, "event": "schedule", "head_branch": "main", "head_repository": {"full_name": REPO}})
        api.ledger_artifacts[900] = [{"id": 200900, "name": "test-selection-ledger", "expired": False}]
        api.blobs[200900] = b"this is not a zip"
        result = self.run_outcomes(api)
        self.assertIn(result.code, (0, 1))
        if result.code == 0:
            self.assertEqual([r["pr"] for r in result.rows], [7])
        else:
            self.assertEqual(result.ledger_text, "")

    def test_the_advisory_listing_asks_for_the_window_and_follows_full_pages(self):
        api = FakeApi()
        for i in range(101):  # 100 on page one (no artifact), the 101st alone on page two
            run_id = 1000 + i
            if i < 100:
                api.advisory_runs.append(
                    {"id": run_id, "head_sha": SHA, "created_at": CREATED, "head_repository": {"full_name": REPO}}
                )
            else:
                api.add_advisory(run_id, advice(pr=42, head_sha=SHA_2), head_sha=SHA_2)
        result = self.run_outcomes(api, days=14)
        self.assertEqual([r["pr"] for r in result.rows], [42])
        listings = [urlsplit(p) for p in api.paths if "test-selection-advisory.yml/runs" in p]
        pages = [parse_qs(q.query).get("page", ["1"])[0] for q in listings]
        self.assertEqual(pages, ["1", "2"], "a short second page ends the listing")
        first = parse_qs(listings[0].query)
        self.assertEqual(first.get("status"), ["completed"])
        self.assertEqual(first.get("per_page"), ["100"])
        self.assertEqual(first.get("created"), [">=2026-12-03"])

    def test_failing_to_list_the_advisory_runs_fails_the_run(self):
        api = self.scenario()
        api.boom_on = lambda p: "test-selection-advisory.yml/runs" in p
        result = self.run_outcomes(api)
        self.assertEqual(result.code, 1)

    def test_a_clean_run_returns_zero_and_warns_about_nothing(self):
        api = self.scenario()
        api.add_ci(SHA, [{}])
        result = self.run_outcomes(api)
        self.assertEqual(result.code, 0)
        self.assertEqual(result.warnings(), [])


# ---------------------------------------------------------------------------
# The summary and the warnings
# ---------------------------------------------------------------------------

class SummaryTests(OutcomesCase):
    def test_a_false_negative_is_a_warning_and_a_row_in_the_summary_table(self):
        api = self.scenario()
        api.pulls[7] = pull(merged=True, state="closed", merge_sha=MERGE)
        api.add_ci(SHA, [{2: ("failure", [BETA])}])
        api.add_ci(MERGE, [{2: ("failure", [BETA])}], kind="push")
        result = self.run_outcomes(api)
        warnings = result.warnings()
        self.assertTrue(warnings)
        self.assertTrue(all(BETA in w for w in warnings), warnings)
        cells = result.table_cells()
        mine = [row for row in cells if BETA in row]
        self.assertTrue(mine, result.summary)
        self.assertTrue(all(any(c.lstrip("#") == "7" for c in row) for row in mine), mine)
        self.assertTrue(any("post-merge" in row for row in mine), mine)
        self.assertTrue(any("pr" in row for row in mine), mine)

    def test_the_summary_is_appended_to_not_replaced(self):
        api = self.scenario()
        result = self.run_outcomes(api, summary_text="earlier step output\n")
        self.assertTrue(result.summary.startswith("earlier step output\n"))
        self.assertGreater(len(result.summary), len("earlier step output\n"))


# ---------------------------------------------------------------------------
# Hostile and oversized artifacts
# ---------------------------------------------------------------------------

def good_advice_json():
    return json.dumps(advice(pr=9, head_sha=SHA_2))


INVALID_ADVICE = [
    # (name, advice overrides, the head sha of the advisory run (None: same as the advice))
    ("a schema other than 1", {"schema": 2}, None),
    ("a boolean pr", {"pr": True}, None),
    ("a zero pr", {"pr": 0}, None),
    ("a negative pr", {"pr": -3}, None),
    ("a string pr", {"pr": "8"}, None),
    ("a float pr", {"pr": 8.0}, None),
    ("a null pr", {"pr": None}, None),
    ("a head sha that is not the run's", {"head_sha": "d" * 40}, SHA),
    ("an uppercase head sha", {"head_sha": "A" * 40}, "A" * 40),
    ("a short head sha", {"head_sha": SHA[:39]}, SHA[:39]),
    ("a head sha that is not hex", {"head_sha": "g" * 40}, "g" * 40),
    ("an unknown mode", {"mode": "weird"}, None),
    ("selected that is not a list", {"selected": ALPHA}, None),
    ("skipped that is null", {"skipped": None}, None),
    ("a class name with markup", {"skipped": [HOSTILE]}, None),
    ("a class name with markup in selected", {"selected": [HOSTILE]}, None),
    ("a class name with a space", {"skipped": ["Foo Bar"]}, None),
    ("a class name starting with a digit", {"skipped": ["1Foo"]}, None),
    ("an empty class name", {"skipped": [""]}, None),
    ("a class name that is not a string", {"skipped": [7]}, None),
    ("a class name with a path separator", {"skipped": ["../Foo"]}, None),
    ("a string total_classes", {"total_classes": "2"}, None),
    ("a float selected_tests", {"selected_tests": 2.5}, None),
    ("a string total_tests", {"total_tests": "100"}, None),
]


class HostileArtifactTests(OutcomesCase):
    def two_runs(self, bad_blob=None, bad_doc=None, bad_sha=SHA):
        """A bad advisory run (501, PR 8) beside a good one (502, PR 9): the good one must survive."""
        api = FakeApi()
        if bad_blob is not None:
            api.add_advisory(501, None, head_sha=bad_sha, raw=bad_blob)
        else:
            api.add_advisory(501, bad_doc, head_sha=bad_sha)
        api.add_advisory(502, advice(pr=9, head_sha=SHA_2), head_sha=SHA_2)
        return api

    def assert_only_the_good_row(self, result):
        self.assertEqual(result.code, 0, result.err)
        self.assertEqual([r["pr"] for r in result.rows], [9], result.rows)
        for hostile in (HOSTILE, "<script>", "../Foo", "Foo Bar"):
            self.assertNotIn(hostile, result.summary)
            self.assertNotIn(hostile, result.ledger_text)
            self.assertNotIn(hostile, result.out)

    def test_every_schema_invalid_advice_is_skipped_and_the_valid_one_beside_it_is_processed(self):
        for name, overrides, run_sha in INVALID_ADVICE:
            with self.subTest(name):
                doc = advice(pr=8, head_sha=SHA)
                doc.update(overrides)
                if run_sha is None:
                    run_sha = doc["head_sha"] if isinstance(doc["head_sha"], str) else SHA
                api = self.two_runs(bad_doc=doc, bad_sha=run_sha)
                self.assert_only_the_good_row(self.run_outcomes(api))

    def test_an_advice_that_is_not_a_zip_with_an_advice_json_is_skipped(self):
        cases = [
            ("not a zip at all", b"definitely not a zip"),
            ("a zip with no advice.json", zip_bytes("other.json", good_advice_json())),
            ("an advice.json that is not JSON", zip_bytes("advice.json", "{nope")),
            ("an advice.json that is a list", zip_bytes("advice.json", "[1, 2, 3]")),
            ("an advice.json that is a string", zip_bytes("advice.json", '"hello"')),
            ("an empty zip", zip_bytes("advice.json", "")),
        ]
        for name, blob in cases:
            with self.subTest(name):
                self.assert_only_the_good_row(self.run_outcomes(self.two_runs(bad_blob=blob)))

    def test_an_oversized_download_is_skipped(self):
        padded = json.dumps(advice(pr=8, head_sha=SHA)) + " " * (300 * 1024)
        blob = zip_bytes("advice.json", padded, compression=zipfile.ZIP_STORED)
        self.assertGreater(len(blob), 256 * 1024)
        self.assert_only_the_good_row(self.run_outcomes(self.two_runs(bad_blob=blob)))

    def test_a_small_zip_that_inflates_to_a_huge_member_is_skipped(self):
        padded = json.dumps(advice(pr=8, head_sha=SHA)) + " " * (8 * 1024 * 1024)
        blob = zip_bytes("advice.json", padded, compression=zipfile.ZIP_DEFLATED)
        self.assertLess(len(blob), 256 * 1024, "the bomb must be small enough to pass the download cap")
        self.assert_only_the_good_row(self.run_outcomes(self.two_runs(bad_blob=blob)))

    def test_a_download_that_raises_is_skipped_and_the_others_continue(self):
        api = self.two_runs(bad_blob=ValueError("download over the cap"))
        self.assert_only_the_good_row(self.run_outcomes(api))

    def test_a_hostile_class_name_in_a_valid_looking_advice_never_reaches_the_summary_or_the_warnings(self):
        api = FakeApi()
        api.add_advisory(501, advice(pr=8, head_sha=SHA, skipped=[HOSTILE]), head_sha=SHA)
        api.add_advisory(502, advice(pr=9, head_sha=SHA_2, skipped=(BETA,)), head_sha=SHA_2)
        api.add_ci(SHA, [{2: ("failure", [HOSTILE])}])
        api.add_ci(SHA_2, [{2: ("failure", [BETA])}])
        self.assert_only_the_good_row(self.run_outcomes(api))

    def test_a_hostile_class_name_in_a_log_is_never_recorded(self):
        api = self.scenario(selected=(), skipped=(ALPHA, BETA), mode="mac_gate_off", selected_tests=0)
        run = api.add_ci(SHA, [{2: ("failure", [BETA])}])
        job_id = [j for j in api.attempt_jobs[(run["id"], 1)] if j["name"].endswith("2/3")][0]["id"]
        api.logs[job_id] += "2026-12-17T08:00:05.0000000Z Test Case '-[NostromoTests.%s testX]' failed (0.1 seconds).\n" % HOSTILE
        result = self.run_outcomes(api)
        self.assertEqual(result.code, 0)
        self.assertNotIn(HOSTILE, result.summary)
        self.assertNotIn(HOSTILE, result.ledger_text)
        self.assertNotIn(HOSTILE, result.out)
        self.assertEqual([fn["class"] for fn in result.row(7)["false_negatives"]], [BETA])


# ---------------------------------------------------------------------------
# The token must not follow a redirect to blob storage
# ---------------------------------------------------------------------------

class RedirectTests(unittest.TestCase):
    URL = "https://api.github.com/repos/o/r/actions/artifacts/1/zip"
    BLOB = "https://blob.example.net/y"

    def test_the_request_itself_carries_the_token(self):
        request = tso().build_request(self.URL, "tok")
        self.assertTrue(request.has_header("Authorization"))
        self.assertIn("tok", request.get_header("Authorization"))

    def test_a_redirect_does_not_forward_the_authorization_header(self):
        request = tso().build_request(self.URL, "tok")
        handler = tso().NoAuthRedirectHandler()
        new = handler.redirect_request(request, None, 302, "Found", {}, self.BLOB)
        self.assertIsNotNone(new)
        self.assertIsNone(new.get_header("Authorization"))
        self.assertFalse(new.has_header("Authorization"))
        self.assertEqual(new.full_url, self.BLOB)

    def test_every_redirect_status_drops_the_authorization_header(self):
        for code in (301, 302, 303, 307):
            with self.subTest(code):
                request = tso().build_request(self.URL, "tok")
                new = tso().NoAuthRedirectHandler().redirect_request(request, None, code, "Moved", {}, self.BLOB)
                self.assertIsNotNone(new)
                self.assertFalse(new.has_header("Authorization"))

    def test_the_handler_is_a_redirect_handler_so_urllib_can_use_it(self):
        self.assertTrue(issubclass(tso().NoAuthRedirectHandler, urllib.request.HTTPRedirectHandler))

    def test_the_stock_handler_would_forward_the_token_so_this_test_is_not_vacuous(self):
        stock = urllib.request.HTTPRedirectHandler()
        request = urllib.request.Request(self.URL, headers={"Authorization": "Bearer tok"})
        new = stock.redirect_request(request, None, 302, "Found", {}, self.BLOB)
        self.assertTrue(new.has_header("Authorization"))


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
