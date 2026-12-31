"""Unit tests for `scripts/ci_rust_macos.py`, the runner of the `Rust macOS (platform code)` job.

All pure: they derive commands from the classifier's constants and never run cargo.

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_rust_macos.py' -v
"""

import importlib.util
import os
import re
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.normpath(os.path.join(HERE, "..", ".."))


def _load(name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(REPO_ROOT, "scripts", name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


runner = _load("ci_rust_macos")
classifier = _load("ci_changes")

PLAIN = "use std::fs;\n"
LINUX_ONLY = '//! doc\n\n// comment\n#![cfg(target_os = "linux")]\nuse std::fs;\n'


def plan(files, extras=None, compile_only=None, known=None, texts=None):
    texts = texts or {}
    return runner.plan(files=files, extras=extras or {}, compile_only=compile_only or {},
                       known=known or {}, read=lambda p: texts.get(p, PLAIN))


class MappingTests(unittest.TestCase):
    def test_lib_modules(self):
        self.assertEqual(runner.lib_filter("src/ipc/orphans.rs"), "ipc::orphans")
        self.assertEqual(runner.lib_filter("src/data/keep_awake/mod.rs"), "data::keep_awake")
        self.assertEqual(runner.lib_filter("src/data/keep_awake/macos.rs"), "data::keep_awake::macos")

    def test_a_prefix_filter_absorbs_its_child(self):
        cmds = plan({"src/data/keep_awake/mod.rs", "src/data/keep_awake/macos.rs", "src/ipc/orphans.rs"})
        self.assertEqual(cmds, [["cargo", "test", "--lib", "--no-fail-fast", "--",
                                 "data::keep_awake", "ipc::orphans"]])

    def test_a_child_alone_keeps_its_own_filter(self):
        self.assertEqual(plan({"src/data/keep_awake/macos.rs"}),
                         [["cargo", "test", "--lib", "--no-fail-fast", "--", "data::keep_awake::macos"]])

    def test_a_bin_maps_to_its_own_command(self):
        self.assertEqual(plan({"src/bin/nostromd.rs"}), [["cargo", "test", "--bin", "nostromd", "--no-fail-fast"]])

    def test_integration_tests_share_one_command_and_helpers_run_nothing(self):
        cmds = plan({"tests/a.rs"}, extras={"tests/b.rs": "r", "tests/support/h.rs": "helper"})
        self.assertEqual(cmds, [["cargo", "test", "--no-fail-fast", "--test", "a", "--test", "b"]])

    def test_a_linux_only_test_is_excluded_and_a_later_cfg_line_does_not_count(self):
        self.assertEqual(plan({"tests/l.rs"}, texts={"tests/l.rs": LINUX_ONLY}), [])
        late = 'use std::fs;\n#![cfg(target_os = "linux")]\n'
        self.assertEqual(len(plan({"tests/l.rs"}, texts={"tests/l.rs": late})), 1)
        self.assertEqual(len(plan({"tests/m.rs"}, texts={"tests/m.rs": '#![cfg(target_os = "macos")]\n'})), 1)

    def test_compile_only_is_excluded(self):
        self.assertEqual(plan({"tests/t.rs", "tests/u.rs"}, compile_only={"tests/t.rs": "why"}),
                         [["cargo", "test", "--no-fail-fast", "--test", "u"]])

    def test_known_failures_become_skips_on_every_command(self):
        cmds = plan({"src/ipc/orphans.rs", "src/bin/nostromd.rs", "tests/a.rs"}, known={"x::y": ("r", "o")})
        for cmd in cmds:
            self.assertEqual(cmd[-2:], ["--skip", "x::y"], cmd)


class TodaysConstantsTests(unittest.TestCase):
    def test_the_plan_is_exactly_the_four_documented_commands(self):
        self.assertEqual(runner.plan(), [
            ["cargo", "test", "--lib", "--no-fail-fast", "--", "data::google_client", "data::keep_awake",
             "data::slack", "env_access::watcher", "ipc::memory_pressure", "ipc::orphans", "ipc::peer_verify",
             "ipc::task_output", "terminal::session", "visuals::encode", "visuals::path_policy"],
            ["cargo", "test", "--bin", "nostromd", "--no-fail-fast"],
            ["cargo", "test", "--no-fail-fast", "--test", "peer_code_identity_macos", "--", "--show-output"],
            ["cargo", "test", "--no-fail-fast", "--test", "agent_visuals_encode", "--test", "env_access_watcher",
             "--test", "graph_browser_sign_in", "--test", "run_orphan_sweep"],
        ])

    def test_the_tunnel_watcher_integration_tests_run_on_macos(self):
        # The real-process tests of tests/env_access_watcher.rs (real process table, real signals on their own
        # children) are what proves the macOS snapshot, identity and kill paths, so the file must be in the plan,
        # run as a whole (no filter), and not hidden behind a known-failure skip.
        flat = [c for c in runner.plan() if "env_access_watcher" in c]
        self.assertEqual(len(flat), 1, flat)
        cmd = flat[0]
        self.assertEqual(cmd[:3], ["cargo", "test", "--no-fail-fast"])
        self.assertIn("--test", cmd)
        self.assertEqual(cmd[cmd.index("env_access_watcher") - 1], "--test")
        self.assertNotIn("--skip", cmd)
        self.assertNotIn("--show-output", cmd)
        self.assertIn("tests/env_access_watcher.rs", classifier._RUST_MACOS_RUN_EXTRA)
        self.assertTrue(classifier._RUST_MACOS_RUN_EXTRA["tests/env_access_watcher.rs"].strip())

    def test_only_the_code_identity_command_shows_passing_output(self):
        for cmd in runner.plan():
            self.assertEqual("--show-output" in cmd, "peer_code_identity_macos" in cmd, cmd)
            if "peer_code_identity_macos" in cmd:
                self.assertEqual(cmd.count("--test"), 1, "it must be on its own command")
                self.assertIn("--no-fail-fast", cmd)

    def test_the_show_output_command_keeps_known_failure_skips(self):
        cmds = plan({"tests/peer_code_identity_macos.rs", "tests/b.rs"}, known={"x::y": ("r", "o")})
        self.assertEqual(cmds[0], ["cargo", "test", "--no-fail-fast", "--test", "peer_code_identity_macos",
                                   "--", "--show-output", "--skip", "x::y"])
        self.assertEqual(cmds[1], ["cargo", "test", "--no-fail-fast", "--test", "b", "--", "--skip", "x::y"])

    def test_the_runner_never_emits_a_bare_cargo_test(self):
        for cmd in runner.plan():
            self.assertEqual(cmd[:2], ["cargo", "test"])
            self.assertTrue(any(a in cmd for a in ("--lib", "--bin", "--test")), cmd)

    def test_compile_only_files_are_not_run_and_the_linux_only_test_is_not_a_command(self):
        flat = " ".join(" ".join(c) for c in runner.plan())
        self.assertNotIn("ws_heartbeat", flat)
        self.assertNotIn("linux_startup", flat)

    def test_every_compile_only_entry_has_a_reason(self):
        for path, reason in runner.COMPILE_ONLY.items():
            self.assertTrue(reason.strip(), path)
            self.assertTrue(os.path.isfile(os.path.join(REPO_ROOT, path)), path)

    def test_every_known_failure_has_a_reason_and_an_owner(self):
        for name, value in runner.KNOWN_MACOS_FAILURES.items():
            reason, owner = value
            self.assertTrue(reason.strip() and owner.strip(), name)

    def test_the_reader_is_the_real_file_and_the_linux_only_file_is_detected(self):
        with open(os.path.join(REPO_ROOT, "tests/linux_startup.rs"), encoding="utf-8") as f:
            self.assertTrue(runner.is_linux_only(f.read()))
        with open(os.path.join(REPO_ROOT, "tests/run_orphan_sweep.rs"), encoding="utf-8") as f:
            self.assertFalse(runner.is_linux_only(f.read()))


def peer_identity_test_names():
    with open(os.path.join(REPO_ROOT, "tests/peer_code_identity_macos.rs"), encoding="utf-8") as f:
        text = f.read()
    return set(re.findall(r"#\[(?:tokio::)?test[^\]]*\][ \t]*\n(?:[ \t]*(?:#\[[^\n]*|//[^\n]*)\n)*[ \t]*(?:async\s+)?fn\s+(\w+)", text))


def forbidden_in_known_failures(name, peer_names):
    """Names that may never be listed: the code-identity trust boundary's tests."""
    return name.startswith("ipc::peer_verify") or name.split("::")[-1] in peer_names


class KnownFailuresPolicyTests(unittest.TestCase):
    def test_the_peer_identity_tests_are_found(self):
        self.assertGreaterEqual(len(peer_identity_test_names()), 18)

    def test_known_macos_failures_never_name_a_peer_identity_test(self):
        peers = peer_identity_test_names()
        for name in runner.KNOWN_MACOS_FAILURES:
            self.assertFalse(forbidden_in_known_failures(name, peers),
                             "%s is a peer_code_identity_macos / ipc::peer_verify test: it must be green, "
                             "never listed in KNOWN_MACOS_FAILURES" % name)

    def test_the_policy_bites(self):
        peers = peer_identity_test_names()
        some = sorted(peers)[0]
        self.assertTrue(forbidden_in_known_failures(some, peers))
        self.assertTrue(forbidden_in_known_failures("ipc::peer_verify::tests::anything", peers))
        self.assertFalse(forbidden_in_known_failures("ipc::orphans::tests::boot_id", peers))
        self.assertFalse(forbidden_in_known_failures("a_ledger_made_the_ordinary_way", peers))


NAME_A = "a_test_that_is_not_exercised"


def line(name):
    return "NOT EXERCISED on this host (hardened runtime not enforced): " + name


def binary_output(not_exercised=(), passed=19, failed=0, result=True, extra=""):
    out = ["running %d tests" % (passed + failed)]
    out += ["test %s ... ok" % n for n in not_exercised]
    out += [line(n) for n in not_exercised]
    out.append(extra)
    if result:
        out.append("test result: %s. %d passed; %d failed; 0 ignored; 0 measured; 0 filtered out; finished in 1s"
                   % ("FAILED" if failed else "ok", passed, failed))
    return "\n".join(out) + "\n"


def names(n):
    return ["t_%d" % i for i in range(n)]


class CodeIdentityReportTests(unittest.TestCase):
    def test_the_bound_is_thirteen(self):
        self.assertEqual(runner.CODE_IDENTITY_NOT_EXERCISED_MAX, 13)

    def test_thirteen_not_exercised_is_ok_and_says_so(self):
        ok, headline, found, problems = runner.code_identity_report(binary_output(names(13)))
        self.assertTrue(ok, problems)
        self.assertEqual(found, names(13))
        self.assertEqual(headline, "code identity: 13 of 19 NOT EXERCISED on this host (hardened runtime not enforced)")

    def test_fourteen_fails(self):
        ok, _, found, problems = runner.code_identity_report(binary_output(names(14)))
        self.assertFalse(ok)
        self.assertEqual(len(found), 14)
        self.assertTrue(any("bound" in p for p in problems))

    def test_zero_is_ok_with_the_all_exercised_sentence(self):
        ok, headline, found, _ = runner.code_identity_report(binary_output([], passed=19))
        self.assertTrue(ok)
        self.assertEqual(found, [])
        self.assertEqual(headline, "code identity: all 19 exercised (this host enforces the hardened runtime)")

    def test_the_total_comes_from_the_result_line(self):
        _, headline, _, _ = runner.code_identity_report(binary_output(names(2), passed=22))
        self.assertIn("2 of 22", headline)

    def test_a_line_with_trailing_text_is_not_counted(self):
        for tail in (" (skipped)", " extra", ".", "::x y"):
            out = binary_output([]) + line(NAME_A) + tail + "\n"
            self.assertEqual(runner.code_identity_report(out)[2], [], repr(tail))

    def test_a_reworded_or_empty_name_line_is_not_counted(self):
        for text in ("NOT EXERCISED on this host: " + NAME_A,
                     "NOT EXERCISED on this host (hardened runtime not enforced): ",
                     "NOT EXERCISED on this host (hardened runtime not enforced): bad name",
                     "prefix " + line(NAME_A)):
            self.assertEqual(runner.code_identity_report(binary_output([]) + text + "\n")[2], [], text)

    def test_a_path_name_is_counted(self):
        self.assertEqual(runner.code_identity_report(binary_output([]) + line("mod_a::t_1") + "\n")[2], ["mod_a::t_1"])

    def test_a_failed_test_fails(self):
        ok, _, _, problems = runner.code_identity_report(binary_output(names(3), passed=16, failed=3))
        self.assertFalse(ok)
        self.assertTrue(any("failed" in p for p in problems))

    def test_a_missing_result_line_fails(self):
        ok, _, _, problems = runner.code_identity_report(binary_output(names(3), result=False))
        self.assertFalse(ok)
        self.assertTrue(any("test result" in p for p in problems))

    def test_demand_mode_text_is_named_as_a_leak(self):
        out = binary_output([], passed=6, failed=13, extra="this host does not enforce the hardened runtime, but ...")
        ok, _, _, problems = runner.code_identity_report(out)
        self.assertFalse(ok)
        self.assertTrue(any(runner.DEMAND_VAR in p for p in problems))

    def test_the_summary_lists_the_names_and_what_it_means(self):
        _, headline, found, _ = runner.code_identity_report(binary_output(names(2)))
        text = runner.summary_markdown(headline, found)
        self.assertIn(headline, text)
        for n in found:
            self.assertIn("`%s`" % n, text)
        self.assertIn("asserted not to be bypassed here but are not exercised", text)
        self.assertIn("make test-code-identity", text)
        self.assertIn("System Integrity Protection", text)

    def test_the_all_exercised_summary_has_no_gap_text(self):
        _, headline, found, _ = runner.code_identity_report(binary_output([]))
        text = runner.summary_markdown(headline, found)
        self.assertIn("all 19 exercised", text)
        self.assertNotIn("not exercised", text)


class RunTests(unittest.TestCase):
    """`run` with a fake `cargo`: a python one-liner that writes the canned output to stdout and stderr."""

    def _run(self, text, env=None):
        import io, sys, tempfile
        script = "import sys; sys.stderr.write(%r); sys.stderr.flush(); sys.stdout.write('test result: ok. 0 passed; 0 failed; 0 ignored;\\n')" % text
        command = [sys.executable, "-c", script, runner.CODE_IDENTITY_TEST]
        out = io.StringIO()
        with tempfile.TemporaryDirectory() as d:
            summary = os.path.join(d, "summary.md")
            status = runner.run([command], stream=out, summary_path=summary)
            with open(summary, encoding="utf-8") as f:
                return status, out.getvalue(), f.read()

    def test_stderr_lines_are_counted_and_written_to_the_summary(self):
        status, out, summary = self._run(binary_output(names(3)))
        self.assertEqual(status, 0, out)
        self.assertIn("3 of 19 NOT EXERCISED", out)
        self.assertIn("`t_2`", summary)

    def test_too_many_lines_fail_the_run(self):
        status, out, _ = self._run(binary_output(names(14)))
        self.assertEqual(status, 1)
        self.assertIn("::error::code identity", out)

    def test_demand_mode_is_never_passed_to_the_commands(self):
        saved = os.environ.get(runner.DEMAND_VAR)
        os.environ[runner.DEMAND_VAR] = "1"
        try:
            self.assertNotIn(runner.DEMAND_VAR, runner.command_environment())
        finally:
            if saved is None:
                del os.environ[runner.DEMAND_VAR]
            else:
                os.environ[runner.DEMAND_VAR] = saved

    def test_the_runner_source_never_sets_the_demand_variable(self):
        with open(os.path.join(REPO_ROOT, "scripts", "ci_rust_macos.py"), encoding="utf-8") as f:
            src = f.read()
        self.assertNotIn(runner.DEMAND_VAR + '"] =', src)
        self.assertNotRegex(src, runner.DEMAND_VAR + r"\s*=\s*[\"']?1")
        with open(os.path.join(REPO_ROOT, ".github", "workflows", "ci.yml"), encoding="utf-8") as f:
            self.assertNotIn(runner.DEMAND_VAR, f.read())

    def test_the_limit_is_owned_by_the_host_modes_policy_test(self):
        with open(os.path.join(REPO_ROOT, "scripts", "ci_rust_macos.py"), encoding="utf-8") as f:
            self.assertIn("tests/ci_policy/test_code_identity_host_modes.py", f.read())


HOSTED = {"RUNNER_ENVIRONMENT": "github-hosted"}
SELF_HOSTED = {"RUNNER_ENVIRONMENT": "self-hosted"}


class HostedRunnerCountTests(unittest.TestCase):
    def test_hosted_with_thirteen_is_ok(self):
        ok, headline, _, problems = runner.code_identity_report(binary_output(names(13)), HOSTED)
        self.assertTrue(ok, problems)
        self.assertIn("13 of 19 NOT EXERCISED", headline)

    def test_hosted_with_zero_fails_with_the_reason_and_names_the_constant(self):
        ok, _, _, problems = runner.code_identity_report(binary_output([]), HOSTED)
        self.assertFalse(ok)
        self.assertIn(runner.HOSTED_ZERO_REASON, problems)
        self.assertIn("GitHub-hosted macOS runners do not enforce the hardened runtime", runner.HOSTED_ZERO_REASON)
        self.assertIn("GITHUB_HOSTED_RUNNERS_ENFORCE_RUNTIME", runner.HOSTED_ZERO_REASON)
        self.assertNotIn("\n", runner.HOSTED_ZERO_REASON)

    def test_not_hosted_with_zero_is_ok_and_says_all_exercised(self):
        for env in (None, {}, SELF_HOSTED, {"RUNNER_ENVIRONMENT": ""}, {"RUNNER_ENVIRONMENT": "GitHub-Hosted"}):
            ok, headline, _, problems = runner.code_identity_report(binary_output([]), env)
            self.assertTrue(ok, (env, problems))
            self.assertEqual(headline, "code identity: all 19 exercised (this host enforces the hardened runtime)")

    def test_hosted_with_fourteen_fails_the_bound(self):
        ok, _, _, problems = runner.code_identity_report(binary_output(names(14)), HOSTED)
        self.assertFalse(ok)
        self.assertTrue(any("bound" in p for p in problems))

    def test_a_total_of_zero_fails_on_every_host(self):
        for env in (None, HOSTED, SELF_HOSTED):
            ok, _, _, problems = runner.code_identity_report(binary_output([], passed=0), env)
            self.assertFalse(ok, env)
            self.assertTrue(any("0 tests" in p for p in problems), problems)

    def test_a_total_of_zero_with_lines_still_fails(self):
        ok, _, _, problems = runner.code_identity_report(binary_output(names(2), passed=0), HOSTED)
        self.assertFalse(ok)
        self.assertTrue(any("0 tests" in p for p in problems), problems)

    def test_the_override_is_a_constant_not_an_environment_switch(self):
        self.assertIs(runner.GITHUB_HOSTED_RUNNERS_ENFORCE_RUNTIME, False)
        saved = runner.GITHUB_HOSTED_RUNNERS_ENFORCE_RUNTIME
        try:
            runner.GITHUB_HOSTED_RUNNERS_ENFORCE_RUNTIME = True
            ok, _, _, problems = runner.code_identity_report(binary_output([]), HOSTED)
            self.assertTrue(ok, problems)
        finally:
            runner.GITHUB_HOSTED_RUNNERS_ENFORCE_RUNTIME = saved
        with open(os.path.join(REPO_ROOT, "scripts", "ci_rust_macos.py"), encoding="utf-8") as f:
            src = f.read()
        self.assertNotRegex(src, r"environ[^\n]*ENFORCE")

    def test_run_reads_the_real_environment_on_a_hosted_runner(self):
        saved = os.environ.get("RUNNER_ENVIRONMENT")
        os.environ["RUNNER_ENVIRONMENT"] = "github-hosted"
        try:
            status, out, _ = RunTests()._run(binary_output([]))
        finally:
            if saved is None:
                del os.environ["RUNNER_ENVIRONMENT"]
            else:
                os.environ["RUNNER_ENVIRONMENT"] = saved
        self.assertEqual(status, 1, out)
        self.assertIn("::error::code identity: GitHub-hosted macOS runners", out)


def _helper_text():
    with open(os.path.join(REPO_ROOT, "tests", "support", "runtime_enforcement.rs"), encoding="utf-8") as f:
        return f.read()


def render_not_exercised_line(helper_text, test):
    """Render the line `not_exercised_line` builds, from the helper's source text. Raises AssertionError
    when the function, its `format!` or the `{test}` placeholder cannot be found (a failure, not a pass).

    Extraction: find `fn not_exercised_line(`, take the first `format!("...")` literal in its body, and
    substitute the `{test}` placeholder (the only one allowed)."""
    m = re.search(r'fn\s+not_exercised_line\s*\(\s*test\s*:\s*&str\s*\)\s*->\s*String\s*\{\s*format!\(\s*"((?:[^"\\]|\\.)*)"\s*\)\s*\}',
                  helper_text)
    if m is None:
        raise AssertionError("tests/support/runtime_enforcement.rs: `fn not_exercised_line(test: &str) -> String "
                             "{ format!(\"...\") }` not found")
    template = m.group(1)
    if "{test}" not in template or re.search(r"\{(?!test\})", template):
        raise AssertionError("not_exercised_line's format string must use exactly the `{test}` placeholder: %r" % template)
    return template.replace("{test}", test)


class PatternMatchesTheHelperTests(unittest.TestCase):
    SAMPLE = "some_module::a_test_name"

    def test_the_helpers_line_matches_the_runners_pattern_in_full(self):
        rendered = render_not_exercised_line(_helper_text(), self.SAMPLE)
        m = runner.NOT_EXERCISED_LINE.fullmatch(rendered)
        self.assertIsNotNone(m, rendered)
        self.assertEqual(m.group(1), self.SAMPLE)

    def test_the_runner_counts_the_rendered_line(self):
        rendered = render_not_exercised_line(_helper_text(), self.SAMPLE)
        self.assertEqual(runner.code_identity_report(binary_output([]) + rendered + "\n")[2], [self.SAMPLE])

    def test_a_mutated_helper_does_not_match(self):
        text = _helper_text()
        original = "NOT EXERCISED on this host (hardened runtime not enforced): {test}"
        self.assertIn(original, text)
        for mutated in ("NOT EXERCISED on this host (the hardened runtime is not enforced): {test}",
                        original + " (skipped)",
                        original + ".",
                        "NOT EXERCISED on this host (hardened runtime not enforced) - {test}",
                        "NOT EXERCISED on this host: {test}",
                        "not exercised on this host (hardened runtime not enforced): {test}"):
            rendered = render_not_exercised_line(text.replace(original, mutated), self.SAMPLE)
            self.assertIsNone(runner.NOT_EXERCISED_LINE.fullmatch(rendered), mutated)

    def test_a_missing_function_or_string_is_a_failure(self):
        text = _helper_text()
        for broken in (text.replace("fn not_exercised_line", "fn renamed_line"),
                       text.replace("format!(\"NOT EXERCISED", "String::from(\"NOT EXERCISED"),
                       text.replace("{test}\")\n}", "{}\", test)\n}", 1)):
            with self.assertRaises(AssertionError):
                render_not_exercised_line(broken, self.SAMPLE)


def _host_modes():
    spec = importlib.util.spec_from_file_location(
        "host_modes_policy", os.path.join(HERE, "test_code_identity_host_modes.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# `on_a_host_that_does_not_enforce_the_runtime_no_helper_is_ever_accepted_as_the_app` is not in
# PASSES_ON_BOTH but never prints NOT EXERCISED: it is about both kinds of host, so it calls
# `runtime_enforcement::expected_on` directly instead of `c.code` / `c.expected_here` (the only
# callers of `not_exercised_line`), and says so in a comment in its body.
SILENT_BUT_NOT_PASSES_ON_BOTH = {
    "on_a_host_that_does_not_enforce_the_runtime_no_helper_is_ever_accepted_as_the_app",
}


def peer_test_bodies(text):
    """name -> body text of every `#[test]` / `#[tokio::test]` function (to the next test attribute)."""
    pattern = r"#\[(?:tokio::)?test[^\]]*\][ \t]*\n(?:[ \t]*(?:#\[[^\n]*|//[^\n]*)\n)*[ \t]*(?:async\s+)?fn\s+(\w+)"
    marks = [(m.group(1), m.start(), m.end()) for m in re.finditer(pattern, text)]
    bodies = {}
    for i, (name, _, end) in enumerate(marks):
        stop = marks[i + 1][1] if i + 1 < len(marks) else len(text)
        bodies[name] = text[end:stop]
    return bodies


def expected_not_exercised_max(text, passes_on_both, silent):
    bodies = peer_test_bodies(text)
    return len(set(bodies) - set(passes_on_both) - set(silent)), bodies


class TheBoundAgreesWithTheOwningListTests(unittest.TestCase):
    def _text(self):
        with open(os.path.join(REPO_ROOT, "tests", "peer_code_identity_macos.rs"), encoding="utf-8") as f:
            return f.read()

    def test_the_bound_is_every_test_but_the_two_kinds_that_print_nothing(self):
        passes = _host_modes().PASSES_ON_BOTH
        expected, bodies = expected_not_exercised_max(self._text(), passes, SILENT_BUT_NOT_PASSES_ON_BOTH)
        self.assertGreaterEqual(len(bodies), 19)
        self.assertTrue(passes <= set(bodies), "PASSES_ON_BOTH names a test that does not exist")
        self.assertTrue(SILENT_BUT_NOT_PASSES_ON_BOTH <= set(bodies))
        self.assertEqual(runner.CODE_IDENTITY_NOT_EXERCISED_MAX, expected,
                         "CODE_IDENTITY_NOT_EXERCISED_MAX must be the tests of tests/peer_code_identity_macos.rs "
                         "minus PASSES_ON_BOTH minus the silent test")

    def test_the_silent_test_really_prints_nothing_and_the_others_can_print(self):
        passes = _host_modes().PASSES_ON_BOTH
        bodies = peer_test_bodies(self._text())
        for name in SILENT_BUT_NOT_PASSES_ON_BOTH:
            self.assertNotIn("c.code(", bodies[name])
            self.assertNotIn("c.expected_here(", bodies[name])
            self.assertIn("expected_on(", bodies[name])
        for name, body in bodies.items():
            if name not in passes and name not in SILENT_BUT_NOT_PASSES_ON_BOTH:
                self.assertTrue("c.code(" in body or "c.expected_here(" in body, name)

    def test_the_derivation_bites(self):
        text = self._text()
        passes = _host_modes().PASSES_ON_BOTH
        base, _ = expected_not_exercised_max(text, passes, SILENT_BUT_NOT_PASSES_ON_BOTH)
        # a new test that goes through the helper raises the expected maximum
        extra = text + "\n#[test]\nfn one_more_case() {\n    let c = check(\"one_more_case\");\n}\n"
        self.assertEqual(expected_not_exercised_max(extra, passes, SILENT_BUT_NOT_PASSES_ON_BOTH)[0], base + 1)
        # a test moved into PASSES_ON_BOTH lowers it
        some = sorted(set(peer_test_bodies(text)) - set(passes) - SILENT_BUT_NOT_PASSES_ON_BOTH)[0]
        self.assertEqual(expected_not_exercised_max(text, set(passes) | {some}, SILENT_BUT_NOT_PASSES_ON_BOTH)[0],
                         base - 1)
        self.assertNotEqual(base + 1, runner.CODE_IDENTITY_NOT_EXERCISED_MAX)


if __name__ == "__main__":
    unittest.main()
