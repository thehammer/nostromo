"""`make install-daemon` moves the launch agent from the pre-rename label to `dev.nostromo.nostromd`.

macOS-only (the recipe is the darwin one; registered in tests/python_platforms.py MACOS_ONLY).
"""
import os
import re
import subprocess
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
LEGACY = "com.hammer.nostromd"
NEW = "dev.nostromo.nostromd"


def dry_run(target):
    r = subprocess.run(
        ["make", "-n", "-C", REPO, "NOSTROMO_TARGET_DIR=target", target],
        capture_output=True, text=True,
    )
    assert r.returncode == 0, r.stderr
    return r.stdout


class LaunchAgentMigrationTests(unittest.TestCase):
    def test_install_daemon_boots_out_and_removes_the_legacy_agent_then_installs_the_new_one(self):
        out = dry_run("install-daemon")
        self.assertRegex(out, rf'launchctl bootout "gui/\$\(id -u\)/{re.escape(LEGACY)}"')
        self.assertIn(f'rm -f "{os.path.expanduser("~")}/Library/LaunchAgents/{LEGACY}.plist"', out)
        self.assertIn(f"dist/launchd/{NEW}.plist", out)
        self.assertRegex(out, rf'launchctl bootstrap "gui/\$\(id -u\)" ".*/{re.escape(NEW)}\.plist"')
        self.assertLess(out.index(f"launchctl bootout \"gui/$(id -u)/{LEGACY}\""),
                        out.index("launchctl bootstrap"))

    def test_the_legacy_label_appears_in_install_daemon_only_inside_the_migration_step(self):
        out = dry_run("install-daemon")
        start = out.index("# Migration:")
        last = f'rm -f "{os.path.expanduser("~")}/Library/LaunchAgents/{LEGACY}.plist"'
        end = out.index(last) + len(last)
        for m in re.finditer(re.escape(LEGACY), out):
            self.assertTrue(start <= m.start() <= end, f"legacy label outside the migration step at {m.start()}")

    def test_uninstall_daemon_removes_both_agents(self):
        out = dry_run("uninstall-daemon")
        for label in (LEGACY, NEW):
            self.assertIn(f'launchctl bootout "gui/$(id -u)/{label}"', out)
            self.assertIn(f"/Library/LaunchAgents/{label}.plist", out)

    def test_the_plist_carries_the_new_label(self):
        text = open(os.path.join(REPO, "dist/launchd", f"{NEW}.plist")).read()
        self.assertIn(f"<string>{NEW}</string>", text)
        self.assertNotIn(LEGACY, text)


if __name__ == "__main__":
    unittest.main()
