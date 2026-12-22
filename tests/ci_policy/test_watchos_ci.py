"""The watchOS checks in the PR-check Swift jobs.

Three things are pinned here:

1. Workflow wiring (check functions over the workflow text; "bites" tests mutate the real file in
   memory and require the check to fail): `swift-tests-kit` and `ios-simulator-build` each run
   `scripts/ci_watchos_sdk.sh --check` gated on their own classifier output; `swift-tests-kit` then
   builds the kit for watchOS after `make kit-test`, with the full compiler output teed to a log
   that the failure artifact uploads; the required check names are untouched.
2. `scripts/ci_watchos_sdk.sh` behaviour, driven from outside through its modes and test hooks
   (`--has-watchos`, `--check`, `--kit-decision`). Never calls the real xcodebuild or a download.
3. `scripts/ci_remote.py` still waits for the same two jobs.

Stdlib only.

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_watchos_ci.py' -v
"""

import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import test_ci_dispatch as d

CI_YML = Path(d.CI_YML_PATH)
REPO = Path(d.REPO_ROOT).resolve()
SCRIPT = REPO / "scripts" / "ci_watchos_sdk.sh"

KIT_JOB, IOS_JOB = "swift-tests-kit", "ios-simulator-build"
GATE = {KIT_JOB: "needs.changes.outputs.kit == 'true'", IOS_JOB: "needs.changes.outputs.ios == 'true'"}
CHECK_CMD = "scripts/ci_watchos_sdk.sh --check"
KIT_LOG = '"$RUNNER_TEMP/kit-build-watchos.log"'


# ---------------------------------------------------------------------------
# Workflow checks (each returns a list of violation strings)
# ---------------------------------------------------------------------------

def _steps(text, key):
    return d._steps_of(d._job_blocks(text).get(key, ""))


def _gate(step):
    m = re.search(r"(?m)^        if:[ \t]*(.*?)[ \t]*$", step)
    return m.group(1) if m else ""


def check_job_keys_exist(text):
    blocks = d._job_blocks(text)
    return ["job `%s` is missing" % k for k in (KIT_JOB, IOS_JOB) if k not in blocks]


def check_sdk_check_steps(text):
    """Both jobs run `--check` in a step gated on exactly their own output."""
    out = []
    for key in (KIT_JOB, IOS_JOB):
        steps = [s for s in _steps(text, key) if CHECK_CMD in s]
        if len(steps) != 1:
            out.append("%s must have exactly one step running `%s`, found %d" % (key, CHECK_CMD, len(steps)))
        elif _gate(steps[0]) != GATE[key]:
            out.append("%s sdk check step is gated on %r, expected %r" % (key, _gate(steps[0]), GATE[key]))
    return out


def check_kit_watchos_build_step(text):
    steps = _steps(text, KIT_JOB)
    builds = [i for i, s in enumerate(steps) if "make kit-build-watchos" in s]
    tests = [i for i, s in enumerate(steps) if re.search(r"make kit-test\b", s)]
    if len(builds) != 1:
        return ["%s must run `make kit-build-watchos` in exactly one step, found %d" % (KIT_JOB, len(builds))]
    if len(tests) != 1:
        return ["%s must run `make kit-test` in exactly one step, found %d" % (KIT_JOB, len(tests))]
    step = steps[builds[0]]
    out = []
    if builds[0] <= tests[0]:
        out.append("the watchOS build must come after the `make kit-test` step")
    if _gate(step) != GATE[KIT_JOB]:
        out.append("the watchOS build step is gated on %r, expected %r" % (_gate(step), GATE[KIT_JOB]))
    lines = step.splitlines()
    make_at = next(i for i, l in enumerate(lines) if "make kit-build-watchos" in l)
    if not any("set -o pipefail" in l for l in lines[:make_at]):
        out.append("`set -o pipefail` must precede `make kit-build-watchos`")
    if not re.search(r"make kit-build-watchos[^|\n]*\|\s*tee\s+%s" % re.escape(KIT_LOG), lines[make_at]):
        out.append("`make kit-build-watchos` must pipe straight into `tee %s`" % KIT_LOG)
    if re.search(r"\|\s*(?:grep|tail|head)\b", step):
        out.append("the watchOS build output must not be filtered through grep/tail/head")
    return out


