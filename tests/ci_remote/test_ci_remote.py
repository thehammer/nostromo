"""Behavioural tests for `scripts/ci_remote.py` (the `make ci-remote` driver).

RED phase: the module does not exist yet. Two layers:

* Pure functions (`parse_failed_log`, `select_run`, `summarize`) tested against
  the real/synthetic fixtures in `tests/ci_remote/fixtures/` plus small inline
  strings for edge cases.
* The CLI, tested end to end as a subprocess with fake `gh` and `git`
  executables first on PATH. The fakes record every argv and serve canned
  responses, so no network and no real repository is touched.

Run with:
    python3 -m unittest discover -s tests/ci_remote -v
"""

import ast
import copy
import datetime as dt
import importlib
import json
import os
import re
import stat
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
SCRIPTS_DIR = os.path.join(REPO_ROOT, "scripts")
SCRIPT = os.path.join(SCRIPTS_DIR, "ci_remote.py")
FIXTURES = os.path.join(HERE, "fixtures")


def fixture_text(name):
    with open(os.path.join(FIXTURES, name), "r", encoding="utf-8") as f:
        return f.read()


def fixture_json(name):
    return json.loads(fixture_text(name))


def load_module():
    if SCRIPTS_DIR not in sys.path:
        sys.path.insert(0, SCRIPTS_DIR)
    try:
        return importlib.import_module("ci_remote")
    except ImportError as e:  # module absent in RED phase
        raise AssertionError(f"scripts/ci_remote.py is not importable: {e}")


class ModuleTestCase(unittest.TestCase):
    def setUp(self):
        self.mod = load_module()


def line(job, text, step="step", ts="2026-10-16T00:00:00.0000000Z"):
    return f"{job}\t{step}\t{ts} {text}"


# ---------------------------------------------------------------------------
# parse_failed_log
# ---------------------------------------------------------------------------

class ParseFailedLogFixtureTests(ModuleTestCase):
    def parse(self, name):
        return self.mod.parse_failed_log(fixture_text(name))

    def test_xctest_failures_are_module_class_slash_test(self):
        self.assertEqual(
            self.parse("mac_xctest_failure.log"),
            {"Swift tests (Mac app)": [
                "NostromoTests.ChatTurnViewLayoutTests/testRenderedHeightMatchesGoldensWithContentAvailable",
                "NostromoTests.ChatTurnViewLayoutTests/testRenderedHeightMatchesGoldensWithContentUnavailable",
            ]},
        )

    def test_cargo_failed_tests_are_listed_and_summary_line_is_not(self):
        self.assertEqual(
            self.parse("cargo_test_failure.log"),
            {"Build & Lint": [
                "a_doc_with_hostile_names_and_values_gives_a_safe_detail_for_the_id_it_was_listed_under",
                "hostile_doc_values_and_names_reach_the_list_only_as_fenced_one_line_data",
            ]},
        )

    def test_clippy_error_is_file_line_and_message(self):
        self.assertEqual(
            self.parse("clippy_error.log"),
            {"Build & Lint": ["src/ipc/tasks.rs:909 consider using `sort_by_key`"]},
        )

    def test_rustc_errors_are_listed_and_could_not_compile_is_not(self):
        self.assertEqual(
            self.parse("rustc_compile_error.log"),
            {"Build & Lint": [
                "src/ipc/panes.rs:214 cannot find value `pane_idd` in this scope",
                "src/data/store.rs:77 mismatched types",
            ]},
        )

    def test_python_unittest_failures_are_dotted_test_ids(self):
        self.assertEqual(
            self.parse("python_unittest_failure.log"),
            {"Python tooling tests": [
                "test_transcript_load_tooling.FixtureOpenReportTests.test_cli_fixture_only_exit_codes",
                "test_transcript_load_tooling.FixtureOpenReportTests.test_log_with_fixture_lines_prints_median_and_sha",
                "test_transcript_load_tooling.FixtureOpenReportTests.test_matching_sha_tag_is_included",
            ]},
        )

    def test_python_subtest_failures_dedupe_to_one_item(self):
        self.assertEqual(
            self.parse("python_unittest_subtest_failure.log"),
            {"Python tooling tests": [
                "test_hit_test_policy.HitTestPolicy.test_overrides_convert_from_the_superview",
            ]},
        )

    def test_kit_log_mixes_xctest_and_swift_testing_items_in_first_seen_order(self):
        self.assertEqual(
            self.parse("kit_swift_test_failure.log"),
            {"Swift tests (NostromoKit)": [
                "NostromoKitTests.FrameCodecTests/testOversizedFrameIsRejected",
                "NostromoKitTests.FrameCodecTests/testRoundTrip",
                "decodesEveryFrameKind()",
                "Pane titles survive a round trip",
            ]},
        )

    def test_swift_compiler_errors_drop_checkout_prefix_and_warnings_and_dupes(self):
        self.assertEqual(
            self.parse("swift_compile_error.log"),
            {"iOS simulator build": [
                "iOS/Nostromo/Views/PaneListView.swift:88 cannot find 'paneTitle' in scope",
                "Shared/NostromoKit/Sources/NostromoKit/Wire.swift:130 "
                "missing return in instance method expected to return 'Int'",
            ]},
        )

    def test_unrecognised_failure_falls_back_to_last_30_lines_tagged_unparsed(self):
        text = fixture_text("unrecognised_failure.log")
        ansi = re.compile(r"\x1b\[[0-9;]*m|\^\[\[[0-9;]*m")
        stripped = []
        for raw in text.splitlines():
            third = raw.split("\t", 2)[2]
            body = third.split(" ", 1)[1] if " " in third else ""
            stripped.append(ansi.sub("", body).rstrip())
        expected = ["[unparsed] " + s for s in stripped[-30:]]

        result = self.mod.parse_failed_log(text)
        self.assertEqual(list(result), ["Build & Lint"])
        got = [s.rstrip() for s in result["Build & Lint"]]
        self.assertEqual(len(got), 30)
        self.assertEqual(got, [e.rstrip() for e in expected])


class ParseFailedLogEdgeTests(ModuleTestCase):
    def test_empty_input_gives_empty_mapping(self):
        self.assertEqual(self.mod.parse_failed_log(""), {})

    def test_real_escape_bytes_are_stripped(self):
        text = line("J", "\x1b[1m\x1b[91merror\x1b[0m\x1b[1m: boom\x1b[0m") + "\n" + \
            line("J", "   \x1b[1m\x1b[94m--> \x1b[0msrc/a.rs:3:4") + "\n"
        self.assertEqual(self.mod.parse_failed_log(text), {"J": ["src/a.rs:3 boom"]})

    def test_caret_bracket_text_escapes_are_stripped(self):
        # `gh` renders ESC as the literal two characters "^[".
        text = line("J", "^[[1m^[[91merror^[[0m^[[1m: boom^[[0m") + "\n" + \
            line("J", "   ^[[1m^[[94m--> ^[[0msrc/a.rs:3:4") + "\n"
        self.assertEqual(self.mod.parse_failed_log(text), {"J": ["src/a.rs:3 boom"]})

    def test_caret_bracket_escapes_are_stripped_from_test_names(self):
        text = line("J", "^[[31mtest a::b ... FAILED^[[0m") + "\n"
        self.assertEqual(self.mod.parse_failed_log(text), {"J": ["a::b"]})

    def test_leading_bom_is_ignored(self):
        text = "﻿" + line("J", "test a::b ... FAILED") + "\n"
        self.assertEqual(self.mod.parse_failed_log(text), {"J": ["a::b"]})

    def test_duplicates_are_removed_keeping_first_position(self):
        text = "\n".join([
            line("J", "test b::two ... FAILED"),
            line("J", "test a::one ... FAILED"),
            line("J", "test b::two ... FAILED"),
        ]) + "\n"
        self.assertEqual(self.mod.parse_failed_log(text), {"J": ["b::two", "a::one"]})

    def test_jobs_are_kept_separate(self):
        text = "\n".join([
            line("Job A", "test a::one ... FAILED"),
            line("Job B", "test b::one ... FAILED"),
            line("Job A", "test a::two ... FAILED"),
        ]) + "\n"
        self.assertEqual(
            self.mod.parse_failed_log(text),
            {"Job A": ["a::one", "a::two"], "Job B": ["b::one"]},
        )

    def test_swift_testing_run_summary_is_not_a_test_item(self):
        text = line("J", "✘ Test run with 2 tests in 1 suite failed after 0.006 seconds with 2 issues.") + "\n"
        result = self.mod.parse_failed_log(text)
        self.assertEqual(list(result), ["J"])
        self.assertTrue(all(i.startswith("[unparsed] ") for i in result["J"]))

    def test_swift_testing_failed_line_by_name_and_by_display_name(self):
        text = "\n".join([
            line("J", "✘ Test decodes() failed after 0.004 seconds with 1 issue."),
            line("J", '✘ Test "Nice display name" failed after 0.004 seconds with 1 issue.'),
        ]) + "\n"
        self.assertEqual(self.mod.parse_failed_log(text), {"J": ["decodes()", "Nice display name"]})

    def test_xctest_error_line_without_column_is_not_a_compile_error(self):
        text = line("J", "/Users/runner/work/r/r/T.swift:718: error: -[Mod.Cls test] : XCTAssertTrue failed") + "\n"
        result = self.mod.parse_failed_log(text)
        self.assertTrue(all(i.startswith("[unparsed] ") for i in result["J"]))

    def test_swift_error_with_column_is_listed_with_linux_checkout_prefix_removed(self):
        text = line("J", "/home/runner/work/repo/repo/Sources/X.swift:7:3: error: bad thing") + "\n"
        self.assertEqual(self.mod.parse_failed_log(text), {"J": ["Sources/X.swift:7 bad thing"]})

    def test_older_unittest_form_with_only_the_class_in_parens(self):
        text = line("J", "ERROR: test_x (mod.Class)") + "\n"
        self.assertEqual(self.mod.parse_failed_log(text), {"J": ["mod.Class.test_x"]})

    def test_job_without_recognised_items_gets_all_its_lines_when_fewer_than_30(self):
        text = "\n".join(line("J", f"noise {i}") for i in range(5)) + "\n"
        result = self.mod.parse_failed_log(text)
        self.assertEqual(
            [s.rstrip() for s in result["J"]],
            [f"[unparsed] noise {i}" for i in range(5)],
        )

    def test_unrecognised_job_does_not_hide_recognised_job_and_is_never_empty(self):
        text = "\n".join([
            line("Good", "test a::b ... FAILED"),
            line("Quiet", "something happened"),
        ]) + "\n"
        result = self.mod.parse_failed_log(text)
        self.assertEqual(result["Good"], ["a::b"])
        self.assertEqual([s.rstrip() for s in result["Quiet"]], ["[unparsed] something happened"])


