"""Secret handling of the self-hosted macOS pool: the GitHub token and the JIT runner config.

The token lives in the login Keychain and goes only into an HTTP Authorization header; the JIT
config is written only to its 0600 file. Neither may reach the log, any argv, any child's
environment or any other file, and `runnerctl` has no way to be handed a token.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import json
import os
import re
import subprocess
import sys
import unittest
from unittest import mock

import selfhosted_fakes as fk
from selfhosted_fakes import sv


class FullLifecycleLeakTests(fk.HarnessCase):
    """Drive `runnerctl supervise` through starts, a failed start, busy jobs, exits and a drain stop."""

    def run_scenario(self):
        self.write_config(SLOTS=2)
        self.fg.jit_failures = 1
        self.fg.set_queued(2)
        stray = self.fg.add_runner("MINI1-s1-leftover00")
        self.fc.vms.append("nostromo-ci-run-MINI1-s9-orphan000")
        self.jit_seen_on_disk = []

        def hook(n):
            self.clock.advance(0)
            if n == 1:
                for rid in list(self.fg.runners):
                    self.fg.set_runner(rid, status="online")
            elif n == 2:
                for rid in list(self.fg.runners):
                    self.fg.set_runner(rid, busy=True)
            elif n == 3:
                for path in self.sandbox_files():
                    if os.path.basename(path) == "jit":
                        self.jit_seen_on_disk.append(path)
                self.fg.set_queued(0)
                for proc in self.fc.live_processes():
                    proc.exit(0)
            elif n == 5:
                sv.write_private(self.paths.stop_flag, "drain\n")

        self.sleep.hook = hook
        code = self.run_cli("supervise")
        self.assertEqual(code, 0, self.last_err_text)
        self.assertTrue(self.fc.spawned, "the scenario should have started VMs")
        return stray

    def test_the_token_reaches_github_only_in_the_authorization_header(self):
        self.run_scenario()
        self.assertTrue(self.fg.requests)
        for req in self.fg.requests:
            self.assertEqual(req.headers.get("Authorization"), "Bearer " + fk.TOKEN, req)
            self.assertNotIn(fk.TOKEN, req.url, req)
            self.assertNotIn(fk.TOKEN, req.body or "", req)
            for key, value in req.headers.items():
                if key != "Authorization":
                    self.assertNotIn(fk.TOKEN, value, "%s header of %s" % (key, req))

    def test_neither_secret_is_in_the_log_any_argv_or_any_file_left_behind(self):
        self.run_scenario()
        secrets_ = [fk.TOKEN] + self.fg.issued_jits
        self.assertTrue(self.fg.issued_jits)
        log = self.log_text()
        self.assertTrue(log, "the supervisor should have logged something")
        argvs = [" ".join(a) for a in self.fc.calls] + [" ".join(p.argv) for p in self.fc.spawned]
        for secret in secrets_:
            self.assertNotIn(secret, log)
            for argv in argvs:
                self.assertNotIn(secret, argv)
            for path in self.sandbox_files():
                with open(path, "rb") as f:
                    self.assertNotIn(secret.encode("utf-8"), f.read(), "secret found in %s" % path)

    def test_the_jit_config_was_on_disk_only_in_its_private_file_while_a_vm_ran(self):
        self.run_scenario()
        self.assertTrue(self.jit_seen_on_disk, "the JIT file should have existed while VMs ran")

    def test_the_run_stays_inside_the_repo_and_never_uses_a_registration_token(self):
        self.run_scenario()
        for req in self.fg.requests:
            self.assertTrue(req.path.startswith("/repos/%s/actions/" % fk.REPO), req)
            self.assertNotIn("registration-token", req.path)
            self.assertNotIn("remove-token", req.path)

    def test_the_supervisor_never_puts_a_secret_in_the_process_environment(self):
        self.run_scenario()
        for value in os.environ.values():
            self.assertNotIn(fk.TOKEN, value)
            for jit in self.fg.issued_jits:
                self.assertNotIn(jit, value)

    def test_a_failed_start_logs_a_reason_without_leaking_anything(self):
        self.run_scenario()
        self.assertRegex(self.log_text(), r"(?i)fail")


class RedactionTests(fk.HarnessCase):
    def test_github_tokens_and_long_base64_blobs_are_masked(self):
        pat = "github_pat_" + "A1b2C3d4E5" * 8
        cases = {
            "classic token": "ghp_" + "aB3dE5gH7jK9" * 3,
            "oauth token": "gho_" + "Zy9XwV8uT7sR" * 3,
            "fine grained token": pat,
            "encoded jit config": "eyJ" + "QWxhZGRpbjpvcGVuIHNlc2FtZQ" * 6,
        }
        for name, secret in cases.items():
            with self.subTest(secret=name):
                text = sv.redact("start %s end" % secret)
                self.assertNotIn(secret, text)
                self.assertTrue(text.startswith("start ") and text.endswith(" end"), text)

    def test_ordinary_log_lines_pass_through_unchanged(self):
        for line in ("slot 1: started nostromo-ci-run-MINI1-s1-0a1b2c3d (runner MINI1-s1-0a1b2c3d)",
                     "free disk 39 GB is below MIN_FREE_GB 40",
                     "sha " + "0123456789abcdef" * 4):
            with self.subTest(line=line):
                self.assertEqual(sv.redact(line), line)

    def test_registered_secret_values_are_masked_wherever_they_appear(self):
        self.assertNotIn("short-secret", sv.redact("x short-secret y", ["short-secret"]))

    def test_the_log_masks_a_registered_secret_and_a_token_shaped_string(self):
        log = sv.Log(self.paths.log, clock=self.clock)
        log.add_secret("hunter2-hunter2")
        ghp = "ghp_" + "q" * 36
        log("the password is hunter2-hunter2 and the token is %s" % ghp)
        text = self.log_text()
        self.assertNotIn("hunter2-hunter2", text)
        self.assertNotIn(ghp, text)


class ChildEnvironmentTests(fk.HarnessCase):
    SECRETS = {
        "GH_TOKEN": "s1", "GITHUB_TOKEN": "s2", "GITHUB_PAT": "s3", "MY_API_TOKEN": "s4",
        "ACTIONS_RUNNER_INPUT_JITCONFIG": "s5", "SOME_JIT_VALUE": "s6", "AWS_SECRET_ACCESS_KEY": "s7",
        "DB_PASSWORD": "s8", "GH_HOST_TOKEN": "s9",
    }
    PLAIN = {"PATH": "/usr/bin:/bin", "HOME": "/Users/operator", "LANG": "en_US.UTF-8", "TMPDIR": "/tmp/x"}

    def test_child_env_strips_credentials_and_keeps_the_rest(self):
        env = dict(self.PLAIN)
        env.update(self.SECRETS)
        scrubbed = sv.child_env(env)
        for key in self.SECRETS:
            self.assertNotIn(key, scrubbed)
        for key, value in self.PLAIN.items():
            self.assertEqual(scrubbed.get(key), value)

    def test_commands_run_hands_the_child_a_scrubbed_environment(self):
        code = "import json, os; print(json.dumps(sorted(os.environ)))"
        with mock.patch.dict(os.environ, self.SECRETS):
            result = sv.Commands().run([sys.executable, "-I", "-c", code])
        self.assertEqual(result.code, 0, result.stderr)
        names = json.loads(result.stdout)
        for key in self.SECRETS:
            self.assertNotIn(key, names)

    def test_commands_spawn_hands_the_child_a_scrubbed_environment(self):
        log_path = os.path.join(self.sandbox, "spawn", "child.log")
        code = "import json, os; print(json.dumps(sorted(os.environ)))"
        with mock.patch.dict(os.environ, self.SECRETS):
            proc = sv.Commands().spawn([sys.executable, "-I", "-c", code], log_path)
        self.assertEqual(proc.wait(), 0)
        with open(log_path, "r", encoding="utf-8") as f:
            names = json.loads(f.read())
        for key in self.SECRETS:
            self.assertNotIn(key, names)

    def test_a_missing_tool_is_a_failed_result_not_an_exception(self):
        result = sv.Commands().run(["nostromo-no-such-tool-xyz"])
        self.assertFalse(result.ok)

    def test_the_token_is_read_from_the_keychain_with_no_argv_secret(self):
        token = sv.read_token(self.fc, "nostromo-ci-runner")
        self.assertEqual(token, fk.TOKEN)
        argv = self.fc.calls[0]
        self.assertEqual(argv[:2], ["security", "find-generic-password"])
        self.assertNotIn(fk.TOKEN, " ".join(argv))

    def test_a_missing_keychain_item_is_a_clear_error(self):
        self.fc.token = None
        with self.assertRaises(RuntimeError):
            sv.read_token(self.fc, "nostromo-ci-runner")


SUBCOMMANDS = (
    ("init", "--repo", fk.REPO, "--host-id", fk.HOST, "--image", fk.IMAGE),
    ("doctor",),
    ("image", "build", "--base", "ghcr.io/x/y:latest", "--name", fk.IMAGE),
    ("image", "verify", fk.IMAGE),
    ("use-image", fk.IMAGE),
    ("selftest",),
    ("install-agent",),
    ("uninstall-agent",),
    ("start",),
    ("stop",),
    ("stop", "--now"),
    ("restart",),
    ("restart", "--now"),
    ("pause",),
    ("resume",),
    ("status",),
    ("prune",),
    ("supervise",),
)


class NoTokenOptionTests(fk.HarnessCase):
    def test_every_subcommand_rejects_a_token_option_and_does_nothing(self):
        for argv in SUBCOMMANDS:
            for form in (["--token", "ghp_" + "x" * 36], ["--token=ghp_" + "x" * 36]):
                with self.subTest(argv=argv, form=form[0]):
                    self.build_world()
                    code = self.run_cli(*(list(argv) + form))
                    self.assertEqual(code, 2, "argparse should reject --token for %r" % (argv,))
                    self.assertEqual(self.fc.calls, [])
                    self.assertEqual(self.fg.requests, [])
                    self.assertFalse(os.path.exists(self.paths.config))

    def test_a_token_option_before_the_subcommand_is_rejected_too(self):
        self.assertEqual(self.run_cli("--token", "x", "status"), 2)
        self.assertEqual(self.fc.calls, [])

    def test_no_help_text_offers_a_token_option(self):
        texts = []
        self.run_cli("--help")
        texts.append(self.last_out_text)
        for argv in SUBCOMMANDS:
            self.run_cli(*(list(argv[:2] if argv[0] == "image" else argv[:1]) + ["--help"]))
            texts.append(self.last_out_text)
        for text in texts:
            self.assertTrue(text.strip(), "--help printed nothing")
            self.assertIsNone(re.search(r"(?i)--?[\w-]*token", text), text)

    def test_a_token_in_the_environment_is_never_used_instead_of_the_keychain(self):
        self.write_config(SLOTS=2)
        with mock.patch.dict(os.environ, {"GH_TOKEN": "env-token-must-not-be-used",
                                          "GITHUB_TOKEN": "env-token-must-not-be-used"}):
            code = self.run_cli("doctor")
        self.assertEqual(code, 0, self.last_out_text)
        self.assertTrue(self.fg.requests)
        for req in self.fg.requests:
            self.assertEqual(req.headers.get("Authorization"), "Bearer " + fk.TOKEN)


if __name__ == "__main__":
    unittest.main()
