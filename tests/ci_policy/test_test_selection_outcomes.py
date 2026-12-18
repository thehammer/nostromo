"""The ledger of what test selection would have missed (`scripts/test_selection_outcomes.py`).

Selection is advisory today. Before it is allowed to skip anything, its advice is checked against
what the full suite then did: for every pull request head that got advice, the ledger records which
classes selection would have skipped and which Mac test classes then failed, at PR time (every CI
attempt) and on the merge commit on main. A false negative is a failing class that selection would
have skipped, that is not just flaky (it passed on a later attempt of the same shard job). A failing
class the advice did not select counts whether or not the map knew it: a class that is new (or that the
map did not cover) is in neither the `selected` nor the `skipped` list and is recorded as `unmapped`.

Tested with a fake GitHub API (`json(path)` and `download(path, max_bytes)`) and artifacts built in
memory with `zipfile`. The properties that matter:

  * a false negative is recorded exactly for a failing, non-flaky class the advice did not select
    (skipped, or `unmapped`: in neither list), per `pr` and `post-merge`; a run-all row never has one;
    a flaky class never is one;
  * a row from a fork's advisory run is recorded as untrusted and never counted or warned about;
  * a row is `pending` until its CI (and, for a merged pull request, the post-merge CI) is complete;
    final rows are never recomputed; the ledger is idempotent and keyed by (pr, head_sha);
  * every artifact is data: a hostile, oversized or schema-invalid advice is skipped without
    stopping the others, and a hostile name never reaches the summary;
  * the API token is never forwarded to the host a download redirects to;
  * the job spends the API budget carefully: an advisory run already in the previous ledger is not read
    again, at most `--max-evaluations` rows are evaluated per run (oldest first, the rest wait and are
    reported as a backlog), and the job stops early, keeping the ledger, when the rate limit the API
    reports (`rate_remaining`) falls under `--rate-floor`.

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
NEW_CLASS = "NewlyAddedTests"  # a test class the class map has never heard of


def fn(cls, when="pr", unmapped=False):
    """A false-negative entry as the ledger records it."""
    return {"class": cls, "when": when, "unmapped": unmapped}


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

    def __init__(self, repo=REPO, boom_on=None, rate_remaining=None):
        self.repo = repo
        self.boom_on = boom_on
        self.rate_remaining = rate_remaining  # None: unknown, else one less per json/download call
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

    def _spend(self):
        if self.rate_remaining is not None:
            self.rate_remaining -= 1

    def json(self, path):
        self._spend()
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
        self._spend()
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
        self.assertEqual(row["selected"], [ALPHA, GAMMA])
        self.assertEqual(row["pr_failures"], [])
        self.assertEqual(row["false_negatives"], [])

    def test_a_run_all_row_does_not_store_the_classes_the_advice_listed_as_selected(self):
        # A run-all advice lists every class as selected; the row never needs them (it cannot have a false negative).
        api = self.scenario(mode="run_all", selected=(ALPHA, BETA, GAMMA), skipped=(), selected_tests=100)
        api.add_ci(SHA, [{}])
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["mode"], "run_all")
        self.assertEqual(row["selected"], [])
        self.assertEqual(row["skipped"], [])

    def test_a_mac_gate_off_row_records_its_selected_list_as_the_advice_gave_it(self):
        api = self.scenario(mode="mac_gate_off", selected=(), skipped=(ALPHA, BETA), selected_tests=0)
        api.add_ci(SHA, [{}])
        self.assertEqual(self.run_outcomes(api).row(7)["selected"], [])

    def test_a_pr_time_false_negative_is_recorded_while_the_pull_request_is_still_open(self):
        api = self.scenario()
        api.add_ci(SHA, [{2: ("failure", [BETA])}])
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["false_negatives"], [fn(BETA)])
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
        self.assertEqual(row["false_negatives"], [fn(ALPHA)])

    def test_a_class_that_only_fails_post_merge_is_a_post_merge_false_negative(self):
        api = self.scenario()
        api.pulls[7] = pull(merged=True, state="closed", merge_sha=MERGE)
        api.add_ci(SHA, [{}])
        api.add_ci(MERGE, [{2: ("failure", [BETA])}], kind="push")
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["false_negatives"], [fn(BETA, "post-merge")])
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


# Every class the advice did not select is a risk, including one the class map never knew: a test class
# added in the same pull request is in neither list, and counting only `failing & skipped` would never see
# it fail. `unmapped` says which kind it was.
FALSE_NEGATIVE_TABLE = [
    # (name, mode, selected, skipped, failing at PR time, failing post-merge (None: not merged), expected entries)
    ("a failing skipped class is mapped", "select", (ALPHA,), (BETA,), [BETA], None, [fn(BETA)]),
    ("a failing class in neither list is unmapped", "select", (ALPHA,), (BETA,), [NEW_CLASS], None, [fn(NEW_CLASS, "pr", True)]),
    ("a failing selected class is no false negative", "select", (ALPHA, BETA), (GAMMA,), [BETA], None, []),
    ("a skipped and an unmapped class fail together", "select", (ALPHA,), (BETA,), [BETA, NEW_CLASS], None,
     [fn(BETA), fn(NEW_CLASS, "pr", True)]),
    ("a selected, a skipped and an unmapped class fail together", "select", (ALPHA,), (BETA,), [ALPHA, BETA, NEW_CLASS], None,
     [fn(BETA), fn(NEW_CLASS, "pr", True)]),
    ("mac_gate_off with a skipped class", "mac_gate_off", (), (ALPHA, BETA), [ALPHA], None, [fn(ALPHA)]),
    ("mac_gate_off with an unmapped class", "mac_gate_off", (), (ALPHA, BETA), [NEW_CLASS], None, [fn(NEW_CLASS, "pr", True)]),
    ("run_all never has one, mapped", "run_all", (ALPHA, BETA, GAMMA), (), [BETA], None, []),
    ("run_all never has one, unmapped", "run_all", (ALPHA, BETA, GAMMA), (), [NEW_CLASS], None, []),
    ("post-merge: an unmapped class", "select", (ALPHA,), (BETA,), [], [NEW_CLASS], [fn(NEW_CLASS, "post-merge", True)]),
    ("post-merge: a skipped class", "select", (ALPHA,), (BETA,), [], [BETA], [fn(BETA, "post-merge")]),
    ("post-merge: a selected class", "select", (ALPHA,), (BETA,), [], [ALPHA], []),
    ("post-merge: run_all with an unmapped class", "run_all", (ALPHA, BETA, GAMMA), (), [], [NEW_CLASS], []),
    ("post-merge: mac_gate_off with an unmapped class", "mac_gate_off", (), (ALPHA, BETA), [], [NEW_CLASS],
     [fn(NEW_CLASS, "post-merge", True)]),
    ("the same unmapped class fails at both times", "select", (ALPHA,), (BETA,), [NEW_CLASS], [NEW_CLASS],
     [fn(NEW_CLASS, "pr", True), fn(NEW_CLASS, "post-merge", True)]),
]


class UnmappedFalseNegativeTests(OutcomesCase):
    def run_case(self, mode, selected, skipped, pr_failing, post_failing):
        api = self.scenario(mode=mode, selected=selected, skipped=skipped, selected_tests=0 if mode == "mac_gate_off" else 25)
        shard = {2: ("failure", list(pr_failing))} if pr_failing else {}
        api.add_ci(SHA, [shard])
        if post_failing is not None:
            api.pulls[7] = pull(merged=True, state="closed", merge_sha=MERGE)
            api.add_ci(MERGE, [{2: ("failure", list(post_failing))} if post_failing else {}], kind="push")
        return self.run_outcomes(api)

    def test_every_failing_class_the_advice_did_not_select_is_a_false_negative_and_unmapped_says_whether_the_map_knew_it(self):
        for name, mode, selected, skipped, pr_failing, post_failing, expected in FALSE_NEGATIVE_TABLE:
            with self.subTest(name):
                result = self.run_case(mode, selected, skipped, pr_failing, post_failing)
                self.assertEqual(result.code, 0, result.err)
                got = sorted(result.row(7)["false_negatives"], key=lambda e: (e["when"], e["class"]))
                self.assertEqual(got, sorted(expected, key=lambda e: (e["when"], e["class"])))

    def test_every_entry_has_exactly_a_class_a_when_and_a_boolean_unmapped(self):
        result = self.run_case("select", (ALPHA,), (BETA,), [BETA, NEW_CLASS], [NEW_CLASS])
        entries = result.row(7)["false_negatives"]
        self.assertEqual(len(entries), 3)
        for entry in entries:
            self.assertEqual(set(entry), {"class", "when", "unmapped"})
            self.assertIn(entry["when"], ("pr", "post-merge"))
            self.assertIsInstance(entry["unmapped"], bool)

    def test_unmapped_is_true_only_for_a_class_in_neither_the_selected_nor_the_skipped_list(self):
        result = self.run_case("select", (ALPHA, GAMMA), (BETA,), [BETA, GAMMA, NEW_CLASS], None)
        by_class = {e["class"]: e["unmapped"] for e in result.row(7)["false_negatives"]}
        self.assertEqual(by_class, {BETA: False, NEW_CLASS: True})

    def test_a_flaky_class_the_map_did_not_know_is_not_a_false_negative(self):
        api = self.scenario()
        api.add_ci(SHA, [{2: ("failure", [NEW_CLASS])}, {}])
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["flaky"], [NEW_CLASS])
        self.assertEqual(row["false_negatives"], [])

    def test_an_unmapped_false_negative_is_a_warning_that_says_the_map_did_not_know_the_class(self):
        result = self.run_case("select", (ALPHA,), (BETA,), [BETA, NEW_CLASS], None)
        warnings = result.warnings()
        self.assertEqual(len(warnings), 2, warnings)
        unmapped = [w for w in warnings if NEW_CLASS in w]
        mapped = [w for w in warnings if BETA in w]
        self.assertEqual(len(unmapped), 1)
        self.assertEqual(len(mapped), 1)
        self.assertTrue(unmapped[0].endswith(" (not in the map)"), unmapped[0])
        self.assertIn("PR #7", unmapped[0])
        self.assertNotIn("not in the map", mapped[0])
        self.assertIn("PR #7", mapped[0])

    def test_a_post_merge_unmapped_warning_names_the_moment_and_the_missing_map_entry(self):
        result = self.run_case("select", (ALPHA,), (BETA,), [], [NEW_CLASS])
        warnings = result.warnings()
        self.assertEqual(len(warnings), 1, warnings)
        self.assertIn("(post-merge)", warnings[0])
        self.assertTrue(warnings[0].endswith(" (not in the map)"), warnings[0])

    def test_a_row_from_a_fork_with_an_unmapped_failure_is_still_never_warned_about(self):
        api = self.scenario(head_repo="someone/r")
        api.add_ci(SHA, [{2: ("failure", [NEW_CLASS])}])
        result = self.run_outcomes(api)
        self.assertEqual(result.warnings(), [])
        self.assertFalse(any(NEW_CLASS in cells for cells in result.table_cells()), result.summary)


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
        self.assertIn(fn(BETA), row["false_negatives"])

    def test_a_pass_on_an_earlier_attempt_does_not_make_a_later_failure_flaky(self):
        api = self.scenario()
        api.add_ci(SHA, [{}, {2: ("failure", [BETA])}])
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["flaky"], [])
        self.assertEqual(row["false_negatives"], [fn(BETA)])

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
        "selected": [ALPHA],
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
        self.assertEqual(second.row(7)["false_negatives"], [fn(BETA)])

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
        kept = ledger_row(7, SHA, status="final", pr_failures=["Zed"], false_negatives=[fn("Zed")], skipped=["Zed"])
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
# The API budget: runs already in the ledger, the evaluation cap, the rate-limit floor
# ---------------------------------------------------------------------------

def advisory_reads(api, run_ids):
    """The calls that read the advice of the given advisory runs: the artifact listing and the zip download."""
    reads = []
    for path in api.paths:
        bare = urlsplit(path).path
        for run_id in run_ids:
            if bare == "/repos/%s/actions/runs/%d/artifacts" % (api.repo, run_id):
                reads.append(path)
            if bare == "/repos/%s/actions/artifacts/%d/zip" % (api.repo, 100000 + run_id):
                reads.append(path)
    return reads


def ci_listings(api):
    return [p for p in api.paths if urlsplit(p).path.endswith("/actions/workflows/ci.yml/runs")]


def pull_reads(api):
    return [p for p in api.paths if re.fullmatch(r"/repos/[^/]+/[^/]+/pulls/\d+", urlsplit(p).path)]


def head_of(n):
    return "%040x" % n


def pending_ledger(count, **over):
    """`count` pending previous-ledger rows, PR 1 the oldest (created one minute apart)."""
    start = datetime(2026, 12, 10, 0, 0, tzinfo=timezone.utc)
    return [
        ledger_row(n, head_of(n), created=(start + timedelta(minutes=n)).strftime("%Y-%m-%dT%H:%M:%SZ"), status="pending", **over)
        for n in range(1, count + 1)
    ]


class AlreadyReadAdvisoryRunTests(OutcomesCase):
    def two_advisories(self, api):
        api.add_advisory(501, advice(pr=7, head_sha=SHA), head_sha=SHA)
        api.add_advisory(502, advice(pr=8, head_sha=SHA_2), head_sha=SHA_2)

    def first_pass(self, closed_pr_7=True):
        """PR 7 is closed with clean CI (a final row); PR 8 has no CI yet (a pending row)."""
        api = FakeApi()
        self.two_advisories(api)
        if closed_pr_7:
            api.pulls[7] = pull(merged=False, state="closed")
        api.add_ci(SHA, [{}])
        first = self.run_outcomes(api)
        self.assertEqual(first.row(7)["status"], "final")
        self.assertEqual(first.row(8, SHA_2)["status"], "pending")
        return first

    def test_an_advisory_run_whose_id_is_in_the_previous_ledger_is_not_read_again_final_or_pending(self):
        first = self.first_pass()
        again = FakeApi()
        self.two_advisories(again)
        again.pulls[7] = pull(merged=False, state="closed")
        again.add_ci(SHA, [{}])
        again.set_previous_ledger(first.rows)
        second = self.run_outcomes(again)
        self.assertEqual(second.code, 0)
        self.assertEqual(advisory_reads(again, [501]), [], "the final row's run was read again")
        self.assertEqual(advisory_reads(again, [502]), [], "the pending row's run was read again")
        self.assertEqual(second.ledger_text, first.ledger_text)

    def test_a_final_row_from_the_previous_ledger_stays_unchanged_and_its_advisory_run_is_not_read(self):
        kept = ledger_row(7, SHA, status="final", advisory_run_id=501, pr_failures=["Zed"], skipped=["Zed"], selected=[ALPHA],
                          false_negatives=[fn("Zed")])
        api = self.scenario(run_id=501)  # the same advisory run, whose advice says something else
        api.set_previous_ledger([kept])
        result = self.run_outcomes(api)
        self.assertEqual(result.rows, [kept])
        self.assertEqual(advisory_reads(api, [501]), [])

    def test_a_pending_row_whose_run_is_in_the_ledger_is_still_evaluated_without_reading_its_advice_again(self):
        row = ledger_row(7, SHA, status="pending", advisory_run_id=501, skipped=[BETA], selected=[ALPHA])
        api = self.scenario(run_id=501)
        api.pulls[7] = pull(merged=False, state="closed")
        api.add_ci(SHA, [{2: ("failure", [BETA])}])
        api.set_previous_ledger([row])
        result = self.run_outcomes(api)
        self.assertEqual(advisory_reads(api, [501]), [])
        self.assertEqual(result.row(7)["status"], "final")
        self.assertEqual(result.row(7)["false_negatives"], [fn(BETA)])

    def test_a_new_advisory_run_is_still_read_beside_runs_the_ledger_already_has(self):
        known = ledger_row(7, SHA, status="final", advisory_run_id=501)
        api = FakeApi()
        api.add_advisory(501, advice(pr=7, head_sha=SHA), head_sha=SHA)
        api.add_advisory(502, advice(pr=8, head_sha=SHA_2, selected=(ALPHA,), skipped=(GAMMA,)), head_sha=SHA_2)
        api.set_previous_ledger([known])
        result = self.run_outcomes(api)
        self.assertEqual(advisory_reads(api, [501]), [])
        self.assertGreater(len(advisory_reads(api, [502])), 0, "a run the ledger has never seen must be read")
        self.assertEqual(result.row(7), known)
        self.assertEqual(result.row(8, SHA_2)["advisory_run_id"], 502)
        self.assertEqual(result.row(8, SHA_2)["skipped"], [GAMMA])
        self.assertEqual(result.row(8, SHA_2)["selected"], [ALPHA])

    def test_a_newer_advisory_run_of_a_pending_head_replaces_its_row(self):
        old = ledger_row(7, SHA, status="pending", advisory_run_id=501, skipped=[BETA], selected=[ALPHA])
        api = FakeApi()
        api.add_advisory(502, advice(pr=7, head_sha=SHA, selected=(ALPHA,), skipped=(GAMMA,)), head_sha=SHA)
        api.set_previous_ledger([old])
        row = self.run_outcomes(api).row(7)
        self.assertEqual(row["advisory_run_id"], 502)
        self.assertEqual(row["skipped"], [GAMMA])


class EvaluationCapTests(OutcomesCase):
    def five_pending_with_ci(self):
        """Five advisory runs (PR 1 the oldest), each with complete clean CI on a closed PR, except PR 5 whose CI fails."""
        api = FakeApi()
        for n in range(1, 6):
            sha = head_of(n)
            api.add_advisory(500 + n, advice(pr=n, head_sha=sha), head_sha=sha, created="2026-12-1%dT10:00:00Z" % n)
            api.pulls[n] = pull(merged=False, state="closed", head=sha)
            api.add_ci(sha, [{2: ("failure", [BETA])}] if n == 5 else [{}])
        return api

    def test_at_most_max_evaluations_rows_are_evaluated_oldest_first_and_the_backlog_is_reported(self):
        api = self.five_pending_with_ci()
        result = self.run_outcomes(api, extra=["--max-evaluations", "2"])
        self.assertEqual(result.code, 0, result.err)
        self.assertEqual(len(result.rows), 5)
        self.assertEqual(len(ci_listings(api)), 2, ci_listings(api))
        self.assertEqual(len(pull_reads(api)), 2, pull_reads(api))
        self.assertEqual(
            {r["pr"]: r["status"] for r in result.rows},
            {1: "final", 2: "final", 3: "pending", 4: "pending", 5: "pending"},
        )
        self.assertIn("backlog: 3 rows not evaluated", result.summary)

    def test_a_row_beyond_the_cap_is_written_pending_with_empty_outcomes_even_if_its_ci_would_fail(self):
        api = self.five_pending_with_ci()
        row = self.run_outcomes(api, extra=["--max-evaluations", "2"]).row(5, head_of(5))
        self.assertEqual(row["status"], "pending")
        for key in ("pr_failures", "post_merge_failures", "flaky", "false_negatives"):
            self.assertEqual(row[key], [], key)

    def test_the_cap_never_loses_a_row_of_the_previous_ledger_and_keeps_the_state_of_the_ones_it_skips(self):
        rows = pending_ledger(2, pr_failures=[BETA], false_negatives=[fn(BETA)])
        api = FakeApi()
        for n in (1, 2):
            api.pulls[n] = pull(merged=False, state="closed", head=head_of(n))
            api.add_ci(head_of(n), [{}])
        api.set_previous_ledger(rows)
        result = self.run_outcomes(api, extra=["--max-evaluations", "1"])
        self.assertEqual(result.code, 0, result.err)
        self.assertEqual(result.row(1, head_of(1))["status"], "final")
        self.assertEqual(result.row(1, head_of(1))["pr_failures"], [], "the oldest row was evaluated")
        self.assertEqual(result.row(2, head_of(2)), rows[1], "the row beyond the cap keeps its previous state")
        self.assertIn("backlog: 1 rows not evaluated", result.summary)

    def test_rows_created_at_the_same_moment_are_evaluated_by_pr_number(self):
        rows = [ledger_row(n, head_of(n), created="2026-12-10T10:00:00Z", status="pending") for n in (9, 3, 6, 4)]
        api = FakeApi()
        api.set_previous_ledger(rows)
        self.run_outcomes(api, extra=["--max-evaluations", "2"])
        asked = " ".join(ci_listings(api))
        self.assertIn(head_of(3), asked)
        self.assertIn(head_of(4), asked)
        for n in (6, 9):
            self.assertNotIn(head_of(n), asked)

    def test_the_default_cap_is_one_hundred_and_fifty_rows(self):
        api = FakeApi()
        api.set_previous_ledger(pending_ledger(151))
        result = self.run_outcomes(api)
        self.assertEqual(result.code, 0, result.err)
        self.assertEqual(len(result.rows), 151)
        self.assertEqual(len(ci_listings(api)), 150)
        self.assertNotIn(head_of(151), " ".join(ci_listings(api)), "the newest row waits")
        self.assertIn("backlog: 1 rows not evaluated", result.summary)

    def test_no_backlog_is_reported_when_every_row_was_evaluated(self):
        api = self.five_pending_with_ci()
        result = self.run_outcomes(api)
        self.assertEqual(len(ci_listings(api)), 5)
        self.assertNotIn("backlog", result.summary)
        self.assertNotIn("stopped early", result.summary)


class RateLimitFloorTests(OutcomesCase):
    def many_advisories(self, api, count=6):
        for n in range(1, count + 1):
            sha = head_of(n)
            api.add_advisory(500 + n, advice(pr=n, head_sha=sha), head_sha=sha, created="2026-12-1%dT10:00:00Z" % n)
            api.pulls[n] = pull(merged=False, state="closed", head=sha)
            api.add_ci(sha, [{}])
        return api

    def test_the_job_stops_reading_advice_under_the_floor_keeps_what_it_has_and_exits_zero(self):
        baseline = self.many_advisories(FakeApi())
        full = self.run_outcomes(baseline)
        self.assertEqual(len(full.rows), 6)

        floor = 50
        api = self.many_advisories(FakeApi(rate_remaining=floor + 4))
        result = self.run_outcomes(api, extra=["--rate-floor", str(floor)])
        self.assertEqual(result.code, 0, result.err)
        self.assertLess(len(api.paths), len(baseline.paths), "the floor must stop the job part-way")
        self.assertGreater(len(result.rows), 0, "the rows read before the floor are written")
        self.assertLess(len(result.rows), 6, "unread runs produce no row this time")
        self.assertIn("stopped early: API rate limit", result.summary)
        self.assertTrue(all(r["status"] == "pending" for r in result.rows), "nothing is evaluated under the floor")

    def test_the_job_stops_evaluating_rows_under_the_floor_and_keeps_the_others_as_they_were(self):
        rows = pending_ledger(8)
        floor = 50

        def build(remaining):
            api = FakeApi(rate_remaining=remaining)
            for n in range(1, 9):
                api.pulls[n] = pull(merged=False, state="closed", head=head_of(n))
                api.add_ci(head_of(n), [{}])
            api.set_previous_ledger(rows)
            return api

        full_api = build(None)
        self.run_outcomes(full_api)
        self.assertEqual(len(ci_listings(full_api)), 8)

        api = build(floor + 7)
        result = self.run_outcomes(api, extra=["--rate-floor", str(floor)])
        self.assertEqual(result.code, 0, result.err)
        evaluated = [r for r in result.rows if r["status"] == "final"]
        self.assertTrue(0 < len(evaluated) < 8, [r["pr"] for r in evaluated])
        self.assertEqual(len(ci_listings(api)), len(evaluated))
        self.assertEqual(len(result.rows), 8, "every row is kept")
        for row in result.rows:
            if row["status"] != "final":
                self.assertEqual(row, rows[row["pr"] - 1], "an unevaluated row is kept as it was")
        self.assertIn("stopped early: API rate limit", result.summary)

    def test_with_an_unknown_rate_limit_nothing_stops_the_job(self):
        api = self.many_advisories(FakeApi())
        self.assertIsNone(api.rate_remaining)
        result = self.run_outcomes(api, extra=["--rate-floor", "1000000"])
        self.assertEqual(len(result.rows), 6)
        self.assertTrue(all(r["status"] == "final" for r in result.rows))
        self.assertNotIn("stopped early", result.summary)

    def test_a_rate_limit_above_the_floor_does_not_stop_the_job(self):
        api = self.many_advisories(FakeApi(rate_remaining=10000))
        result = self.run_outcomes(api, extra=["--rate-floor", "50"])
        self.assertEqual(len(result.rows), 6)
        self.assertTrue(all(r["status"] == "final" for r in result.rows))
        self.assertNotIn("stopped early", result.summary)

    def test_the_default_floor_is_three_hundred(self):
        rows = pending_ledger(3)
        stopped = FakeApi()
        stopped.set_previous_ledger(rows)
        stopped.rate_remaining = 299  # one under the default floor, whatever the earlier calls cost
        result = self.run_outcomes(stopped)
        self.assertEqual(result.code, 0, result.err)
        self.assertEqual(ci_listings(stopped), [])
        self.assertEqual(result.rows, rows)
        self.assertIn("stopped early: API rate limit", result.summary)

        fine = FakeApi(rate_remaining=5000)
        fine.set_previous_ledger(rows)
        self.run_outcomes(fine)
        self.assertEqual(len(ci_listings(fine)), 3)

    def test_the_options_are_documented_in_the_help_text(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out), self.assertRaises(SystemExit):
            tso().main(["--help"])
        text = out.getvalue()
        self.assertIn("--max-evaluations", text)
        self.assertIn("--rate-floor", text)


# ---------------------------------------------------------------------------
# The API client reports the rate limit it was last told
# ---------------------------------------------------------------------------

class FakeHeaders:
    """What `.headers` of an HTTP response offers: a case-insensitive `get`."""

    def __init__(self, values):
        self._values = {k.lower(): v for k, v in values.items()}

    def get(self, name, default=None):
        return self._values.get(name.lower(), default)


class FakeResponse:
    def __init__(self, body, headers):
        self._body = body
        self.headers = FakeHeaders(headers)

    def read(self, amount=-1):
        return self._body if amount is None or amount < 0 else self._body[:amount]

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False


class FakeOpener:
    def __init__(self, *responses):
        self._responses = list(responses)
        self.requests = []

    def open(self, request, timeout=None):
        self.requests.append(request)
        return self._responses.pop(0)


class GitHubApiRateLimitTests(unittest.TestCase):
    def api(self, *responses):
        api = tso().ts.GitHubApi("token")
        api._opener = FakeOpener(*responses)
        return api

    @staticmethod
    def reply(remaining=None, body=b"{}"):
        headers = {} if remaining is None else {"X-RateLimit-Remaining": remaining}
        return FakeResponse(body, headers)

    def test_the_remaining_budget_is_unknown_before_the_first_call(self):
        self.assertIsNone(self.api().rate_remaining)

    def test_a_json_call_records_the_remaining_budget_as_an_integer(self):
        api = self.api(self.reply("4321", b'{"a": 1}'))
        self.assertEqual(api.json("/x"), {"a": 1})
        self.assertEqual(api.rate_remaining, 4321)
        self.assertIs(type(api.rate_remaining), int)

    def test_a_download_records_the_remaining_budget_too(self):
        api = self.api(self.reply("17", b"zip bytes"))
        self.assertEqual(api.download("/y", 1024), b"zip bytes")
        self.assertEqual(api.rate_remaining, 17)

    def test_the_latest_response_wins(self):
        api = self.api(self.reply("100"), self.reply("99"))
        api.json("/x")
        api.json("/x")
        self.assertEqual(api.rate_remaining, 99)

    def test_zero_is_a_real_value(self):
        api = self.api(self.reply("5"), self.reply("0"))
        api.json("/x")
        api.json("/x")
        self.assertEqual(api.rate_remaining, 0)

    def test_a_missing_or_malformed_header_keeps_the_previous_value(self):
        for name, headers in [("missing", None), ("not a number", "soon"), ("empty", ""), ("a float", "12.5")]:
            with self.subTest(name):
                api = self.api(self.reply("250"), self.reply(headers))
                api.json("/x")
                api.json("/x")
                self.assertEqual(api.rate_remaining, 250)

    def test_a_missing_header_leaves_an_unknown_budget_unknown(self):
        api = self.api(self.reply(None))
        api.json("/x")
        self.assertIsNone(api.rate_remaining)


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

    def test_the_table_says_whether_the_map_knew_each_class(self):
        api = self.scenario()
        api.add_ci(SHA, [{2: ("failure", [BETA, NEW_CLASS])}])
        cells = self.run_outcomes(api).table_cells()
        self.assertIn(["PR", "class", "when", "in map"], cells)
        self.assertIn(["#7", BETA, "pr", "yes"], cells)
        self.assertIn(["#7", NEW_CLASS, "pr", "no"], cells)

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
# The ledger row is data too
# ---------------------------------------------------------------------------

class LedgerRowSchemaTests(unittest.TestCase):
    def good(self, **over):
        return ledger_row(7, SHA, **over)

    def test_a_row_records_which_classes_the_advice_selected(self):
        self.assertIn("selected", tso().ROW_KEYS)
        self.assertEqual(tso().validate_row(self.good(selected=[ALPHA, GAMMA]))["selected"], [ALPHA, GAMMA])

    def test_a_row_with_an_unmapped_false_negative_is_valid(self):
        row = self.good(false_negatives=[fn(NEW_CLASS, "post-merge", True), fn(BETA)])
        self.assertEqual(tso().validate_row(row)["false_negatives"], [fn(NEW_CLASS, "post-merge", True), fn(BETA)])

    def test_a_malformed_row_is_rejected(self):
        def without(key):
            row = self.good()
            del row[key]
            return row

        cases = [
            ("no selected", without("selected")),
            ("selected that is not a list", self.good(selected=ALPHA)),
            ("selected with a null", self.good(selected=None)),
            ("selected with a hostile name", self.good(selected=[HOSTILE])),
            ("selected with a non-string name", self.good(selected=[7])),
            ("an old-shape false negative without unmapped", self.good(false_negatives=[{"class": BETA, "when": "pr"}])),
            ("unmapped as a string", self.good(false_negatives=[fn(BETA, "pr", "no")])),
            ("unmapped as an integer", self.good(false_negatives=[fn(BETA, "pr", 1)])),
            ("unmapped as null", self.good(false_negatives=[fn(BETA, "pr", None)])),
            ("an extra key in a false negative", self.good(false_negatives=[dict(fn(BETA), extra=True)])),
            ("an unknown moment", self.good(false_negatives=[fn(BETA, "later")])),
            ("a hostile class in a false negative", self.good(false_negatives=[fn(HOSTILE)])),
            ("an extra row key", self.good(extra=1)),
        ]
        for name, row in cases:
            with self.subTest(name):
                with self.assertRaises(ValueError):
                    tso().validate_row(row)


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
