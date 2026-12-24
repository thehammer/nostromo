"""DM4-3 and the gitignore check: the rendered Homebrew cask, the zap list, and the ignored release output.

Run with:  python3 -m unittest discover -s tests/mac_release -v
"""
import os
import re
import shutil
import sys
import tempfile
import unittest

from _helpers import DOC, REPO, RENDER, clean_env, git, read, run, zap_lines

SHA = "ab" * 32
FIELDS = ("--version", "1.2.3", "--sha256", SHA, "--repo", "octo/nostromo")


def render(out, version="1.2.3", sha=SHA, repo="octo/nostromo"):
    return run([sys.executable, "-I", RENDER, "--version", version, "--sha256", sha, "--repo", repo, "--out", out],
               clean_env(os.path.dirname(out)))


class CaskTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.out = os.path.join(cls.tmp.name, "out", "nostromo.rb")
        r = render(cls.out)
        assert r.returncode == 0, r.stderr
        cls.cask = read(cls.out)

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def test_version_sha_and_url(self):
        self.assertRegex(self.cask, r'(?m)^\s*version "1\.2\.3"$')
        self.assertRegex(self.cask, r'(?m)^\s*sha256 "%s"$' % SHA)
        self.assertIn('url "https://github.com/octo/nostromo/releases/download/v#{version}/Nostromo-#{version}.zip"',
                      self.cask)

    def test_no_placeholder_is_left(self):
        self.assertEqual(re.findall(r"@[A-Z_]+@", self.cask), [])

    def test_uninstall_stops_the_launch_agent_whose_label_the_plist_declares(self):
        plist = read(os.path.join(REPO, "macOS", "LaunchAgents", "dev.nostromo.nostromd.app.plist"))
        label = re.search(r"<key>Label</key>\s*<string>([^<]+)</string>", plist).group(1)
        self.assertRegex(self.cask, r'uninstall\s+launchctl:\s*"%s"' % re.escape(label))

    def test_uninstall_quits_the_app_by_its_bundle_id(self):
        self.assertRegex(self.cask, r'quit:\s*"dev\.nostromo\.mac"')

    def test_minimum_macos_matches_the_xcode_deployment_target(self):
        pbx = read(os.path.join(REPO, "macOS", "Nostromo.xcodeproj", "project.pbxproj"))
        targets = set(re.findall(r"(?<!IPHONEOS_)MACOSX_DEPLOYMENT_TARGET = ([0-9.]+);", pbx))
        self.assertEqual(targets, {"14.0"})
        self.assertIn('depends_on macos: ">= :sonoma"', self.cask)  # macOS 14 is Sonoma

    def test_the_cask_is_valid_ruby(self):
        ruby = shutil.which("ruby")
        if ruby:
            r = run([ruby, "-c", self.out], clean_env(self.tmp.name))
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            return
        # No ruby on PATH: a structural check instead.
        code = "\n".join(ln for ln in self.cask.splitlines() if not ln.strip().startswith("#"))
        # heredoc bodies (<<~EOS ... EOS) are text, not code
        code = re.sub(r"<<~(\w+)\n.*?\n\s*\1\n", "\n", code, flags=re.S)
        opens = len(re.findall(r"\bdo\s*$", code, flags=re.M))
        ends = len(re.findall(r"^\s*end\s*$", code, flags=re.M))
        self.assertEqual(opens, ends)
        self.assertEqual(code.count("["), code.count("]"))
        for stanza in ('cask "nostromo" do', "version ", "sha256 ", "url ", "app ", "uninstall ", "zap "):
            self.assertIn(stanza, code)

    def test_zap_trashes_every_path_in_the_zap_list(self):
        paths = zap_lines()
        self.assertTrue(paths)
        block = re.search(r"zap trash: \[(.*?)\n\s*\]", self.cask, flags=re.S).group(1)
        trashed = re.findall(r'"([^"]+)"', block)
        for p in paths:
            self.assertIn(p, trashed)
        self.assertEqual(sorted(trashed), sorted(paths))

    def test_the_docs_list_every_zap_path_and_cite_the_list(self):
        doc = read(DOC)
        self.assertIn("dist/homebrew/zap-paths.txt", doc)
        for p in zap_lines():
            self.assertIn("`%s`" % p, doc, "docs/release-mac.md does not list %s" % p)


class RenderErrorTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.out = os.path.join(self.tmp.name, "nostromo.rb")

    def assert_rejected(self, **kw):
        r = render(self.out, **kw)
        self.assertNotEqual(r.returncode, 0, "accepted %r" % kw)
        self.assertFalse(os.path.exists(self.out), "a rejected render must not leave a cask")

    def test_bad_sha_is_rejected(self):
        for bad in ("abc", "g" * 64, "AB" * 32, SHA + "0", ""):
            self.assert_rejected(sha=bad)

    def test_bad_version_is_rejected(self):
        for bad in ("1.2", "v1.2.3", "1.2.3-rc1", "banana", ""):
            self.assert_rejected(version=bad)

    def test_bad_repo_is_rejected(self):
        for bad in ("justowner", "a/b/c", "has space/repo", "owner/rep\"o", ""):
            self.assert_rejected(repo=bad)


class GitignoreTests(unittest.TestCase):
    def test_release_output_is_git_ignored(self):
        e = clean_env(tempfile.gettempdir())
        for path in ("dist/homebrew/out/nostromo.rb", "dist/homebrew/out/Nostromo-1.2.3.zip", "Nostromo-1.2.3.zip"):
            r = run(["git", "check-ignore", "-q", path], e, cwd=REPO)
            self.assertEqual(r.returncode, 0, "%s is not ignored" % path)

    def test_the_template_and_zap_list_are_not_ignored(self):
        e = clean_env(tempfile.gettempdir())
        for path in ("dist/homebrew/nostromo.rb.template", "dist/homebrew/zap-paths.txt"):
            r = run(["git", "check-ignore", "-q", path], e, cwd=REPO)
            self.assertEqual(r.returncode, 1, "%s must be tracked, not ignored" % path)


class ZapCoversWhatTheCodeWritesTests(unittest.TestCase):
    """Each home path the code writes, with the source that writes it (the zap list is useless if it drifts)."""

    # (zap path, source file, text that source must still contain)
    SOURCES = [
        ("~/.nostromo", "src/config.rs", '".nostromo"'),
        ("~/.config/nostromo", "src/config.rs", ".config/nostromo"),
        ("~/.cache/nostromo", "src/config.rs", ".cache/nostromo"),
        ("~/.cache/nostromd", "src/bin/nostromd.rs", '.join(".cache")\n        .join("nostromd")\n        .join("log")'),
        ("~/.nostromo-spaces", "src/conversations/mod.rs", 'SPACES_DIR_NAME: &str = ".nostromo-spaces"'),
        ("~/Library/Application Support/nostromo", "macOS/Nostromo/Setup/FirstRunWindow.swift", "PublicDefaultConfig.configURL"),
        ("~/Library/Application Support/Nostromo", "macOS/Nostromo/Data/TranscriptDiagnostics.swift", "NostromoHome.applicationSupportDirectory"),
        ("~/Library/Preferences/dev.nostromo.mac.plist", "macOS/Nostromo.xcodeproj/project.pbxproj", "dev.nostromo.mac"),
        ("~/Library/WebKit/dev.nostromo.mac", "macOS/Nostromo/UI/ReviewPane/BrowserProfile.swift", "WKWebsiteDataStore(forIdentifier: workIdentifier)"),
    ]
    # Written but intentionally NOT zapped: ~/.claude/activity.jsonl, appended by the bundled nostromo-activity-hook.
    # It lives in Claude Code's own folder, so the cask leaves it (docs/release-mac.md says so).

    def test_zap_list_covers_every_path_the_code_writes(self):
        listed = zap_lines()
        for zap, source, needle in self.SOURCES:
            self.assertIn(zap, listed, "zap-paths.txt is missing %s (written by %s)" % (zap, source))
            self.assertIn(needle, read(os.path.join(REPO, source)),
                          "%s no longer mentions %r: update this table and zap-paths.txt" % (source, needle))

    def test_zap_list_stays_under_the_home_directory(self):
        for p in zap_lines():
            self.assertTrue(p.startswith("~/"), p)
            self.assertNotIn("..", p)
            self.assertNotEqual(p.rstrip("/"), "~")


if __name__ == "__main__":
    unittest.main()
