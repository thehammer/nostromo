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
    def run_install(self, launchctl_body):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        home = Path(tmp.name) / "home"
        bindir = Path(tmp.name) / "bin"
        home.mkdir()
        bindir.mkdir()
        fake = bindir / "launchctl"
        fake.write_text(f"#!/bin/sh\n{launchctl_body}\n")
        fake.chmod(fake.stat().st_mode | stat.S_IXUSR)
        env = dict(os.environ, HOME=str(home), PATH=f"{bindir}:{os.environ['PATH']}")
        # `-o daemon`: do not build. The check is the first recipe line, so nothing else runs.
        r = subprocess.run(["make", "-o", "daemon", "install-daemon"], cwd=REPO, env=env,
                           capture_output=True, text=True)
        return r, home

    def assert_stopped(self, launchctl_body):
        r, home = self.run_install(launchctl_body)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(MESSAGE, r.stderr)
        self.assertEqual(list(home.rglob("*")), [], "nothing may be created or replaced under HOME")

    def test_a_loaded_bundled_agent_stops_the_install_and_replaces_nothing(self):
        self.assert_stopped('case "$*" in *nostromd.app*) exit 0;; esac; exit 1')

    def test_a_registered_but_not_yet_loaded_bundled_agent_also_stops_the_install(self):
        # An agent awaiting approval is not loaded (`print` fails) but is listed as disabled.
        self.assert_stopped('case "$1" in print-disabled) echo \'\t"dev.nostromo.nostromd.app" => disabled\'; exit 0;; esac; exit 1')


if __name__ == "__main__":
    unittest.main()