NEXTEST_FIXTURES = os.path.join(REPO_ROOT, "tests", "ci_policy", "fixtures")
SHARD_JOB = "Rust tests shard 2/4"


def nextest_lines(name):
    """A real coloured `cargo nextest` log, line by line."""
    with open(os.path.join(NEXTEST_FIXTURES, "nextest_partitioned_%s.txt" % name), encoding="utf-8") as f:
        return f.read().splitlines()


def as_log(lines, job=SHARD_JOB):
    """`lines` as `gh run view --log-failed` prints them for `job`."""
    return "".join(line(job, text) + "\n" for text in lines)


# `gh` renders ESC as the two characters `^[`; real ESC bytes can arrive too.
ESCAPES = ("\x1b", "^[")


class ParseNextestLogTests(ModuleTestCase):
    def test_each_failed_test_is_listed_once_by_binary_and_name(self):
        # nextest prints a failure when it happens and again after the summary; the captured output
        # of the failing test (`test a_failing_test ... FAILED`, indented) adds nothing.
        expected = {
            "failing": ["nostromo::zz_fixture an_exiting_test", "nostromo::zz_fixture a_failing_test"],
            "aborted": ["nostromo::zz_fixture an_aborting_test"],
        }
        for name, items in expected.items():
            for escape in ESCAPES:
                with self.subTest(fixture=name, escape=escape):
                    text = as_log(nextest_lines(name)).replace("\x1b", escape)
                    self.assertEqual(self.mod.parse_failed_log(text), {SHARD_JOB: items})

    def test_every_failing_status_is_listed_and_a_pass_a_leak_or_a_slow_note_is_not(self):
        real = next(l for l in nextest_lines("aborted") if "SIGABRT" in l)
        slow = next(l for l in nextest_lines("cut_off") if "SLOW" in l)

        def status(word, test):
            return real.replace("SIGABRT", word, 1).replace("an_aborting_test", test)

        lines = [slow, status("PASS", "passed"), status("LEAK", "leaked"),
                 status("FAIL", "failed"), status("SIGSEGV", "segfaulted"), status("TIMEOUT", "timed_out"),
                 status("LEAK-FAIL", "leak_failed"), status("FAIL + LEAK", "failed_and_leaked"),
                 status("ABORT SIG 42", "aborted"),
                 "        FAIL [  12.002s] (  4/103) nostromo ipc::a::tests::uncoloured_and_padded"]
        self.assertEqual(self.mod.parse_failed_log(as_log(lines)), {SHARD_JOB: [
            "nostromo::zz_fixture failed", "nostromo::zz_fixture segfaulted", "nostromo::zz_fixture timed_out",
            "nostromo::zz_fixture leak_failed", "nostromo::zz_fixture failed_and_leaked",
            "nostromo::zz_fixture aborted", "nostromo ipc::a::tests::uncoloured_and_padded",
        ]})


# ---------------------------------------------------------------------------
# select_run
# ---------------------------------------------------------------------------

class SelectRunTests(ModuleTestCase):
    SHA = "a" * 40
    NOT_BEFORE = dt.datetime(2026, 10, 16, 12, 0, 0, tzinfo=dt.timezone.utc)

    def run_(self, rid, created, sha=None, event="workflow_dispatch"):
        return {
            "databaseId": rid, "headSha": sha or self.SHA, "createdAt": created,
            "url": f"https://example.invalid/runs/{rid}", "event": event,
        }

    def select(self, runs):
        return self.mod.select_run(runs, self.SHA, self.NOT_BEFORE)

    def test_empty_list_gives_none(self):
        self.assertIsNone(self.select([]))

    def test_matching_run_is_returned(self):
        r = self.run_(1, "2026-10-16T12:00:05Z")
        self.assertEqual(self.select([r]), r)

    def test_wrong_event_is_ignored(self):
        self.assertIsNone(self.select([self.run_(1, "2026-10-16T12:00:05Z", event="push")]))

    def test_wrong_sha_is_ignored(self):
        self.assertIsNone(self.select([self.run_(1, "2026-10-16T12:00:05Z", sha="b" * 40)]))

    def test_run_just_outside_the_ten_second_slack_is_ignored(self):
        self.assertIsNone(self.select([self.run_(1, "2026-10-16T11:59:49Z")]))

    def test_run_inside_the_ten_second_slack_is_accepted(self):
        r = self.run_(1, "2026-10-16T11:59:51Z")
        self.assertEqual(self.select([r]), r)

    def test_newest_of_several_matches_wins_regardless_of_list_order(self):
        old = self.run_(1, "2026-10-16T12:00:01Z")
        new = self.run_(2, "2026-10-16T12:00:09Z")
        mid = self.run_(3, "2026-10-16T12:00:04Z")
        self.assertEqual(self.select([old, new, mid]), new)
        self.assertEqual(self.select([new, mid, old]), new)

    def test_non_matching_newer_run_does_not_beat_matching_older_run(self):
        good = self.run_(1, "2026-10-16T12:00:01Z")
        other = self.run_(2, "2026-10-16T12:00:30Z", event="push")
        self.assertEqual(self.select([other, good]), good)


# ---------------------------------------------------------------------------
# summarize
# ---------------------------------------------------------------------------

class SummarizeTests(ModuleTestCase):
    def test_green_fixture_exits_zero_with_every_job_success(self):
        jobs, code = self.mod.summarize(fixture_json("run_view_success.json"))
        self.assertEqual(code, 0)
        self.assertEqual(
            jobs,
            {
                "Python tooling tests": "success",
                "Swift tests (Mac app)": "success",
                "Build & Lint": "success",
                "Swift tests (NostromoKit)": "success",
                "iOS simulator build": "success",
            },
        )

    def test_failed_fixture_exits_one_and_names_the_failed_job(self):
        jobs, code = self.mod.summarize(fixture_json("run_view_failed.json"))
        self.assertEqual(code, 1)
        self.assertEqual(jobs["Build & Lint"], "failure")
        self.assertEqual(jobs["iOS simulator build"], "success")

    def test_skipped_jobs_alongside_successes_pass(self):
        data = fixture_json("run_view_success.json")
        for j in data["jobs"][:3]:
            j["conclusion"] = "skipped"
        jobs, code = self.mod.summarize(data)
        self.assertEqual(code, 0)
        self.assertEqual(sorted(set(jobs.values())), ["skipped", "success"])

    def test_cancelled_run_fails_even_if_jobs_look_fine(self):
        data = fixture_json("run_view_success.json")
        data["conclusion"] = "cancelled"
        self.assertEqual(self.mod.summarize(data)[1], 1)

    def test_timed_out_run_fails(self):
        data = fixture_json("run_view_success.json")
        data["conclusion"] = "timed_out"
        self.assertEqual(self.mod.summarize(data)[1], 1)

    def test_startup_failure_run_fails(self):
        data = fixture_json("run_view_success.json")
        data["conclusion"] = "startup_failure"
        self.assertEqual(self.mod.summarize(data)[1], 1)

    def test_one_cancelled_job_fails_the_run(self):
        data = copy.deepcopy(fixture_json("run_view_success.json"))
        data["jobs"][1]["conclusion"] = "cancelled"
        jobs, code = self.mod.summarize(data)
        self.assertEqual(code, 1)
        self.assertEqual(jobs[data["jobs"][1]["name"]], "cancelled")

    def test_job_without_conclusion_maps_to_its_status_and_fails(self):
        for empty in (None, ""):
            data = copy.deepcopy(fixture_json("run_view_success.json"))
            data["jobs"][0]["status"] = "in_progress"
            data["jobs"][0]["conclusion"] = empty
            jobs, code = self.mod.summarize(data)
            self.assertEqual(jobs[data["jobs"][0]["name"]], "in_progress")
            self.assertEqual(code, 1)


# ---------------------------------------------------------------------------
# CLI end to end with fake gh / git
# ---------------------------------------------------------------------------

