"""The from-source install path is untouched by the bundled-daemon work (distribution M2, DM2-6).

`make install-daemon`, `make mac-install` and what it builds (`mac-release`) must read exactly as they did
before the app started bundling the daemon: the bundling is opt-in (NOSTROMO_BUNDLE_DAEMON=1 in the Xcode
build phase) and adds no step to these recipes. The recipes are compared as text against fixtures captured
from the base commit, not by running `make -n`, which evaluates `$(shell ...)` on the machine running the test.

Run with:
    python3 -m unittest discover -s tests/ci_policy -p 'test_from_source_install_unchanged.py' -v
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = Path(__file__).resolve().parent / "fixtures" / "makefile_recipes"


def recipes(makefile_text, target):
    """Every definition of `target`: its header line and the recipe lines under it, joined by newlines."""
    lines = makefile_text.splitlines()
    found, i = [], 0
    while i < len(lines):
        if re.match(rf"^{re.escape(target)}:", lines[i]):
            block = [lines[i]]
            i += 1
            while i < len(lines) and (
                lines[i].startswith("\t")
                or (lines[i].strip() == "" and i + 1 < len(lines) and lines[i + 1].startswith("\t"))
            ):
                block.append(lines[i])
                i += 1
            found.append("\n".join(block))
        else:
            i += 1
    return found


class FromSourceInstallUnchanged(unittest.TestCase):
    def check(self, target):
        expected = (FIXTURES / f"{target}.txt").read_text().rstrip("\n").split("\n---\n")
        actual = recipes((ROOT / "Makefile").read_text(), target)
        self.assertEqual(actual, expected, f"the `{target}` recipe changed; the from-source install must not")

    def test_install_daemon_is_unchanged(self):
        self.check("install-daemon")

    def test_mac_install_is_unchanged(self):
        self.check("mac-install")

    def test_mac_release_is_unchanged(self):
        self.check("mac-release")

    def test_the_extractor_bites(self):
        # Vacuity guard: an edited recipe must not compare equal.
        text = (ROOT / "Makefile").read_text().replace("@scripts/doctor-preflight.sh", "@scripts/doctor-preflight.sh --x")
        self.assertNotEqual(recipes(text, "doctor"), recipes((ROOT / "Makefile").read_text(), "doctor"))

    def test_the_bundle_phase_does_nothing_without_the_opt_in(self):
        import os
        import subprocess

        env = {k: v for k, v in os.environ.items() if not k.startswith(("NOSTROMO_", "SRCROOT", "TARGET_BUILD_DIR"))}
        for value in (None, "0", ""):
            e = dict(env)
            if value is not None:
                e["NOSTROMO_BUNDLE_DAEMON"] = value
            done = subprocess.run(["bash", str(ROOT / "macOS/scripts/bundle-daemon.sh")], env=e, capture_output=True, text=True)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertIn("skipped", done.stdout)


if __name__ == "__main__":
    unittest.main()
