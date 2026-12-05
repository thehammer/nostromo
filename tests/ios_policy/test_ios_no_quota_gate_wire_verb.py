"""No iOS Swift file may contain the literal wire verb `"quota-gate"`.

The Mac test `MotherQuotaGateControlTests.testTheWireVerbQuotaGateAppearsOnlyInTheBrokerClient`
used to walk `iOS/**/*.swift` as well. That made every iOS Swift change need the Mac shards, so
the iOS half moved here: it is Python, it runs for every iOS change (`make python-test`, and the
`Python tooling tests` job, which `scripts/ci_changes.py` gates on `code`), and an iOS-only change
no longer has to run the Mac shards.

The check is a plain function over `{relative path: source}` returning offenders (empty == pass),
with a vacuity guard on the real scan and a "bites" test on synthetic input. This suite must never
report a skip.

Run with:
    python3 -m unittest discover -s tests/ios_policy -v
"""

import os
import unittest

REPO_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
IOS_ROOT = os.path.join(REPO_ROOT, "iOS")
SKIP_DIRS = {"build", ".build", "DerivedData"}
VERB = '"quota-gate"'
MIN_FILES = 20
MUST_SCAN = "iOS/Nostromo/Views/PerriView.swift"


def offenders(files):
    """Paths of the files in `{path: source}` that contain the quoted wire verb."""
    return sorted(path for path, text in files.items() if VERB in text)


def real_ios_swift_files():
    files = {}
    for dirpath, dirnames, filenames in os.walk(IOS_ROOT):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS]
        for name in filenames:
            if name.endswith(".swift"):
                path = os.path.join(dirpath, name)
                with open(path, encoding="utf-8", errors="replace") as f:
                    files[os.path.relpath(path, REPO_ROOT)] = f.read()
    return files


class IosHasNoQuotaGateWireVerbTests(unittest.TestCase):
    def test_no_ios_swift_file_contains_the_quota_gate_wire_verb(self):
        found = offenders(real_ios_swift_files())
        self.assertEqual(found, [], "the wire verb %s appears in: %s" % (VERB, found))

    def test_the_scan_is_not_vacuous(self):
        files = real_ios_swift_files()
        self.assertGreaterEqual(len(files), MIN_FILES, "scanned only %d iOS Swift files" % len(files))
        self.assertIn(MUST_SCAN, files)

    def test_the_check_bites_on_a_file_that_sends_the_verb(self):
        files = {"iOS/Nostromo/Bad.swift": 'let v = "quota-gate"', "iOS/Nostromo/Ok.swift": "let v = 1"}
        self.assertEqual(offenders(files), ["iOS/Nostromo/Bad.swift"])

    def test_the_verb_inside_a_longer_literal_is_not_the_verb(self):
        self.assertEqual(offenders({"iOS/x.swift": 'let v = "quota-gated"'}), [])


if __name__ == "__main__":
    unittest.main()
