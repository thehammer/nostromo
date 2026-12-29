"""The CI archive check: unsigned, never uploads, and nothing in a workflow reaches Apple's upload paths."""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CI = (ROOT / ".github" / "workflows" / "ci.yml").read_text()
STEP = "Archive for TestFlight (unsigned) and check it"
NO_WATCH_STEP = "Archive without the watch app (unsigned), as TestFlight uploads it"


def step_body(name=STEP):
    start = CI.index(f"- name: {name}")
    nxt = CI.find("\n      - name:", start + 1)
    return CI[start:nxt]


class TestflightCiStepTests(unittest.TestCase):
    def test_the_step_archives_release_unsigned_and_checks_the_archive(self):
        body = step_body()
        for needle in ("archive -project Nostromo.xcodeproj", "-configuration Release", "CODE_SIGNING_ALLOWED=NO",
                       "ios_archive_check.py archive", "ios_archive_check.py entitlements-file"):
            self.assertIn(needle, body)

    def test_the_step_is_on_the_ios_job_and_path_filtered(self):
        self.assertIn("needs.changes.outputs.ios == 'true'", step_body())
        job = CI[CI.index("  ios-simulator-build:"):]
        self.assertIn(STEP, job)

    def test_the_step_runs_only_when_the_ios_build_and_the_archive_check_are_both_needed(self):
        conditions = re.findall(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", step_body())
        self.assertEqual(
            conditions, ["needs.changes.outputs.ios == 'true' && needs.changes.outputs.archive == 'true'"])

    def test_the_archive_without_the_watch_app_is_built_from_a_staged_copy_and_checked(self):
        body = step_body(NO_WATCH_STEP)
        for needle in ("scripts/ios_without_watch.py stage",
                       'archive -project "$RUNNER_TEMP/without-watch/iOS/Nostromo.xcodeproj"',
                       "-configuration Release", "CODE_SIGNING_ALLOWED=NO", "scripts/build-identity.sh print",
                       "ios_archive_check.py archive", "--no-watch"):
            self.assertIn(needle, body)

    def test_the_archive_without_the_watch_app_runs_on_the_ios_job_under_the_same_condition(self):
        start = CI.index("  ios-simulator-build:\n")
        following = re.search(r"(?m)^  [\w-]+:\n", CI[start + 3:])
        job = CI[start:start + 3 + following.start()] if following else CI[start:]
        self.assertIn(f"- name: {NO_WATCH_STEP}", job)
        conditions = re.findall(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", step_body(NO_WATCH_STEP))
        self.assertEqual(
            conditions, ["needs.changes.outputs.ios == 'true' && needs.changes.outputs.archive == 'true'"])

    def test_no_workflow_signs_uploads_or_holds_an_app_store_connect_key(self):
        for wf in (ROOT / ".github" / "workflows").glob("*.yml"):
            text = wf.read_text()
            self.assertNotRegex(text, r"-exportArchive|altool|notarytool|authenticationKey|ASC_KEY|testflight\.sh", wf.name)
            self.assertFalse(re.search(r"allowProvisioningUpdates", text), wf.name)


if __name__ == "__main__":
    unittest.main()
