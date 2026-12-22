"""Policy: no personal prefix (`com.hammer`) in the Mac half's identifiers (distribution M1, criterion H3).

The Mac app, the daemon's launch agent, the log subsystems and the QA bundles use `dev.nostromo.*`.
`com.hammer` may remain only where it is deliberate:

  * `iOS/`, `Shared/` (the iPhone app and Kit keep their identifiers until the iOS rename job),
    `docs/prds/`, `docs/plans/` (historical);
  * the iOS bundle id `com.hammer.nostromo.ios[...]` wherever it is named (App Store docs, the iOS policy tests);
  * the migration code that must name the pre-rename identifiers (ALLOWED_MIGRATION_FILES).

Run with:  python3 -m unittest discover -s tests/state_path_policy -v
"""
import os
import re
import subprocess
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
EXEMPT_PREFIXES = ("iOS/", "Shared/", "docs/prds/", "docs/plans/")
IOS_ID = re.compile(r"com\.hammer\.nostromo\.ios")
# Files that name the legacy identifiers on purpose: the launch-agent migration and the defaults migration.
ALLOWED_MIGRATION_FILES = {
    "Makefile",
    "macOS/Nostromo/Data/LegacyDefaultsMigration.swift",
    "tests/state_path_policy/test_no_personal_identifiers.py",
    "tests/restart_guard/test_launch_agent_rename.py",
    "tests/ci_policy/fixtures/makefile_recipes/install-daemon.txt",
}


def tracked_files():
    out = subprocess.run(["git", "ls-files", "-z"], cwd=REPO, capture_output=True, check=True).stdout
    return [p for p in out.decode().split("\0") if p]


class NoPersonalIdentifierTests(unittest.TestCase):
    def test_no_tracked_file_outside_the_exempt_areas_names_com_hammer(self):
        offenders = []
        for rel in tracked_files():
            if rel.startswith(EXEMPT_PREFIXES) or rel in ALLOWED_MIGRATION_FILES:
                continue
            path = os.path.join(REPO, rel)
            if not os.path.isfile(path):
                continue
            try:
                text = open(path, encoding="utf-8").read()
            except (UnicodeDecodeError, OSError):
                continue
            for n, line in enumerate(text.splitlines(), 1):
                if re.search(r"com\\?\.hammer", IOS_ID.sub("", line)):
                    offenders.append(f"{rel}:{n}: {line.strip()[:100]}")
        self.assertEqual(offenders, [], "personal prefix outside the exempt areas:\n" + "\n".join(offenders))

    def test_the_legacy_launch_agent_plist_is_gone(self):
        self.assertFalse(os.path.exists(os.path.join(REPO, "dist/launchd/com.hammer.nostromd.plist")))
        self.assertTrue(os.path.exists(os.path.join(REPO, "dist/launchd/dev.nostromo.nostromd.plist")))


if __name__ == "__main__":
    unittest.main()
