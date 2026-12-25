"""Which Python tooling tests need macOS. Read by scripts/python_test_select.py and the policy tests.

`make python-test-linux` runs every suite minus the tests registered in MACOS_ONLY; `make
python-test-macos-only` runs only those. A registered test is EXCLUDED from the Linux run, never
run-and-skipped there: a skipped test is a vacuously passing test. Standard library only.
"""

# Tests that must run on macOS and are therefore EXCLUDED from the Linux run (never skipped there).
# Key: "<suite dir>::<unittest id prefix>", where the id is what
# `python3 -m unittest discover -s <suite dir>` reports (module.Class or module.Class.test_method),
# or "<suite dir>::*" for a whole suite. Value: the reason, required.
MACOS_ONLY = {
    "tests/restart_guard::test_signing_stability.SigningStability": "signs fixture bundles ad hoc and reads them with `codesign`; skipUnless(darwin)",
    "tests/restart_guard::test_install_daemon_conflict.Behaviour": "runs the darwin `install-daemon` recipe; on Linux the Makefile aliases it to the `-linux` recipe",
    "tests/operator_pin::*": "builds Mach-O apps and runs codesign, lipo and csrutil; checks the mac install recipes",
    "tests/restart_guard::test_launch_agent_rename.LaunchAgentMigrationTests": "asserts the darwin `install-daemon` / `uninstall-daemon` launchd recipes; on Linux the Makefile aliases these names to the `-linux` recipes",
    "tests/restart_guard::test_restart_guard.MakefileWiringTests.test_install_daemon_stages_signs_and_moves_the_bridge_after_the_other_checks": "macOS install-daemon recipe (codesign); skipUnless(darwin)",
    "tests/restart_guard::test_restart_guard.MakefileWiringTests.test_install_daemon_never_copies_the_bridge_over_its_destination_in_place": "macOS install-daemon recipe (codesign); skipUnless(darwin)",
    "tests/restart_guard::test_restart_guard.MakefileWiringTests.test_install_daemon_runs_the_guard_after_the_build": "asserts the darwin `install-daemon` / `uninstall-daemon` recipe; on Linux the Makefile aliases these names to the `-linux` recipes",
    "tests/restart_guard::test_restart_guard.MakefileWiringTests.test_uninstall_daemon_runs_the_guard_before_anything_else": "asserts the darwin `install-daemon` / `uninstall-daemon` recipe; on Linux the Makefile aliases these names to the `-linux` recipes",
    "tests/restart_guard::test_code_signing.DefaultIdentityTests": "asserts the darwin `install-daemon` recipe's codesign calls; on Linux the Makefile aliases it to the -linux recipe",
    "tests/restart_guard::test_code_signing.NamedIdentityTests": "asserts the darwin `install-daemon` / `install` / `mac-verify-install` codesign calls; on Linux install-daemon is the -linux recipe",
    "tests/transcript_load::test_transcript_load_tooling.ShellScriptCpuGuardDeadPidTests": "cpu_seconds() against BSD ps; procps would pass it vacuously",
    "tests/transcript_load::test_transcript_load_tooling.PsTimeSecondsAwkTests": "ps-time-seconds.awk runs under macOS awk in production; Ubuntu's awk is mawk",
}

