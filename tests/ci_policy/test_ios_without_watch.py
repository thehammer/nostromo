"""scripts/ios_without_watch.py and the watch-app parts of scripts/ios_archive_check.py.

The committed iOS project is only ever read: every edit happens on a copy in a temp directory.
Standard library and git only. Run with:
    python3 -m unittest discover -s tests/ci_policy -p 'test_ios_without_watch.py' -v
"""

import os
import plistlib
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from pbxproj_fixtures import (COMMITTED_PBXPROJ, PBXPROJ_PATH, ROOT, WATCH_DEPENDENCY, WATCH_EMBED_PHASE,
                              add_widgets_target, list_ids, target_blocks)

SCRIPT = ROOT / "scripts" / "ios_without_watch.py"
CHECK = ROOT / "scripts" / "ios_archive_check.py"


def run_py(script, *args):
    return subprocess.run([sys.executable, "-I", str(script), *map(str, args)], capture_output=True, text=True)


def git(cwd, *args):
    env = dict(os.environ, GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.com",
               GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.com")
    return subprocess.run(["git", *args], cwd=cwd, env=env, check=True, capture_output=True, text=True).stdout


class TempDirCase(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.original = COMMITTED_PBXPROJ.read_text()

    def project(self, text):
        f = self.tmp / "project.pbxproj"
        f.write_text(text)
        return f


class StripTests(TempDirCase):
    def assert_only_the_watch_left_the_app(self, before, after):
        old, new = target_blocks(before), target_blocks(after)
        self.assertEqual(set(new), set(old), "no target is added or removed")
        for key, gone in (("buildPhases", WATCH_EMBED_PHASE), ("dependencies", WATCH_DEPENDENCY)):
            self.assertIn(gone, list_ids(old["Nostromo"], key))
            self.assertEqual(list_ids(new["Nostromo"], key), [i for i in list_ids(old["Nostromo"], key) if i != gone])
        for name in old:
            if name != "Nostromo":
                self.assertEqual(new[name], old[name], name)
        for opening, closing in ("{}", "()"):
            self.assertEqual(after.count(opening), after.count(closing), "the project is still well formed")

    def test_the_app_no_longer_depends_on_or_embeds_the_watch_app(self):
        f = self.project(self.original)
        r = run_py(SCRIPT, "strip", f)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_only_the_watch_left_the_app(self.original, f.read_text())

    def test_the_committed_project_is_not_touched(self):
        r = run_py(SCRIPT, "strip", self.project(self.original))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(COMMITTED_PBXPROJ.read_text(), self.original)

    def test_a_widgets_extension_embedded_in_the_watch_app_does_not_get_in_the_way(self):
        before = add_widgets_target(self.original)
        f = self.project(before)
        r = run_py(SCRIPT, "strip", f)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_only_the_watch_left_the_app(before, f.read_text())

    def assert_refused_and_untouched(self, text):
        f = self.project(text)
        r = run_py(SCRIPT, "strip", f)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("ios_without_watch:", r.stderr)
        self.assertEqual(f.read_text(), text)

    def without_line(self, line):
        self.assertIn(line, self.original, "fixture out of date")
        return self.original.replace(line, "", 1)

    def test_it_refuses_a_project_that_is_already_stripped(self):
        f = self.project(self.original)
        self.assertEqual(run_py(SCRIPT, "strip", f).returncode, 0)
        self.assert_refused_and_untouched(f.read_text())

    def test_it_refuses_a_project_with_no_watch_app(self):
        self.assert_refused_and_untouched(self.original.replace("NostromoWatch", "OtherApp"))

    def test_it_refuses_a_dependency_with_no_embed_phase(self):
        self.assert_refused_and_untouched(
            self.without_line("\t\t\t\t%s /* Embed Watch Content */,\n" % WATCH_EMBED_PHASE))

    def test_it_refuses_an_embed_phase_with_no_dependency(self):
        self.assert_refused_and_untouched(
            self.without_line("\t\t\t\t%s /* PBXTargetDependency */,\n" % WATCH_DEPENDENCY))

    def test_it_refuses_an_embed_phase_that_also_embeds_something_else(self):
        line = "\t\t\t\tWA0000000000000000000009 /* NostromoWatch.app in Embed Watch Content */,\n"
        self.assertIn(line, self.original, "fixture out of date")
        self.assert_refused_and_untouched(self.original.replace(
            line, line + "\t\t\t\tBP1600000000000000000006 /* NostromoNotificationService.appex */,\n", 1))


class StageTests(TempDirCase):
    def setUp(self):
        super().setUp()
        self.repo = self.tmp / "repo"
        (self.repo / PBXPROJ_PATH).parent.mkdir(parents=True)
        git(self.tmp, "init", "-b", "main", str(self.repo))
        (self.repo / PBXPROJ_PATH).write_text(self.original)
        (self.repo / "tracked.txt").write_text("committed")
        self.commit()
        self.dest = self.tmp / "staged"

    def commit(self):
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-m", "c")

    def status(self):
        return git(self.repo, "status", "--porcelain")

    def test_it_stages_head_without_the_watch_app_and_leaves_the_repo_alone(self):
        r = run_py(SCRIPT, "stage", self.repo, self.dest)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((self.dest / "tracked.txt").read_text(), "committed")
        app = target_blocks((self.dest / PBXPROJ_PATH).read_text())["Nostromo"]
        self.assertNotIn(WATCH_EMBED_PHASE, list_ids(app, "buildPhases"))
        self.assertNotIn(WATCH_DEPENDENCY, list_ids(app, "dependencies"))
        self.assertEqual((self.repo / PBXPROJ_PATH).read_text(), self.original)
        self.assertEqual(self.status(), "")

    def test_it_stages_committed_content_only(self):
        (self.repo / "tracked.txt").write_text("uncommitted edit")
        (self.repo / "untracked.txt").write_text("untracked")
        before = self.status()
        r = run_py(SCRIPT, "stage", self.repo, self.dest)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((self.dest / "tracked.txt").read_text(), "committed")
        self.assertFalse((self.dest / "untracked.txt").exists())
        self.assertEqual(self.status(), before)

    def assert_failed_with_a_message(self, r):
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertIn("ios_without_watch:", r.stderr)

    def test_it_refuses_a_destination_that_exists(self):
        self.dest.mkdir()
        (self.dest / "keep").write_text("mine")
        self.assert_failed_with_a_message(run_py(SCRIPT, "stage", self.repo, self.dest))
        self.assertEqual([p.name for p in self.dest.iterdir()], ["keep"])

    def test_it_fails_for_something_that_is_not_a_git_repo(self):
        plain = self.tmp / "plain"
        plain.mkdir()
        self.assert_failed_with_a_message(run_py(SCRIPT, "stage", plain, self.dest))

    def test_it_fails_when_the_committed_project_has_no_watch_app_to_remove(self):
        (self.repo / PBXPROJ_PATH).write_text(self.original.replace("NostromoWatch", "OtherApp"))
        self.commit()
        self.assert_failed_with_a_message(run_py(SCRIPT, "stage", self.repo, self.dest))


class ArchiveCheckWatchTests(TempDirCase):
    def archive(self, watch):
        archive = self.tmp / "N.xcarchive"
        app = archive / "Products" / "Applications" / "Nostromo.app"
        for bundle in (app, app / "PlugIns" / "NostromoNotificationService.appex"):
            bundle.mkdir(parents=True)
            with open(bundle / "Info.plist", "wb") as fh:
                plistlib.dump({"CFBundleShortVersionString": "0.1", "CFBundleVersion": "3",
                               "ITSAppUsesNonExemptEncryption": False}, fh)
            (bundle / "PrivacyInfo.xcprivacy").write_text("x")
        if watch:
            (app / "Watch" / "NostromoWatch.app").mkdir(parents=True)
        return archive

    def test_no_watch_rejects_an_archive_that_holds_the_watch_app(self):
        r = run_py(CHECK, "archive", self.archive(watch=True), "--no-watch")
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertRegex(r.stderr, r"(?i)watch app")

    def test_no_watch_accepts_an_archive_without_the_watch_app(self):
        r = run_py(CHECK, "archive", self.archive(watch=False), "--no-watch", "--build", "3")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_without_the_flag_an_archive_may_hold_the_watch_app(self):
        r = run_py(CHECK, "archive", self.archive(watch=True))
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_export_options_name_the_watch_profiles_by_bundle_id(self):
        ids = ("com.hammer.nostromo.ios", "com.hammer.nostromo.ios.NotificationService",
               "com.hammer.nostromo.ios.watchkitapp", "com.hammer.nostromo.ios.watchkitapp.widgets")
        names = ("app profile", "nse profile", "watch profile", "widgets profile")
        for count in (3, 4):
            with self.subTest(profiles=count):
                out = self.tmp / f"out{count}.plist"
                r = run_py(CHECK, "export-options", ROOT / "scripts" / "ExportOptions.plist", out, "export", "cert",
                           *names[:count])
                self.assertEqual(r.returncode, 0, r.stderr)
                with open(out, "rb") as fh:
                    self.assertEqual(plistlib.load(fh)["provisioningProfiles"], dict(zip(ids[:count], names[:count])))


if __name__ == "__main__":
    unittest.main()
