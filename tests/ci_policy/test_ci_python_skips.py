"""`scripts/ci_python_skips.py` fails a Python PR check that skipped anything not on its allowlist.

Both Python parts (Linux and macOS-only) run it on their own log. A skip is how a suite quietly stops
checking something, so a skip that is not allowlisted, or a `(skipped=N)` summary that disagrees with the
skips the log reports, must fail the check. The script reads how unittest REPORTS a skip (`... skipped
'reason'` and `(skipped=N)`), not the bare word: tests such as `test_blank_lines_are_skipped` exist
because skipping a malformed log line is the behaviour under test, and must never count.

These tests feed canned logs to the script through `--log`, as the workflows do. Stdlib only.

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_python_skips.py' -v
"""

import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
SCRIPT = os.path.join(REPO, "scripts", "ci_python_skips.py")


def _load():
    spec = importlib.util.spec_from_file_location("ci_python_skips_under_test", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


SKIPS = _load()
FIRST_ALLOWED = SKIPS.ALLOWED_SKIPS[0]

OK_LINE = "test_it_works (test_mod.SomeTests.test_it_works) ... ok"
SUMMARY_OK = "\n----------------------------------------------------------------------\nRan 3 tests in 0.010s\n\nOK"


def summary_with_skips(n):
    return SUMMARY_OK + " (skipped=%d)" % n


def skip_line(test_id, reason="reason"):
    return "%s ... skipped '%s'" % (test_id, reason)


class CliCase(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.dir = self._tmp.name

    def run_log(self, *lines):
        path = os.path.join(self.dir, "pytests.txt")
        with open(path, "w", encoding="utf-8") as f:
            f.write("\n".join(lines) + "\n")
        return self.run_path(path)

    def run_path(self, path):
        return subprocess.run(
            [sys.executable, SCRIPT, "--log", path], capture_output=True, text=True, timeout=60,
            env=dict(os.environ, PYTHONDONTWRITEBYTECODE="1"),
        )


class NoSkipsTests(CliCase):
    def test_a_log_with_no_skips_passes(self):
        result = self.run_log(OK_LINE, OK_LINE.replace("works", "also_works"), SUMMARY_OK)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("::error::", result.stdout)

    def test_a_test_named_blank_lines_are_skipped_that_ran_ok_does_not_count(self):
        result = self.run_log(
            "test_blank_lines_are_skipped (test_nostromo_doctor.LogTests.test_blank_lines_are_skipped) ... ok",
            "test_malformed_json_line_is_skipped_without_raising "
            "(test_nostromo_doctor.LogTests.test_malformed_json_line_is_skipped_without_raising) ... ok",
            SUMMARY_OK,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_the_word_skipped_in_assertion_output_or_a_docstring_does_not_count(self):
        result = self.run_log(
            OK_LINE,
            "    skipped lines are counted in the report",
            "AssertionError: 0 != 1 : the line was skipped",
            SUMMARY_OK,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


class AllowedSkipsTests(CliCase):
    def test_the_first_allowed_skip_with_a_matching_summary_passes(self):
        result = self.run_log(OK_LINE, skip_line(FIRST_ALLOWED, "no Mother checkout"), summary_with_skips(1))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("::error::", result.stdout)

    def test_every_allowed_skip_with_a_matching_summary_passes(self):
        lines = [skip_line(allowed) for allowed in SKIPS.ALLOWED_SKIPS]
        result = self.run_log(*lines, summary_with_skips(len(lines)))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_the_skip_reason_text_does_not_matter(self):
        for reason in ("a", "no Mother checkout with contract-check.sh at /x (set NOSTROMO_MOTHER_REPO)", ""):
            with self.subTest(reason=reason):
                result = self.run_log(skip_line(FIRST_ALLOWED, reason), summary_with_skips(1))
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_summaries_of_several_suite_runs_add_up(self):
        # `make python-test-*` runs one process per suite: each prints its own summary.
        result = self.run_log(
            skip_line(SKIPS.ALLOWED_SKIPS[0]), summary_with_skips(1),
            OK_LINE, SUMMARY_OK,
            skip_line(SKIPS.ALLOWED_SKIPS[1]), summary_with_skips(1),
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_the_allowlist_stays_the_three_mother_contract_skips(self):
        # Keep it strict: widening it is a decision to make on purpose, in this file and in the script.
        self.assertEqual(len(SKIPS.ALLOWED_SKIPS), 3)
        joined = "\n".join(SKIPS.ALLOWED_SKIPS)
        for name in ("test_vendored_copy_matches_mothers_origin_main",
                     "test_mothers_contract_check_script_accepts_every_vendored_fixture",
                     "test_every_broker_message_conforms_to_mothers_contract_check"):
            self.assertIn(name, joined)


class UnexpectedSkipsTests(CliCase):
    def test_a_skip_that_is_not_allowlisted_fails_with_an_error_annotation(self):
        line = skip_line("test_needs_a_tool (test_mod.ToolTests.test_needs_a_tool)", "tool not installed")
        result = self.run_log(OK_LINE, line, summary_with_skips(1))
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::", result.stdout)
        self.assertIn(line, result.stdout, "the offending line must be printed")

    def test_an_allowed_skip_beside_an_unexpected_one_still_fails(self):
        result = self.run_log(
            skip_line(FIRST_ALLOWED),
            skip_line("test_other (test_mod.Other.test_other)"),
            summary_with_skips(2),
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::", result.stdout)
        self.assertIn("test_other", result.stdout)

    def test_an_allowlisted_name_in_another_module_or_class_is_not_allowed(self):
        method = FIRST_ALLOWED.split(" ")[0]
        for impostor in (
            "%s (test_elsewhere.UpstreamDriftTests.%s)" % (method, method),
            "%s (test_contract_fixtures.OtherTests.%s)" % (method, method),
            "extra " + FIRST_ALLOWED,
        ):
            with self.subTest(impostor=impostor):
                result = self.run_log(skip_line(impostor), summary_with_skips(1))
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn("::error::", result.stdout)

    def test_every_unexpected_skip_is_listed(self):
        a = skip_line("test_a (m.A.test_a)")
        b = skip_line("test_b (m.B.test_b)")
        result = self.run_log(a, b, summary_with_skips(2))
        self.assertEqual(result.returncode, 1)
        self.assertIn(a, result.stdout)
        self.assertIn(b, result.stdout)


class SummaryMismatchTests(CliCase):
    def test_a_summary_count_above_the_reported_allowed_skips_fails(self):
        result = self.run_log(skip_line(FIRST_ALLOWED), summary_with_skips(2))
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::", result.stdout)

    def test_a_summary_that_reports_skips_the_log_never_lists_fails(self):
        result = self.run_log(OK_LINE, summary_with_skips(1))
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::", result.stdout)

    def test_a_summary_count_below_the_reported_allowed_skips_fails(self):
        result = self.run_log(skip_line(SKIPS.ALLOWED_SKIPS[0]), skip_line(SKIPS.ALLOWED_SKIPS[1]), summary_with_skips(1))
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::", result.stdout)

    def test_an_allowed_skip_with_no_summary_count_fails(self):
        result = self.run_log(skip_line(FIRST_ALLOWED), SUMMARY_OK)
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::", result.stdout)


class LogFileTests(CliCase):
    def test_a_missing_log_file_is_an_error_exit(self):
        result = self.run_path(os.path.join(self.dir, "does-not-exist.txt"))
        self.assertNotEqual(result.returncode, 0, "a missing log must never pass quietly")
        self.assertNotIn("::error::a test was skipped", result.stdout, "it is a read error, not a skip verdict")

    def test_the_log_argument_is_required(self):
        result = subprocess.run([sys.executable, SCRIPT], capture_output=True, text=True, timeout=60)
        self.assertNotEqual(result.returncode, 0)

    def test_a_log_with_undecodable_bytes_is_still_read(self):
        path = os.path.join(self.dir, "binary.txt")
        with open(path, "wb") as f:
            f.write(b"\xff\xfe garbage\n" + OK_LINE.encode() + b"\n" + SUMMARY_OK.encode() + b"\n")
        self.assertEqual(self.run_path(path).returncode, 0)
        with open(path, "wb") as f:
            f.write(b"\xff\xfe\n" + skip_line("test_x (m.X.test_x)").encode() + b"\n")
        self.assertEqual(self.run_path(path).returncode, 1)


class CheckFunctionTests(unittest.TestCase):
    """`check(text)` is the script's pure core: (unexpected lines, allowed count, summary count)."""

    def test_it_separates_allowed_from_unexpected_and_sums_the_summaries(self):
        text = "\n".join([
            skip_line(FIRST_ALLOWED),
            skip_line("test_x (m.X.test_x)"),
            summary_with_skips(1),
            summary_with_skips(1),
        ])
        unexpected, n_allowed, n_summary = SKIPS.check(text)
        self.assertEqual(unexpected, [skip_line("test_x (m.X.test_x)")])
        self.assertEqual((n_allowed, n_summary), (1, 2))

    def test_a_clean_log_has_nothing_to_report(self):
        self.assertEqual(SKIPS.check(OK_LINE + SUMMARY_OK), ([], 0, 0))


if __name__ == "__main__":
    unittest.main()
