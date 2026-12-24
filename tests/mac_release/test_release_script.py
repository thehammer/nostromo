"""DM4-1 / DM4-2: scripts/release/mac-release.sh --dry-run and --check.

Run with:  python3 -m unittest discover -s tests/mac_release -v

Nothing here builds, signs or uploads: --dry-run prints and runs nothing, and --check only reads a throwaway
git repo whose `origin` is a local bare directory (no network).
"""
import os
import plistlib
import re
import tempfile
import unittest

from _helpers import CREDS, SCRIPT, SENTINEL_ID, SENTINEL_PROFILE, clean_env, git, run


def make_app(root, helpers=("nostromd", "nostromo-guard", "fake-helper"), version=None):
    app = os.path.join(root, "Nostromo.app")
    hdir = os.path.join(app, "Contents", "Helpers")
    os.makedirs(hdir)
    if version is not None:
        with open(os.path.join(app, "Contents", "Info.plist"), "wb") as f:
            plistlib.dump({"CFBundleShortVersionString": version}, f)
    for h in helpers:
        p = os.path.join(hdir, h)
        with open(p, "w") as f:
            f.write("#!/bin/sh\nexit 0\n")
        os.chmod(p, 0o755)
    return app


def plus_lines(stdout):
    return [ln[2:] for ln in stdout.splitlines() if ln.startswith("+ ")]


def first_index(lines, pattern):
    for i, ln in enumerate(lines):
        if re.search(pattern, ln):
            return i
    raise AssertionError("no printed step matches %r in:\n%s" % (pattern, "\n".join(lines)))


class DryRunTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.out = os.path.join(self.tmp.name, "out")
        self.empty_repo = os.path.join(self.tmp.name, "norepo")
        os.makedirs(self.empty_repo)
        self.home = os.path.join(self.tmp.name, "home")
        os.makedirs(self.home)

    def env(self, **extra):
        return clean_env(self.home, NOSTROMO_RELEASE_OUT=self.out, NOSTROMO_REPO=self.empty_repo, **extra)

    def dry_run(self, app, **extra):
        return run(["bash", SCRIPT, "--dry-run", "--version", "1.2.3", "--app", app], self.env(**extra))

    def test_dry_run_prints_the_signing_notarizing_order(self):
        app = make_app(self.tmp.name)
        r = self.dry_run(app)
        self.assertEqual(r.returncode, 0, r.stderr)
        steps = plus_lines(r.stdout)

        app_sign = first_index(steps, r"codesign .*--entitlements")
        for h in ("nostromd", "nostromo-guard", "fake-helper"):
            idx = first_index(steps, r"codesign .*Contents/Helpers/%s\"?$" % re.escape(h))
            self.assertLess(idx, app_sign, "helper %s must be signed before the app" % h)

        verify = first_index(steps, r"codesign --verify")
        zip_ = first_index(steps, r"ditto -c -k")
        submit = first_index(steps, r"notarytool submit")
        staple = first_index(steps, r"stapler staple")
        spctl = first_index(steps, r"spctl ")
        self.assertLess(app_sign, verify)
        self.assertLess(verify, zip_)
        self.assertLess(zip_, submit)
        self.assertLess(submit, staple)
        self.assertLess(staple, spctl)

    def test_dry_run_signs_exactly_the_helpers_in_the_bundle(self):
        app = make_app(self.tmp.name, helpers=("only-one",))
        steps = plus_lines(self.dry_run(app).stdout)
        helper_signs = [s for s in steps if s.startswith("codesign --force") and "Contents/Helpers/" in s]
        self.assertEqual(len(helper_signs), 1)
        self.assertIn("only-one", helper_signs[0])

    def test_dry_run_runs_nothing(self):
        app = make_app(self.tmp.name)
        r = self.dry_run(app)
        self.assertEqual(r.returncode, 0, r.stderr)
        leftovers = []
        if os.path.isdir(self.out):
            for _, _, files in os.walk(self.out):
                leftovers += files
        self.assertEqual(leftovers, [], "dry-run must create no zip or cask")
        self.assertFalse(os.path.exists(os.path.join(self.tmp.name, "Nostromo.app", "Contents", "_CodeSignature")))

    def test_dry_run_never_prints_credential_values(self):
        app = make_app(self.tmp.name)
        r = self.dry_run(app, **CREDS)
        self.assertEqual(r.returncode, 0, r.stderr)
        combined = r.stdout + r.stderr
        self.assertNotIn(SENTINEL_ID, combined)
        self.assertNotIn(SENTINEL_PROFILE, combined)
        self.assertIn("$NOSTROMO_DEVELOPER_ID", combined)
        self.assertIn("$NOSTROMO_NOTARY_PROFILE", combined)

    def test_dry_run_passes_when_the_built_app_has_the_release_version(self):
        app = make_app(self.tmp.name, version="1.2.3")
        r = self.dry_run(app)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("CFBundleShortVersionString", r.stdout)

    def test_dry_run_stops_when_the_built_app_has_another_version(self):
        app = make_app(self.tmp.name, version="0.1.0")
        r = self.dry_run(app)
        self.assertNotEqual(r.returncode, 0)
        combined = r.stdout + r.stderr
        self.assertIn("0.1.0", combined)
        self.assertIn("1.2.3", combined)
        self.assertNotIn("notarytool", combined, "the version gate must stop the run before signing and notarizing")

    def test_dry_run_creates_no_output_directory(self):
        app = make_app(self.tmp.name)
        self.assertEqual(self.dry_run(app).returncode, 0)
        self.assertFalse(os.path.exists(self.out))

    def test_dry_run_without_version_or_tag_fails(self):
        r = run(["bash", SCRIPT, "--dry-run"], self.env())
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("version", (r.stdout + r.stderr).lower())

    def test_malformed_version_fails(self):
        r = run(["bash", SCRIPT, "--dry-run", "--version", "banana"], self.env())
        self.assertNotEqual(r.returncode, 0)

    def test_unknown_argument_fails(self):
        r = run(["bash", SCRIPT, "--dry-run", "--version", "1.2.3", "--frobnicate"], self.env())
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("--frobnicate", r.stdout + r.stderr)