FAKE_TOOL = r'''#!{python}
import datetime, json, os, sys

d = os.environ["FAKE_DIR"]
tool = os.path.basename(sys.argv[0])
args = sys.argv[1:]
with open(os.path.join(d, "calls.jsonl"), "a") as f:
    f.write(json.dumps([tool] + args) + "\n")
cfg = json.load(open(os.path.join(d, "config.json")))


def out(s=""):
    sys.stdout.write(s)
    sys.stdout.flush()


def counter(name):
    p = os.path.join(d, "counter_" + name)
    n = int(open(p).read()) if os.path.exists(p) else 0
    open(p, "w").write(str(n + 1))
    return n


if tool == "git":
    if args == ["rev-parse", "HEAD"]:
        out(cfg["head"] + "\n")
    elif args == ["rev-parse", "--abbrev-ref", "HEAD"]:
        out(cfg["branch"] + "\n")
    elif args[:1] == ["ls-remote"]:
        seq = cfg.get("remote_sha_seq")
        sha = (seq[min(counter("lsr"), len(seq) - 1)] if seq else cfg.get("remote_sha"))
        if sha:
            out(sha + "\t" + args[-1] + "\n")
    else:
        sys.stderr.write("fake git: unsupported " + repr(args) + "\n")
        sys.exit(1)
elif tool == "gh":
    if args[:2] == ["auth", "status"]:
        if not cfg.get("auth_ok", True):
            sys.stderr.write("You are not logged into any GitHub hosts.\n")
            sys.exit(1)
    elif args[:2] == ["workflow", "run"]:
        wr = cfg.get("workflow_run", {{}})
        if wr.get("rc", 0):
            sys.stderr.write(wr.get("stderr", "") + "\n")
            sys.exit(wr["rc"])
    elif args[:2] == ["run", "list"]:
        event = args[args.index("--event") + 1] if "--event" in args else None
        if event == "pull_request":
            n = counter("pr_list")
            appear = cfg.get("pr_runs_appear_after", 0)
            out(json.dumps(cfg.get("pr_runs", []) if n >= appear else []))
        else:
            now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
            runs = [
                {{"databaseId": 1, "headSha": "0" * 40, "createdAt": "2020-01-01T00:00:00Z",
                 "url": "https://example.invalid/runs/1", "event": "workflow_dispatch",
                 "headBranch": cfg["branch"], "status": "completed"}},
                {{"databaseId": 2, "headSha": cfg["head"], "createdAt": now,
                 "url": "https://example.invalid/runs/2", "event": "push",
                 "headBranch": cfg["branch"], "status": "completed"}},
            ]
            runs.extend(cfg.get("dispatch_runs", []))
            if cfg.get("discoverable", True):
                runs.insert(0, {{"databaseId": cfg["run_id"], "headSha": cfg["head"],
                                "createdAt": now, "url": cfg["run_url"],
                                "event": "workflow_dispatch", "headBranch": cfg["branch"],
                                "status": "completed"}})
            out(json.dumps(runs))
    elif args[:2] == ["pr", "list"]:
        out(json.dumps(cfg.get("prs", [])))
    elif args[:2] == ["run", "cancel"]:
        if cfg.get("cancel_rc", 0):
            sys.stderr.write("cannot cancel\n")
            sys.exit(cfg["cancel_rc"])
    elif args[:2] == ["run", "view"] and "--log-failed" in args:
        out(cfg.get("log_failed", ""))
    elif args[:2] == ["run", "view"]:
        views = cfg["views"]
        n = counter("view")
        out(json.dumps(views[min(n, len(views) - 1)]))
    else:
        sys.stderr.write("fake gh: unsupported " + repr(args) + "\n")
        sys.exit(1)
'''

HEAD = "c" * 40
RUN_ID = 424242
RUN_URL = "https://github.com/example/nostromo/actions/runs/424242"


def view(status, conclusion, jobs, url=RUN_URL, event=None):
    """jobs: list of (name, status, conclusion). `event` is added only when given."""
    payload = {
        "status": status,
        "conclusion": conclusion,
        "url": url,
        "jobs": [{"name": n, "status": s, "conclusion": c} for n, s, c in jobs],
    }
    if event is not None:
        payload["event"] = event
    return payload


# ---------------------------------------------------------------------------
# Early stop: expected_group_jobs / group_settled
# ---------------------------------------------------------------------------

CHANGES = "Detect changed paths"
MAC_JOBS = ["Mac tests shard 1/3", "Mac tests shard 2/3", "Mac tests shard 3/3", "Swift tests (Mac app)"]
RUST_SHARD_JOBS = ["Rust tests shard %d/4" % k for k in (1, 2, 3, 4)]
RUST_JOBS = ["Rust format", "Rust clippy", "Rust tests", "Rust macOS (platform code)", "Build & Lint"] + RUST_SHARD_JOBS
PYTHON_JOBS = ["Python tooling tests", "Python tooling tests (Linux)", "Python tooling tests (macOS-only set)"]


def jobs_view(pairs, status="in_progress", conclusion=None):
    return view(status, conclusion, [(n, st, c) for n, st, c in pairs])


def all_done(names, conclusion="success"):
    return [(n, "completed", conclusion) for n in names]


class ExpectedGroupJobsTests(ModuleTestCase):
    def test_every_group_names_its_jobs_and_the_changes_job(self):
        expect = {
            "mac": [CHANGES] + MAC_JOBS,
            "kit": [CHANGES, "Swift tests (NostromoKit)"],
            "ios": [CHANGES, "iOS simulator build"],
            "tv": [CHANGES, "tvOS simulator build"],
            "python": [CHANGES] + PYTHON_JOBS,
            "rust": [CHANGES] + RUST_JOBS,
        }
        for only, names in expect.items():
            with self.subTest(only=only):
                self.assertEqual(sorted(self.mod.expected_group_jobs(only)), sorted(names))

    def test_the_python_group_waits_for_the_aggregate_and_both_parts(self):
        names = self.mod.expected_group_jobs("python")
        for name in PYTHON_JOBS:
            with self.subTest(name=name):
                self.assertIn(name, names)

    def test_swift_is_the_union_of_mac_kit_ios_and_tv(self):
        union = set(self.mod.expected_group_jobs("mac")) | set(self.mod.expected_group_jobs("kit")) | set(
            self.mod.expected_group_jobs("ios")) | set(self.mod.expected_group_jobs("tv"))
        self.assertEqual(set(self.mod.expected_group_jobs("swift")), union)

    def test_every_expected_name_is_counted_by_the_group_filter(self):
        for only in ("rust", "python", "swift", "mac", "kit", "ios", "tv"):
            for name in self.mod.expected_group_jobs(only):
                with self.subTest(only=only, name=name):
                    self.assertTrue(self.mod.job_in_group(name, only))

    def test_the_shard_count_matches_the_aggregate_gate(self):
        if SCRIPTS_DIR not in sys.path:
            sys.path.insert(0, SCRIPTS_DIR)
        aggregate = importlib.import_module("ci_mac_aggregate")
        self.assertEqual(self.mod.MAC_SHARD_COUNT, aggregate.SHARD_COUNT)

    def test_the_rust_shard_count_matches_the_aggregate_gate(self):
        if SCRIPTS_DIR not in sys.path:
            sys.path.insert(0, SCRIPTS_DIR)
        aggregate = importlib.import_module("ci_rust_shards")
        self.assertEqual(self.mod.RUST_SHARD_COUNT, 4)
        self.assertEqual(self.mod.RUST_SHARD_COUNT, aggregate.SHARD_COUNT)


class GroupSettledTests(ModuleTestCase):
    SWIFT_DONE = all_done([CHANGES] + MAC_JOBS + ["Swift tests (NostromoKit)", "iOS simulator build", "tvOS simulator build"])

    def test_a_completed_run_is_settled(self):
        self.assertTrue(self.mod.group_settled(view("completed", "success", []), "kit"))

    def test_every_expected_job_completed_while_another_job_is_queued_is_settled(self):
        run = jobs_view(self.SWIFT_DONE + [("Rust tests", "queued", None), ("Python tooling tests", "queued", None)])
        self.assertTrue(self.mod.group_settled(run, "swift"))

    def test_an_aggregate_not_yet_listed_is_not_settled(self):
        jobs = [j for j in self.SWIFT_DONE if j[0] != "Swift tests (Mac app)"]
        self.assertFalse(self.mod.group_settled(jobs_view(jobs), "swift"))

    def test_a_missing_ios_job_is_not_settled(self):
        jobs = [j for j in self.SWIFT_DONE if j[0] != "iOS simulator build"]
        self.assertFalse(self.mod.group_settled(jobs_view(jobs), "swift"))
        self.assertTrue(self.mod.group_settled(jobs_view(jobs), "mac"))

    def test_a_shard_still_running_is_not_settled(self):
        jobs = [(n, "in_progress", None) if n == "Mac tests shard 2/3" else (n, st, c) for n, st, c in self.SWIFT_DONE]
        self.assertFalse(self.mod.group_settled(jobs_view(jobs), "mac"))

    def test_the_rust_group_waits_for_every_shard_to_be_listed_and_finished(self):
        done = all_done([CHANGES] + RUST_JOBS)
        self.assertTrue(self.mod.group_settled(jobs_view(done), "rust"))
        for shard in RUST_SHARD_JOBS:
            with self.subTest(shard=shard):
                listed = [j for j in done if j[0] != shard]
                self.assertFalse(self.mod.group_settled(jobs_view(listed), "rust"))
                running = [(n, "in_progress", None) if n == shard else (n, st, c) for n, st, c in done]
                self.assertFalse(self.mod.group_settled(jobs_view(running), "rust"))

    def test_a_failed_changes_job_settles_the_group(self):
        run = jobs_view([(CHANGES, "completed", "failure")])
        for only in ("swift", "kit", "rust"):
            with self.subTest(only=only):
                self.assertTrue(self.mod.group_settled(run, only))

    def test_the_python_group_is_not_settled_until_both_parts_and_the_aggregate_finished(self):
        done = all_done([CHANGES] + PYTHON_JOBS)
        self.assertTrue(self.mod.group_settled(jobs_view(done), "python"))
        for missing in PYTHON_JOBS:
            with self.subTest(missing=missing):
                listed = [j for j in done if j[0] != missing]
                self.assertFalse(self.mod.group_settled(jobs_view(listed), "python"))
                running = [(n, "in_progress", None) if n == missing else (n, st, c) for n, st, c in done]
                self.assertFalse(self.mod.group_settled(jobs_view(running), "python"))

    def test_the_python_group_matches_dispatch_suffixed_part_names(self):
        done = [(n + " (dispatch)", st, c)
                for n, st, c in all_done([CHANGES] + PYTHON_JOBS)]
        self.assertTrue(self.mod.group_settled(jobs_view(done), "python"))

    def test_a_skipped_changes_job_does_not_settle_the_group(self):
        self.assertFalse(self.mod.group_settled(jobs_view([(CHANGES, "completed", "skipped")]), "kit"))

    def test_changes_still_running_is_not_settled(self):
        self.assertFalse(self.mod.group_settled(jobs_view([(CHANGES, "in_progress", None)]), "kit"))

    def test_dispatch_suffixed_names_match(self):
        jobs = [(n + " (dispatch)", st, c) for n, st, c in all_done([CHANGES, "Swift tests (NostromoKit)"])]
        self.assertTrue(self.mod.group_settled(jobs_view(jobs), "kit"))

    def test_the_changes_job_is_required_even_when_the_group_job_finished(self):
        self.assertFalse(self.mod.group_settled(jobs_view(all_done(["Swift tests (NostromoKit)"])), "kit"))

    def test_the_run_json_is_not_modified(self):
        run = jobs_view(self.SWIFT_DONE)
        before = copy.deepcopy(run)
        self.mod.group_settled(run, "swift")
        self.assertEqual(run, before)


