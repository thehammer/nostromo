"""`make install-daemon` refuses to run while the bundled (Homebrew/App) daemon's agent is loaded (distribution B10).

Static: the check precedes every `cp` in the recipe. Behavioural (macOS): with a fake `launchctl` that reports
the bundled label loaded, the recipe exits non-zero with the message and creates nothing under HOME.

Run with:  python3 -m unittest discover -s tests/restart_guard -p 'test_install_daemon_conflict.py' -v
"""
import os
import re
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
MAKEFILE = (REPO / "Makefile").read_text()
MESSAGE = ("The Homebrew/App Nostromo daemon is running; uninstall it (Nostromo \u25b8 Uninstall Nostromo\u2026) "
           "before installing from source.")
REGISTERED_MESSAGE = "The Homebrew/App Nostromo daemon is installed and registered"
STALE_NOTE = "ignoring a stale launchd registration record"
LISTED = 'case "$1" in print-disabled) echo \'\t"dev.nostromo.nostromd.app" => %s\'; exit 0;; esac; exit 1'


def darwin_recipe():
    m = re.search(r"^else\ninstall-daemon: daemon\n(.*?)^uninstall-daemon:", MAKEFILE, re.M | re.S)
    assert m, "darwin install-daemon recipe not found"
    return m.group(1)


SCRIPT = REPO / "scripts" / "check-bundled-agent.sh"


class Static(unittest.TestCase):
    def test_the_bundled_agent_check_runs_before_any_copy_or_mkdir(self):
        recipe = darwin_recipe()
        check = recipe.index("scripts/check-bundled-agent.sh")
        for token in (" cp ", "mkdir", " mv ", "codesign", "sed \\"):
            self.assertIn(token, recipe)
            self.assertLess(check, recipe.index(token), f"the conflict check must precede `{token.strip()}`")

    def test_the_check_script_looks_for_a_loaded_and_a_registered_agent_and_exits_non_zero_with_the_message(self):
        text = SCRIPT.read_text()
        self.assertIn('launchctl print "$domain/$label"', text)
        self.assertIn('launchctl print-disabled "$domain"', text)
        self.assertIn("label=dev.nostromo.nostromd.app", text)
        self.assertIn(MESSAGE, text)
        self.assertRegex(text, r"echo \"The Homebrew/App[^\n]*>&2\n  exit 1")


@unittest.skipUnless(sys.platform == "darwin", "the darwin install-daemon recipe")
class Behaviour(unittest.TestCase):
    def run_install(self, launchctl_body, app_installed=False):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        home = Path(tmp.name) / "home"
        bindir = Path(tmp.name) / "bin"
        home.mkdir()
        bindir.mkdir()
        fake = bindir / "launchctl"
        fake.write_text(f"#!/bin/sh\n{launchctl_body}\n")
        fake.chmod(fake.stat().st_mode | stat.S_IXUSR)
        apps = Path(tmp.name) / "Applications"
        apps.mkdir()
        if app_installed:
            agents = apps / "Nostromo.app" / "Contents" / "Library" / "LaunchAgents"
            agents.mkdir(parents=True)
            (agents / "dev.nostromo.nostromd.app.plist").write_text("<plist/>")
        env = dict(os.environ, HOME=str(home), PATH=f"{bindir}:{os.environ['PATH']}",
                   NOSTROMO_APPLICATIONS_DIR=str(apps))
        # `-o daemon`: do not build. The check is the first recipe line, so nothing else runs.
        r = subprocess.run(["make", "-o", "daemon", "install-daemon"], cwd=REPO, env=env,
                           capture_output=True, text=True)
        return r, home

    def assert_stopped(self, launchctl_body, message, app_installed=False):
        r, home = self.run_install(launchctl_body, app_installed)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(message, r.stderr)
        self.assertEqual(list(home.rglob("*")), [], "nothing may be created or replaced under HOME")

    def test_a_loaded_bundled_agent_stops_the_install_and_replaces_nothing(self):
        self.assert_stopped('case "$*" in *nostromd.app*) exit 0;; esac; exit 1', MESSAGE)

    def test_a_loaded_bundled_agent_stops_the_install_even_with_no_app_present(self):
        self.assert_stopped('case "$*" in *nostromd.app*) exit 0;; esac; exit 1', MESSAGE, app_installed=False)

    def test_a_registered_but_not_yet_loaded_agent_with_the_app_installed_stops_the_install(self):
        # An agent awaiting approval is not loaded (`print` fails) but is listed as disabled.
        for state in ("disabled", "enabled"):
            with self.subTest(state=state):
                self.assert_stopped(LISTED % state, REGISTERED_MESSAGE, app_installed=True)

    def test_the_registered_but_not_running_refusal_does_not_say_the_daemon_is_running(self):
        r, _ = self.run_install(LISTED % "disabled", app_installed=True)
        self.assertNotIn("is running", r.stderr)

    def test_a_leftover_record_with_no_app_installed_does_not_stop_the_install(self):
        # launchd keeps the record after an uninstall; it must not refuse forever.
        for state in ("disabled", "enabled"):
            with self.subTest(state=state):
                r = subprocess.run(["bash", str(SCRIPT)], cwd=REPO, capture_output=True, text=True,
                                   env=self.fake_env(LISTED % state))
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertIn(STALE_NOTE, r.stderr)

    def fake_env(self, launchctl_body):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        bindir = Path(tmp.name) / "bin"
        apps = Path(tmp.name) / "Applications"
        bindir.mkdir()
        apps.mkdir()
        fake = bindir / "launchctl"
        fake.write_text(f"#!/bin/sh\n{launchctl_body}\n")
        fake.chmod(fake.stat().st_mode | stat.S_IXUSR)
        return dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}", NOSTROMO_APPLICATIONS_DIR=str(apps))


if __name__ == "__main__":
    unittest.main()
