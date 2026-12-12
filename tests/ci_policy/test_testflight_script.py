"""scripts/testflight.sh: the guards, the build number and the secrecy of the App Store Connect key.

Nothing here touches Xcode, Apple or the network: a throwaway git repo with a local `origin`, and
fake archive / export / codesign tools (Python scripts on PATH) that write what the real ones would
and log what they were asked to do. Run with:
    python3 -m unittest discover -s tests/ci_policy -p 'test_testflight_script.py' -v
"""

import json
import os
import plistlib
import stat
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "testflight.sh"

SENTINELS = {
    "ASC_KEY_ID": "SENTINELKEYID123",
    "ASC_ISSUER_ID": "sentinel-issuer-0000-1111-2222",
}
KEY_BODY = "-----BEGIN PRIVATE KEY-----SENTINELKEYBODY-----END PRIVATE KEY-----"

FAKE_BUILD_TOOL = textwrap.dedent(
    '''\
    #!/usr/bin/env python3
    import json, os, plistlib, sys, zipfile
    argv = sys.argv[1:]
    with open(os.environ["FAKE_LOG"], "a") as log:
        log.write(json.dumps(argv) + "\\n")
    def opt(name):
        return argv[argv.index(name) + 1] if name in argv else None
    if "archive" in argv:
        build = [a.split("=", 1)[1] for a in argv if a.startswith("CURRENT_PROJECT_VERSION=")][0]
        app = os.path.join(opt("-archivePath"), "Products", "Applications", "Nostromo.app")
        ext = os.path.join(app, "PlugIns", "NostromoNotificationService.appex")
        for bundle, version, extra in (
            (app, "0.1", {"NostromoBuildCommit": os.environ["FAKE_COMMIT"], "NostromoBuildDirty": os.environ.get("FAKE_DIRTY", "0")}),
            (ext, os.environ.get("FAKE_EXT_VERSION", "0.1"), {}),
        ):
            os.makedirs(bundle)
            info = {"CFBundleShortVersionString": version, "CFBundleVersion": build,
                    "ITSAppUsesNonExemptEncryption": False, **extra}
            with open(os.path.join(bundle, "Info.plist"), "wb") as fh:
                plistlib.dump(info, fh)
            if not (bundle == ext and os.environ.get("FAKE_NO_EXT_MANIFEST")):
                open(os.path.join(bundle, "PrivacyInfo.xcprivacy"), "w").write("x")
    elif "-exportArchive" in argv:
        with open(opt("-exportOptionsPlist"), "rb") as fh:
            dest = plistlib.load(fh)["destination"]
        if dest == "export":
            os.makedirs(opt("-exportPath"))
            with zipfile.ZipFile(os.path.join(opt("-exportPath"), "Nostromo.ipa"), "w") as z:
                z.writestr("Payload/Nostromo.app/Info.plist", "x")
    '''
)

FAKE_CODESIGN = textwrap.dedent(
    '''\
    #!/usr/bin/env python3
    import os, plistlib, sys
    sys.stdout.buffer.write(plistlib.dumps({"aps-environment": os.environ.get("FAKE_APS", "production")}))
    '''
)