def check_kit_log_is_uploaded(text):
    ups = [s for s in _steps(text, KIT_JOB) if "actions/upload-artifact" in s]
    if not ups:
        return ["%s has no artifact upload step" % KIT_JOB]
    return [] if any("kit-build-watchos.log" in s for s in ups) else ["no upload step carries kit-build-watchos.log"]


CHECKS = (check_job_keys_exist, check_sdk_check_steps, check_kit_watchos_build_step, check_kit_log_is_uploaded)


def mutate_job(text, key, fn):
    m = re.search(r"(?ms)^  %s:\n.*?(?=^  [A-Za-z0-9_-]+:\n|\Z)" % re.escape(key), text)
    assert m, key
    new = fn(m.group(0))
    assert new != m.group(0), "mutation was a no-op"
    return text[:m.start()] + new + text[m.end():]


class WorkflowWiringTests(unittest.TestCase):
    def setUp(self):
        self.text = CI_YML.read_text()

    def test_real_workflow_passes_every_check(self):
        for check in CHECKS:
            with self.subTest(check=check.__name__):
                self.assertEqual(check(self.text), [])

    def test_required_check_job_keys_and_names_are_unchanged(self):
        blocks = d._job_blocks(self.text)
        self.assertEqual(check_job_keys_exist(self.text), [])
        self.assertIn("Swift tests (NostromoKit)", d._job_level(blocks[KIT_JOB], "name"))
        self.assertIn("iOS simulator build", d._job_level(blocks[IOS_JOB], "name"))

    def bite(self, check, key, fn):
        self.assertEqual(check(self.text), [])
        self.assertTrue(check(mutate_job(self.text, key, fn)), "%s did not notice the mutation" % check.__name__)

    def test_dropping_the_sdk_check_from_either_job_fails(self):
        for key in (KIT_JOB, IOS_JOB):
            with self.subTest(job=key):
                self.bite(check_sdk_check_steps, key, lambda b: b.replace(CHECK_CMD, "true"))

    def test_sdk_check_gated_on_the_wrong_output_or_ungated_fails(self):
        for key, other in ((KIT_JOB, "ios"), (IOS_JOB, "kit"), (KIT_JOB, "mac")):
            def swap(b, key=key, other=other):
                gate = "        if: %s\n        run: %s" % (GATE[key], CHECK_CMD)
                assert gate in b
                return b.replace(gate, gate.replace(GATE[key], "needs.changes.outputs.%s == 'true'" % other))
            with self.subTest(job=key, other=other):
                self.bite(check_sdk_check_steps, key, swap)
        for key in (KIT_JOB, IOS_JOB):
            ungate = lambda b, key=key: b.replace("        if: %s\n        run: %s" % (GATE[key], CHECK_CMD), "        run: %s" % CHECK_CMD)
            with self.subTest(job=key, gate="removed"):
                self.bite(check_sdk_check_steps, key, ungate)

    def test_dropping_the_watchos_build_fails(self):
        self.bite(check_kit_watchos_build_step, KIT_JOB, lambda b: b.replace("make kit-build-watchos", "true"))

    def test_watchos_build_before_kit_test_fails(self):
        def reorder(block):
            parts = block.split("\n      - name: ")
            names = [p.split("\n", 1)[0] for p in parts[1:]]
            i = next(n for n, name in enumerate(names) if "make kit-test" in name)
            j = next(n for n, p in enumerate(parts[1:]) if "make kit-build-watchos" in p)
            parts[1 + i], parts[1 + j] = parts[1 + j], parts[1 + i]
            return "\n      - name: ".join(parts)
        self.bite(check_kit_watchos_build_step, KIT_JOB, reorder)

    def test_watchos_build_gated_on_the_wrong_output_fails(self):
        def regate(block):
            parts = block.split("\n      - name: ")
            for n, p in enumerate(parts):
                if "make kit-build-watchos" in p:
                    parts[n] = p.replace(GATE[KIT_JOB], "needs.changes.outputs.ios == 'true'", 1)
            return "\n      - name: ".join(parts)
        self.bite(check_kit_watchos_build_step, KIT_JOB, regate)

    def test_watchos_build_without_pipefail_fails(self):
        def drop(block):
            i = block.index("make kit-build-watchos")
            j = block.rindex("set -o pipefail", 0, i)
            return block[:j] + "true" + block[j + len("set -o pipefail"):]
        self.bite(check_kit_watchos_build_step, KIT_JOB, drop)

    def test_watchos_build_without_the_log_tee_fails(self):
        self.bite(check_kit_watchos_build_step, KIT_JOB,
                  lambda b: b.replace(" | tee %s" % KIT_LOG, ""))
        self.bite(check_kit_watchos_build_step, KIT_JOB,
                  lambda b: b.replace("kit-build-watchos.log", "elsewhere.log", 1))

    def test_filtering_the_build_output_fails(self):
        for filt in ("grep error", "tail -n 50", "head -n 50"):
            with self.subTest(filter=filt):
                self.bite(check_kit_watchos_build_step, KIT_JOB,
                          lambda b, filt=filt: b.replace("make kit-build-watchos 2>&1 |", "make kit-build-watchos 2>&1 | %s |" % filt))

    def test_dropping_the_log_from_the_failure_artifact_fails(self):
        self.bite(check_kit_log_is_uploaded, KIT_JOB, lambda b: b.replace("kit-build-watchos.log", "other.log"))

    def test_a_missing_job_key_fails(self):
        for key in (KIT_JOB, IOS_JOB):
            mutated = self.text.replace("\n  %s:\n" % key, "\n  %s-renamed:\n" % key, 1)
            with self.subTest(job=key):
                self.assertNotEqual(mutated, self.text)
                self.assertTrue(check_job_keys_exist(mutated))


