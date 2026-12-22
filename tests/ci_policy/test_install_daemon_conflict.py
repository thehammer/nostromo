"""`make install-daemon` refuses to run while the bundled (Homebrew/App) daemon's agent is loaded (distribution B10).

Static: the check precedes every `cp` in the recipe. Behavioural (macOS): with a fake `launchctl` that reports
the bundled label loaded, the recipe exits non-zero with the message and creates nothing under HOME.

Run with:  python3 -m unittest discover -s tests/ci_policy -p 'test_install_daemon_conflict.py' -v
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


class Static(unittest.TestCase):
    def test_the_bundled_label_is_checked_before_any_copy_or_mkdir(self):
        recipe = darwin_recipe()
        check = recipe.index('launchctl print "gui/$$(id -u)/dev.nostromo.nostromd.app"')
        for token in (" cp ", "mkdir", " mv ", "codesign", "sed \\"):
            self.assertIn(token, recipe)
            self.assertLess(check, recipe.index(token), f"the conflict check must precede `{token.strip()}`")

    def test_the_check_exits_non_zero_with_the_message(self):
        recipe = darwin_recipe()
        self.assertIn(MESSAGE, recipe)
        self.assertRegex(recipe, r"echo \"The Homebrew/App[^\n]*>&2; exit 1")


@unittest.skipUnless(sys.platform == "darwin", "the darwin install-daemon recipe")
class Behaviour(unittest.TestCase):
    def test_a_loaded_bundled_agent_stops_the_install_and_replaces_nothing(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        home = Path(tmp.name) / "home"
        bindir = Path(tmp.name) / "bin"
        home.mkdir()
        bindir.mkdir()
        fake = bindir / "launchctl"
        fake.write_text('#!/bin/sh\ncase "$*" in *nostromd.app*) exit 0;; esac\nexit 1\n')
        fake.chmod(fake.stat().st_mode | stat.S_IXUSR)
        env = dict(os.environ, HOME=str(home), PATH=f"{bindir}:{os.environ['PATH']}")
        # `-o daemon`: do not build. The check is the first recipe line, so nothing else runs.
        r = subprocess.run(["make", "-o", "daemon", "install-daemon"], cwd=REPO, env=env,
                           capture_output=True, text=True)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(MESSAGE, r.stderr)
        self.assertEqual(list(home.rglob("*")), [], "nothing may be created or replaced under HOME")


if __name__ == "__main__":
    unittest.main()
