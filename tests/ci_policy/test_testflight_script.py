"""scripts/testflight.sh: the guards, the build number and the secrecy of the App Store Connect key.

Nothing here touches Xcode, Apple or the network: a throwaway git repo with a local `origin`, and
fake archive / export / xcrun / codesign tools (Python scripts on PATH) that write what the real ones would
and log what they were asked to do. Run with:
    python3 -m unittest discover -s tests/ci_policy -p 'test_testflight_script.py' -v
"""

import json
import os
import plistlib
import re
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

# Every shim appends one JSON record per call to FAKE_LOG: the tool, its argv and whether
# API_PRIVATE_KEYS_DIR was set (and to what). A shim that is asked to do what the new flow forbids
# fails loudly (exit 97) so a regression cannot pass by accident.
SHIM_PRELUDE = textwrap.dedent(
    '''\
    #!/usr/bin/env python3
    import json, os, plistlib, sys, zipfile
    argv = sys.argv[1:]
    TOOL = os.path.basename(sys.argv[0])
    def record(**extra):
        with open(os.environ["FAKE_LOG"], "a") as log:
            log.write(json.dumps({"tool": TOOL, "argv": argv,
                                  "keys_dir": os.environ.get("API_PRIVATE_KEYS_DIR"), **extra}) + "\\n")
    def opt(name):
        return argv[argv.index(name) + 1] if name in argv else None
    def violation(msg):
        print("SHIM VIOLATION: " + msg, file=sys.stderr)
        sys.exit(97)
    '''
)

FAKE_BUILD_TOOL = SHIM_PRELUDE + textwrap.dedent(
    '''\
    record()
    if "-authenticationKeyPath" in argv or "-authenticationKeyID" in argv or "-authenticationKeyIssuerID" in argv:
        violation("xcodebuild must not carry the App Store Connect key")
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
        if dest != "export":
            violation("the only export is destination=export, got " + str(dest))
        os.makedirs(opt("-exportPath"))
        with zipfile.ZipFile(os.path.join(opt("-exportPath"), "Nostromo.ipa"), "w") as z:
            z.writestr("Payload/Nostromo.app/Info.plist", "x")
            if not os.environ.get("FAKE_NO_APPEX"):
                z.writestr("Payload/Nostromo.app/PlugIns/NostromoNotificationService.appex/Info.plist", "x")
    '''
)

FAKE_XCRUN = SHIM_PRELUDE + textwrap.dedent(
    '''\
    uploaded_file = opt("-f") if "--upload-app" in argv else opt("-assetFile")
    record(file_exists=bool(uploaded_file) and os.path.isfile(uploaded_file))
    if argv[:2] == ["altool", "--help"]:
        if os.environ.get("FAKE_ALTOOL_NO_UPLOAD"):
            print("usage: altool --validate-app --notarize-app")
        else:
            print("usage: altool --validate-app --upload-app --notarize-app")
    elif argv[:2] == ["--find", "iTMSTransporter"]:
        sys.exit(0 if os.environ.get("FAKE_HAS_TRANSPORTER") else 1)
    elif argv[:2] == ["--find", "altool"]:
        sys.exit(0)
    elif argv[:2] == ["altool", "--upload-app"]:
        if os.environ.get("FAKE_ALTOOL_FAIL"):
            print("denied for " + (opt("--apiKey") or "?"), file=sys.stderr)
            sys.exit(1)
    elif argv[:1] == ["iTMSTransporter"]:
        pass
    else:
        violation("unexpected xcrun call " + json.dumps(argv))
    '''
)

FAKE_UNZIP = SHIM_PRELUDE + textwrap.dedent(
    '''\
    record()
    ipa = [a for a in argv if a.endswith(".ipa")][0]
    with zipfile.ZipFile(ipa) as z:
        z.extractall(opt("-d"))
    '''
)

FAKE_CODESIGN = textwrap.dedent(
    '''\
    #!/usr/bin/env python3
    import os, plistlib, sys
    ent = {"aps-environment": os.environ.get("FAKE_APS", "production")}
    if not os.environ.get("FAKE_NO_GROUP"):
        ent["com.apple.security.application-groups"] = ["group.com.hammer.nostromo.ios"]
    sys.stdout.buffer.write(plistlib.dumps(ent))
    '''
)