class CliHarness(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.dir = self._tmp.name
        self.bin = os.path.join(self.dir, "bin")
        os.mkdir(self.bin)
        body = FAKE_TOOL.format(python=sys.executable)
        for tool in ("gh", "git"):
            p = os.path.join(self.bin, tool)
            with open(p, "w") as f:
                f.write(body)
            os.chmod(p, os.stat(p).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
        self.config = {
            "head": HEAD, "branch": "feature/x", "remote_sha": HEAD, "auth_ok": True,
            "workflow_run": {"rc": 0}, "run_id": RUN_ID, "run_url": RUN_URL,
            "discoverable": True,
            "views": [view("completed", "success", [("Job", "completed", "success")])],
            "log_failed": "",
        }

    def run_cli(self, *argv):
        self.assertTrue(os.path.exists(SCRIPT), "scripts/ci_remote.py does not exist yet")
        with open(os.path.join(self.dir, "config.json"), "w") as f:
            json.dump(self.config, f)
        env = dict(os.environ)
        env["PATH"] = self.bin + os.pathsep + env.get("PATH", "")
        env["FAKE_DIR"] = self.dir
        proc = subprocess.run(
            [sys.executable, SCRIPT] + list(argv),
            cwd=self.dir, env=env, stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            universal_newlines=True, timeout=60,
        )
        self.proc = proc
        self.combined = proc.stdout + proc.stderr
        return proc

    def calls(self):
        path = os.path.join(self.dir, "calls.jsonl")
        if not os.path.exists(path):
            return []
        with open(path) as f:
            return [json.loads(l) for l in f if l.strip()]

    def calls_matching(self, *prefix):
        n = len(prefix)
        return [c for c in self.calls() if tuple(c[:n]) == prefix]

    FAST = ("--interval-s", "0", "--discover-interval-s", "0", "--discover-timeout-s", "2")


class CliPreflightTests(CliHarness):
    def test_unpushed_head_exits_2_telling_the_user_to_push_first(self):
        self.config["remote_sha"] = "d" * 40
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 2, self.combined)
        self.assertIn("push first", self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])

    def test_branch_missing_on_remote_exits_2_telling_the_user_to_push_first(self):
        self.config["remote_sha"] = ""
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 2, self.combined)
        self.assertIn("push first", self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])

    def test_gh_not_authenticated_exits_2_pointing_at_gh_auth_login(self):
        self.config["auth_ok"] = False
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 2, self.combined)
        self.assertIn("gh auth login", self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])

    def test_invalid_only_value_is_an_argparse_error(self):
        p = self.run_cli("--branch", "feature/x", "--only", "bogus", *self.FAST)
        self.assertEqual(p.returncode, 2, self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])

    def test_branch_defaults_to_the_current_git_branch(self):
        self.config["branch"] = "feature/current"
        self.config["remote_sha"] = HEAD
        self.config["views"] = [
            view("completed", "success", [("Swift tests (NostromoKit) (dispatch)", "completed", "success")])
        ]
        p = self.run_cli("--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertEqual(
            self.calls_matching("gh", "workflow", "run"),
            [["gh", "workflow", "run", "ci.yml", "--ref", "feature/current", "-f", "only=kit"]],
        )


class CliDispatchTests(CliHarness):
    def test_workflow_without_dispatch_trigger_explains_rebase_onto_main(self):
        self.config["workflow_run"] = {
            "rc": 1,
            "stderr": "could not create workflow dispatch event: HTTP 422: "
                      "Workflow does not have 'workflow_dispatch' trigger",
        }
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 2, self.combined)
        self.assertIn("predates the dispatch trigger", self.combined)
        self.assertIn("rebase onto main", self.combined)

    def test_happy_path_dispatches_discovers_waits_and_reports_success(self):
        self.config["views"] = [
            view("in_progress", None, [("Swift tests (NostromoKit) (dispatch)", "in_progress", None)]),
            view("completed", "success", [("Swift tests (NostromoKit) (dispatch)", "completed", "success")]),
        ]
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)

        self.assertEqual(
            self.calls_matching("gh", "workflow", "run"),
            [["gh", "workflow", "run", "ci.yml", "--ref", "feature/x", "-f", "only=kit"]],
        )
        discovery = [c for c in self.calls_matching("gh", "run", "list") if "10" in c]
        self.assertEqual(
            discovery[0],
            ["gh", "run", "list", "--workflow", "ci.yml", "--branch", "feature/x",
             "--event", "workflow_dispatch", "--limit", "10",
             "--json", "databaseId,headSha,createdAt,url,event"],
        )
        views = self.calls_matching("gh", "run", "view", str(RUN_ID))
        self.assertGreaterEqual(len(views), 2)
        self.assertIn(
            ["gh", "run", "view", str(RUN_ID), "--json", "status,conclusion,jobs,url,event"], views
        )
        self.assertEqual(self.combined.count(RUN_URL), 1, self.combined)
        self.assertRegex(
            self.combined,
            r"(?m)^.*Swift tests \(NostromoKit\) \(dispatch\).*success.*$",
        )
        self.assertEqual(
            [c for c in self.calls() if "--log-failed" in c], [],
            "a green run must not fetch failure logs",
        )

    def test_run_that_never_finishes_exits_3_with_resume_hint_and_never_cancels(self):
        self.config["views"] = [
            view("in_progress", None, [("Job", "in_progress", None)])
        ]
        p = self.run_cli("--branch", "feature/x", "--only", "kit", "--timeout-min", "0", *self.FAST)
        self.assertEqual(p.returncode, 3, self.combined)
        self.assertIn(RUN_URL, self.combined)
        self.assertIn(f"make ci-remote RUN={RUN_ID}", self.combined)
        self.assertEqual(self.calls_matching("gh", "run", "cancel"), [])

    def test_run_never_discovered_exits_3_saying_it_could_not_be_found(self):
        self.config["discoverable"] = False
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 3, self.combined)
        self.assertRegex(
            self.combined.lower(),
            r"(could not|couldn't|unable to) (be )?(find|found|discover)|not found",
        )
        self.assertEqual(self.calls_matching("gh", "run", "cancel"), [])

    def test_job_state_lines_print_once_per_change_not_once_per_poll(self):
        A, B = "Alpha job", "Beta job"
        self.config["views"] = [
            view("in_progress", None, [(A, "in_progress", None), (B, "queued", None)]),
            view("in_progress", None, [(A, "completed", "success"), (B, "in_progress", None)]),
            view("in_progress", None, [(A, "completed", "success"), (B, "in_progress", None)]),
            view("in_progress", None, [(A, "completed", "success"), (B, "in_progress", None)]),
            view("completed", "success", [(A, "completed", "success"), (B, "completed", "success")]),
        ]
        p = self.run_cli("--branch", "feature/x", "--only", "all", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)

        def count(job, status_re):
            return len([
                l for l in self.combined.splitlines()
                if job in l and re.search(status_re, l)
            ])

        # B stays in_progress across three polls: it is announced once.
        self.assertEqual(count(B, r"in[_ ]progress"), 1, self.combined)
        self.assertEqual(count(A, r"in[_ ]progress"), 1, self.combined)
        # A's success is announced at the change, and may be repeated once in
        # the final summary, but never once per poll (3 polls saw it).
        self.assertGreaterEqual(count(A, r"success"), 1)
        self.assertLessEqual(count(A, r"success"), 2, self.combined)
        self.assertGreaterEqual(count(B, r"success"), 1)