def git(cwd, *args):
    env = dict(os.environ, GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.com",
               GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.com")
    return subprocess.run(["git", *args], cwd=cwd, env=env, check=True, capture_output=True, text=True).stdout.strip()


class TestflightScriptTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)
        origin = self.tmp / "origin.git"
        self.repo = self.tmp / "work"
        git(self.tmp, "init", "--bare", "-b", "main", str(origin))
        git(self.tmp, "clone", str(origin), str(self.repo))
        git(self.repo, "checkout", "-b", "main")
        for n in range(3):
            (self.repo / "f.txt").write_text(str(n))
            git(self.repo, "add", "f.txt")
            git(self.repo, "commit", "-m", f"c{n}")
        git(self.repo, "push", "origin", "main")
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        for name, body in (("xcodebuild", FAKE_BUILD_TOOL), ("codesign", FAKE_CODESIGN)):
            (self.bin / name).write_text(body)
            (self.bin / name).chmod(0o755)
        self.log = self.tmp / "tool.log"
        self.out = self.tmp / "out"
        self.key = self.tmp / "AuthKey.p8"
        self.key.write_text(KEY_BODY)
        self.key.chmod(0o600)

    def head(self):
        return git(self.repo, "rev-parse", "HEAD")

    def run_script(self, *args, env=None, with_asc=True):
        e = {
            "PATH": f"{self.bin}{os.pathsep}{os.environ.get('PATH', '/usr/bin:/bin')}",
            "HOME": str(self.tmp),
            "NOSTROMO_REPO": str(self.repo),
            "NOSTROMO_TESTFLIGHT_OUT": str(self.out),
            "FAKE_LOG": str(self.log),
            "FAKE_COMMIT": self.head()[:12],
        }
        if with_asc:
            e.update(SENTINELS, ASC_KEY_PATH=str(self.key))
        e.update(env or {})
        return subprocess.run(["/bin/bash", str(SCRIPT), *args], env=e, capture_output=True, text=True, cwd=self.tmp)

    def tool_calls(self):
        if not self.log.exists():
            return []
        return [json.loads(line) for line in self.log.read_text().splitlines()]

    # ---- the build number

    def test_build_number_is_the_injected_count(self):
        r = self.run_script("build-number", env={"NOSTROMO_COMMIT_COUNT": "742"})
        self.assertEqual((r.returncode, r.stdout.strip()), (0, "742"))

    def test_build_number_defaults_to_the_commit_count_of_the_repo(self):
        r = self.run_script("build-number")
        self.assertEqual((r.returncode, r.stdout.strip()), (0, "3"))

    def test_build_number_rejects_a_count_that_is_not_a_positive_integer(self):
        for bad in ("0", "-1", "12a", "1 2"):
            r = self.run_script("build-number", env={"NOSTROMO_COMMIT_COUNT": bad})
            self.assertNotEqual(r.returncode, 0, bad)
            self.assertEqual(r.stdout.strip(), "", bad)

    def test_the_archive_gets_the_build_number_for_every_target(self):
        r = self.run_script("--no-upload", env={"NOSTROMO_COMMIT_COUNT": "742"})
        self.assertEqual(r.returncode, 0, r.stderr)
        archive = next(c for c in self.tool_calls() if "archive" in c)
        self.assertIn("CURRENT_PROJECT_VERSION=742", archive)
        self.assertIn("build number:      742", r.stdout)

    # ---- the guards

    def test_refuses_a_dirty_tree(self):
        (self.repo / "f.txt").write_text("edited")
        r = self.run_script("--no-upload")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("uncommitted", r.stderr)
        self.assertEqual(self.tool_calls(), [])

    def test_refuses_a_dirty_tree_even_with_allow_branch(self):
        (self.repo / "f.txt").write_text("edited")
        r = self.run_script("--no-upload", "--allow-branch")
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(self.tool_calls(), [])

    def test_refuses_a_head_that_is_not_origin_main(self):
        git(self.repo, "checkout", "-b", "feature/x")
        (self.repo / "g.txt").write_text("x")
        git(self.repo, "add", "g.txt")
        git(self.repo, "commit", "-m", "branch work")
        r = self.run_script("--no-upload", env={"FAKE_COMMIT": self.head()[:12]})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("origin/main", r.stderr)
        self.assertEqual(self.tool_calls(), [])

    def test_allow_branch_builds_a_clean_branch_head(self):
        git(self.repo, "checkout", "-b", "feature/x")
        (self.repo / "g.txt").write_text("x")
        git(self.repo, "add", "g.txt")
        git(self.repo, "commit", "-m", "branch work")
        r = self.run_script("--no-upload", "--allow-branch")
        self.assertEqual(r.returncode, 0, r.stderr)

    # ---- the archive is verified before anything is exported

    def test_a_dirty_build_identity_in_the_archive_stops_before_the_export(self):
        r = self.run_script("--no-upload", env={"FAKE_DIRTY": "1"})
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(any("-exportArchive" in c for c in self.tool_calls()))

    def test_a_build_commit_that_is_not_head_stops_before_the_export(self):
        r = self.run_script("--no-upload", env={"FAKE_COMMIT": "0" * 12})
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(any("-exportArchive" in c for c in self.tool_calls()))

    def test_an_extension_version_that_differs_from_the_app_stops_before_the_export(self):
        r = self.run_script("--no-upload", env={"FAKE_EXT_VERSION": "0.2"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("version mismatch", r.stderr)
        self.assertFalse(any("-exportArchive" in c for c in self.tool_calls()))

    def test_a_missing_privacy_manifest_stops_before_the_export(self):
        r = self.run_script("--no-upload", env={"FAKE_NO_EXT_MANIFEST": "1"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("PrivacyInfo.xcprivacy", r.stderr)
        self.assertFalse(any("-exportArchive" in c for c in self.tool_calls()))

    def test_a_development_push_entitlement_in_the_export_fails_and_nothing_uploads(self):
        r = self.run_script(env={"FAKE_APS": "development"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("production", r.stderr)
        self.assertFalse(any("-authenticationKeyPath" in c for c in self.tool_calls()))

    # ---- upload

    def test_no_upload_never_sends_anything_or_reads_the_key(self):
        r = self.run_script("--no-upload", with_asc=False)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(any("-authenticationKeyPath" in c for c in self.tool_calls()))
        self.assertIn("exported only", r.stdout)

    def test_upload_authenticates_with_the_environment_key_and_reports_the_build(self):
        r = self.run_script()
        self.assertEqual(r.returncode, 0, r.stderr)
        uploads = [c for c in self.tool_calls() if "-authenticationKeyPath" in c]
        self.assertEqual(len(uploads), 1)
        self.assertEqual(uploads[0][uploads[0].index("-authenticationKeyPath") + 1], str(self.key))
        for needle in ("marketing version: 0.1", "build number:      3", self.head()[:12], "90 days"):
            self.assertIn(needle, r.stdout)

    def test_the_asc_values_appear_nowhere_in_the_output(self):
        for args in ((), ("--no-upload",), ("--dry-run",)):
            for extra in ({}, {"FAKE_DIRTY": "1"}, {"FAKE_APS": "development"}):
                r = self.run_script(*args, env=extra)
                for secret in (*SENTINELS.values(), "SENTINELKEYBODY"):
                    self.assertNotIn(secret, r.stdout, (args, extra))
                    self.assertNotIn(secret, r.stderr, (args, extra))

    def test_the_asc_values_stay_out_of_the_output_when_tracing_is_requested(self):
        r = self.run_script(env={"BASHOPTS": "xtrace", "SHELLOPTS": "xtrace"})
        for secret in (*SENTINELS.values(), "SENTINELKEYBODY"):
            self.assertNotIn(secret, r.stdout)
            self.assertNotIn(secret, r.stderr)

    def test_a_failed_upload_does_not_echo_what_the_tool_said(self):
        failing = self.bin / "xcodebuild"
        failing.write_text(
            FAKE_BUILD_TOOL
            + '\nif "-authenticationKeyPath" in argv:\n'
            + '    print("denied for " + argv[argv.index("-authenticationKeyID") + 1], file=sys.stderr); sys.exit(1)\n'
        )
        r = self.run_script()
        self.assertNotEqual(r.returncode, 0)
        for secret in SENTINELS.values():
            self.assertNotIn(secret, r.stdout + r.stderr)

    def test_refuses_a_key_file_with_loose_permissions(self):
        for mode in (0o644, 0o640, 0o604):
            self.key.chmod(mode)
            r = self.run_script()
            self.assertNotEqual(r.returncode, 0, oct(mode))
            self.assertIn("chmod 600", r.stderr)
            self.assertEqual(self.tool_calls(), [])
            self.assertNotIn(str(self.key), r.stdout + r.stderr)

    def test_accepts_a_read_only_key_file(self):
        self.key.chmod(stat.S_IRUSR)
        self.assertEqual(self.run_script().returncode, 0)

    def test_upload_needs_all_three_asc_variables(self):
        for name in ("ASC_KEY_ID", "ASC_ISSUER_ID", "ASC_KEY_PATH"):
            e = {name: ""}
            r = self.run_script(env=e)
            self.assertNotEqual(r.returncode, 0, name)
            self.assertIn(name, r.stderr)
            self.assertEqual(self.tool_calls(), [])

    def test_a_missing_key_file_is_refused(self):
        self.key.unlink()
        r = self.run_script()
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(self.tool_calls(), [])

    # ---- dry run

    def test_dry_run_runs_nothing(self):
        r = self.run_script("--dry-run")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.tool_calls(), [])
        self.assertFalse(self.out.exists())
        self.assertIn("CURRENT_PROJECT_VERSION=3", r.stdout)
        self.assertIn("nothing below is executed", r.stdout)

    def test_dry_run_still_applies_the_guards(self):
        (self.repo / "f.txt").write_text("edited")
        self.assertNotEqual(self.run_script("--dry-run").returncode, 0)

    # ---- the plan's other contract points, as files

    def test_the_script_never_turns_tracing_on_or_cats_a_key(self):
        text = SCRIPT.read_text()
        code = "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))
        self.assertIn("set +x", code)
        self.assertNotIn("set -x", text.replace("set +x", ""))
        self.assertNotIn("set -o xtrace", text)
        for forbidden in ("cat ", "altool", "notarytool", "echo \"$ASC", "printf '%s' \"$ASC"):
            self.assertNotIn(forbidden, code)


if __name__ == "__main__":
    unittest.main()
