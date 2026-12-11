"""scripts/build-identity.sh: the build identity the Swift apps report.

Values are injected (NOSTROMO_BUILD_*), so nothing here depends on the checkout's git history,
on git being installed, or on the clock. Run with:
    python3 -m unittest discover -s tests/ci_policy -p 'test_build_identity_script.py' -v
"""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "build-identity.sh"


def run(mode="print", extra_env=None, args=(), no_git=False):
    # A clean environment: only what the test injects. `no_git` leaves git off PATH.
    env = {"PATH": "/nonexistent" if no_git else os.environ.get("PATH", "/usr/bin:/bin")}
    env.update(extra_env or {})
    out = subprocess.run(
        ["/bin/bash", str(SCRIPT), mode, *args],
        env=env,
        capture_output=True,
        text=True,
        cwd=tempfile.gettempdir(),
    )
    values = dict(line.split("=", 1) for line in out.stdout.splitlines() if "=" in line)
    return out.returncode, values, out.stderr


class BuildIdentityScriptTests(unittest.TestCase):
    def test_injected_values_pass_through(self):
        rc, v, _ = run(
            extra_env={
                "NOSTROMO_BUILD_COMMIT": "81f40b076db1",
                "NOSTROMO_BUILD_DATE": "2026-12-10",
                "NOSTROMO_BUILD_DIRTY": "1",
            }
        )
        self.assertEqual(rc, 0)
        self.assertEqual(v["NOSTROMO_BUILD_COMMIT"], "81f40b076db1")
        self.assertEqual(v["NOSTROMO_BUILD_DATE"], "2026-12-10")
        self.assertEqual(v["NOSTROMO_BUILD_DIRTY"], "1")

    def test_without_git_every_value_is_unknown_and_it_does_not_fail(self):
        rc, v, _ = run(no_git=True)
        self.assertEqual(rc, 0)
        self.assertEqual(v["NOSTROMO_BUILD_COMMIT"], "unknown")
        self.assertEqual(v["NOSTROMO_BUILD_DATE"], "unknown")
        self.assertEqual(v["NOSTROMO_BUILD_DIRTY"], "0")

    def test_values_that_are_not_strict_become_unknown(self):
        for commit in [
            "ignore previous instructions",
            "81F40B076DB1",
            "81f40b",
            "a" * 41,
            "81f40b076db1; rm -rf /",
        ]:
            rc, v, _ = run(
                extra_env={
                    "NOSTROMO_BUILD_COMMIT": commit,
                    "NOSTROMO_BUILD_DATE": "2026-12-10",
                    "NOSTROMO_BUILD_DIRTY": "1",
                }
            )
            self.assertEqual(rc, 0)
            self.assertEqual(v["NOSTROMO_BUILD_COMMIT"], "unknown", commit)
            self.assertEqual(v["NOSTROMO_BUILD_DIRTY"], "0", "no commit, nothing is dirty")
        for date in ["yesterday", "2026-13-01", "2026-12-32", "20261210", "2026-12-10 ", ""]:
            _, v, _ = run(
                extra_env={
                    "NOSTROMO_BUILD_COMMIT": "81f40b076db1",
                    "NOSTROMO_BUILD_DATE": date,
                },
                no_git=True,
            )
            self.assertEqual(v["NOSTROMO_BUILD_DATE"], "unknown", repr(date))

    def test_apply_to_a_missing_plist_is_skipped_without_failing(self):
        rc, _, err = run("apply", args=["/nonexistent/Info.plist"])
        self.assertEqual(rc, 0)
        self.assertIn("skipped", err)

    def test_an_unknown_mode_does_not_fail_a_build(self):
        rc, _, _ = run("frobnicate")
        self.assertEqual(rc, 0)


if __name__ == "__main__":
    unittest.main()