class CliRunIdTests(CliHarness):
    def test_run_id_skips_dispatch_remote_check_and_run_list(self):
        self.config["views"] = [fixture_json("run_view_success.json")]
        p = self.run_cli("--run-id", "38900814201", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])
        self.assertEqual(self.calls_matching("git", "ls-remote"), [])
        self.assertEqual(self.calls_matching("gh", "run", "list"), [])
        self.assertTrue(self.calls_matching("gh", "run", "view", "38900814201"))

    def test_green_run_by_id_exits_0_with_no_failed_lines_and_no_log_fetch(self):
        self.config["views"] = [fixture_json("run_view_success.json")]
        p = self.run_cli("--run-id", "38900814201", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertNotRegex(p.stdout, r"(?m)^FAILED ")
        self.assertEqual([c for c in self.calls() if "--log-failed" in c], [])

    def test_failed_run_by_id_exits_1_and_prints_a_FAILED_line_per_parsed_failure(self):
        self.config["views"] = [fixture_json("run_view_failed.json")]
        self.config["log_failed"] = fixture_text("cargo_test_failure.log")
        p = self.run_cli("--run-id", "38812665891", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)
        self.assertTrue(self.calls_matching("gh", "run", "view", "38812665891", "--log-failed"))
        failed_lines = [l for l in p.stdout.splitlines() if l.startswith("FAILED ")]
        self.assertEqual(
            failed_lines,
            [
                "FAILED Build & Lint: a_doc_with_hostile_names_and_values_gives_a_safe_detail_for_the_id_it_was_listed_under",
                "FAILED Build & Lint: hostile_doc_values_and_names_reach_the_list_only_as_fenced_one_line_data",
            ],
        )

    def test_failed_run_by_id_with_xctest_log_names_each_test(self):
        self.config["views"] = [fixture_json("run_view_failed.json")]
        log = fixture_text("mac_xctest_failure.log").replace("Swift tests (Mac app)", "Build & Lint")
        self.config["log_failed"] = log
        p = self.run_cli("--run-id", "38812665891", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)
        for name in ("testRenderedHeightMatchesGoldensWithContentAvailable",
                     "testRenderedHeightMatchesGoldensWithContentUnavailable"):
            self.assertIn(
                f"FAILED Build & Lint: NostromoTests.ChatTurnViewLayoutTests/{name}",
                p.stdout.splitlines(),
            )
        self.assertEqual(self.calls_matching("gh", "run", "cancel"), [])


# ---------------------------------------------------------------------------
# Attach to the PR's own run, ONLY= filtering, stale dispatch cancel, superseded
# ---------------------------------------------------------------------------

def _iso(minutes_ago):
    t = dt.datetime.now(dt.timezone.utc) - dt.timedelta(minutes=minutes_ago)
    return t.strftime("%Y-%m-%dT%H:%M:%SZ")


def pr_run(run_id=777, head=HEAD, minutes_ago=5, status="in_progress", conclusion=None):
    return {"databaseId": run_id, "headSha": head, "createdAt": _iso(minutes_ago),
            "url": "https://github.com/example/nostromo/actions/runs/%d" % run_id,
            "event": "pull_request", "status": status, "conclusion": conclusion}


SWIFT_OK = [
    ("Detect changed paths", "completed", "success"),
    ("Mac tests shard 1/3", "completed", "success"),
    ("Mac tests shard 2/3", "completed", "success"),
    ("Mac tests shard 3/3", "completed", "success"),
    ("Swift tests (Mac app)", "completed", "success"),
    ("Swift tests (NostromoKit)", "completed", "success"),
    ("iOS simulator build", "completed", "success"),
    ("tvOS simulator build", "completed", "success"),
]


class JobInGroupTests(ModuleTestCase):
    def test_every_group(self):
        g = self.mod.job_in_group
        for name in ("Rust format", "Rust clippy", "Rust tests", "Rust macOS (platform code)", "Build & Lint"):
            self.assertTrue(g(name, "rust"), name)
            self.assertFalse(g(name, "swift"), name)
        for name in PYTHON_JOBS:
            self.assertTrue(g(name, "python"), name)
            self.assertFalse(g(name, "swift"), name)
            self.assertFalse(g(name, "rust"), name)
        for name in ("Mac tests shard 1/3", "Mac tests shard 3/3", "Swift tests (Mac app)"):
            self.assertTrue(g(name, "mac"), name)
            self.assertTrue(g(name, "swift"), name)
            self.assertFalse(g(name, "kit"), name)
            self.assertFalse(g(name, "ios"), name)
        self.assertTrue(g("Swift tests (NostromoKit)", "kit"))
        self.assertTrue(g("Swift tests (NostromoKit)", "swift"))
        self.assertFalse(g("Swift tests (NostromoKit)", "mac"))
        self.assertTrue(g("iOS simulator build", "ios"))
        self.assertTrue(g("iOS simulator build", "swift"))
        self.assertFalse(g("iOS simulator build", "kit"))
        self.assertTrue(g("tvOS simulator build", "tv"))
        self.assertTrue(g("tvOS simulator build", "swift"))
        self.assertFalse(g("tvOS simulator build", "ios"))
        self.assertFalse(g("iOS simulator build", "tv"))
        self.assertTrue(g("anything at all", "all"))

    def test_dispatch_suffix_is_ignored(self):
        g = self.mod.job_in_group
        self.assertTrue(g("Mac tests shard 2/3 (dispatch)", "mac"))
        self.assertTrue(g("Swift tests (NostromoKit) (dispatch)", "kit"))
        self.assertTrue(g("iOS simulator build (dispatch)", "ios"))
        for name in PYTHON_JOBS:
            self.assertTrue(g(name + " (dispatch)", "python"), name)

    def test_shard_regex_is_strict(self):
        g = self.mod.job_in_group
        self.assertFalse(g("Mac tests shard x/3", "mac"))
        self.assertFalse(g("Mac tests shard 1/3 extra", "mac"))

    def test_rust_test_shards_are_counted_by_the_rust_group_only(self):
        for name in RUST_SHARD_JOBS:
            for job in (name, name + " (dispatch)"):
                with self.subTest(job=job):
                    self.assertTrue(self.mod.job_in_group(job, "rust"))
                    for only in ("swift", "python", "mac", "kit", "ios", "tv"):
                        self.assertFalse(self.mod.job_in_group(job, only), only)

    def test_the_rust_shard_regex_is_strict(self):
        for name in ("Rust tests shard x/4", "Rust tests shard 1/4 extra", "Old Rust tests shard 1/4"):
            with self.subTest(name=name):
                self.assertFalse(self.mod.job_in_group(name, "rust"))

    def test_detect_changed_paths_is_in_every_group(self):
        for only in ("rust", "python", "swift", "mac", "kit", "ios", "all"):
            self.assertTrue(self.mod.job_in_group("Detect changed paths", only), only)
            self.assertTrue(self.mod.job_in_group("Detect changed paths (dispatch)", only), only)


class SelectPrRunTests(ModuleTestCase):
    def test_keeps_only_pull_request_runs_of_the_head(self):
        runs = [pr_run(1, head="d" * 40), dict(pr_run(2), event="push"), dict(pr_run(3), event="workflow_dispatch")]
        self.assertIsNone(self.mod.select_pr_run(runs, HEAD))

    def test_newest_wins_ties_by_larger_id(self):
        a, b, c = pr_run(10, minutes_ago=30), pr_run(11, minutes_ago=2), pr_run(12, minutes_ago=2)
        b["createdAt"] = c["createdAt"]
        self.assertEqual(self.mod.select_pr_run([a, b, c], HEAD)["databaseId"], 12)
        self.assertEqual(self.mod.select_pr_run([c, a, b], HEAD)["databaseId"], 12)


class StaleDispatchRunsTests(ModuleTestCase):
    def run_(self, **kw):
        base = {"databaseId": 5, "headSha": "a" * 40, "headBranch": "feature/x",
                "status": "in_progress", "event": "workflow_dispatch"}
        base.update(kw)
        return base

    def stale(self, runs, branch="feature/x", head=HEAD):
        return [r["databaseId"] for r in self.mod.stale_dispatch_runs(runs, branch, head)]

    def test_returns_open_dispatch_runs_of_another_head_on_the_same_branch(self):
        for status in ("queued", "in_progress", "waiting", "pending", "requested"):
            self.assertEqual(self.stale([self.run_(status=status)]), [5], status)

    def test_nothing_for_everything_else(self):
        self.assertEqual(self.stale([self.run_(status="completed")]), [])
        self.assertEqual(self.stale([self.run_(headSha=HEAD)]), [])
        self.assertEqual(self.stale([self.run_(event="pull_request")]), [])
        self.assertEqual(self.stale([self.run_(event="push")]), [])
        self.assertEqual(self.stale([self.run_(headBranch="other")]), [])
        self.assertEqual(self.stale([self.run_(headBranch="main")], branch="main"), [])


class SummarizeGroupTests(ModuleTestCase):
    def run_json(self, jobs, conclusion="failure"):
        return view("completed", conclusion, jobs)

    def test_all_matches_summarize(self):
        run = self.run_json([("Rust tests", "completed", "failure")])
        _, _, code = self.mod.summarize_group(run, "all", "pull_request")
        self.assertEqual(code, self.mod.summarize(run)[1])

    def test_rust_failure_does_not_fail_swift(self):
        run = self.run_json(SWIFT_OK + [("Rust tests", "completed", "failure")])
        sel, other, code = self.mod.summarize_group(run, "swift", "pull_request")
        self.assertEqual(code, 0)
        self.assertEqual(other, {"Rust tests": "failure"})
        self.assertNotIn("Rust tests", sel)

    def test_selected_failure_or_pr_skip_is_bad(self):
        failed = self.run_json([SWIFT_OK[0], ("Swift tests (NostromoKit)", "completed", "failure")])
        self.assertEqual(self.mod.summarize_group(failed, "swift", "pull_request")[2], 1)
        skipped = self.run_json([SWIFT_OK[0], ("iOS simulator build", "completed", "skipped")])
        self.assertEqual(self.mod.summarize_group(skipped, "swift", "pull_request")[2], 1)
        self.assertEqual(self.mod.summarize_group(skipped, "swift", "workflow_dispatch")[2], 0)

    def test_changes_job_failure_is_bad_for_every_group(self):
        run = self.run_json([("Detect changed paths", "completed", "failure")] + SWIFT_OK[1:])
        self.assertEqual(self.mod.summarize_group(run, "ios", "pull_request")[2], 1)

    def test_run_without_the_group_is_exit_3(self):
        run = self.run_json([SWIFT_OK[0], ("Rust tests", "completed", "success")], "success")
        self.assertEqual(self.mod.summarize_group(run, "swift", "workflow_dispatch")[2], 3)

    def test_unfinished_selected_job_is_bad(self):
        run = view("completed", "success", [SWIFT_OK[0], ("iOS simulator build", "in_progress", None)])
        self.assertEqual(self.mod.summarize_group(run, "ios", "pull_request")[2], 1)


class CliAttachTests(CliHarness):
    def swift_view(self, jobs=None, conclusion="success"):
        return view("completed", conclusion, jobs or SWIFT_OK, url="https://x/runs/777")

    def test_attaches_to_the_pr_run_and_never_dispatches(self):
        self.config["pr_runs"] = [pr_run(776, minutes_ago=20), pr_run(777, minutes_ago=5)]
        self.config["views"] = [self.swift_view()]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])
        self.assertTrue(self.calls_matching("gh", "run", "view", "777"))
        self.assertIn("Attaching to pull_request run 777 for cccccccccc (no dispatch); reporting ONLY=swift jobs",
                      self.combined)
        self.assertEqual(self.calls_matching("gh", "run", "cancel"), [])

    def test_only_swift_ignores_a_rust_failure_and_says_so(self):
        self.config["pr_runs"] = [pr_run(777)]
        self.config["views"] = [self.swift_view(SWIFT_OK + [("Rust tests", "completed", "failure")], "failure")]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertIn("Outside ONLY=swift: 1 failed (Rust tests) - not counted", p.stdout)
        self.assertNotRegex(p.stdout, r"(?m)^FAILED ")

    def test_only_swift_fails_on_a_failed_or_skipped_selected_job(self):
        self.config["pr_runs"] = [pr_run(777)]
        jobs = [j for j in SWIFT_OK if j[0] != "iOS simulator build"] + [("iOS simulator build", "completed", "skipped")]
        self.config["views"] = [self.swift_view(jobs, "success")]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)
        self.assertIn("FAILED iOS simulator build: skipped", p.stdout)

    def test_a_failed_rust_shard_is_reported_as_the_rust_check_with_the_test_name(self):
        self.config["pr_runs"] = [pr_run(777)]
        jobs = [(CHANGES, "completed", "success")] + [
            (n, "completed", "failure" if n in (SHARD_JOB, "Rust tests") else "success") for n in RUST_JOBS]
        self.config["views"] = [view("completed", "failure", jobs)]
        self.config["log_failed"] = as_log(nextest_lines("failing")).replace("\x1b", "^[")
        p = self.run_cli("--branch", "feature/x", "--only", "rust", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)
        self.assertIn("FAILED Rust tests / shard 2: nostromo::zz_fixture a_failing_test", p.stdout)

    def test_failed_lines_only_for_selected_jobs(self):
        self.config["pr_runs"] = [pr_run(777)]
        jobs = [SWIFT_OK[0], ("Swift tests (NostromoKit)", "completed", "failure"),
                ("Rust tests", "completed", "failure")]
        self.config["views"] = [self.swift_view(jobs, "failure")]
        self.config["log_failed"] = (
            line("Swift tests (NostromoKit)", "Test Case '-[KitTests.FooTests testBar]' failed (0.1 seconds).") + "\n"
            + line("Rust tests", "test some::rust_test ... FAILED") + "\n")
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)
        failed = [l for l in p.stdout.splitlines() if l.startswith("FAILED ")]
        self.assertEqual(failed, ["FAILED Swift tests (NostromoKit): KitTests.FooTests/testBar"])

    def test_waits_for_the_pr_run_to_appear(self):
        self.config["prs"] = [{"number": 9, "baseRefName": "main", "mergeable": "MERGEABLE"}]
        self.config["pr_runs"] = [pr_run(777)]
        self.config["pr_runs_appear_after"] = 3
        self.config["views"] = [self.swift_view()]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST, "--pr-run-wait-s", "20")
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])
        self.assertTrue(self.calls_matching("gh", "pr", "list"))

    def test_no_pr_run_after_the_wait_exits_3_without_dispatching(self):
        self.config["prs"] = [{"number": 9, "baseRefName": "main", "mergeable": "MERGEABLE"}]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST, "--pr-run-wait-s", "0.2")
        self.assertEqual(p.returncode, 3, self.combined)
        self.assertIn("not dispatching a duplicate", self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])

    def test_conflicting_pr_exits_2_with_rebase_message(self):
        self.config["prs"] = [{"number": 9, "baseRefName": "main", "mergeable": "CONFLICTING"}]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST, "--pr-run-wait-s", "0.2")
        self.assertEqual(p.returncode, 2, self.combined)
        self.assertIn("PR #9 conflicts with main, so GitHub runs no pull_request checks for it: "
                      "rebase onto main and push.", self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])

    def test_pr_into_another_base_is_not_a_pr_into_main(self):
        self.config["prs"] = [{"number": 9, "baseRefName": "release", "mergeable": "MERGEABLE"}]
        self.config["views"] = [view("completed", "success", [("Swift tests (NostromoKit) (dispatch)", "completed", "success")])]
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertEqual(len(self.calls_matching("gh", "workflow", "run")), 1)

    def test_no_pr_dispatches_as_before(self):
        self.config["views"] = [view("completed", "success", [("Swift tests (NostromoKit) (dispatch)", "completed", "success")])]
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertEqual(
            self.calls_matching("gh", "workflow", "run"),
            [["gh", "workflow", "run", "ci.yml", "--ref", "feature/x", "-f", "only=kit"]])

    def test_in_flight_dispatch_of_the_same_head_is_attached_to(self):
        self.config["dispatch_runs"] = [{
            "databaseId": 555, "headSha": HEAD, "headBranch": "feature/x", "createdAt": _iso(3),
            "status": "in_progress", "url": "https://x/runs/555", "event": "workflow_dispatch"}]
        self.config["views"] = [view("completed", "success", [("Swift tests (NostromoKit) (dispatch)", "completed", "success")])]
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])
        self.assertTrue(self.calls_matching("gh", "run", "view", "555"))
        self.assertIn("Attaching to in-flight dispatch run 555 for cccccccccc (no new dispatch)", self.combined)

    def test_dispatch_flag_dispatches_even_with_a_pr_run(self):
        self.config["pr_runs"] = [pr_run(777)]
        self.config["views"] = [view("completed", "success", [("Swift tests (NostromoKit) (dispatch)", "completed", "success")])]
        p = self.run_cli("--branch", "feature/x", "--only", "kit", "--dispatch", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertEqual(len(self.calls_matching("gh", "workflow", "run")), 1)

    def test_run_id_makes_no_list_pr_or_cancel_calls(self):
        self.config["views"] = [fixture_json("run_view_success.json")]
        self.run_cli("--run-id", "38900814201", "--only", "all", *self.FAST)
        self.assertEqual(self.calls_matching("gh", "run", "list"), [])
        self.assertEqual(self.calls_matching("gh", "pr", "list"), [])
        self.assertEqual(self.calls_matching("gh", "run", "cancel"), [])
        self.assertEqual(self.calls_matching("git", "ls-remote"), [])

    def test_cancelled_pr_run_with_unchanged_head_exits_3_with_rerun_hint(self):
        self.config["pr_runs"] = [pr_run(777, status="completed", conclusion="cancelled")]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 3, self.combined)
        self.assertIn("gh run rerun 777", self.combined)
        self.assertIn("make ci-remote DISPATCH=1", self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])
        self.assertEqual(self.calls_matching("gh", "run", "view"), [])

    def test_cancelled_pr_run_after_the_branch_moved_says_so(self):
        self.config["pr_runs"] = [pr_run(777, status="completed", conclusion="cancelled")]
        self.config["remote_sha_seq"] = [HEAD, "e" * 40]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 3, self.combined)
        self.assertIn("feature/x moved on to eeeeeeeeee; nothing to report for cccccccccc", self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])

    def test_run_cancelled_after_the_branch_moved_on_exits_3_not_1(self):
        self.config["pr_runs"] = [pr_run(777)]
        self.config["remote_sha_seq"] = [HEAD, "e" * 40]
        self.config["views"] = [view("completed", "cancelled", [("Swift tests (NostromoKit)", "completed", "cancelled")])]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 3, self.combined)
        self.assertIn("feature/x moved on to eeeeeeeeee; run 777 was cancelled as superseded"
                      " - nothing failed in cccccccccc", self.combined)

    def test_run_cancelled_with_unchanged_head_still_fails(self):
        self.config["pr_runs"] = [pr_run(777)]
        self.config["views"] = [view("completed", "cancelled", [("Swift tests (NostromoKit)", "completed", "cancelled")])]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)

    def test_dispatch_run_without_the_selected_group_exits_3(self):
        self.config["views"] = [view("completed", "success", [("Rust tests (dispatch)", "completed", "success")])]
        p = self.run_cli("--branch", "feature/x", "--only", "rust", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        p = self.run_cli("--branch", "feature/x", "--only", "ios", "--dispatch", *self.FAST)
        self.assertEqual(p.returncode, 3, self.combined)
        self.assertIn("did not include the ONLY=ios jobs; force one with make ci-remote DISPATCH=1 ONLY=ios",
                      self.combined)


class CliEarlyStopTests(CliHarness):
    SWIFT_DONE = all_done([CHANGES] + MAC_JOBS + ["Swift tests (NostromoKit)", "iOS simulator build", "tvOS simulator build"])

    def swift_views(self):
        running = [(n, "in_progress", None) if n == "Swift tests (NostromoKit)" else (n, st, c)
                   for n, st, c in self.SWIFT_DONE]
        settled = self.SWIFT_DONE + [("Python tooling tests", "queued", None), ("Rust tests", "completed", "failure")]
        return [view("in_progress", None, running, url="https://x/runs/777", event="pull_request"),
                view("in_progress", None, settled, url="https://x/runs/777", event="pull_request")]

    def plain_views(self, calls):
        return [c for c in calls if c[:4] == ["gh", "run", "view", "777"] and "--log-failed" not in c]

    def test_only_swift_stops_once_the_swift_jobs_finished_and_names_the_queued_job(self):
        self.config["pr_runs"] = [pr_run(777)]
        self.config["views"] = self.swift_views()
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertIn("Stopped waiting: every ONLY=swift job has finished; 1 other jobs still queued or "
                      "running (not counted): Python tooling tests", p.stdout)
        self.assertIn("Outside ONLY=swift: 1 failed (Rust tests) - not counted", p.stdout)
        self.assertIn("PR checks run 777: in progress", p.stdout)
        self.assertNotRegex(p.stdout, r"(?m)^FAILED ")
        self.assertEqual(len(self.plain_views(self.calls())), 2, "no run view after settling")

    def test_a_still_running_group_job_keeps_the_wait_going_until_it_settles(self):
        self.config["pr_runs"] = [pr_run(777)]
        views = self.swift_views()
        self.config["views"] = [views[0], views[0], views[1]]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertEqual(len(self.plain_views(self.calls())), 3)

    def test_only_all_waits_for_the_run_to_complete(self):
        self.config["pr_runs"] = [pr_run(777)]
        settled = self.swift_views()[1]
        done = view("completed", "failure", settled["jobs"], url="https://x/runs/777", event="pull_request")
        for j in done["jobs"]:
            if j["name"] == "Python tooling tests":
                j.update(status="completed", conclusion="success")
        self.config["views"] = [settled, done]
        self.config["log_failed"] = ""
        p = self.run_cli("--branch", "feature/x", "--only", "all", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)
        self.assertNotIn("Stopped waiting", p.stdout)
        self.assertEqual(len(self.plain_views(self.calls())), 2)

    def test_a_failed_selected_job_is_reported_on_an_early_stop(self):
        self.config["pr_runs"] = [pr_run(777)]
        jobs = [(n, st, "failure" if n == "iOS simulator build" else c) for n, st, c in self.SWIFT_DONE]
        jobs.append(("Rust tests", "queued", None))
        self.config["views"] = [view("in_progress", None, jobs, url="https://x/runs/777", event="pull_request")]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)
        self.assertIn("FAILED iOS simulator build: failure (no failed-step log available)", p.stdout)
        self.assertIn("Stopped waiting", p.stdout)

    def test_a_skipped_selected_job_on_a_pr_run_fails_an_early_stop(self):
        self.config["pr_runs"] = [pr_run(777)]
        jobs = [(n, st, "skipped" if n == "iOS simulator build" else c) for n, st, c in self.SWIFT_DONE]
        jobs.append(("Rust tests", "queued", None))
        self.config["views"] = [view("in_progress", None, jobs, url="https://x/runs/777", event="pull_request")]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)
        self.assertIn("FAILED iOS simulator build: skipped", p.stdout)

    def test_a_failed_changes_job_stops_the_wait_with_a_failure(self):
        self.config["pr_runs"] = [pr_run(777)]
        self.config["views"] = [view("in_progress", None, [(CHANGES, "completed", "failure"),
                                                          ("Rust tests", "queued", None)],
                                     url="https://x/runs/777", event="pull_request")]
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)
        self.assertIn("FAILED %s: failure" % CHANGES, p.stdout)

    def test_a_selected_job_cancelled_because_the_branch_moved_on_exits_3(self):
        self.config["pr_runs"] = [pr_run(777)]
        self.config["remote_sha_seq"] = [HEAD, "e" * 40]
        jobs = [(n, st, "cancelled" if n == "Swift tests (NostromoKit)" else c) for n, st, c in self.SWIFT_DONE]
        jobs.append(("Rust tests", "queued", None))
        self.config["views"] = [view("in_progress", None, jobs, url="https://x/runs/777", event="pull_request")]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 3, self.combined)
        self.assertIn("feature/x moved on to eeeeeeeeee; run 777 was cancelled as superseded", self.combined)

    def test_a_selected_job_cancelled_with_an_unchanged_head_still_fails(self):
        self.config["pr_runs"] = [pr_run(777)]
        jobs = [(n, st, "cancelled" if n == "Swift tests (NostromoKit)" else c) for n, st, c in self.SWIFT_DONE]
        self.config["views"] = [view("in_progress", None, jobs, url="https://x/runs/777", event="pull_request")]
        p = self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)


