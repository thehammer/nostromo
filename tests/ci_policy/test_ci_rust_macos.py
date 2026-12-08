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
    def test_the_plan_is_exactly_the_three_documented_commands(self):
        self.assertEqual(runner.plan(), [
            ["cargo", "test", "--lib", "--no-fail-fast", "--", "data::google_client", "data::keep_awake",
             "ipc::orphans", "ipc::peer_verify", "ipc::task_output", "terminal::session"],
            ["cargo", "test", "--bin", "nostromd", "--no-fail-fast"],
            ["cargo", "test", "--no-fail-fast", "--test", "peer_code_identity_macos", "--test", "run_orphan_sweep"],
        ])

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


if __name__ == "__main__":
    unittest.main()
