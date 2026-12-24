"""scripts/release/check-signing-stability.sh: fails when two builds differ in designated requirement.

Fixtures are ad hoc signed bundles; signing a helper with a different identifier changes its code
directory and so its ad hoc designated requirement (`cdhash H"..."`), so no certificate is needed. macOS only (`codesign`).

Run with:  python3 -m unittest discover -s tests/restart_guard -p 'test_signing_stability.py' -v
"""
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "release" / "check-signing-stability.sh"


@unittest.skipUnless(sys.platform == "darwin" and shutil.which("codesign"), "needs macOS codesign")
class SigningStability(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)

    def bundle(self, name, app_id, daemon_id):
        app = self.tmp / name / "Nostromo.app"
        macos = app / "Contents" / "MacOS"
        macos.mkdir(parents=True)
        for exe, ident in (("Nostromo", app_id), ("nostromd", daemon_id)):
            shutil.copy("/usr/bin/true", macos / exe)
            subprocess.run(["codesign", "--force", "-s", "-", "-i", ident, str(macos / exe)],
                           check=True, capture_output=True)
        (app / "Contents" / "Info.plist").write_text(
            '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>'
            "<key>CFBundleIdentifier</key><string>dev.nostromo.mac</string>"
            "<key>CFBundleExecutable</key><string>Nostromo</string>"
            "<key>CFBundlePackageType</key><string>APPL</string></dict></plist>")
        subprocess.run(["codesign", "--force", "-s", "-", str(app)], check=True, capture_output=True)
        return app

    def run_check(self, old, new):
        return subprocess.run([str(SCRIPT), str(old), str(new)], capture_output=True, text=True)

    def test_equal_requirements_pass_and_are_printed(self):
        old = self.bundle("old", "dev.nostromo.mac", "dev.nostromo.nostromd")
        new = self.tmp / "new" / "Nostromo.app"
        shutil.copytree(old, new, symlinks=True)
        r = self.run_check(old, new)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("same    Contents/MacOS/nostromd", r.stdout)
        self.assertIn("same    .\n", r.stdout)

    def test_a_helper_with_a_different_identifier_fails(self):
        old = self.bundle("old", "dev.nostromo.mac", "dev.nostromo.nostromd")
        new = self.bundle("new", "dev.nostromo.mac", "nostromd-renamed")
        r = self.run_check(old, new)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("DIFFERS Contents/MacOS/nostromd", r.stdout)

    def test_a_helper_present_in_only_one_build_fails(self):
        old = self.bundle("old", "dev.nostromo.mac", "dev.nostromo.nostromd")
        new = self.tmp / "new" / "Nostromo.app"
        shutil.copytree(old, new, symlinks=True)
        (new / "Contents" / "MacOS" / "nostromd").unlink()
        r = self.run_check(old, new)
        self.assertEqual(r.returncode, 1)
        self.assertIn("MISSING Contents/MacOS/nostromd", r.stderr)

    def test_a_non_bundle_is_a_usage_error_and_never_signs(self):
        r = self.run_check(self.tmp / "nope", self.tmp / "nope2")
        self.assertEqual(r.returncode, 2)
        self.assertNotRegex(SCRIPT.read_text(), r"codesign\s+(--force|-f\b|-s\b|--sign)")


if __name__ == "__main__":
    unittest.main()