class CliRunIdEventTests(CliHarness):
    def skipped_ios(self, event):
        jobs = [(n, st, "skipped" if n == "iOS simulator build" else c) for n, st, c in SWIFT_OK]
        return view("completed", "success", jobs, event=event)

    def test_a_skipped_selected_job_on_a_pull_request_run_is_a_failure(self):
        self.config["views"] = [self.skipped_ios("pull_request")]
        p = self.run_cli("--run-id", "777", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 1, self.combined)
        self.assertRegex(p.stdout, r"(?m)^FAILED iOS simulator build: skipped")

    def test_the_same_payload_from_a_dispatch_run_is_fine(self):
        self.config["views"] = [self.skipped_ios("workflow_dispatch")]
        p = self.run_cli("--run-id", "777", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertNotRegex(p.stdout, r"(?m)^FAILED ")

    def test_a_payload_without_an_event_is_judged_as_a_dispatch_run(self):
        self.config["views"] = [self.skipped_ios(None)]
        p = self.run_cli("--run-id", "777", "--only", "swift", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)

    def test_run_id_asks_for_the_event_and_makes_no_list_pr_or_cancel_calls(self):
        self.config["views"] = [self.skipped_ios("pull_request")]
        self.run_cli("--run-id", "777", "--only", "swift", *self.FAST)
        self.assertEqual(self.calls_matching("gh", "run", "list"), [])
        self.assertEqual(self.calls_matching("gh", "pr", "list"), [])
        self.assertEqual(self.calls_matching("gh", "run", "cancel"), [])
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [])
        self.assertIn(["gh", "run", "view", "777", "--json", "status,conclusion,jobs,url,event"],
                      self.calls_matching("gh", "run", "view", "777"))