# Tests whose source names a macOS tool but never runs the real one (fakes on PATH, argv builders,
# canned output), or is guaranteed its tool on both runners. Key: "<suite dir>::<module>.<Class>" or
# "<suite dir>::<module>" (every flagged class in that module); value: why. Read by
# tests/ci_policy/test_python_platforms.py. Filled from the first run of its scan.
NAMES_A_MACOS_TOOL_BUT_PORTABLE = {
    "tests/mac_release::test_no_signing_secrets.PatternSelfTests": "prints commands or matches text; no Apple tool runs",
    "tests/mac_release::test_release_script.DryRunTests": "prints commands or matches text; no Apple tool runs",
    "scripts/qa/tests::test_scripts_lint.TestShellcheck": "skipUnless(which('shellcheck')); the tool is installed on both runners (pinned release on Linux, brew on macOS) and a skip fails the PR checks via scripts/ci_python_skips.py",
    "tests/ci_policy::test_test_selection_map.FakeRun": "a fake command runner that answers canned `xcrun llvm-profdata` / `llvm-cov` output; Apple's tools never run",
    "tests/ci_policy::test_test_selection_map.ShardTests": "drives `test_selection_map.py shard` through the FakeRun command runner; xcrun never runs",
    "tests/ci_policy::test_testflight_script.TestflightScriptTests": "puts fake archive, export and codesign tools (Python scripts) on PATH; Apple's tools never run",
    "tests/doctor_preflight::test_doctor_preflight.DoctorPreflightTests": "puts fake xcodebuild and xcrun scripts on PATH; Apple's tools never run",
    "tests/fake_mother::test_fake_mother_broker.ContractTest": "skipTest when there is no Mother checkout or no jq; the runner has no Mother checkout, so the skip is by design and is on the scripts/ci_python_skips.py allowlist",
    "tests/gates::test_crew_config.CrewConfigTests": "setUpClass raises (never skips) on Darwin or when CI is set and .mother/crew.yml cannot be parsed; no Apple tool runs",
    "tests/mother_contract::test_contract_fixtures.MothersOwnCheckerTests": "skipTest when there is no Mother checkout or no jq; the runner has no Mother checkout, so the skip is by design and is on the scripts/ci_python_skips.py allowlist",
    "tests/qa_instance::test_qa_instance.SnapshotTests": "'defaults export' is the text of a problem the guard reports over canned snapshots; the macOS defaults command never runs",
    "tests/restart_guard::test_restart_guard.MakefileWiringTests": "its four tests of the darwin install-daemon / uninstall-daemon recipes are registered in MACOS_ONLY on their own; the rest read `make -n` output of targets that are the same on both platforms or of the -linux recipes, and assert that the Linux recipes contain no codesign or launchctl",
    "tests/restart_guard::test_install_daemon_conflict.Static": "reads the Makefile text for the order of the `launchctl print` check against the copies; the fake `launchctl` of the Behaviour class is registered in MACOS_ONLY on its own, and the real tool never runs here",
    "tests/restart_guard::test_code_signing": "the module names darwin only to skip the install-daemon recipe tests, which are registered in MACOS_ONLY on their own; the rest read the Makefile text, `git check-ignore`, and `make -n` output of targets that are the same on both platforms",
    "tests/restart_guard::test_code_signing.SignOperatorAppTests": "runs scripts/sign-operator-app.sh against a fake `codesign` on PATH that logs argv and exits 1; the real tool never runs and the argv under test is the same on both platforms",
    "tests/transcript_load::test_transcript_load_tooling.EvaluateSampleFileMustContainCallGraphTests": "'sample file has no call graph' is a message asserted over canned input; the macOS sample tool never runs",
    "tests/transcript_load::test_transcript_load_tooling.ShellScriptSyntaxTests": "the shellcheck test is skipUnless(which('shellcheck')); the tool is installed on both runners (pinned release on Linux, brew on macOS) and a skip fails the PR checks via scripts/ci_python_skips.py",
    "tests/selfhosted::test_restart.RestartTests": "fake command runner; no Apple tool runs (a stub bin/ on PATH fails the test if one is ever executed)",
    "tests/selfhosted::test_restart.TwoVmCapTests": "fake command runner; no Apple tool runs (a stub bin/ on PATH fails the test if one is ever executed)",
    "tests/selfhosted::test_runnerctl.AgentTests": "fake command runner; no Apple tool runs (a stub bin/ on PATH fails the test if one is ever executed)",
    "tests/selfhosted::test_secrets.ChildEnvironmentTests": "fake command runner; no Apple tool runs (a stub bin/ on PATH fails the test if one is ever executed)",
    "tests/selfhosted::test_slots_and_guards.SlotLimitTests": "fake command runner; no Apple tool runs (a stub bin/ on PATH fails the test if one is ever executed)",
}

# Tests that name a target whose Makefile recipe differs by platform (an `ifeq ($(shell uname -s),...)`
# block) and are deliberately left on the Linux job, because they assert the LINUX recipe. Key:
# "<suite dir>::<module>.<Class>.<method>"; value: why. Read by tests/ci_policy/test_python_platforms.py.
# A test that names such a target and is in neither this table nor MACOS_ONLY fails that policy test.
ASSERTS_THE_LINUX_RECIPE = {}