FAKE_SECURITY = SHIM_PRELUDE + textwrap.dedent(
    '''\
    record()
    if argv[:1] == ["find-identity"]:
        if not os.environ.get("FAKE_NO_IDENTITY"):
            print('  1) AAAA "Apple Distribution: Test Person (TEAM123456)"')
    elif argv[:2] == ["cms", "-D"]:
        import datetime
        name = open(argv[3]).read().strip()
        exp = datetime.datetime(2999, 1, 1) if not os.environ.get("FAKE_PROFILE_EXPIRED") else datetime.datetime(2000, 1, 1)
        sys.stdout.buffer.write(plistlib.dumps({"Name": name, "ExpirationDate": exp}))
    else:
        violation("unexpected security call " + json.dumps(argv))
    '''
)

SIGNING = {
    "NOSTROMO_DIST_IDENTITY": "Apple Distribution: Test Person (TEAM123456)",
    "NOSTROMO_PROFILE_APP": "Test App Profile",
    "NOSTROMO_PROFILE_NSE": "Test NSE Profile",
}

KEY_NAME = "AuthKey_SENTINELKEYID123.p8"
TIME_RE = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$")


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
        self.origin = origin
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
        for name, body in (("xcodebuild", FAKE_BUILD_TOOL), ("xcrun", FAKE_XCRUN),
                           ("unzip", FAKE_UNZIP), ("codesign", FAKE_CODESIGN), ("security", FAKE_SECURITY)):
            (self.bin / name).write_text(body)
            (self.bin / name).chmod(0o755)
        self.log = self.tmp / "tool.log"
        self.out = self.tmp / "out"
        self.home = self.tmp / "home"
        self.home.mkdir()
        self.record = self.home / ".nostromo" / "testflight" / "last-upload.json"
        self.keys = self.tmp / "keys"
        self.keys.mkdir()
        self.key = self.keys / KEY_NAME
        self.key.write_text(KEY_BODY)
        self.key.chmod(0o600)
        profiles = self.home / "Library" / "Developer" / "Xcode" / "UserData" / "Provisioning Profiles"
        profiles.mkdir(parents=True)
        for i, name in enumerate((SIGNING["NOSTROMO_PROFILE_APP"], SIGNING["NOSTROMO_PROFILE_NSE"])):
            (profiles / f"p{i}.mobileprovision").write_text(name)

    def head(self):
        return git(self.repo, "rev-parse", "HEAD")

    def run_script(self, *args, env=None, with_asc=True):
        e = {
            "PATH": f"{self.bin}{os.pathsep}{os.environ.get('PATH', '/usr/bin:/bin')}",
            "HOME": str(self.home),
            "NOSTROMO_REPO": str(self.repo),
            "NOSTROMO_TESTFLIGHT_OUT": str(self.out),
            "FAKE_LOG": str(self.log),
            "FAKE_COMMIT": self.head()[:12],
            **SIGNING,
        }
        if with_asc:
            e.update(SENTINELS, ASC_KEY_PATH=str(self.key))
        e.update(env or {})
        return subprocess.run(["/bin/bash", str(SCRIPT), *args], env=e, capture_output=True, text=True, cwd=self.tmp)

    def records(self):
        if not self.log.exists():
            return []
        return [json.loads(line) for line in self.log.read_text().splitlines()]

    def tool_calls(self):
        """Every shim call as [tool, *argv]."""
        return [[r["tool"], *r["argv"]] for r in self.records()]

    def uploads(self):
        """Calls that send the build to Apple, by either supported tool."""
        return [r for r in self.records() if r["tool"] == "xcrun" and r["argv"][:2] == ["altool", "--upload-app"]
                or r["tool"] == "xcrun" and r["argv"][:1] == ["iTMSTransporter"]]

    def altool_uploads(self):
        return [r for r in self.records() if r["tool"] == "xcrun" and r["argv"][:2] == ["altool", "--upload-app"]]

    def exports(self):
        return [c for c in self.tool_calls() if "-exportArchive" in c]

    def secrets(self):
        return (*SENTINELS.values(), "SENTINELKEYBODY", str(self.key))

    def assert_no_secret(self, r, label=""):
        for secret in self.secrets():
            self.assertNotIn(secret, r.stdout, label)
            self.assertNotIn(secret, r.stderr, label)

    def commit_file(self, path, subject):
        f = self.repo / path
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(subject)
        git(self.repo, "add", path)
        git(self.repo, "commit", "-m", subject)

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
        self.assertEqual(self.exports(), [])

    def test_a_build_commit_that_is_not_head_stops_before_the_export(self):
        r = self.run_script("--no-upload", env={"FAKE_COMMIT": "0" * 12})
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(self.exports(), [])

    def test_an_extension_version_that_differs_from_the_app_stops_before_the_export(self):
        r = self.run_script("--no-upload", env={"FAKE_EXT_VERSION": "0.2"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("version mismatch", r.stderr)
        self.assertEqual(self.exports(), [])

    def test_a_missing_privacy_manifest_stops_before_the_export(self):
        r = self.run_script("--no-upload", env={"FAKE_NO_EXT_MANIFEST": "1"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("PrivacyInfo.xcprivacy", r.stderr)
        self.assertEqual(self.exports(), [])

    def test_a_development_push_entitlement_in_the_export_fails_and_nothing_uploads(self):
        r = self.run_script(env={"FAKE_APS": "development"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("production", r.stderr)
        self.assertEqual(self.uploads(), [])
        self.assertFalse(self.record.exists())

    def test_a_missing_app_group_entitlement_in_the_export_fails_and_nothing_uploads(self):
        r = self.run_script(env={"FAKE_NO_GROUP": "1"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("app group", r.stderr)
        self.assertEqual(self.uploads(), [])

    def test_an_export_without_the_extension_fails_and_nothing_uploads(self):
        r = self.run_script(env={"FAKE_NO_APPEX": "1"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("extension", r.stderr)
        self.assertEqual(self.uploads(), [])

    # ---- upload

    def test_no_upload_never_sends_anything_or_reads_the_key(self):
        r = self.run_script("--no-upload", with_asc=False)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.uploads(), [])
        self.assertIn("exported only", r.stdout)

    def test_no_upload_never_invokes_xcrun_at_all(self):
        # Mutation (b): altool (or the tool check) must not run when nothing is being uploaded.
        r = self.run_script("--no-upload")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual([c for c in self.tool_calls() if c[0] == "xcrun"], [])
        self.assertFalse(self.record.exists())

    def test_no_upload_does_not_need_or_inspect_the_key(self):
        bad = self.keys / "wrong-name.p8"
        bad.write_text(KEY_BODY)
        bad.chmod(0o644)
        r = self.run_script("--no-upload", env={"ASC_KEY_PATH": str(bad)})
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_upload_sends_the_exported_ipa_with_altool_and_reports_the_build(self):
        r = self.run_script()
        self.assertEqual(r.returncode, 0, r.stderr)
        ups = self.altool_uploads()
        self.assertEqual(len(ups), 1)
        argv = ups[0]["argv"]
        ipa = argv[argv.index("-f") + 1]
        self.assertTrue(ipa.endswith(".ipa"))
        self.assertTrue(os.path.realpath(ipa).startswith(os.path.realpath(self.out / "export") + os.sep), ipa)
        self.assertTrue(ups[0]["file_exists"], "the .ipa must exist when altool is called")
        self.assertEqual(argv[argv.index("-t") + 1], "ios")
        self.assertEqual(argv[argv.index("--apiKey") + 1], SENTINELS["ASC_KEY_ID"])
        self.assertEqual(argv[argv.index("--apiIssuer") + 1], SENTINELS["ASC_ISSUER_ID"])
        for needle in ("marketing version: 0.1", "build number:      3", self.head()[:12], "90 days"):
            self.assertIn(needle, r.stdout)

    def test_altool_finds_the_key_through_an_environment_variable_set_for_that_call_only(self):
        r = self.run_script()
        self.assertEqual(r.returncode, 0, r.stderr)
        with_dir = [x for x in self.records() if x["keys_dir"] is not None]
        self.assertEqual(len(with_dir), 1, [x["argv"] for x in with_dir])
        self.assertEqual(with_dir[0]["argv"][:2], ["altool", "--upload-app"])
        self.assertEqual(os.path.realpath(with_dir[0]["keys_dir"]), os.path.realpath(self.keys))

    def test_there_is_exactly_one_export_and_it_is_not_an_upload_export(self):
        # Mutation (a): a second `xcodebuild -exportArchive` (the old upload) must not come back.
        r = self.run_script()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(len(self.exports()), 1)
        self.assertFalse(any("-authenticationKeyPath" in c or "-authenticationKeyID" in c for c in self.tool_calls()))
        self.assertFalse((self.out / "ExportOptions.upload.plist").exists())

    def test_the_upload_tool_check_runs_before_the_archive_starts(self):
        r = self.run_script()
        self.assertEqual(r.returncode, 0, r.stderr)
        calls = self.tool_calls()
        help_at = next(i for i, c in enumerate(calls) if c[:3] == ["xcrun", "altool", "--help"])
        archive_at = next(i for i, c in enumerate(calls) if c[0] == "xcodebuild" and "archive" in c)
        self.assertLess(help_at, archive_at)

    def test_without_altool_upload_support_it_falls_back_to_itmstransporter(self):
        r = self.run_script(env={"FAKE_ALTOOL_NO_UPLOAD": "1", "FAKE_HAS_TRANSPORTER": "1"})
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.altool_uploads(), [])
        ups = self.uploads()
        self.assertEqual(len(ups), 1)
        argv = ups[0]["argv"]
        self.assertEqual(argv[:3], ["iTMSTransporter", "-m", "upload"])
        self.assertTrue(argv[argv.index("-assetFile") + 1].endswith(".ipa"))
        self.assertTrue(ups[0]["file_exists"])
        self.assertEqual(argv[argv.index("-apiKey") + 1], SENTINELS["ASC_KEY_ID"])
        self.assertEqual(argv[argv.index("-apiIssuer") + 1], SENTINELS["ASC_ISSUER_ID"])
        self.assert_no_secret(r)

    def test_with_no_upload_tool_at_all_it_stops_before_any_build_and_names_the_docs(self):
        r = self.run_script(env={"FAKE_ALTOOL_NO_UPLOAD": "1"})
        self.assertNotEqual(r.returncode, 0)
        self.assertRegex(r.stderr, r"altool|iTMSTransporter")
        self.assertIn("docs/testflight.md", r.stderr)
        self.assertFalse(any(c[0] == "xcodebuild" for c in self.tool_calls()))
        self.assertEqual(self.uploads(), [])
        self.assert_no_secret(r)

    def test_the_asc_values_appear_nowhere_in_the_output(self):
        for args in ((), ("--no-upload",), ("--dry-run",), ("--check",)):
            for extra in ({}, {"FAKE_DIRTY": "1"}, {"FAKE_APS": "development"}, {"FAKE_ALTOOL_FAIL": "1"}):
                r = self.run_script(*args, env=extra)
                self.assert_no_secret(r, (args, extra))

    def test_the_asc_values_stay_out_of_the_output_when_tracing_is_requested(self):
        for extra in ({}, {"FAKE_ALTOOL_FAIL": "1"}):
            r = self.run_script(env={"BASHOPTS": "xtrace", "SHELLOPTS": "xtrace", **extra})
            self.assert_no_secret(r, extra)

    def test_a_failed_upload_fails_without_echoing_what_the_tool_said(self):
        r = self.run_script(env={"FAKE_ALTOOL_FAIL": "1"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("the upload failed", r.stderr)
        self.assertIn(str(self.out / "upload.log"), r.stderr)
        self.assert_no_secret(r)
        log = self.out / "upload.log"
        self.assertTrue(log.exists())
        self.assertIn(SENTINELS["ASC_KEY_ID"], log.read_text(), "the tool's output belongs in upload.log")
        self.assertFalse(self.record.exists())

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

    def test_a_key_file_not_named_as_apple_names_it_is_refused_before_any_tool_runs(self):
        # Mutation (c): the AuthKey_<ASC_KEY_ID>.p8 basename rule.
        for bad in ("AuthKey.p8", "AuthKey_OTHERKEYID999.p8", f"{KEY_NAME}.bak", f"x{KEY_NAME}", "AuthKey_SENTINELKEYID123.pem"):
            f = self.keys / bad
            f.write_text(KEY_BODY)
            f.chmod(0o600)
            r = self.run_script(env={"ASC_KEY_PATH": str(f)})
            self.assertNotEqual(r.returncode, 0, bad)
            self.assertIn("rename the key file to the name Apple gave it", r.stderr, bad)
            self.assertEqual(self.tool_calls(), [], bad)
            self.assertNotIn(str(f), r.stdout + r.stderr, bad)
            self.assertNotIn(SENTINELS["ASC_KEY_ID"], r.stdout + r.stderr, bad)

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

    # ---- the record of the last upload

    def test_a_successful_upload_records_what_was_uploaded(self):
        r = self.run_script()
        self.assertEqual(r.returncode, 0, r.stderr)
        text = self.record.read_text()
        data = json.loads(text)
        self.assertEqual(set(data), {"commit", "build", "version", "time"})
        self.assertEqual(data["commit"], self.head())
        self.assertEqual(str(data["build"]), "3")
        self.assertEqual(data["version"], "0.1")
        self.assertRegex(data["time"], TIME_RE)
        for secret in self.secrets() + (str(self.keys), KEY_NAME):
            self.assertNotIn(secret, text)

    def test_the_upload_record_is_private_and_leaves_no_temp_files(self):
        self.run_script()
        self.assertEqual(stat.S_IMODE(self.record.stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(self.record.parent.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(self.record.parent.parent.stat().st_mode), 0o700)
        self.assertEqual([p.name for p in self.record.parent.iterdir()], ["last-upload.json"])

    def test_a_later_upload_replaces_the_record(self):
        self.run_script()
        self.commit_file("g.txt", "next")
        git(self.repo, "push", "origin", "main")
        self.assertEqual(self.run_script(env={"FAKE_COMMIT": self.head()[:12]}).returncode, 0)
        data = json.loads(self.record.read_text())
        self.assertEqual((data["commit"], str(data["build"])), (self.head(), "4"))

    def test_nothing_is_recorded_unless_the_upload_succeeded(self):
        for args, extra in ((("--no-upload",), {}), (("--dry-run",), {}), (("--check",), {}), ((), {"FAKE_ALTOOL_FAIL": "1"})):
            self.run_script(*args, env=extra)
            self.assertFalse(self.record.exists(), (args, extra))
            self.assertFalse((self.home / ".nostromo").exists(), (args, extra))

    # ---- dry run

    def test_dry_run_runs_nothing(self):
        r = self.run_script("--dry-run")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.tool_calls(), [])
        self.assertFalse(self.out.exists())
        self.assertIn("CURRENT_PROJECT_VERSION=3", r.stdout)
        self.assertIn("nothing below is executed", r.stdout)

    def test_dry_run_describes_the_altool_upload(self):
        r = self.run_script("--dry-run")
        self.assertIn("altool", r.stdout)
        self.assertNotIn("ExportOptions.upload", r.stdout)

    def test_dry_run_prints_no_credentials(self):
        # Mutation (d): key id, issuer id, key path and key body never reach the plan.
        r = self.run_script("--dry-run")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_no_secret(r)

    def test_dry_run_still_applies_the_guards(self):
        (self.repo / "f.txt").write_text("edited")
        self.assertNotEqual(self.run_script("--dry-run").returncode, 0)

    def test_dry_run_still_applies_the_key_checks(self):
        self.key.chmod(0o644)
        self.assertNotEqual(self.run_script("--dry-run").returncode, 0)
        self.key.chmod(0o600)
        bad = self.keys / "AuthKey.p8"
        bad.write_text(KEY_BODY)
        bad.chmod(0o600)
        self.assertNotEqual(self.run_script("--dry-run", env={"ASC_KEY_PATH": str(bad)}).returncode, 0)

    # ---- --check

    def check(self, *args, env=None, **kw):
        e = {"NOSTROMO_TESTFLIGHT_MIN_FREE_GB": "1"}
        e.update(env or {})
        return self.run_script("--check", *args, env=e, **kw)

    def lines(self, r, prefix=None):
        out = [l for l in r.stdout.splitlines() if l.strip()]
        return [l for l in out if prefix is None or l.startswith(prefix)]

    def assert_check_clean(self, r):
        self.assertEqual(self.lines(r, "FAIL "), [], r.stdout)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def assert_check_failed(self, r, *needles):
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        fails = self.lines(r, "FAIL ")
        self.assertTrue(any(all(n in l for n in needles) for l in fails), (needles, r.stdout))
        self.assertEqual(self.tool_calls() and [c for c in self.tool_calls() if c[0] == "xcodebuild"], [])
        self.assert_no_secret(r)

    def test_the_archive_is_signed_per_target_and_nothing_uses_an_xcode_account(self):
        r = self.run_script("--no-upload")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        for call in self.tool_calls():
            self.assertNotIn("-allowProvisioningUpdates", call)
        archive = [c for c in self.tool_calls() if c[0] == "xcodebuild" and "archive" in c][0]
        self.assertNotIn("CODE_SIGNING_ALLOWED=NO", archive)
        self.assertIn("CODE_SIGN_STYLE=Manual", archive)
        self.assertIn("CODE_SIGN_IDENTITY=" + SIGNING["NOSTROMO_DIST_IDENTITY"], archive)
        self.assertIn("DEVELOPMENT_TEAM=656WFH973S", archive)
        # each target resolves its own profile through its target name
        self.assertIn("PROVISIONING_PROFILE_SPECIFIER=$(NOSTROMO_PROFILE_FOR_$(TARGET_NAME))", archive)
        self.assertIn("NOSTROMO_PROFILE_FOR_Nostromo=" + SIGNING["NOSTROMO_PROFILE_APP"], archive)
        self.assertIn("NOSTROMO_PROFILE_FOR_NostromoNotificationService=" + SIGNING["NOSTROMO_PROFILE_NSE"], archive)

    def test_the_export_signs_manually_with_the_named_certificate_and_profiles(self):
        r = self.run_script("--no-upload")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        with open(self.out / "ExportOptions.export.plist", "rb") as fh:
            opts = plistlib.load(fh)
        self.assertEqual(opts["signingStyle"], "manual")
        self.assertEqual(opts["signingCertificate"], SIGNING["NOSTROMO_DIST_IDENTITY"])
        self.assertEqual(opts["provisioningProfiles"], {
            "com.hammer.nostromo.ios": SIGNING["NOSTROMO_PROFILE_APP"],
            "com.hammer.nostromo.ios.NotificationService": SIGNING["NOSTROMO_PROFILE_NSE"],
        })

    def test_a_missing_signing_variable_stops_before_any_build(self):
        for name in SIGNING:
            self.log.unlink(missing_ok=True)
            r = self.run_script("--no-upload", env={name: ""})
            self.assertNotEqual(r.returncode, 0, name)
            self.assertIn(name, r.stderr)
            self.assertEqual([c for c in self.tool_calls() if c[0] == "xcodebuild"], [], name)

    def test_check_fails_when_the_certificate_is_not_in_the_keychain(self):
        r = self.check(env={"FAKE_NO_IDENTITY": "1"})
        self.assert_check_failed(r, "code-signing identity")

    def test_check_fails_when_a_profile_is_not_installed(self):
        r = self.check(env={"NOSTROMO_PROFILE_NSE": "Some Other Profile"})
        self.assert_check_failed(r, "NOSTROMO_PROFILE_NSE", "no installed")

    def test_check_fails_when_a_profile_has_expired(self):
        r = self.check(env={"FAKE_PROFILE_EXPIRED": "1"})
        self.assert_check_failed(r, "no installed")

    def test_check_passes_and_prints_only_ok_fail_and_note_lines(self):
        r = self.check()
        self.assert_check_clean(r)
        self.assertGreaterEqual(len(self.lines(r, "OK ")), 6, r.stdout)
        for l in self.lines(r):
            self.assertRegex(l, r"^(OK|FAIL|NOTE) ")
        self.assertLessEqual(len(self.lines(r, "NOTE ")), 1)
        self.assert_no_secret(r)

    def test_check_reports_each_asc_variable_on_its_own_line(self):
        r = self.check()
        oks = self.lines(r, "OK ")
        for name in ("ASC_KEY_ID", "ASC_ISSUER_ID", "ASC_KEY_PATH"):
            self.assertTrue(any(name in l for l in oks), name)
        self.assertFalse(any("ASC_KEY_ID" in l and "ASC_ISSUER_ID" in l for l in oks))

    def test_check_builds_exports_and_uploads_nothing_and_writes_nothing(self):
        self.check()
        self.assertEqual([c for c in self.tool_calls() if c[0] == "xcodebuild"], [])
        self.assertEqual(self.uploads(), [])
        self.assertFalse(self.out.exists())

    def test_check_accepts_itmstransporter_when_altool_cannot_upload(self):
        self.assert_check_clean(self.check(env={"FAKE_ALTOOL_NO_UPLOAD": "1", "FAKE_HAS_TRANSPORTER": "1"}))

    def test_check_fails_with_no_upload_tool(self):
        r = self.check(env={"FAKE_ALTOOL_NO_UPLOAD": "1"})
        self.assert_check_failed(r)
        self.assertTrue(any(re.search(r"altool|iTMSTransporter", l) for l in self.lines(r, "FAIL ")), r.stdout)

    def test_check_fails_and_counts_when_head_is_behind_origin_main(self):
        other = self.tmp / "other"
        git(self.tmp, "clone", str(self.origin), str(other))
        for n in range(2):
            (other / "n.txt").write_text(str(n))
            git(other, "add", "n.txt")
            git(other, "commit", "-m", f"upstream {n}")
        git(other, "push", "origin", "main")
        r = self.check()
        self.assert_check_failed(r, "behind")
        self.assertTrue(any("behind" in l and re.search(r"\b2\b", l) for l in self.lines(r, "FAIL ")), r.stdout)

    def test_check_fails_when_head_is_not_origin_main_unless_allow_branch(self):
        git(self.repo, "checkout", "-b", "feature/x")
        self.commit_file("g.txt", "branch work")
        self.assert_check_failed(self.check(), "origin/main")
        self.assert_check_clean(self.check("--allow-branch"))

    def test_check_lists_tracked_edits_by_name_and_ignores_untracked_files(self):
        (self.repo / "f.txt").write_text("edited")
        (self.repo / "scratch-notes.txt").write_text("untracked")
        r = self.check()
        self.assert_check_failed(r, "f.txt", "git stash")
        self.assertNotIn("scratch-notes.txt", r.stdout)
        self.assertNotRegex(r.stdout, r"checkout --|reset --hard|restore|discard")
        (self.repo / "f.txt").write_text("2")
        self.assert_check_clean(self.check())

    def test_check_fails_for_each_unset_asc_variable_on_its_own_line(self):
        others = {"ASC_KEY_ID": "ASC_ISSUER_ID", "ASC_ISSUER_ID": "ASC_KEY_ID", "ASC_KEY_PATH": "ASC_ISSUER_ID"}
        for name, other in others.items():
            r = self.check(env={name: ""})
            self.assert_check_failed(r, name)
            self.assertTrue(any(other in l for l in self.lines(r, "OK ")), (name, r.stdout))

    def test_check_fails_for_a_missing_key_file(self):
        self.key.unlink()
        self.assert_check_failed(self.check())

    def test_check_fails_for_a_key_with_loose_permissions(self):
        self.key.chmod(0o644)
        self.assert_check_failed(self.check(), "chmod 600")

    def test_check_accepts_a_read_only_key(self):
        self.key.chmod(stat.S_IRUSR)
        self.assert_check_clean(self.check())

    def test_check_fails_for_a_key_not_named_as_apple_names_it(self):
        bad = self.keys / "AuthKey.p8"
        bad.write_text(KEY_BODY)
        bad.chmod(0o600)
        r = self.check(env={"ASC_KEY_PATH": str(bad)})
        self.assert_check_failed(r, "rename the key file to the name Apple gave it")
        self.assertNotIn(str(bad), r.stdout + r.stderr)

    def test_check_fails_when_free_disk_is_under_the_floor(self):
        r = self.check(env={"NOSTROMO_TESTFLIGHT_MIN_FREE_GB": "999999999"})
        self.assert_check_failed(r)
        self.assertTrue(any(re.search(r"(?i)disk|free|space", l) for l in self.lines(r, "FAIL ")), r.stdout)

    def test_check_never_needs_a_note_to_pass(self):
        # The Xcode account cannot be told offline: at most a NOTE, never a FAIL and never an exit code.
        r = self.check()
        self.assertEqual(r.returncode, 0)
        self.assertEqual([l for l in self.lines(r, "FAIL ")], [])

    def test_check_keeps_secrets_out_of_every_failure_mode(self):
        modes = ({"ASC_KEY_ID": ""}, {"ASC_ISSUER_ID": ""}, {"ASC_KEY_PATH": ""}, {"FAKE_ALTOOL_NO_UPLOAD": "1"},
                 {"NOSTROMO_TESTFLIGHT_MIN_FREE_GB": "999999999"}, {"BASHOPTS": "xtrace", "SHELLOPTS": "xtrace"})
        for extra in modes:
            self.assert_no_secret(self.check(env=extra), extra)
        self.key.chmod(0o644)
        self.assert_no_secret(self.check(), "loose")
        self.key.unlink()
        self.assert_no_secret(self.check(), "missing")

    # ---- --since-last

    def write_record(self, sha, **over):
        self.record.parent.mkdir(parents=True, exist_ok=True)
        data = {"commit": sha, "build": "3", "version": "0.1", "time": "2026-01-01T00:00:00Z", **over}
        self.record.write_text(json.dumps(data))

    def test_since_last_counts_only_commits_that_touch_ios_or_shared(self):
        self.write_record(self.head())
        self.commit_file("iOS/x/a.swift", "ios change one")
        self.commit_file("docs/z.md", "docs only change")
        self.commit_file("Shared/y/b.swift", "shared change two")
        self.commit_file("iOS/x/c.swift", "ios change three")
        self.commit_file("iOS/x/d.swift", "ios change four")
        git(self.repo, "push", "origin", "main")
        r = self.run_script("--since-last")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertRegex(r.stdout, r"\b4\b")
        for subject in ("ios change one", "shared change two", "ios change three", "ios change four"):
            self.assertIn(subject, r.stdout)
        self.assertNotIn("docs only change", r.stdout)
        self.assertEqual(self.tool_calls(), [])
        self.assert_no_secret(r)

    def test_since_last_lists_at_most_ten_subjects(self):
        self.write_record(self.head())
        for n in range(12):
            self.commit_file(f"iOS/x/f{n}.swift", f"ios-change-{n:02d}")
        git(self.repo, "push", "origin", "main")
        r = self.run_script("--since-last")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertRegex(r.stdout, r"\b12\b")
        self.assertEqual(len(re.findall(r"ios-change-\d\d", r.stdout)), 10)

    def test_since_last_with_nothing_new_to_ship_exits_zero(self):
        self.write_record(self.head())
        self.commit_file("docs/z.md", "docs only change")
        git(self.repo, "push", "origin", "main")
        r = self.run_script("--since-last")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("docs only change", r.stdout)

    def test_since_last_without_a_record_says_so_and_exits_zero(self):
        r = self.run_script("--since-last")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("no upload recorded", r.stdout)
        self.assertEqual(self.tool_calls(), [])

    def test_since_last_exits_zero_for_a_record_it_cannot_use(self):
        self.write_record("0" * 40)
        self.assertEqual(self.run_script("--since-last").returncode, 0)
        self.record.write_text("not json")
        self.assertEqual(self.run_script("--since-last").returncode, 0)

    def test_since_last_needs_no_network(self):
        self.write_record(self.head())
        self.commit_file("iOS/x/a.swift", "ios change one")
        git(self.repo, "push", "origin", "main")
        git(self.repo, "remote", "set-url", "origin", str(self.tmp / "gone.git"))
        r = self.run_script("--since-last")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ios change one", r.stdout)

    def test_since_last_changes_nothing_on_disk(self):
        self.write_record(self.head())
        before = self.record.read_text()
        self.run_script("--since-last")
        self.assertEqual(self.record.read_text(), before)
        self.assertFalse(self.out.exists())

    # ---- the plan's other contract points, as files

    def test_the_script_never_turns_tracing_on_or_cats_a_key(self):
        text = SCRIPT.read_text()
        code = "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))
        self.assertIn("set +x", code)
        self.assertNotIn("set -x", text.replace("set +x", ""))
        self.assertNotIn("set -o xtrace", text)
        self.assertIn("altool", code)
        for forbidden in ("cat ", "notarytool", "echo \"$ASC", "printf '%s' \"$ASC"):
            self.assertNotIn(forbidden, code)


if __name__ == "__main__":
    unittest.main()