class CliStaleDispatchTests(CliHarness):
    STALE = {"databaseId": 901, "headSha": "a" * 40, "headBranch": "feature/x", "createdAt": _iso(60),
             "status": "in_progress", "url": "https://x/runs/901", "event": "workflow_dispatch"}

    def ok_view(self):
        return view("completed", "success", [("Swift tests (NostromoKit) (dispatch)", "completed", "success")])

    def test_cancels_exactly_the_stale_run(self):
        other_branch = dict(self.STALE, databaseId=902, headBranch="other")
        current = dict(self.STALE, databaseId=903, headSha=HEAD)
        done = dict(self.STALE, databaseId=904, status="completed")
        self.config["dispatch_runs"] = [self.STALE, other_branch, current, done]
        self.config["views"] = [self.ok_view()]
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertEqual(self.calls_matching("gh", "run", "cancel"), [["gh", "run", "cancel", "901"]])
        self.assertIn("Cancelled superseded dispatch run 901 (aaaaaaaaaa) on feature/x", p.stdout)

    def test_a_failed_cancel_warns_and_keeps_the_exit_code(self):
        self.config["dispatch_runs"] = [self.STALE]
        self.config["cancel_rc"] = 1
        self.config["views"] = [self.ok_view()]
        p = self.run_cli("--branch", "feature/x", "--only", "kit", *self.FAST)
        self.assertEqual(p.returncode, 0, self.combined)
        self.assertIn("could not cancel superseded dispatch run 901", p.stderr)

    def test_main_is_never_cancelled(self):
        self.config["branch"] = "main"
        self.config["dispatch_runs"] = [dict(self.STALE, headBranch="main")]
        self.config["views"] = [self.ok_view()]
        self.run_cli("--branch", "main", "--only", "kit", *self.FAST)
        self.assertEqual(self.calls_matching("gh", "run", "cancel"), [])

    def test_dispatch_flag_still_cancels_stale_runs(self):
        self.config["dispatch_runs"] = [self.STALE]
        self.config["views"] = [self.ok_view()]
        self.run_cli("--branch", "feature/x", "--only", "kit", "--dispatch", *self.FAST)
        self.assertEqual(self.calls_matching("gh", "run", "cancel"), [["gh", "run", "cancel", "901"]])

    def test_pull_request_runs_are_never_cancelled(self):
        self.config["pr_runs"] = [pr_run(777)]
        self.config["views"] = [view("completed", "success", SWIFT_OK)]
        self.run_cli("--branch", "feature/x", "--only", "swift", *self.FAST)
        self.assertEqual(self.calls_matching("gh", "run", "cancel"), [])
        self.assertEqual(self.calls_matching("gh", "run", "rerun"), [])