# ---------------------------------------------------------------------------
# Script behaviour
# ---------------------------------------------------------------------------

def sdk_text(watchos="-sdk watchos27.2", sim="-sdk watchsimulator27.2"):
    lines = ["iOS SDKs:", "\tiOS 27.0                      \t-sdk iphoneos27.0", "", "watchOS SDKs:"]
    if watchos:
        lines.append("\twatchOS 27.2                  \t%s" % watchos)
    lines += ["", "watchOS Simulator SDKs:"]
    if sim:
        lines.append("\tSimulator - watchOS 27.2      \t%s" % sim)
    return "\n".join(lines) + "\n"


def run_script(args, env_extra=None, stdin=None):
    env = {k: v for k, v in os.environ.items() if not k.startswith("CI_WATCHOS_")}
    env.update(env_extra or {})
    return subprocess.run(["bash", str(SCRIPT)] + list(args), input=stdin, env=env,
                          capture_output=True, text=True, timeout=60)


class HasWatchosTests(unittest.TestCase):
    def has(self, text):
        return run_script(["--has-watchos"], stdin=text).returncode

    def test_both_sdks_listed_succeeds(self):
        self.assertEqual(self.has(sdk_text()), 0)

    def test_only_watchos_fails(self):
        self.assertEqual(self.has(sdk_text(sim=None)), 1)

    def test_only_watchsimulator_fails(self):
        self.assertEqual(self.has(sdk_text(watchos=None)), 1)

    def test_neither_fails(self):
        self.assertEqual(self.has(sdk_text(None, None)), 1)
        self.assertEqual(self.has(""), 1)

    def test_the_word_watchos_in_a_header_or_a_path_is_not_an_sdk(self):
        text = (
            "watchOS SDKs:\n"
            "Xcode at /Applications/Xcode_watchOS.app/Contents/Developer\n"
            "watchOS Simulator SDKs:\n"
            "\t/Library/Developer/CoreSimulator/watchOS/watchsimulator\n"
        )
        self.assertEqual(self.has(text), 1)

    def test_version_formats(self):
        for watchos, sim in (("-sdk watchos27", "-sdk watchsimulator27"),
                             ("-sdk watchos27.2", "-sdk watchsimulator27.2"),
                             ("-sdk watchos27", "-sdk watchsimulator27.2")):
            with self.subTest(watchos=watchos, sim=sim):
                self.assertEqual(self.has(sdk_text(watchos, sim)), 0)

    def test_reads_a_file_argument(self):
        with tempfile.TemporaryDirectory() as tmp:
            good, bad = Path(tmp, "good.txt"), Path(tmp, "bad.txt")
            good.write_text(sdk_text())
            bad.write_text(sdk_text(sim=None))
            self.assertEqual(run_script(["--has-watchos", str(good)]).returncode, 0)
            self.assertEqual(run_script(["--has-watchos", str(bad)]).returncode, 1)