class RealRunTagTests(unittest.TestCase):
    """A real run releases what is tagged at HEAD. Nothing here builds: both runs stop before any step."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = os.path.join(self.tmp.name, "home")
        self.repo = os.path.join(self.tmp.name, "repo")
        os.makedirs(self.home)
        os.makedirs(self.repo)
        e = clean_env(self.home)
        git(["init", "-b", "main"], self.repo, e)
        with open(os.path.join(self.repo, "f.txt"), "w") as f:
            f.write("x\n")
        git(["add", "f.txt"], self.repo, e)
        git(["commit", "-m", "init"], self.repo, e)
        git(["tag", "v1.2.3"], self.repo, e)
        self.out = os.path.join(self.tmp.name, "out")

    def real_run(self, version):
        env = clean_env(self.home, NOSTROMO_REPO=self.repo, NOSTROMO_RELEASE_OUT=self.out)
        return run(["bash", SCRIPT, "--version", version], env)

    def test_a_version_that_is_not_the_tag_at_head_is_refused(self):
        r = self.real_run("9.9.9")
        self.assertNotEqual(r.returncode, 0)
        combined = r.stdout + r.stderr
        self.assertIn("not the tag", combined)
        self.assertNotIn("precondition", combined)

    def test_the_tag_version_gets_past_the_tag_gate(self):
        r = self.real_run("1.2.3")
        self.assertNotEqual(r.returncode, 0)  # no credentials in the clean environment
        combined = r.stdout + r.stderr
        self.assertNotIn("not the tag", combined)
        self.assertIn("precondition", combined)
        self.assertFalse(os.path.exists(self.out))


class CheckTests(unittest.TestCase):
    """--check against a throwaway repo; `origin` is a local bare directory, so nothing touches the network."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = os.path.join(self.tmp.name, "home")
        os.makedirs(self.home)
        self.bare = os.path.join(self.tmp.name, "origin.git")
        self.repo = os.path.join(self.tmp.name, "repo")
        os.makedirs(self.repo)
        e = clean_env(self.home)
        git(["init", "--bare", "-b", "main", self.bare], self.tmp.name, e)
        git(["init", "-b", "main"], self.repo, e)
        with open(os.path.join(self.repo, "f.txt"), "w") as f:
            f.write("x\n")
        git(["add", "f.txt"], self.repo, e)
        git(["commit", "-m", "init"], self.repo, e)
        git(["remote", "add", "origin", self.bare], self.repo, e)
        git(["push", "origin", "main"], self.repo, e)
        self.out = os.path.join(self.tmp.name, "out")

    def env(self, **extra):
        return clean_env(self.home, NOSTROMO_REPO=self.repo, NOSTROMO_RELEASE_OUT=self.out, **extra)

    def check(self, **extra):
        return run(["bash", SCRIPT, "--check"], self.env(**extra))

    def test_check_reports_ok_and_fail_lines_and_exits_nonzero_when_something_is_missing(self):
        r = self.check(**CREDS)
        # No vX.Y.Z tag and no GitHub origin in the fixture: at least two preconditions fail.
        self.assertNotEqual(r.returncode, 0)
        lines = r.stdout.splitlines()
        self.assertTrue(any(ln.startswith("OK") for ln in lines), r.stdout)
        self.assertTrue(any(ln.startswith("FAIL") for ln in lines), r.stdout)
        self.assertTrue(any(ln.startswith("OK") and "NOSTROMO_DEVELOPER_ID" in ln for ln in lines), r.stdout)
        self.assertTrue(any(ln.startswith("OK") and "NOSTROMO_NOTARY_PROFILE" in ln for ln in lines), r.stdout)

    def test_check_never_prints_credential_values(self):
        r = self.check(**CREDS)
        combined = r.stdout + r.stderr
        self.assertNotIn(SENTINEL_ID, combined)
        self.assertNotIn(SENTINEL_PROFILE, combined)

    def test_check_fails_the_credential_lines_when_the_variables_are_unset(self):
        r = self.check()
        self.assertNotEqual(r.returncode, 0)
        fails = [ln for ln in r.stdout.splitlines() if ln.startswith("FAIL")]
        self.assertTrue(any("NOSTROMO_DEVELOPER_ID" in ln for ln in fails), r.stdout)
        self.assertTrue(any("NOSTROMO_NOTARY_PROFILE" in ln for ln in fails), r.stdout)

    def test_check_passes_the_git_preconditions_for_a_tagged_clean_up_to_date_head(self):
        git(["tag", "v1.2.3"], self.repo, clean_env(self.home))
        r = self.check(NOSTROMO_GITHUB_REPO="owner/repo",
                       **CREDS)
        ok = [ln for ln in r.stdout.splitlines() if ln.startswith("OK")]
        fail = [ln for ln in r.stdout.splitlines() if ln.startswith("FAIL")]
        self.assertTrue(any("tag" in ln for ln in ok), r.stdout)
        self.assertTrue(any("origin/main" in ln for ln in ok), r.stdout)
        self.assertFalse(any("tag" in ln or "origin/main" in ln or "tracked" in ln for ln in fail), r.stdout)

    def test_check_fails_when_a_tracked_file_is_edited(self):
        with open(os.path.join(self.repo, "f.txt"), "w") as f:
            f.write("changed\n")
        r = self.check()
        fails = [ln for ln in r.stdout.splitlines() if ln.startswith("FAIL")]
        self.assertTrue(any("f.txt" in ln for ln in fails), r.stdout)

    def test_check_fails_when_head_is_not_origin_main(self):
        e = clean_env(self.home)
        with open(os.path.join(self.repo, "g.txt"), "w") as f:
            f.write("y\n")
        git(["add", "g.txt"], self.repo, e)
        git(["commit", "-m", "local only"], self.repo, e)
        r = self.check()
        self.assertNotEqual(r.returncode, 0)
        self.assertTrue(any(ln.startswith("FAIL") and "origin/main" in ln for ln in r.stdout.splitlines()), r.stdout)


if __name__ == "__main__":
    unittest.main()