# ---------------------------------------------------------------------------
# A pull_request run whose macOS checks were deferred to main
# ---------------------------------------------------------------------------

MARKER = "macOS checks deferred to main"


def deferred_view(jobs=None, marker="success", event="pull_request", status="completed",
                  conclusion="success", marker_job=CHANGES):
    """A run whose `marker_job` carries the marker step with conclusion `marker` (None: no such step)."""
    payload = view(status, conclusion, jobs or SWIFT_OK, url="https://x/runs/777", event=event)
    for job in payload["jobs"]:
        steps = [{"name": "Set up job", "conclusion": "success", "status": "completed"},
                 {"name": "Classify changed paths", "conclusion": "success", "status": "completed"}]
        if marker is not None and job["name"] == marker_job:
            steps.append({"name": MARKER, "conclusion": marker, "status": "completed"})
        job["steps"] = steps
    return payload


class DeferredMacosChecksTests(CliHarness):
    MACOS_GROUPS = ("swift", "mac", "kit", "ios", "tv")

    def run_pr(self, only, payload):
        self.config["pr_runs"] = [pr_run(777)]
        self.config["views"] = [payload]
        return self.run_cli("--branch", "feature/x", "--only", only, *self.FAST)

    def deferred_lines(self):
        return [ln for ln in self.proc.stdout.splitlines() + self.proc.stderr.splitlines()
                if "deferred" in ln.lower()]

    def fresh(self):
        """A new fake gh/git directory for the next row of a table."""
        self.doCleanups()
        self.setUp()

    def assert_nothing_verified(self, only):
        self.assertEqual(self.proc.returncode, 3, self.combined)
        self.assertIn("deferred", self.combined)
        self.assertIn("nothing was verified", self.combined.lower())
        self.assertIn("make ci-remote ONLY=%s DISPATCH=1" % only, self.combined)
        self.assertNotIn("did not include", self.combined)
        self.assertEqual(self.calls_matching("gh", "workflow", "run"), [], "never dispatches by itself")

    def test_the_marker_is_a_module_constant(self):
        self.assertEqual(getattr(load_module(), "DEFERRED_STEP", None), MARKER)

    def test_pmm7_a_green_deferred_run_is_not_a_pass_for_a_macos_group(self):
        for only in self.MACOS_GROUPS:
            with self.subTest(only=only):
                self.fresh()
                self.run_pr(only, deferred_view())
                self.assert_nothing_verified(only)

    def test_pmm7_run_id_of_a_deferred_run_exits_3_too(self):
        for only in self.MACOS_GROUPS:
            with self.subTest(only=only):
                self.fresh()
                self.config["views"] = [deferred_view()]
                self.run_cli("--run-id", "777", "--only", only, *self.FAST)
                self.assert_nothing_verified(only)

    def test_pmm7_an_early_stop_while_the_run_is_still_going_detects_the_deferral(self):
        jobs = SWIFT_OK + [("Rust tests", "queued", None)]
        self.run_pr("swift", deferred_view(jobs, status="in_progress", conclusion=None))
        self.assertIn("Stopped waiting", self.combined)
        self.assert_nothing_verified("swift")

    def test_pmm7_a_failed_selected_job_of_a_deferred_run_still_exits_1(self):
        jobs = [(n, st, "failure" if n == "iOS simulator build" else c) for n, st, c in SWIFT_OK]
        self.run_pr("swift", deferred_view(jobs, conclusion="failure"))
        self.assertEqual(self.proc.returncode, 1, self.combined)
        self.assertIn("FAILED iOS simulator build: failure", self.proc.stdout)

    def test_pmm7_other_groups_keep_their_verdict_and_say_the_macos_parts_were_deferred(self):
        jobs = SWIFT_OK + [(n, "completed", "success") for n in RUST_JOBS + PYTHON_JOBS]
        for only in ("all", "rust", "python"):
            with self.subTest(only=only, verdict="green"):
                self.fresh()
                self.run_pr(only, deferred_view(jobs))
                self.assertEqual(self.proc.returncode, 0, self.combined)
                self.assertEqual(len(self.deferred_lines()), 1, self.combined)
                self.assertIn("macOS", self.deferred_lines()[0])
        for only, bad in (("all", "Rust tests"), ("rust", "Rust tests"), ("python", "Python tooling tests")):
            with self.subTest(only=only, verdict="red"):
                self.fresh()
                red = [(n, st, "failure" if n == bad else c) for n, st, c in jobs]
                self.run_pr(only, deferred_view(red, conclusion="failure"))
                self.assertEqual(self.proc.returncode, 1, self.combined)
                self.assertEqual(len(self.deferred_lines()), 1, self.combined)

    def assert_judged_as_before(self):
        self.assertEqual(self.proc.returncode, 0, self.combined)
        self.assertEqual(self.deferred_lines(), [], self.combined)

    def test_pmm7_a_run_without_the_marker_behaves_as_before(self):
        rows = {
            "no such step": deferred_view(marker=None),
            "marker step skipped": deferred_view(marker="skipped"),
            "marker on another job": deferred_view(marker_job="Swift tests (NostromoKit)"),
            "payload without steps": view("completed", "success", SWIFT_OK, event="pull_request"),
        }
        for name, payload in rows.items():
            for only in ("swift", "all"):
                with self.subTest(name, only=only):
                    self.fresh()
                    self.run_pr(only, payload)
                    self.assert_judged_as_before()

    def test_pmm7_a_dispatch_or_push_run_is_never_deferred(self):
        for event in ("workflow_dispatch", "push"):
            with self.subTest(event=event):
                self.fresh()
                self.config["views"] = [deferred_view(event=event)]
                self.run_cli("--run-id", "777", "--only", "swift", *self.FAST)
                self.assert_judged_as_before()

    def test_pmm7_a_forced_dispatch_is_never_deferred(self):
        self.config["views"] = [deferred_view(event="workflow_dispatch")]
        self.run_cli("--branch", "feature/x", "--only", "swift", "--dispatch", *self.FAST)
        self.assert_judged_as_before()


# ---------------------------------------------------------------------------
# Belt and braces: this suite itself must never skip.
# ---------------------------------------------------------------------------

class ShardAttributionTests(ModuleTestCase):
    def test_shard_job_names_read_as_the_mac_check_they_belong_to(self):
        d = self.mod.display_job_name
        self.assertEqual(d("Mac tests shard 2/3"), "Swift tests (Mac app) / shard 2")
        self.assertEqual(d("Mac tests shard 3/3 (dispatch)"), "Swift tests (Mac app) (dispatch) / shard 3")

    def test_rust_shard_job_names_read_as_the_rust_check_they_belong_to(self):
        d = self.mod.display_job_name
        self.assertEqual(d("Rust tests shard 2/4"), "Rust tests / shard 2")
        self.assertEqual(d("Rust tests shard 2/4 (dispatch)"), "Rust tests (dispatch) / shard 2")

    def test_other_job_names_are_unchanged(self):
        d = self.mod.display_job_name
        for name in ("Swift tests (Mac app)", "Build & Lint", "Swift tests (NostromoKit) (dispatch)", "Mac tests shard x/3",
                     "Rust tests", "Rust tests shard x/4"):
            self.assertEqual(d(name), name)

    def test_failed_log_keys_stay_raw_so_attribution_is_a_display_concern(self):
        text = line("Mac tests shard 2/3", "Test Case '-[NostromoTests.FooTests testBar]' failed (0.1 seconds).") + "\n"
        self.assertEqual(
            self.mod.parse_failed_log(text),
            {"Mac tests shard 2/3": ["NostromoTests.FooTests/testBar"]},
        )

    def test_a_failed_shard_makes_the_run_fail_even_if_the_aggregate_is_skipped(self):
        run = {"conclusion": "failure", "jobs": [
            {"name": "Mac tests shard 1/3", "conclusion": "success"},
            {"name": "Mac tests shard 2/3", "conclusion": "failure"},
            {"name": "Swift tests (Mac app)", "conclusion": "failure"},
        ]}
        _, code = self.mod.summarize(run)
        self.assertEqual(code, 1)


class SuiteNeverSkipsTests(unittest.TestCase):
    """The CI job greps this suite's output for the skip report and fails on
    it; this is a source-level second guard, parsed with `ast` so the check
    can describe what it forbids without matching itself."""

    def test_this_module_defines_no_skip_decorator_or_skipTest_call(self):
        with open(__file__, "r", encoding="utf-8") as f:
            tree = ast.parse(f.read())
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                for dec in node.decorator_list:
                    self.assertNotIn(
                        "skip", ast.dump(dec).lower(),
                        f"{node.name} carries a skip-shaped decorator: {ast.dump(dec)}",
                    )
            if isinstance(node, ast.Call):
                target = node.func
                name = getattr(target, "attr", None) or getattr(target, "id", None)
                self.assertNotEqual(name, "skipTest", "a skipTest(...) call was found in this module")


if __name__ == "__main__":
    unittest.main()