class CheckModeTests(unittest.TestCase):
    XCODE_PATH = "/Applications/Xcode_27.2.app/Contents/Developer"
    VERSION = "Xcode 27.2\nBuild version 27C1\n"

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)
        self.state = self.tmp / "sdks.txt"
        self.marker = self.tmp / "download-ran"
        (self.tmp / "version.txt").write_text(self.VERSION)
        (self.tmp / "installed.txt").write_text(sdk_text())

    def run_check(self, sdks, download_installs=False):
        self.state.write_text(sdks)
        download = "touch '%s'" % self.marker
        if download_installs:
            download += " && cp '%s' '%s'" % (self.tmp / "installed.txt", self.state)
        env = {
            "CI_WATCHOS_SHOWSDKS_CMD": "cat '%s'" % self.state,
            "CI_WATCHOS_VERSION_CMD": "cat '%s'" % (self.tmp / "version.txt"),
            "CI_WATCHOS_DOWNLOAD_CMD": download,
            "CI_WATCHOS_XCODE_PATH_CMD": "echo %s" % self.XCODE_PATH,
        }
        return run_script(["--check"], env)

    def test_present_succeeds_without_downloading(self):
        r = self.run_check(sdk_text())
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(self.marker.exists(), "download must not run when the SDKs are present")

    def test_missing_then_installed_by_the_download_succeeds(self):
        r = self.run_check(sdk_text(None, None), download_installs=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(self.marker.exists())

    def test_missing_and_download_does_not_help_fails_naming_path_and_version(self):
        r = self.run_check(sdk_text(sim=None))
        self.assertEqual(r.returncode, 1)
        self.assertTrue(self.marker.exists(), "one download attempt is made")
        lines = [l for l in r.stderr.splitlines() if "watchOS platform is not installed on this runner image" in l]
        self.assertEqual(len(lines), 1, r.stderr)
        self.assertIn(self.XCODE_PATH, lines[0])
        self.assertIn("Xcode 27.2", lines[0])


class TvosCheckModeTests(unittest.TestCase):
    """`--check --platform tvOS` looks for the `appletvos` and `appletvsimulator` SDKs, nothing else."""

    TV = "\ttvOS 27.2                    \t-sdk appletvos27.2\n\tSimulator - tvOS 27.2         \t-sdk appletvsimulator27.2\n"
    TV_NO_SIM = "\ttvOS 27.2                    \t-sdk appletvos27.2\n"

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)
        self.marker = self.tmp / "download-ran"

    def run_check(self, sdks, extra_args=("--platform", "tvOS")):
        state = self.tmp / "sdks.txt"
        state.write_text(sdks)
        env = {
            "CI_WATCHOS_SHOWSDKS_CMD": "cat '%s'" % state,
            "CI_WATCHOS_VERSION_CMD": "echo Xcode 27.2",
            "CI_WATCHOS_DOWNLOAD_CMD": "touch '%s'" % self.marker,
            "CI_WATCHOS_XCODE_PATH_CMD": "echo /Applications/Xcode_27.2.app/Contents/Developer",
        }
        return run_script(["--check"] + list(extra_args), env)

    def test_both_tvos_sdks_present_succeeds_without_downloading(self):
        r = self.run_check(self.TV)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(self.marker.exists())

    def test_watchos_sdks_alone_do_not_satisfy_the_tvos_check(self):
        r = self.run_check(sdk_text())
        self.assertEqual(r.returncode, 1)
        self.assertTrue(self.marker.exists(), "one download attempt is made")
        self.assertIn("tvOS platform is not installed on this runner image", r.stderr)

    def test_a_missing_simulator_sdk_fails(self):
        self.assertEqual(self.run_check(self.TV_NO_SIM).returncode, 1)

    def test_tvos_sdks_do_not_satisfy_the_default_watchos_check(self):
        self.assertEqual(self.run_check(self.TV, extra_args=()).returncode, 1)

    def test_an_unknown_platform_is_a_usage_error(self):
        self.assertEqual(self.run_check(self.TV, extra_args=("--platform", "visionOS")).returncode, 2)


