"""Policy tests for the stable code-signing identity (SIGN_IDENTITY).

Binaries are signed ad hoc (`-`) unless the operator names a certificate, either in the
untracked local.mk (`SIGN_IDENTITY := <name>`) or on the make command line. A named
identity also turns off the secure timestamp (--timestamp=none) so installs work offline.
The same identity reaches scripts/sign-operator-app.sh through NOSTROMO_SIGN_IDENTITY.

Tests use the placeholder identity "Test Identity" and only ever run `make -n` and a fake
`codesign`; nothing is signed or installed. Stdlib only.

Run with:
    python3 -m unittest discover -s tests/restart_guard -v
"""

import os
import re
import stat
import subprocess
import sys
import tempfile
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
MAKEFILE = os.path.join(REPO, "Makefile")
SIGN_APP = os.path.join(REPO, "scripts", "sign-operator-app.sh")
IDENTITY = "Test Identity"
DARWIN = sys.platform == "darwin"


def dry_run(target, *extra):
    result = subprocess.run(
        ["make", "-n", "-C", REPO, "NOSTROMO_TARGET_DIR=target", *extra, target],
        capture_output=True, text=True,
    )
    assert result.returncode == 0, result.stderr
    return result.stdout


def codesign_force_calls(text):
    """Every `codesign --force ...` invocation (up to the next && / ; / | / newline)."""
    return re.findall(r"codesign --force[^&;|\n]*", text)


class DefaultIdentityTests(unittest.TestCase):
    @unittest.skipUnless(DARWIN, "Linux aliases install-daemon to the -linux recipe (no codesign)")
    def test_default_install_signs_ad_hoc_without_a_timestamp_override(self):
        calls = codesign_force_calls(dry_run("install-daemon", "SIGN_IDENTITY=-"))
        self.assertEqual(len(calls), 5, calls)
        for call in calls:
            self.assertIn('-s "-"', call)
            self.assertNotIn("--timestamp=none", call)

    @unittest.skipUnless(DARWIN, "Linux aliases install-daemon to the -linux recipe (no codesign)")
    def test_unset_sign_identity_defaults_to_ad_hoc(self):
        # Run from a pristine copy of the Makefile so a developer's local.mk cannot interfere.
        with tempfile.TemporaryDirectory() as tmp:
            copy = os.path.join(tmp, "Makefile")
            with open(MAKEFILE) as src, open(copy, "w") as dst:
                dst.write(src.read())
            env = {k: v for k, v in os.environ.items() if k != "SIGN_IDENTITY"}
            out = subprocess.run(
                ["make", "-n", "-C", tmp, "NOSTROMO_TARGET_DIR=target", "install-daemon"],
                capture_output=True, text=True, env=env,
            )
            self.assertEqual(out.returncode, 0, out.stderr)
            self.assertIn('-s "-"', out.stdout)
            self.assertNotIn("--timestamp=none", out.stdout)


class MakefileTextTests(unittest.TestCase):
    def test_no_codesign_force_hardcodes_the_identity(self):
        with open(MAKEFILE) as f:
            text = f.read()
        calls = codesign_force_calls(text)
        self.assertGreaterEqual(len(calls), 5, "expected the daemon/guard/bridge/cli/install signings")
        for call in calls:
            self.assertIn('-s "$(SIGN_IDENTITY)"', call)
            self.assertNotRegex(call, r'-s\s+"?-"?(\s|$)')

    def test_local_mk_is_untracked_and_git_ignored(self):
        result = subprocess.run(["git", "check-ignore", "-q", "local.mk"], cwd=REPO)
        self.assertEqual(result.returncode, 0, "local.mk must be in .gitignore")


@unittest.skipUnless(DARWIN, "Linux aliases install-daemon to the -linux recipe (no codesign)")
class NamedIdentityTests(unittest.TestCase):
    def test_install_daemon_signs_all_five_binaries_with_the_named_identity(self):
        out = dry_run("install-daemon", "SIGN_IDENTITY=" + IDENTITY)
        calls = codesign_force_calls(out)
        self.assertEqual(len(calls), 5, calls)
        for ident in ("nostromd", "nostromo-guard", "nostromo-mcp-bridge", "nostromo-visual-encode", "nostromo"):
            matching = [c for c in calls if re.search(r"--identifier %s\b" % re.escape(ident) + r"(?!-)", c)]
            self.assertEqual(len(matching), 1, (ident, calls))
            self.assertIn('-s "%s"' % IDENTITY, matching[0])
            self.assertIn("--timestamp=none", matching[0])

    def test_install_signs_the_daemon_with_the_named_identity(self):
        out = dry_run("install", "SIGN_IDENTITY=" + IDENTITY)
        calls = [c for c in codesign_force_calls(out) if "--identifier nostromd" in c]
        self.assertTrue(calls, out)
        for call in calls:
            self.assertIn('-s "%s"' % IDENTITY, call)
            self.assertIn("--timestamp=none", call)

    def test_mac_verify_install_reports_the_certificate_authority(self):
        out = dry_run("mac-verify-install")
        self.assertIn("Authority", out)
        self.assertIn("TeamIdentifier", out)


class SignOperatorAppTests(unittest.TestCase):
    def test_script_reads_identity_from_environment_defaulting_to_ad_hoc(self):
        with open(SIGN_APP) as f:
            text = f.read()
        self.assertRegex(text, r"NOSTROMO_SIGN_IDENTITY:-\-\}")
        self.assertNotRegex(text, r"--sign\s+-(\s|$)")

    def _run_with_fake_codesign(self, identity):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = os.path.realpath(tmp)
            bindir = os.path.join(tmp, "bin")
            os.makedirs(bindir)
            log = os.path.join(tmp, "argv.log")
            fake = os.path.join(bindir, "codesign")
            with open(fake, "w") as f:
                # log argv, then fail so the script stops before real verification
                f.write('#!/bin/sh\necho "$*" >> "%s"\nexit 1\n' % log)
            os.chmod(fake, os.stat(fake).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
            app = os.path.join(tmp, "Nostromo.app")
            os.makedirs(app)
            env = {k: v for k, v in os.environ.items() if k != "NOSTROMO_SIGN_IDENTITY"}
            env["PATH"] = bindir + os.pathsep + env["PATH"]
            if identity is not None:
                env["NOSTROMO_SIGN_IDENTITY"] = identity
            subprocess.run(["bash", SIGN_APP, app], capture_output=True, text=True, env=env)
            with open(log) as f:
                return f.read().splitlines()

    def test_default_signs_ad_hoc_with_no_timestamp_override(self):
        lines = self._run_with_fake_codesign(None)
        self.assertEqual(len(lines), 1, lines)
        self.assertIn("--sign - ", lines[0] + " ")
        self.assertNotIn("--timestamp=none", lines[0])

    def test_named_identity_is_used_with_no_timestamp(self):
        lines = self._run_with_fake_codesign(IDENTITY)
        self.assertEqual(len(lines), 1, lines)
        self.assertIn("--sign %s " % IDENTITY, lines[0])
        self.assertIn("--timestamp=none", lines[0])
        self.assertIn("--options runtime", lines[0])


if __name__ == "__main__":
    unittest.main()