class KitDecisionTests(unittest.TestCase):
    NONE_LINE = "NostromoKit does not declare watchOS yet (no .watchOS in Package.swift); watchOS build not run"
    PLAIN_PKG = "// swift-tools-version: 6.0\nlet package = Package(platforms: [.macOS(.v15), .iOS(.v18)])\n"
    WATCH_PKG = "// swift-tools-version: 6.0\nlet package = Package(platforms: [.iOS(.v18), .watchOS(.v11)])\n"
    TARGET_MAKEFILE = "kit-test:\n\tswift test\n\nkit-build-watchos:\n\txcodebuild build\n"
    NO_TARGET_MAKEFILE = "kit-test:\n\tswift test\n"

    def decide(self, makefile, package):
        with tempfile.TemporaryDirectory() as tmp:
            mk, pkg = Path(tmp, "Makefile"), Path(tmp, "Package.swift")
            mk.write_text(makefile)
            pkg.write_text(package)
            return run_script(["--kit-decision", str(mk), str(pkg)])

    def assert_none(self, makefile, package):
        r = self.decide(makefile, package)
        self.assertEqual((r.returncode, r.stdout.strip()), (0, "none"), r.stderr)
        self.assertIn(self.NONE_LINE, r.stderr.splitlines())

    def assert_fails(self, makefile, package):
        r = self.decide(makefile, package)
        self.assertEqual(r.returncode, 1)
        self.assertEqual(r.stdout, "")

    def test_no_watchos_and_no_target_is_none_with_the_plain_line(self):
        self.assert_none(self.NO_TARGET_MAKEFILE, self.PLAIN_PKG)

    def test_target_present_builds_with_or_without_watchos_declared(self):
        for pkg in (self.PLAIN_PKG, self.WATCH_PKG):
            r = self.decide(self.TARGET_MAKEFILE, pkg)
            self.assertEqual((r.returncode, r.stdout.strip()), (0, "build"), r.stderr)

    def test_watchos_declared_without_a_target_fails_with_empty_stdout(self):
        self.assert_fails(self.NO_TARGET_MAKEFILE, self.WATCH_PKG)

    def test_commented_out_watchos_does_not_count_as_declared(self):
        for pkg in (
            "// .watchOS(.v11)\nlet p = 1\n",
            "let p = 1 // platforms: [.watchOS(.v11)]\n",
            "/* .watchOS( */\nlet p = 1\n",
            "/*\n  platforms: [.watchOS(.v11)]\n*/\nlet p = 1\n",
            "/* a */ let p = 1 /* .watchOS(.v11) */\n",
        ):
            with self.subTest(package=pkg):
                self.assert_none(self.NO_TARGET_MAKEFILE, pkg)

    def test_code_after_a_block_comment_still_counts(self):
        self.assert_fails(self.NO_TARGET_MAKEFILE, "/* platforms */ let p = [.watchOS(.v11)]\n")

    def test_a_non_rule_mention_of_the_target_does_not_count(self):
        for mk in (
            "# kit-build-watchos: builds the kit for watchOS\nkit-test:\n\tswift test\n",
            ".PHONY: kit-test kit-build-watchos\nkit-test:\n\tswift test\n",
            "kit-build-watchos := x\nkit-test:\n\tswift test\n",
            "kit-test:\n\tswift test\n\t@echo kit-build-watchos:\n",
        ):
            with self.subTest(makefile=mk):
                self.assert_none(mk, self.PLAIN_PKG)
                self.assert_fails(mk, self.WATCH_PKG)

    def test_a_real_rule_with_a_tab_recipe_counts(self):
        r = self.decide("kit-build-watchos:\n\txcodebuild build\n", self.WATCH_PKG)
        self.assertEqual((r.returncode, r.stdout.strip()), (0, "build"), r.stderr)

    def test_a_rule_with_prerequisites_counts(self):
        r = self.decide("kit-build-watchos: kit-test\n\txcodebuild build\n", self.WATCH_PKG)
        self.assertEqual((r.returncode, r.stdout.strip()), (0, "build"), r.stderr)


# ---------------------------------------------------------------------------
# ci_remote.py still waits for the same jobs
# ---------------------------------------------------------------------------

class CiRemoteGroupTests(unittest.TestCase):
    def test_the_swift_group_still_waits_for_the_kit_and_ios_jobs(self):
        sys.path.insert(0, str(REPO / "scripts"))
        try:
            import ci_remote
        finally:
            sys.path.remove(str(REPO / "scripts"))
        swift = ci_remote.expected_group_jobs("swift")
        self.assertIn("Swift tests (NostromoKit)", swift)
        self.assertIn("iOS simulator build", swift)
        self.assertIn("Swift tests (NostromoKit)", ci_remote.expected_group_jobs("kit"))
        self.assertIn("iOS simulator build", ci_remote.expected_group_jobs("ios"))


if __name__ == "__main__":
    unittest.main()
