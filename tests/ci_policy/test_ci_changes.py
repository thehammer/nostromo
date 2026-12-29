"""Behavioural tests for `scripts/ci_changes.py`, the path classifier the CI
`changes` job uses to decide which job groups can be skipped on a pull request.

It prints two independent verdicts, `swift=` and `code=`, and each is
DEFAULT-RUN: `swift_jobs_needed` / `code_jobs_needed` return False only when
EVERY changed path is provably irrelevant to that group. Skipping a job that
should have run lets a broken build merge, so anything unknown runs.

`swift_jobs_needed` (Mac app tests + compile gate, NostromoKit tests, iOS
simulator build). A path is skippable only if it is:

  1. under `docs/`, `.claude/` or `src/` (every file under `src/`, not only
     `.rs`: no Swift test may read the Rust sources any more)
  2. a `.rs` file under `tests/` that is NOT under `tests/fixtures/`
     (Swift tests read tests/fixtures/**)
  3. exactly `build.rs`, `Cargo.toml`, `Cargo.lock` or `rust-toolchain.toml`
  4. (per Swift group, see `PerGroupClassifierTests` / `SwiftGateCarveOutTests`) the exact root file
     `.gitignore`, a script on the explicit `_SCRIPTS_NOT_READ_BY_SWIFT` list, and for `mac` only
     `macOS/icon/**`. `README.md` and any script not on that list stay non-skippable.

`code_jobs_needed` (Rust fmt / clippy / tests and `Python tooling tests`). A
path is skippable only if it is under `docs/` or `.claude/`, except the exact
paths `docs/terminal.md` and `docs/mcp/tools.md`, which Rust tests read
(tests/terminal_agent_guide_docs.rs, tests/terminal_staging_tools.rs).
Everything else runs the Rust and Python jobs: README.md, scripts/, the
Makefile, every test, fixtures, workflows, src/.

For both: an empty list, or any odd-looking path (`..` segment, leading `/` or
`./`, backslash, empty string or empty segment) means the jobs run.

The module is loaded lazily via importlib so a load failure fails each test
clearly rather than as one collection error.

Drift guards (each "bites" tests prove the scanner can fail, and a vacuity
check proves it finds the reads that exist today):

  * `SwiftSourcesDoNotReadSkippablePathsTests` scans the Swift sources for
    repo-relative reads that point into the Swift-skippable set: string
    literals passed to appendingPathComponent / URL(fileURLWithPath:), bare
    "docs" / "tests" / ".claude" literals in `for x in [...]` walks, and, in any
    file that derives the repo root from `#filePath`, every literal that names
    `src`, `src/...`, `build.rs`, `Cargo.toml`, `Cargo.lock` or
    `rust-toolchain.toml`.
  * `SwiftJobScriptDerivationTests` derives the `scripts/` paths the Swift jobs run or read (ci.yml run text,
    Makefile recipes, Xcode projects, Package.swift, transitive script references) and fails if one is
    skippable or differs from `_SWIFT_JOB_SCRIPTS`; `ScriptAllowListTests` fails on a stale list entry.
  * `RustAndPythonTestsDoNotReadSkippableDocsTests` scans Rust (`tests/`,
    `src/`) and Python (`tests/**`, `scripts/**/tests/**`) tests for reads of
    repo docs (`docs/**`, `.claude/**`) and asserts the `code` classifier does
    not skip each one. Known limit: Rust reads through a variable bound
    elsewhere (`let root = Path::new(env!("CARGO_MANIFEST_DIR"));` then
    `root.join("docs/x.md")`) are not seen; only reads whose path is spelled in
    one expression are.

Run with:
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_changes.py' -v
"""

import ast
import importlib.util
import os
import posixpath
import re
import subprocess
import sys
import unittest

REPO_ROOT = os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
)
CI_CHANGES_PATH = os.path.join(REPO_ROOT, "scripts", "ci_changes.py")

_MODULE = None


def _mod():
    """Load scripts/ci_changes.py (cached). Raises if it does not exist yet."""
    global _MODULE
    if _MODULE is None:
        spec = importlib.util.spec_from_file_location("ci_changes", CI_CHANGES_PATH)
        if spec is None or spec.loader is None:
            raise ImportError(f"cannot load {CI_CHANGES_PATH}")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        _MODULE = module
    return _MODULE


def swift_needed(paths):
    return _mod().swift_jobs_needed(list(paths))


def code_needed(paths):
    return _mod().code_jobs_needed(list(paths))


def mac_needed(paths):
    return _mod().mac_jobs_needed(list(paths))


def kit_needed(paths):
    return _mod().kit_jobs_needed(list(paths))


def ios_needed(paths):
    return _mod().ios_jobs_needed(list(paths))


def pymac_needed(paths):
    return _mod().pymac_jobs_needed(list(paths))


def rsmac_needed(paths, read=None):
    return _mod().rsmac_jobs_needed(list(paths), read)


def bundle_needed(paths):
    return _mod().bundle_jobs_needed(list(paths))


def archive_needed(paths):
    return _mod().archive_jobs_needed(list(paths))


# The CLI's output names, in line order.
CLI_OUTPUTS = ("mac", "kit", "ios", "code", "pymac", "rsmac", "bundle", "archive")


def run_cli(stdin_bytes):
    return subprocess.run(
        [sys.executable, CI_CHANGES_PATH],
        input=stdin_bytes,
        capture_output=True,
        cwd=REPO_ROOT,
        timeout=60,
    )


def nul(*paths):
    return b"".join(p.encode("utf-8") + b"\0" for p in paths)


# ---------------------------------------------------------------------------
# Skippable paths: the only ways a change can avoid running Swift.
# ---------------------------------------------------------------------------
class SkippablePathsTests(unittest.TestCase):
    def test_docs_only_change_skips_swift(self):
        self.assertIs(swift_needed(["docs/architecture.md"]), False)

    def test_nested_docs_file_skips_swift(self):
        self.assertIs(swift_needed(["docs/plans/2026/q4/ci.md"]), False)

    def test_claude_dir_only_change_skips_swift(self):
        self.assertIs(swift_needed([".claude/prds/ci-speedup.md"]), False)

    def test_rust_integration_test_skips_swift(self):
        self.assertIs(swift_needed(["tests/terminal_pane.rs"]), False)

    def test_nested_rust_integration_test_skips_swift(self):
        self.assertIs(swift_needed(["tests/support/helpers/mod.rs"]), False)

    def test_cargo_manifest_lock_and_toolchain_skip_swift(self):
        self.assertIs(
            swift_needed(["Cargo.toml", "Cargo.lock", "rust-toolchain.toml"]), False
        )

    def test_mixed_docs_cargo_lock_and_rust_test_skip_swift(self):
        self.assertIs(
            swift_needed(["docs/a.md", "Cargo.lock", "tests/foo.rs"]), False
        )


# ---------------------------------------------------------------------------
# Default-run: everything not on the skippable list runs Swift.
# ---------------------------------------------------------------------------
class DefaultRunTests(unittest.TestCase):
    def test_empty_change_list_runs_swift(self):
        self.assertIs(swift_needed([]), True)

    def test_mac_app_swift_file_runs_swift(self):
        self.assertIs(swift_needed(["macOS/Nostromo/Data/AppStore.swift"]), True)

    def test_ios_file_runs_swift(self):
        self.assertIs(swift_needed(["iOS/Nostromo/App.swift"]), True)

    def test_an_ios_only_pull_request_selects_the_ios_build_and_tests(self):
        # The shape of an iOS-only PR (Act tier, slice 6: PR #627): the app, the hosted test target,
        # the Xcode project and the Python policy tests. The `ios` gate also gates the
        # `iOS simulator build` job's build and `make ios-test` steps (the job's steps all test it),
        # so this must be true for each part alone and for the whole.
        parts = [
            "iOS/Nostromo/AppSession.swift",
            "iOS/Nostromo/Views/ActGrantSheet.swift",
            "iOS/Nostromo/Info.plist",
            "iOS/Nostromo.xcodeproj/project.pbxproj",
            "iOS/NostromoTests/HostedHarnessTests.swift",
            "tests/ios_policy/test_ios_hosted_chat_policy.py",
        ]
        for path in parts:
            self.assertIs(swift_needed([path]), not path.endswith(".py"), path)
        self.assertIs(swift_needed(parts), True)
        result = run_cli(nul(*parts))
        self.assertEqual(result.returncode, 0)
        # tests/ios_policy/*.py is a Python suite path: no Swift group reads it, so only `ios` is on,
        # with or without that file.
        self.assertEqual(
            result.stdout.splitlines(),
            [b"mac=false", b"kit=false", b"ios=true", b"code=true", b"pymac=false", b"rsmac=false",
             b"bundle=false", b"archive=true"],
        )
        without_python = run_cli(nul(*[p for p in parts if not p.endswith(".py")]))
        self.assertEqual(
            without_python.stdout.splitlines(),
            [b"mac=false", b"kit=false", b"ios=true", b"code=true", b"pymac=false", b"rsmac=false",
             b"bundle=false", b"archive=true"],
        )

    def test_shared_kit_source_runs_swift(self):
        self.assertIs(
            swift_needed(["Shared/NostromoKit/Sources/NostromoKit/Wire.swift"]), True
        )

    def test_package_manifest_runs_swift(self):
        self.assertIs(swift_needed(["Shared/NostromoKit/Package.swift"]), True)

    def test_kit_tests_run_swift(self):
        self.assertIs(
            swift_needed(
                ["Shared/NostromoKit/Tests/NostromoKitTests/MotherCrewWireTests.swift"]
            ),
            True,
        )

    def test_xcode_project_file_runs_swift(self):
        self.assertIs(swift_needed(["macOS/Nostromo.xcodeproj/project.pbxproj"]), True)

    def test_makefile_runs_swift(self):
        self.assertIs(swift_needed(["Makefile"]), True)

    def test_ci_workflow_runs_swift(self):
        self.assertIs(swift_needed([".github/workflows/ci.yml"]), True)

    def test_any_other_github_file_runs_swift(self):
        self.assertIs(swift_needed([".github/dependabot.yml"]), True)

    def test_bin_and_scripts_run_swift(self):
        # "Unknown means run": a script is skippable only when it is on the explicit list, so the
        # scripts a Swift job runs and a script nobody classified keep every Swift job on.
        self.assertIs(swift_needed(["bin/nostromo-dev"]), True)
        self.assertIs(swift_needed(["scripts/ci_changes.py"]), True)
        self.assertIs(swift_needed(["scripts/mac_shards.py"]), True)
        self.assertIs(swift_needed(["scripts/brand_new_script.py"]), True)

    def test_readme_runs_swift(self):
        self.assertIs(swift_needed(["README.md"]), True)

    def test_unknown_root_level_file_runs_swift(self):
        self.assertIs(swift_needed([".swiftlint.yml"]), True)
        self.assertIs(swift_needed(["something-new-nobody-classified"]), True)

    def test_test_fixtures_run_swift(self):
        # Swift tests read tests/fixtures/** (work_query_cases.json, tracker/*,
        # approvals/*, mother-contract/*).
        self.assertIs(swift_needed(["tests/fixtures/work_query_cases.json"]), True)
        self.assertIs(swift_needed(["tests/fixtures/tracker/pane.json"]), True)
        self.assertIs(swift_needed(["tests/fixtures/approvals/q.json"]), True)
        self.assertIs(swift_needed(["tests/fixtures/mother-contract/x.json"]), True)
        # A Rust-only golden regeneration (tests/mother_origin.rs writes it, the
        # Kit tests read it) must still run the Swift jobs.
        self.assertIs(
            swift_needed(["tests/fixtures/mother-v2/mother-jobs-annotated.json"]), True
        )
        self.assertIs(
            swift_needed(
                [
                    "tests/mother_origin.rs",
                    "tests/fixtures/mother-v2/mother-jobs-annotated.json",
                ]
            ),
            True,
        )

    def test_rust_file_inside_fixtures_runs_swift(self):
        self.assertIs(swift_needed(["tests/fixtures/sample.rs"]), True)

    def test_python_suites_under_tests_skip_swift_but_root_level_data_runs_it(self):
        self.assertIs(swift_needed(["tests/ci_policy/test_ci_dispatch.py"]), False)
        self.assertIs(swift_needed(["tests/cases.json"]), True)

    def test_rs_suffix_lookalikes_under_tests_run_swift(self):
        # Only a real `.rs` extension makes a tests/ file skippable.
        self.assertIs(swift_needed(["tests/foo.rsx"]), True)
        self.assertIs(swift_needed(["tests/foo.rs.json"]), True)

    def test_tests_rs_file_is_skippable_control(self):
        # Control for the two lookalikes above.
        self.assertIs(swift_needed(["tests/foo.rs"]), False)

    def test_fixtures_lookalike_dirs_are_not_fixtures(self):
        # Only the exact `tests/fixtures/` directory is carved out. A sibling
        # whose name merely starts with "fixtures" is an ordinary Rust test path.
        self.assertIs(swift_needed(["tests/fixtures-old/x.rs"]), False)
        self.assertIs(swift_needed(["tests/fixtures.rs"]), False)

    def test_cargo_lookalikes_run_swift(self):
        self.assertIs(swift_needed(["Cargo.toml.bak"]), True)
        self.assertIs(swift_needed(["Shared/Cargo.toml"]), True)
        self.assertIs(swift_needed(["Cargo.TOML"]), True)
        self.assertIs(swift_needed(["rust-toolchain"]), True)
        self.assertIs(swift_needed(["rust-toolchain.toml.orig"]), True)


# ---------------------------------------------------------------------------
# src/** and build.rs skip Swift: no Swift test reads the Rust sources any more
# (the source-text guards live in tests/swift_rust_source_guards.rs). The drift
# guard further down fails if a Swift file starts reading them again.
# ---------------------------------------------------------------------------
class SrcAndBuildRsSkipSwiftTests(unittest.TestCase):
    def test_every_path_under_src_skips_swift(self):
        for path in [
            "src/activity/store.rs",
            "src/activity/mod.rs",
            "src/activity/store.rs.bak",
            "src/store.rs",
            "src/lib.rs",
            "src/main.rs",
            "src/bin/nostromd.rs",
            "src/ipc/protocol.rs",
            "src/schema/queries.sql",
            "src/data/fixtures/sample.json",
            "src/anything",
            "src/.hidden",
            "src/ünï/mod.rs",
            "src/with space/日本語.rs",
        ]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), False)

    def test_src_only_change_skips_swift(self):
        self.assertIs(swift_needed(["src/lib.rs"]), False)

    def test_rust_pull_request_shape_skips_swift(self):
        self.assertIs(
            swift_needed(["src/ipc/router.rs", "tests/ws_heartbeat.rs", "Cargo.lock"]),
            False,
        )

    def test_src_among_other_skippable_paths_skips_swift(self):
        self.assertIs(swift_needed(["docs/a.md", "src/lib.rs", "Cargo.lock"]), False)

    def test_build_rs_skips_swift(self):
        self.assertIs(swift_needed(["build.rs"]), False)
        self.assertIs(swift_needed(["build.rs", "src/lib.rs", "Cargo.toml"]), False)

    def test_lookalikes_of_src_still_run_swift(self):
        for path in ["srcs/x.rs", "src-old/lib.rs", "src.rs", "Src/lib.rs", "SRC/lib.rs", "src"]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), True)

    def test_lookalikes_of_build_rs_still_run_swift(self):
        for path in ["build.rs.bak", "sub/build.rs", "Build.rs", "build.rs/x", "build.rsx", "build"]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), True)

    def test_src_with_an_odd_segment_runs_swift(self):
        for path in ["src/../Makefile", "src//lib.rs", "src/./lib.rs", "src\\lib.rs", "/src/lib.rs", "./src/lib.rs"]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), True)

    def test_fixtures_still_run_swift_even_alongside_src(self):
        self.assertIs(swift_needed(["src/lib.rs", "tests/fixtures/x.json"]), True)
        self.assertIs(
            swift_needed(["tests/fixtures/mother-v2/mother-jobs-annotated.json", "src/lib.rs"]),
            True,
        )

    def test_a_swift_path_next_to_src_runs_swift(self):
        self.assertIs(swift_needed(["src/lib.rs", "macOS/Nostromo/Data/AppStore.swift"]), True)
        self.assertIs(swift_needed(["macOS/Nostromo/Data/AppStore.swift", "src/lib.rs"]), True)

    def test_rename_between_src_and_macos_runs_swift(self):
        # `--no-renames` lists both sides.
        self.assertIs(swift_needed(["src/a.rs", "macOS/Nostromo/a.swift"]), True)

    def test_five_thousand_src_paths_skip_swift(self):
        paths = [f"src/generated/mod_{i}.rs" for i in range(5000)]
        self.assertIs(swift_needed(paths), False)
        self.assertIs(swift_needed(paths + ["Shared/NostromoKit/Package.swift"]), True)


# ---------------------------------------------------------------------------
# The `code` gate: Rust fmt/clippy/tests and Python tooling tests. Skippable
# ONLY under docs/ and .claude/, minus the two docs Rust tests read.
# ---------------------------------------------------------------------------
CARVED_OUT_DOCS = ("docs/terminal.md", "docs/mcp/tools.md", "docs/mcp/panes.md")


class CodeGateSkipsDocsOnlyTests(unittest.TestCase):
    def test_docs_only_change_skips_code_jobs(self):
        self.assertIs(code_needed(["docs/architecture.md"]), False)

    def test_nested_and_unicode_docs_skip_code_jobs(self):
        for path in [
            "docs/plans/2026/q4/ci.md",
            "docs/résumé 日本語.md",
            "docs/with space/a b.md",
            "docs/mcp/tracker.md",
            "docs/mcp/other.md",
            "docs/.hidden/x.md",
        ]:
            with self.subTest(path=path):
                self.assertIs(code_needed([path]), False)

    def test_claude_dir_only_change_skips_code_jobs(self):
        self.assertIs(code_needed([".claude/prds/ci-speedup.md"]), False)
        self.assertIs(code_needed([".claude/wip/topic/index.md", ".claude/notes/n.md"]), False)

    def test_docs_and_claude_together_skip_code_jobs(self):
        self.assertIs(code_needed(["docs/a.md", ".claude/b.md"]), False)

    def test_docs_rename_within_docs_skips_both_gates(self):
        paths = ["docs/old.md", "docs/new.md"]
        self.assertIs(swift_needed(paths), False)
        self.assertIs(code_needed(paths), False)

    def test_five_thousand_docs_paths_skip_code_jobs(self):
        self.assertIs(code_needed([f"docs/generated/page-{i}.md" for i in range(5000)]), False)

    def test_five_thousand_docs_paths_plus_one_code_path_run_code_jobs(self):
        paths = [f"docs/generated/page-{i}.md" for i in range(5000)] + ["src/lib.rs"]
        self.assertIs(code_needed(paths), True)
        self.assertIs(code_needed(["Makefile"] + paths), True)

    def test_five_thousand_docs_paths_including_a_carve_out_run_code_jobs(self):
        paths = [f"docs/generated/page-{i}.md" for i in range(2500)]
        paths.append("docs/terminal.md")
        paths += [f"docs/generated/more-{i}.md" for i in range(2500)]
        self.assertIs(code_needed(paths), True)

    def test_input_list_is_not_mutated(self):
        paths = ["docs/a.md", "docs/terminal.md"]
        code_needed(paths)
        self.assertEqual(paths, ["docs/a.md", "docs/terminal.md"])


class CodeGateCarveOutTests(unittest.TestCase):
    """Rust tests read these two docs, so a change to either must run them."""

    def test_each_carved_out_doc_alone_runs_code_jobs(self):
        for path in CARVED_OUT_DOCS:
            with self.subTest(path=path):
                self.assertIs(code_needed([path]), True)

    def test_carved_out_doc_mixed_with_other_docs_runs_code_jobs(self):
        for path in CARVED_OUT_DOCS:
            for others in (["docs/a.md"], [".claude/x.md", "docs/b.md"]):
                with self.subTest(path=path, others=others):
                    self.assertIs(code_needed(others + [path]), True)
                    self.assertIs(code_needed([path] + others), True)
                    self.assertIs(code_needed(others + [path] + others), True)

    def test_both_carved_out_docs_together_run_code_jobs(self):
        self.assertIs(code_needed(list(CARVED_OUT_DOCS)), True)

    def test_a_carved_out_doc_still_skips_swift(self):
        # The Swift gate does not read these docs; only the code gate carves them out.
        for path in CARVED_OUT_DOCS:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), False)

    def test_lookalikes_of_the_carved_out_docs_are_ordinary_docs(self):
        for path in [
            "docs/terminal.md.bak",
            "docs/terminal.mdx",
            "docs/mcp/tools.md/x",
            "docs/Terminal.md",
            "docs/mcp/tools.txt",
            "docs/mcp/terminal.md",
            "docs/mcp/Tools.md",
            "docs/terminal.md/index.md",
            "docs/other/terminal.md",
            "docs/mcp/other/tools.md",
            "docs/tools.md",
            "docs/mcp/tools.md.orig",
        ]:
            with self.subTest(path=path):
                self.assertIs(code_needed([path]), False)

    def test_carve_outs_are_exact_not_prefix_matches(self):
        self.assertIs(code_needed(["docs/terminal.md.bak", "docs/mcp/tools.txt"]), False)

    def test_carve_out_spelled_with_an_odd_segment_runs_code_jobs(self):
        # Odd paths run everything: not because they match the carve-out, but because
        # they are not plain repo-relative names.
        for path in ["docs//terminal.md", "./docs/terminal.md", "docs/./terminal.md", "docs/../docs/terminal.md"]:
            with self.subTest(path=path):
                self.assertIs(code_needed([path]), True)


class CodeGateRunsEverythingElseTests(unittest.TestCase):
    def test_ordinary_repo_paths_run_code_jobs(self):
        for path in [
            "README.md",
            "Makefile",
            "scripts/ci_changes.py",
            "scripts/qa/appctl.py",
            "tests/terminal_pane.rs",
            "tests/support/helpers/mod.rs",
            "tests/fixtures/work_query_cases.json",
            "tests/fixtures/sample.rs",
            "tests/ci_policy/test_ci_dispatch.py",
            "tests/cases.json",
            ".github/workflows/ci.yml",
            ".github/dependabot.yml",
            "src/lib.rs",
            "src/schema/queries.sql",
            "build.rs",
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            "macOS/Nostromo/Data/AppStore.swift",
            "iOS/Nostromo/App.swift",
            "Shared/NostromoKit/Package.swift",
            "bin/nostromo-dev",
            "dist/systemd/nostromd.service",
            ".mother/crew.yml",
            ".swiftlint.yml",
            "something-new-nobody-classified",
        ]:
            with self.subTest(path=path):
                self.assertIs(code_needed([path]), True)

    def test_docs_lookalikes_run_code_jobs(self):
        for path in ["docs-old/x", "docs.md", "docsx/a.md", ".claude-old/x", ".claudex/y.md", ".claude", "docs", "docs/"]:
            with self.subTest(path=path):
                self.assertIs(code_needed([path]), True)

    def test_matching_is_case_sensitive(self):
        for path in ["Docs/readme.md", "DOCS/a.md", ".Claude/x.md", ".CLAUDE/x.md"]:
            with self.subTest(path=path):
                self.assertIs(code_needed([path]), True)

    def test_odd_paths_run_code_jobs(self):
        for path in [
            "docs/../macOS/App.swift",
            "../docs/x",
            "docs/x/..",
            "docs/..",
            "..",
            "/docs/x",
            "./docs/x",
            "docs\\x.md",
            "docs\\..\\macOS",
            "docs/a\\b.md",
            "",
            "docs//x",
            "docs/./x.md",
            ".claude//x",
            ".claude/../Makefile",
        ]:
            with self.subTest(path=path):
                self.assertIs(code_needed([path]), True)

    def test_empty_change_list_runs_code_jobs(self):
        self.assertIs(code_needed([]), True)

    def test_a_malformed_path_among_docs_runs_code_jobs(self):
        self.assertIs(code_needed(["docs/a.md", ""]), True)
        self.assertIs(code_needed(["docs/a.md", "docs//b.md"]), True)

    def test_any_single_non_skippable_path_wins_in_any_position(self):
        docs = ["docs/a.md", ".claude/b.md", "docs/c/d.md"]
        for odd in ["README.md", "src/lib.rs", "tests/foo.rs", "macOS/x.swift", "docs/terminal.md", ""]:
            for pos in range(len(docs) + 1):
                paths = docs[:pos] + [odd] + docs[pos:]
                with self.subTest(odd=odd, pos=pos):
                    self.assertIs(code_needed(paths), True)

    def test_rename_out_of_macos_into_docs_runs_both_gates(self):
        # `git diff --no-renames` lists the old and the new path.
        paths = ["macOS/Nostromo/A.swift", "docs/A.swift"]
        self.assertIs(swift_needed(paths), True)
        self.assertIs(code_needed(paths), True)
        self.assertIs(swift_needed(list(reversed(paths))), True)
        self.assertIs(code_needed(list(reversed(paths))), True)

    def test_rename_out_of_src_into_docs_runs_code_jobs_but_not_swift(self):
        paths = ["src/old.rs", "docs/old.rs.md"]
        self.assertIs(swift_needed(paths), False)
        self.assertIs(code_needed(paths), True)

    def test_rename_out_of_docs_carve_out_runs_code_jobs(self):
        self.assertIs(code_needed(["docs/terminal.md", "docs/terminal-guide.md"]), True)
        self.assertIs(code_needed(["docs/mcp/tools.md", "docs/mcp/tool-list.md"]), True)


class GateTableTests(unittest.TestCase):
    """One row per change shape: (name, changed paths, swift needed, code needed)."""

    CASES = [
        ("rust only: src, rust tests, lockfile",
         ["src/ipc/router.rs", "tests/ws_heartbeat.rs", "Cargo.lock"], False, True),
        ("rust only plus build.rs and manifest",
         ["build.rs", "Cargo.toml", "src/lib.rs"], False, True),
        ("rust plus fixtures",
         ["src/lib.rs", "tests/foo.rs", "tests/fixtures/mother-v2/jobs.json"], True, True),
        ("rust plus swift",
         ["src/ipc/router.rs", "macOS/Nostromo/Data/AppStore.swift"], True, True),
        ("rust plus docs",
         ["src/lib.rs", "docs/ci.md"], False, True),
        ("docs only",
         ["docs/ci.md", "docs/plans/x.md"], False, False),
        ("docs and .claude only",
         ["docs/ci.md", ".claude/notes/n.md"], False, False),
        ("docs only with a carved-out doc",
         ["docs/a.md", "docs/mcp/tools.md"], False, True),
        ("rename out of macOS/ into docs/",
         ["macOS/Nostromo/A.swift", "docs/A.swift"], True, True),
        ("rename within docs/",
         ["docs/old.md", "docs/new.md"], False, False),
        ("python script only",
         ["scripts/ci_changes.py"], True, True),
        ("workflow only",
         [".github/workflows/ci.yml"], True, True),
        ("readme only",
         ["README.md"], True, True),
        ("empty change list",
         [], True, True),
        ("malformed: parent traversal",
         ["docs/../macOS/A.swift"], True, True),
        ("malformed: empty path",
         [""], True, True),
        ("malformed: absolute path",
         ["/docs/a.md"], True, True),
        ("malformed: backslash",
         ["docs\\a.md"], True, True),
        ("malformed: empty segment",
         ["docs//a.md"], True, True),
        ("malformed one among skippable docs",
         ["docs/a.md", "./docs/b.md"], True, True),
    ]

    def test_every_change_shape_gets_the_expected_verdicts(self):
        for name, paths, swift, code in self.CASES:
            with self.subTest(name=name):
                self.assertIs(swift_needed(paths), swift, "swift")
                self.assertIs(code_needed(paths), code, "code")


class PerGroupClassifierTests(unittest.TestCase):
    """Each group skips exactly its own carve-outs; everything unknown runs."""

    def test_mac_skips_ios_except_the_file_a_mac_test_reads(self):
        self.assertIs(mac_needed(["iOS/Nostromo/Views/ActGrantSheet.swift"]), False)
        self.assertIs(mac_needed(["iOS/Nostromo.xcodeproj/project.pbxproj"]), False)
        self.assertIs(mac_needed(["iOS/Nostromo/Views/PerriView.swift"]), True)
        self.assertIs(mac_needed(["macOS/Nostromo/A.swift"]), True)

    def test_kit_skips_both_apps_except_the_file_a_kit_test_reads(self):
        self.assertIs(kit_needed(["macOS/Nostromo/A.swift"]), False)
        self.assertIs(kit_needed(["iOS/Nostromo/A.swift"]), False)
        self.assertIs(kit_needed(["macOS/Nostromo/UI/MotherJobGrouping.swift"]), True)
        self.assertIs(kit_needed(["Shared/NostromoKit/Sources/NostromoKit/Wire.swift"]), True)

    def test_ios_skips_macos(self):
        self.assertIs(ios_needed(["macOS/Nostromo/A.swift"]), False)
        self.assertIs(ios_needed(["macOS/NostromoTests/ATests.swift"]), False)
        self.assertIs(ios_needed(["iOS/Nostromo/A.swift"]), True)

    def test_the_tvos_app_target_runs_the_ios_and_kit_gates_not_mac(self):
        # `tvos-simulator-build` is gated on `ios`: iOS/NostromoTV/** runs ios and kit (TvOSSurfaceTests scans it), not mac.
        for path in ("iOS/NostromoTV/NostromoTVApp.swift", "iOS/NostromoTV/Info.plist",
                     "iOS/NostromoTV/Assets.xcassets/Contents.json", "iOS/NostromoTV/NostromoTV.entitlements"):
            with self.subTest(path=path):
                self.assertIs(ios_needed([path]), True)
                self.assertIs(mac_needed([path]), False)
                self.assertIs(kit_needed([path]), True)

    def test_a_pr_changing_only_the_tv_target_selects_the_kit_group(self):
        # TvOSSurfaceTests scans iOS/NostromoTV for senders, so the Kit job group must run.
        self.assertIs(kit_needed(["iOS/NostromoTV/Wall.swift"]), True)
        self.assertIs(swift_needed(["iOS/NostromoTV/Wall.swift"]), True)
        self.assertIs(kit_needed(["iOS/NostromoTVOther/x.swift"]), False)

    def test_shared_and_other_areas_run_every_group(self):
        for path in ("Shared/A2UI/Package.swift", "Shared/x.swift", "tests/fixtures/a.json", ".github/workflows/ci.yml",
                     "scripts/x.py", "bin/x", "Makefile", "README.md", "dist/x", "infra/x",
                     "tests/fixtures/keep_awake/x.json", "tests/cases.json", "tests/README.md", "tests",
                     "tests/fixtures", "brand-new-dir/x"):
            with self.subTest(path=path):
                self.assertEqual((mac_needed([path]), kit_needed([path]), ios_needed([path])), (True, True, True))

    def test_prefixes_are_case_sensitive_and_need_the_slash(self):
        for path in ("ios/x", "iOSX/y", "macOSfoo", "iOS", "macOS", "MacOS/x"):
            with self.subTest(path=path):
                self.assertEqual((mac_needed([path]), kit_needed([path]), ios_needed([path])), (True, True, True))

    def test_malformed_paths_are_never_skippable_for_any_group(self):
        for path in ("macOS/../src/x", "/abs", "./macOS/x", "macOS//x", "iOS\\x", ""):
            with self.subTest(path=path):
                self.assertEqual((mac_needed([path]), kit_needed([path]), ios_needed([path])), (True, True, True))

    def test_swift_jobs_needed_is_the_union_of_the_three_groups(self):
        for paths in (["macOS/A.swift"], ["iOS/A.swift"], ["docs/a.md"], ["src/lib.rs"], [], ["Shared/x"]):
            with self.subTest(paths=paths):
                expected = mac_needed(paths) or kit_needed(paths) or ios_needed(paths)
                self.assertIs(swift_needed(paths), expected)

    def test_an_ios_only_composer_change_selects_the_kit_group(self):
        for path in ("iOS/Nostromo/Views/HostedChatComposer.swift", "iOS/Nostromo/Views/HostedChatView.swift"):
            with self.subTest(path=path):
                self.assertTrue(kit_needed([path]))
                self.assertTrue(ios_needed([path]))
                self.assertFalse(mac_needed([path]))

    def test_the_carve_out_sets_are_exactly_the_known_reads(self):
        m = _mod()
        self.assertEqual(m._MAC_READS_FROM_IOS, frozenset(["iOS/Nostromo/Views/PerriView.swift"]))
        self.assertEqual(
            m._KIT_READS_FROM_APPS,
            frozenset(
                [
                    "macOS/Nostromo/UI/MotherJobGrouping.swift",
                    "iOS/Nostromo/Views/ApprovalCardView.swift",
                    "iOS/Nostromo/Views/ApprovalReaderView.swift",
                    "iOS/NostromoTV",
                    "iOS/Nostromo/Views/HostedChatView.swift",
                    "iOS/Nostromo/Views/HostedChatComposer.swift",
                ]
            ),
        )
        self.assertEqual(m._IOS_READS_FROM_MAC, frozenset())
        self.assertEqual(
            m._KIT_READS_FROM_SRC, frozenset(["src/approvals/device.rs", "src/approvals/display.rs"])
        )

    def test_rust_files_a_kit_test_reads_run_kit_but_not_the_other_groups(self):
        for path in ("src/approvals/device.rs", "src/approvals/display.rs"):
            with self.subTest(path=path):
                self.assertTrue(kit_needed([path]))
                self.assertFalse(mac_needed([path]))
                self.assertFalse(ios_needed([path]))
        self.assertFalse(kit_needed(["src/approvals/other.rs"]))


PR_662_PATHS = [
    "macOS/Nostromo.xcodeproj/project.pbxproj",
    "macOS/Nostromo/Data/AppStore.swift",
    "macOS/Nostromo/Data/StandupStore.swift",
    "macOS/Nostromo/Data/TeriViewState.swift",
    "macOS/Nostromo/UI/Settings/ShortcutCatalog.swift",
    "macOS/Nostromo/UI/Views/StandupCopyText.swift",
    "macOS/Nostromo/UI/Views/StandupDetailView.swift",
    "macOS/Nostromo/UI/Views/TeriStandupTab.swift",
    "macOS/Nostromo/UI/Views/TeriSurfaceView.swift",
    "macOS/NostromoTests/StandupCopyTextTests.swift",
    "macOS/NostromoTests/StandupHardeningTests.swift",
    "macOS/NostromoTests/TeriStandupHistoryTests.swift",
    "macOS/NostromoTests/TeriStandupTabTests.swift",
    "tests/fixtures/standup/copy/report-f01.txt",
    "tests/fixtures/standup/copy/section-carefeed.txt",
    "tests/fixtures/standup/copy/section-reviews.txt",
]


class FixtureAndSuiteClassifierTests(unittest.TestCase):
    """Rules F1-F4 and P1: fixtures by reader, Python suites skippable."""

    def verdicts(self, path):
        return (mac_needed([path]), kit_needed([path]), ios_needed([path]))

    def test_a_mapped_fixture_key_is_needed_exactly_by_the_groups_that_read_it(self):
        module = _mod()
        for key, groups in module._FIXTURE_READERS.items():
            with self.subTest(key=key):
                want = tuple(g in groups for g in ("mac", "kit", "ios"))
                self.assertEqual(self.verdicts("tests/fixtures/%s/deep/x.json" % key), want)

    def test_the_key_is_the_first_segment_whatever_the_depth(self):
        self.assertEqual(self.verdicts("tests/fixtures/standup/copy/x.txt"), (True, False, False))
        self.assertEqual(self.verdicts("tests/fixtures/standup/x.txt"), (True, False, False))

    def test_a_root_fixture_file_is_its_own_key(self):
        self.assertEqual(self.verdicts("tests/fixtures/work_query_cases.json"), (True, False, False))
        self.assertEqual(self.verdicts("tests/fixtures/focus_layout_split.json"), (False, False, False))
        self.assertEqual(self.verdicts("tests/fixtures/new_file.json"), (True, True, True))

    def test_keys_no_swift_file_reads_skip_every_group(self):
        for key in _mod()._FIXTURES_NOT_READ_BY_SWIFT:
            with self.subTest(key=key):
                self.assertEqual(self.verdicts("tests/fixtures/%s/x.json" % key), (False, False, False))

    def test_an_unclassified_key_runs_every_group(self):
        for path in ("tests/fixtures/keep_awake/x.json", "tests/fixtures/device_sharing/a/b.json"):
            with self.subTest(path=path):
                self.assertEqual(self.verdicts(path), (True, True, True))

    def test_the_bare_fixtures_directory_and_lookalikes_run_every_group(self):
        for path in ("tests/fixtures", "tests/fixtures/", "tests/fixtures/../x", "tests/fixtures//x",
                     "tests/fixtures/./standup/x", "tests/fixtures/standup/../x/../.."):
            with self.subTest(path=path):
                self.assertEqual(self.verdicts(path), (True, True, True))

    def test_the_two_constants_do_not_overlap(self):
        module = _mod()
        self.assertEqual(set(module._FIXTURE_READERS) & set(module._FIXTURES_NOT_READ_BY_SWIFT), set())

    def test_every_mapped_group_is_a_real_group(self):
        for key, groups in _mod()._FIXTURE_READERS.items():
            with self.subTest(key=key):
                self.assertTrue(groups)
                self.assertLessEqual(set(groups), {"mac", "kit", "ios"})

    def test_a_fixture_change_always_runs_the_code_jobs(self):
        for path in ("tests/fixtures/huey/x.json", "tests/fixtures/standup/x.json", "tests/fixtures/new/x"):
            with self.subTest(path=path):
                self.assertIs(code_needed([path]), True)

    def test_a_rust_file_inside_an_unclassified_fixture_directory_still_runs_every_group(self):
        self.assertEqual(self.verdicts("tests/fixtures/sample.rs"), (True, True, True))
        self.assertEqual(self.verdicts("tests/fixtures/keep_awake/x.rs"), (True, True, True))

    def test_python_suite_paths_skip_every_group(self):
        for path in ("tests/ios_policy/test_x.py", "tests/ci_remote/fixtures/run.json",
                     "tests/launch_smoke/x.sh", "tests/a/b/c/d.txt", "tests/foo.py"):
            with self.subTest(path=path):
                self.assertEqual(self.verdicts(path), (False, False, False))
                self.assertIs(code_needed([path]), True)

    def test_other_root_level_tests_files_and_the_bare_directory_run_every_group(self):
        for path in ("tests/cases.json", "tests/foo.rsx", "tests/README.md", "tests/foo.py.json", "tests"):
            with self.subTest(path=path):
                self.assertEqual(self.verdicts(path), (True, True, True))

    def test_a_suite_lookalike_directory_runs_every_group(self):
        for path in ("tests-old/x/y.py", "Tests/ios_policy/test_x.py", "testsx/a/b.py"):
            with self.subTest(path=path):
                self.assertEqual(self.verdicts(path), (True, True, True))

    def test_scripts_workflows_makefile_and_bin_still_run_every_group(self):
        for path in ("scripts/x.py", ".github/workflows/ci.yml", "Makefile", "bin/x", "scripts/ci_changes.py",
                     "scripts/mac_shards.py", "scripts/brand_new_script.py", "scripts/newdir/x.sh"):
            with self.subTest(path=path):
                self.assertEqual(self.verdicts(path), (True, True, True))

    def test_the_cli_prints_five_lines_for_pr_662_and_a_typical_ios_pr(self):
        out = run_cli(nul(*PR_662_PATHS)).stdout.decode().splitlines()
        self.assertEqual(out[:5], ["mac=true", "kit=false", "ios=false", "code=true", "pymac=false"])
        self.assertRegex(out[5], r"^rsmac=(true|false)$")
        ios = ["iOS/Nostromo/Views/X.swift", "iOS/Nostromo.xcodeproj/project.pbxproj", "tests/ios_policy/test_x.py"]
        out = run_cli(nul(*ios)).stdout.decode().splitlines()
        self.assertEqual(out[:5], ["mac=false", "kit=false", "ios=true", "code=true", "pymac=false"])
        self.assertEqual(out[5], "rsmac=false")


class GroupGateTableTests(unittest.TestCase):
    """The truth table of docs/ci.md: (row, changed paths, mac, kit, ios, code).

    Rows 1-18 are the first table (#659); rows 19-36 are rows N1-N18 of the fixture / Python-suite
    table (row 19 + k - 1 is N<k>); rows 37-41 are the script, icon and root-file carve-outs
    (`SwiftGateCarveOutTests` below pins the pymac and rsmac columns of the same shapes)."""

    T, F = True, False
    CASES = [
        (1, ["macOS/Nostromo/UI/X.swift", "docs/a.md"], T, F, F, T),
        (2, ["macOS/NostromoTests/XTests.swift", "macOS/ci/mac-shards.json"], T, F, F, T),
        (3, ["iOS/Nostromo/Views/ActGrantSheet.swift", "iOS/Nostromo.xcodeproj/project.pbxproj"], F, F, T, T),
        (4, ["macOS/Nostromo/A.swift", "iOS/Nostromo/B.swift"], T, F, T, T),
        (5, ["Shared/NostromoKit/Sources/NostromoKit/Wire.swift"], T, T, T, T),
        (6, ["src/lib.rs", "tests/foo.rs"], F, F, F, T),
        (7, ["docs/ci.md"], F, F, F, F),
        (8, ["macOS/Nostromo/A.swift", "src/lib.rs"], T, F, F, T),
        (9, ["iOS/Nostromo/Views/PerriView.swift"], T, F, T, T),
        (10, ["macOS/Nostromo/UI/MotherJobGrouping.swift"], T, T, F, T),
        (11, ["iOS/Nostromo/X.swift", "tests/fixtures/a.json"], T, T, T, T),
        (12, ["iOS/Nostromo/X.swift", "tests/ios_policy/test_y.py"], F, F, T, T),
        (13, ["macOS/X.swift", ".github/workflows/ci.yml"], T, T, T, T),
        (13, ["macOS/X.swift", "scripts/x.py"], T, T, T, T),
        (13, ["macOS/X.swift", "Makefile"], T, T, T, T),
        (13, ["macOS/X.swift", "README.md"], T, T, T, T),
        (13, ["macOS/X.swift", "bin/x"], T, T, T, T),
        (14, ["macOS/A.swift", "iOS/A.swift"], T, F, T, T),
        (15, [], T, T, T, T),
        (16, ["macOS/../src/x", "/abs", "./macOS/x", "macOS//x", "ios/x", "iOSX/y"], T, T, T, T),
        (17, ["Shared/A2UI/Package.swift"], T, T, T, T),
        (18, ["iOS/NostromoNotificationService/X.swift"], F, F, T, T),
        # Rows N1-N18 of the fixture / Python-suite table (docs/ci.md). Numbers continue from 19.
        (19, PR_662_PATHS, T, F, F, T),
        (20, ["iOS/Nostromo/Views/X.swift", "iOS/Nostromo.xcodeproj/project.pbxproj", "tests/ios_policy/test_x.py"],
         F, F, T, T),
        (21, ["tests/ci_policy/test_ci_changes.py"], F, F, F, T),
        (22, ["tests/ci_remote/fixtures/run.json"], F, F, F, T),
        (23, ["tests/fixtures/a2ui/x.json"], T, T, F, T),
        (24, ["tests/fixtures/standup/wire/x.json"], T, F, F, T),
        (25, ["tests/fixtures/approvals/x.json"], F, T, F, T),
        (26, ["tests/fixtures/hosts/chat/x.json"], T, T, F, T),
        (27, ["tests/fixtures/huey/x.json"], F, F, F, T),
        (28, ["tests/fixtures/keep_awake/x.json"], T, T, T, T),
        (29, ["tests/fixtures/work_query_cases.json"], T, F, F, T),
        (30, ["tests/fixtures/new_file.json"], T, T, T, T),
        (31, ["tests/fixtures"], T, T, T, T),
        (31, ["tests/fixtures/../x"], T, T, T, T),
        (32, ["src/standup/x.rs", "tests/standup_wire_golden.rs", "tests/fixtures/standup/wire/frame.json"],
         T, F, F, T),
        (33, ["tests/fixtures/act/x.json", "src/x.rs"], T, T, F, T),
        (34, ["tests/cases.json"], T, T, T, T),
        (34, ["tests/README.md"], T, T, T, T),
        (34, ["tests"], T, T, T, T),
        (35, ["tests/foo.py"], F, F, F, T),
        (36, ["tests/ios_policy/test_x.py", "scripts/x.py"], T, T, T, T),
        # Rows 37-41: scripts no Swift job reads, the icon sources and `.gitignore`.
        (37, ["scripts/ci_remote.py"], F, F, F, T),
        (37, ["scripts/qa/lib/x.sh"], F, F, F, T),
        (37, ["scripts/tracker/tests/test_x.py"], F, F, F, T),
        (37, ["scripts/ci_remote.py", "scripts/debug/space-watch.sh", ".gitignore"], F, F, F, T),
        (38, ["scripts/ci_changes.py"], T, T, T, T),
        (38, ["scripts/mac_shards.py"], T, T, T, T),
        (38, ["scripts/brand_new_script.py"], T, T, T, T),
        (38, ["scripts/newdir/x.sh"], T, T, T, T),
        (38, ["scripts", "Scripts/ci_remote.py", "scripts/qa"], T, T, T, T),
        (38, ["scripts/ci_remote.py", "scripts/brand_new_script.py"], T, T, T, T),
        (39, ["macOS/icon/nostromo-icon.svg"], F, F, F, T),
        (39, ["macOS/icon/preview/small-sizes-8x.png", "macOS/icon/build-icon.sh"], F, F, F, T),
        (39, ["macOS/icon"], T, F, F, T),
        (39, ["macOS/iconx/a"], T, F, F, T),
        (40, [".gitignore"], F, F, F, T),
        (40, ["macOS/.gitignore"], T, F, F, T),
        (40, ["README.md"], T, T, T, T),
        (40, ["README.md.bak"], T, T, T, T),
        (40, ["readme.md"], T, T, T, T),
        (41, ["scripts/ci_remote.py", "macOS/Nostromo/X.swift"], T, F, F, T),
        (41, ["README.md", "Shared/NostromoKit/Sources/X.swift"], T, T, T, T),
        (41, ["macOS/icon/x.svg", "iOS/Nostromo/X.swift"], F, F, T, T),
        (41, [".gitignore", "scripts/ci_remote.py", "iOS/Nostromo/X.swift"], F, F, T, T),
        # The `main` run scripts: two are run by the `changes` job (everything), two by their own workflows.
        (38, ["scripts/ci_push_base.py"], T, T, T, T),
        (38, ["scripts/ci_main_runs.py"], T, T, T, T),
        (37, ["scripts/ci_scheduled_full.py"], F, F, F, T),
        (37, ["scripts/ci_main_alert.py"], F, F, F, T),
        (37, ["scripts/ci_main_unverified.py"], F, F, F, T),
    ]

    def test_every_row_gets_the_expected_verdicts(self):
        self.assertEqual({c[0] for c in self.CASES}, set(range(1, 42)))
        for row, paths, mac, kit, ios, code in self.CASES:
            with self.subTest(row=row, paths=paths):
                self.assertEqual(
                    (mac_needed(paths), kit_needed(paths), ios_needed(paths), code_needed(paths)),
                    (mac, kit, ios, code),
                )

    def test_the_cli_agrees_with_the_functions_for_every_row(self):
        for row, paths, mac, kit, ios, code in self.CASES:
            with self.subTest(row=row):
                out = run_cli(nul(*paths)).stdout.decode().splitlines()
                want = ["%s=%s" % (n, "true" if v else "false")
                        for n, v in zip(CLI_OUTPUTS,
                                        (mac, kit, ios, code, pymac_needed(paths), rsmac_needed(paths),
                                         bundle_needed(paths), archive_needed(paths)))]
                self.assertEqual(out, want)


# Changed-path lists of three merged pull requests, as `gh pr view <n> --json files` lists them
# (hardcoded: the test never reads git or GitHub).
# #664 feat(daemon): device approvals, signed Allow once / Deny from an accepted Act phone. It touches the
# README, so the macOS-only Python job does run for it as filed; PR_664_WITHOUT_README is the same change
# without that one path.
PR_664_PATHS = [
    "README.md",
    "docs/device-approvals.md",
    "macOS/Nostromo/Data/DeviceAdminModel.swift",
    "macOS/NostromoTests/DeviceActivityViewModelTests.swift",
    "src/approvals/audit.rs",
    "src/approvals/broker.rs",
    "src/approvals/device.rs",
    "src/approvals/device_rules.rs",
    "src/approvals/device_rules_tests.rs",
    "src/approvals/display.rs",
    "src/approvals/mod.rs",
    "src/approvals/wire.rs",
    "src/bin/nostromd.rs",
    "src/config.rs",
    "src/config/edit.rs",
    "src/ipc/act/activity_log.rs",
    "src/ipc/act/attach_view.rs",
    "src/ipc/act/executor.rs",
    "src/ipc/act/executor_approve_tests.rs",
    "src/ipc/act/executor_tests.rs",
    "src/ipc/act/mod.rs",
    "src/ipc/act/primary.rs",
    "src/ipc/act/primary_tests.rs",
    "src/ipc/act/rules.rs",
    "src/ipc/chat_safe.rs",
    "src/ipc/device_approvals.rs",
    "src/ipc/device_hub.rs",
    "src/ipc/mod.rs",
    "src/ipc/peer.rs",
    "src/ipc/protocol.rs",
    "src/ipc/router.rs",
    "src/ipc/server.rs",
    "src/ipc/uplink.rs",
    "src/ipc/uplink_gate_tests.rs",
    "src/ipc/uplink_redact.rs",
    "src/ipc/ws.rs",
    "tests/act_approvals.rs",
    "tests/act_approvals_golden.rs",
    "tests/act_questions.rs",
    "tests/act_send.rs",
    "tests/act_wire_golden.rs",
    "tests/approval_cards_privacy.rs",
    "tests/approvals_device_answer.rs",
    "tests/approvals_unreadable.rs",
    "tests/chat_wire_golden.rs",
    "tests/fixtures/act/activity-vocabulary.json",
    "tests/fixtures/act/approval-card-digest-bash-extras.json",
    "tests/fixtures/act/approval-card-digest-edit.json",
    "tests/fixtures/act/approval-card-digest-heredoc.json",
    "tests/fixtures/act/approval-card-digest-non-ascii.json",
    "tests/fixtures/act/approval-card-digest-plain-bash.json",
    "tests/fixtures/act/approval-card-digest-rlo.json",
    "tests/fixtures/act/approval-card-digest-text-omitted.json",
    "tests/fixtures/act/approve-signed-bytes.json",
    "tests/fixtures/act/client-device-act-approve.json",
    "tests/fixtures/act/client-device-approvals-set.json",
    "tests/fixtures/act/server-approval-resolved-by-device.json",
    "tests/fixtures/act/server-device-act-result-approve.json",
    "tests/fixtures/act/server-device-approvals-state.json",
    "tests/fixtures/act/server-session-approval-card.json",
    "tests/fixtures/act/server-session-device-gate-approvals.json",
    "tests/ipc_peer_gating.rs",
    "tests/ipc_session_bridge.rs",
    "tests/ipc_ws_transport.rs",
    "tests/merged_turns_wire.rs",
    "tests/phi_single_resolution.rs",
    "tests/satellite_primary.rs",
    "tests/session_host_integration.rs",
    "tests/session_queue_wire.rs",
    "tests/session_sharing_privacy.rs",
    "tests/support/act_world.rs",
    "tests/support/approvals_helpers.rs",
    "tests/support/fake_claude_perm.py",
    "tests/terminal_follow.rs",
    "tests/tokyo_device_sharing.rs",
    "tests/uplink_chat.rs",
    "tests/uplink_egress.rs",
    "tests/uplink_roundtrip.rs",
]
PR_664_WITHOUT_README = [p for p in PR_664_PATHS if p != "README.md"]
# #666 ci: the Python tooling tests split into a Linux part and a macOS-only part (this very change).
PR_666_PATHS = [
    "docs/ci.md",
    "scripts/ci_changes.py",
    "scripts/ci_remote.py",
    "tests/ci_policy/test_changes_job_classify_step.py",
    "tests/ci_policy/test_ci_changes.py",
    "tests/ci_remote/test_ci_remote.py",
]


def pymac_gate_rows():
    """(name, changed paths, pymac, code). Rows listing several single-path alternatives are
    expanded by the test, so each path is also judged alone."""
    T, F = True, False
    return [
        ("docs only", ["docs/ci.md"], F, F),
        ("rust source and rust test", ["src/lib.rs", "tests/foo.rs"], F, T),
        ("PR 664 without its README change", PR_664_WITHOUT_README, F, T),
        ("PR 664 as filed (the README keeps the macOS-only job on)", PR_664_PATHS, T, T),
        ("PR 662 (Mac app, its tests, the project and fixtures)", PR_662_PATHS, F, T),
        ("iOS source and an ios_policy test",
         ["iOS/Nostromo/X.swift", "tests/ios_policy/test_x.py"], F, T),
        ("Shared kit source", ["Shared/NostromoKit/Sources/X.swift"], F, T),
        ("an unregistered Python suite", ["tests/ci_policy/test_ci_changes.py"], F, T),
        ("operator_pin, a registered suite", ["tests/operator_pin/test_operator_pin.py"], T, T),
        ("restart_guard, a registered suite", ["tests/restart_guard/test_restart_guard.py"], T, T),
        ("transcript_load, a registered suite", ["tests/transcript_load/x.py"], T, T),
        ("the registry itself", ["tests/python_platforms.py"], T, T),
        ("the operator signing script", ["scripts/sign-operator-app.sh"], T, T),
        ("the classifier script", ["scripts/ci_changes.py"], T, T),
        ("a bin script", ["bin/nostromo-doctor"], T, T),
        ("the Makefile", ["Makefile"], T, T),
        ("the workflow", [".github/workflows/ci.yml"], T, T),
        ("the awk script under test", ["macOS/scripts/ps-time-seconds.awk"], T, T),
        ("the Mac shard list", ["macOS/ci/mac-shards.json"], T, T),
        ("the README", ["README.md"], T, T),
        ("an unknown root file", ["something-new-at-the-root.txt"], T, T),
        ("an empty change list", [], T, T),
        ("malformed: ./ prefix", ["./x"], T, T),
        ("malformed: empty segment", ["a//b"], T, T),
        ("malformed: absolute", ["/abs"], T, T),
        ("PR 666 (this change)", PR_666_PATHS, T, T),
    ]


def pymac_implication_violations(rows, pymac_fn, code_fn):
    """Rows where pymac is on but code is off: the macOS job would run without the Linux one."""
    return [name for name, paths, _p, _c in rows if pymac_fn(paths) and not code_fn(paths)]


class PymacGateTableTests(unittest.TestCase):
    """The truth table of the `pymac` gate (docs/ci.md): which changes need `Python tooling tests
    (macOS-only set)`. Each row is (changed paths, pymac, code); pymac implies code on every row."""

    def test_every_row_gets_the_expected_pymac_and_code_verdicts(self):
        for name, paths, pymac, code in pymac_gate_rows():
            with self.subTest(row=name):
                self.assertIs(pymac_needed(paths), pymac, "pymac")
                self.assertIs(code_needed(paths), code, "code")

    def test_pymac_implies_code_on_every_row(self):
        rows = pymac_gate_rows()
        self.assertEqual(pymac_implication_violations(rows, pymac_needed, code_needed), [])
        for name, paths, pymac, code in rows:
            with self.subTest(row=name):
                self.assertTrue(code or not pymac, "the table itself has pymac without code")

    def test_pymac_implies_code_for_every_single_path_of_every_row(self):
        for name, paths, _pymac, _code in pymac_gate_rows():
            for path in paths:
                with self.subTest(row=name, path=path):
                    self.assertTrue(code_needed([path]) or not pymac_needed([path]))

    def test_the_implication_check_can_fail(self):
        rows = pymac_gate_rows()
        always = lambda _paths: True  # noqa: E731
        never = lambda _paths: False  # noqa: E731
        self.assertTrue(pymac_implication_violations(rows, always, never))
        self.assertTrue(pymac_implication_violations(rows, always, lambda paths: paths != ["docs/ci.md"]))

    def test_one_path_that_needs_the_job_among_skippable_ones_turns_it_on(self):
        skippable = ["docs/ci.md", "src/lib.rs", "macOS/Nostromo/UI/X.swift", "iOS/Nostromo/X.swift",
                     "tests/fixtures/standup/copy/a.txt", "tests/ios_policy/test_x.py"]
        self.assertIs(pymac_needed(skippable), False)
        for needing in ("tests/operator_pin/test_x.py", "Makefile", "scripts/x.sh", "README.md"):
            with self.subTest(path=needing):
                self.assertIs(pymac_needed(skippable + [needing]), True)
                self.assertIs(pymac_needed([needing] + skippable), True)

    def test_every_registered_python_suite_turns_it_on_for_any_file_under_it(self):
        for suite in _mod()._PYMAC_SUITES:
            for name in ("test_x.py", "fixtures/data.json", "helper.sh"):
                with self.subTest(suite=suite, name=name):
                    self.assertIs(pymac_needed([suite + "/" + name]), True)

    def test_a_suite_name_lookalike_is_not_a_registered_suite(self):
        # `tests/operator_pin_extra/` is a different directory: another suite's tests, skippable.
        self.assertIs(pymac_needed(["tests/operator_pin_extra/test_x.py"]), False)
        self.assertIs(pymac_needed(["tests/operator_pin"]), True)

    def test_the_cli_prints_the_table_verdicts_on_the_fifth_line(self):
        for name, paths, pymac, code in pymac_gate_rows():
            with self.subTest(row=name):
                lines = run_cli(nul(*paths)).stdout.decode().splitlines()
                self.assertEqual(lines[3:5], ["code=" + ("true" if code else "false"),
                                              "pymac=" + ("true" if pymac else "false")])


class RealPullRequestShapeTests(unittest.TestCase):
    """Changed-path lists lifted from this repository's merged history (hardcoded:
    the test never reads git). Each comment names the commit the list came from."""

    # Rust-only: src, Rust integration tests, a test support file.
    # 1b74f962 fix(authored-prs): consistent GitHub rate-limit handling on merge, enqueue and repeated secondary limits (#545)
    RUST_ONLY_AUTHORED_PRS = [
        "src/data/authored_prs/engine.rs",
        "src/data/authored_prs/github.rs",
        "src/data/authored_prs/merge.rs",
        "tests/authored_prs_budget.rs",
        "tests/authored_prs_merge.rs",
        "tests/authored_prs_verdicts.rs",
        "tests/support/authored_prs_rig.rs",
    ]
    # 6688eb10 fix(model-switch): leave Applying before answering the requester (#537)
    RUST_ONLY_MODEL_SWITCH = [
        "src/ipc/session_manager/mod.rs",
        "src/ipc/session_manager/model_switch.rs",
    ]
    # 1a685509 Root-cause two Rust test flakes: huey run gate probe race and claude_login baseline races (#530)
    RUST_ONLY_FLAKES = ["src/huey/mod.rs", "tests/claude_login.rs"]
    # 5eac868a Review leftovers sweep 2 (Rust): Jira identity, 403 body check, ticket client redirects, spawn wire test (#510)
    RUST_ONLY_SWEEP = [
        "src/bin/nostromd.rs",
        "src/data/authored_prs/github.rs",
        "src/data/authored_prs/merge.rs",
        "src/data/authored_prs/safe_read.rs",
        "src/data/tickets/jira.rs",
        "src/data/tickets/jira_projects.rs",
        "src/data/work/jira.rs",
        "src/ipc/server.rs",
        "tests/approvals_wire.rs",
        "tests/authored_prs_budget.rs",
        "tests/authored_prs_merge.rs",
        "tests/authored_prs_verdicts.rs",
        "tests/support/authored_prs_rig.rs",
        "tests/work_jira.rs",
    ]
    # 02415e16 Tracker hardening: pin mutation proofs, undo-guard gap test, docs wording (#546)
    RUST_PLUS_ORDINARY_DOC = [
        "docs/mcp/tracker.md",
        "tests/tracker_concurrency.rs",
        "tests/tracker_two_way.rs",
    ]
    # 03a72458 perri.record_verdict: verify an approval against GitHub's live head, not the poller's snapshot (#493)
    RUST_PLUS_CARVED_OUT_DOC = [
        "docs/authored-prs.md",
        "docs/mcp/tools.md",
        "src/data/authored_prs/actions.rs",
        "src/data/authored_prs/merge.rs",
        "src/mcp/tools/perri_verdict.rs",
        "tests/authored_prs_merge.rs",
        "tests/authored_prs_verdicts.rs",
        "tests/mcp_perri_record_verdict.rs",
    ]
    # f06ba51f docs: test time and value audit (read-only, nothing changed) (#523)
    DOCS_ONLY_SINGLE = ["docs/test-time-audit.md"]
    # 4cafd5e8 docs(prds): operator answers to open questions 3 and 5 (Fred on Sendai reads Google; calendar stays home) (#527)
    DOCS_ONLY_PLANS = [
        "docs/plans/backplane-sequencing.md",
        "docs/plans/backplane/W10-satellite-uplink.md",
        "docs/prds/daemon-pairing-flow.md",
        "docs/prds/push-relay.md",
        "docs/visions/ipad.md",
        "docs/visions/iphone.md",
    ]
    # bfb58f02 docs(backplane): refresh W9-W16 plans against main 8f0328b9 (readiness, B11 merge gate, wire at 98 verbs) (#520)
    DOCS_ONLY_REFRESH = [
        "docs/plans/backplane-sequencing.md",
        "docs/plans/backplane/W10-satellite-uplink.md",
        "docs/plans/backplane/W11-ios-ws-client.md",
        "docs/plans/backplane/W12-seq-resume.md",
        "docs/plans/backplane/W13-push-relay.md",
        "docs/plans/backplane/W14-linux-primary.md",
        "docs/plans/backplane/W15-mac-device-admin.md",
        "docs/plans/backplane/W16-ios-push-enrichment.md",
        "docs/plans/backplane/W9-ws-transport.md",
        "docs/plans/platform-evolution-sequencing.md",
        "docs/prds/daemon-pairing-flow.md",
        "docs/prds/push-relay.md",
    ]
    # b0add1a4 Backplane leftovers: Hello deadline, guard tests, uplink gaps, push status (#550)
    MIXED_RUST_AND_SWIFT = [
        "docs/plans/backplane/W12-seq-resume.md",
        "docs/push-enrichment.md",
        "macOS/NostromoTests/DeviceAdminModelTests.swift",
        "macOS/NostromoTests/DeviceWireDecodingTests.swift",
        "src/ipc/router.rs",
        "src/ipc/server.rs",
        "src/ipc/uplink.rs",
        "src/ipc/ws.rs",
        "src/push/mod.rs",
        "src/push/wire.rs",
        "tests/push_engine.rs",
        "tests/push_wire.rs",
        "tests/seq_resume.rs",
        "tests/support/ws_rig.rs",
        "tests/uplink_roundtrip.rs",
        "tests/ws_heartbeat.rs",
    ]
    # 8f223b1b W11 slice 2: hosted focuses, Perri and decisions on the phone, with an All / Work / Personal / per-host filter (#554)
    SWIFT_PLUS_FIXTURES = [
        "Shared/NostromoKit/Sources/NostromoKit/NeedsYou/ReasonPhrases.swift",
        "Shared/NostromoKit/Sources/NostromoKit/Store/DaemonStore.swift",
        "Shared/NostromoKit/Tests/NostromoKitTests/HostScopeTests.swift",
        "iOS/Nostromo.xcodeproj/project.pbxproj",
        "iOS/Nostromo/Views/FocusListView.swift",
        "tests/fixtures/hosts/approval_pending.personal.json",
        "tests/fixtures/hosts/approval_pending.work.json",
        "tests/ios_policy/test_ios_backplane_policy.py",
    ]
    # 1d30909a Review leftovers sweep 2 (Mac): command end states, deterministic copy-timer test, wire/wiring/404 tests (#518)
    MAC_ONLY = [
        "macOS/Nostromo.xcodeproj/project.pbxproj",
        "macOS/Nostromo/Data/ChatModels.swift",
        "macOS/Nostromo/Data/ChatSession.swift",
        "macOS/Nostromo/UI/Views/MarkdownCardView.swift",
        "macOS/NostromoTests/CodeCopyButtonTests.swift",
    ]
    # aa44b92a chore: refresh vendored Mother contract fixtures (0a38549) (#463): Rust-only on its face, the Kit tests read these
    FIXTURES_ONLY = [
        "tests/fixtures/mother-contract/MANIFEST.json",
        "tests/fixtures/mother-contract/gate_hold_answered.ndjson",
        "tests/fixtures/mother-contract/ipc_mother_jobs.golden.json",
        "tests/fixtures/mother-contract/limiter_block.json",
    ]
    # 9515c089 ci: run skipped Swift jobs on Linux so docs-only PRs need no macOS runner (#524)
    CI_WORKFLOW_CHANGE = [
        ".github/workflows/ci.yml",
        "docs/ci.md",
        "tests/ci_policy/test_ci_dispatch.py",
        "tests/ci_policy/test_linux_runner_pin.py",
        "tests/ci_policy/test_swift_runner_choice.py",
    ]
    # 4e256e47 feat(daemon): package nostromd as a Linux primary (systemd user unit) [W14] (#525)
    BUILD_FILES_AND_RUST = [
        ".github/workflows/ci.yml",
        "Makefile",
        "README.md",
        "dist/systemd/nostromd.service",
        "docs/ci.md",
        "src/bin/nostromd.rs",
        "src/mother/mod.rs",
        "tests/linux_startup.rs",
        "tests/restart_guard/test_restart_guard.py",
    ]
    # a8338c6e Rust flake leftovers: lib log capture, ... nostromo-app --since (#551): a bin/ script and a Python test ride along
    RUST_PLUS_BIN_AND_PYTHON = [
        "bin/nostromo-app",
        "src/approvals/broker.rs",
        "src/lib.rs",
        "src/test_log.rs",
        "tests/app_control/test_nostromo_app_cli.py",
        "tests/approvals_session_rules.rs",
        "tests/support/authored_prs_rig.rs",
    ]
    # d191dd4d chore(mother): raise python-test and swift-ci gate timeouts (#519)
    UNKNOWN_ROOT_DIR = [".mother/crew.yml", "docs/ci.md", "docs/mother-crew.md", "tests/gates/test_crew_config.py"]
    # A README outside docs/ is not a docs-only change.
    README_OUTSIDE_DOCS = ["infra/example/README.md"]

    def verdicts(self, paths):
        return swift_needed(paths), code_needed(paths)

    def test_rust_only_pull_requests_skip_swift_and_run_rust(self):
        for name in [
            "RUST_ONLY_AUTHORED_PRS",
            "RUST_ONLY_MODEL_SWITCH",
            "RUST_ONLY_FLAKES",
            "RUST_ONLY_SWEEP",
            "RUST_PLUS_ORDINARY_DOC",
            "RUST_PLUS_CARVED_OUT_DOC",
        ]:
            with self.subTest(shape=name):
                self.assertEqual(self.verdicts(getattr(self, name)), (False, True))

    def test_docs_only_pull_requests_skip_both_gates(self):
        for name in ["DOCS_ONLY_SINGLE", "DOCS_ONLY_PLANS", "DOCS_ONLY_REFRESH"]:
            with self.subTest(shape=name):
                self.assertEqual(self.verdicts(getattr(self, name)), (False, False))

    def test_a_docs_only_change_that_includes_a_carved_out_doc_runs_code_jobs(self):
        # The real change (03a72458) also touched Rust; this is the docs-only slice of it.
        paths = ["docs/authored-prs.md", "docs/mcp/tools.md"]
        self.assertEqual(self.verdicts(paths), (False, True))

    def test_mixed_rust_and_swift_runs_both_gates(self):
        self.assertEqual(self.verdicts(self.MIXED_RUST_AND_SWIFT), (True, True))

    def test_swift_trees_and_fixtures_run_swift(self):
        for name in ["MAC_ONLY", "SWIFT_PLUS_FIXTURES", "FIXTURES_ONLY"]:
            with self.subTest(shape=name):
                swift, code = self.verdicts(getattr(self, name))
                self.assertTrue(swift)
                self.assertTrue(code)

    def test_ci_scripts_makefile_readme_and_unknown_roots_run_both_gates(self):
        for name in [
            "CI_WORKFLOW_CHANGE",
            "BUILD_FILES_AND_RUST",
            "RUST_PLUS_BIN_AND_PYTHON",
            "UNKNOWN_ROOT_DIR",
            "README_OUTSIDE_DOCS",
        ]:
            with self.subTest(shape=name):
                self.assertEqual(self.verdicts(getattr(self, name)), (True, True))

    def test_each_gate_trigger_alone_is_enough_inside_a_real_shape(self):
        # Add one path to a Rust-only change: the Swift verdict flips, the Rust one stays.
        base = list(self.RUST_ONLY_MODEL_SWITCH)
        self.assertEqual(self.verdicts(base), (False, True))
        for extra in [
            "macOS/Nostromo/Data/ChatModels.swift",
            "Shared/NostromoKit/Package.swift",
            "iOS/Nostromo/App.swift",
            ".github/workflows/ci.yml",
            "scripts/ci_changes.py",
            "Makefile",
            "tests/fixtures/hosts/decision_request.work.json",
        ]:
            with self.subTest(extra=extra):
                self.assertEqual(self.verdicts(base + [extra]), (True, True))


# ---------------------------------------------------------------------------
# Prefix lookalikes and case sensitivity: must not be mistaken for skippable.
# ---------------------------------------------------------------------------

    # Merged PRs by group (file lists from `gh pr view <n> --json files`).
    # #655 (Mac only; project.pbxproj is the Mac project)
    PR_655_MAC_ONLY = [
        "macOS/Nostromo.xcodeproj/project.pbxproj",
        "macOS/Nostromo/Data/AppStore.swift",
        "macOS/Nostromo/Data/Models.swift",
        "macOS/Nostromo/Data/NostromodClient.swift",
        "macOS/Nostromo/UI/Views/DynamicFocusView.swift",
        "macOS/Nostromo/UI/Views/PaneContentView.swift",
        "macOS/NostromoTests/DescribedInterfaceDecodeTests.swift",
        "macOS/NostromoTests/DescribedInterfaceDrawnReportTests.swift",
        "macOS/NostromoTests/DescribedInterfaceNoPaneFillSourceTests.swift",
        "macOS/NostromoTests/DescribedInterfacePaneTests.swift",
    ]
    # #649 (Mac only, one file)
    PR_649_MAC_ONLY = ["macOS/Nostromo/UI/Settings/ShortcutCatalog.swift"]
    # #654 (Shared + both apps + a Python iOS policy test)
    PR_654_ALL = [
        "Shared/NostromoKit/Sources/NostromoKit/Layout/TabPlan.swift",
        "Shared/NostromoKit/Sources/NostromoKit/Store/DaemonStore.swift",
        "Shared/NostromoKit/Sources/NostromoKit/Transport/WebSocketClient.swift",
        "Shared/NostromoKit/Sources/NostromoKit/Wire/DescribedInterfaceDrawn.swift",
        "Shared/NostromoKit/Sources/NostromoKit/Wire/PaneLayout.swift",
        "Shared/NostromoKit/Tests/NostromoKitTests/DescribedInterfaceDrawnMessageTests.swift",
        "Shared/NostromoKit/Tests/NostromoKitTests/DescribedInterfaceWireDecodeTests.swift",
        "iOS/Nostromo.xcodeproj/project.pbxproj",
        "iOS/Nostromo/Views/DynamicFocusView.swift",
        "iOS/Nostromo/Views/Panes/DescribedInterfacePaneView.swift",
        "iOS/Nostromo/Views/Panes/PaneSurfaceView.swift",
        "iOS/NostromoTests/DescribedInterfacePaneViewTests.swift",
        "tests/ios_policy/test_ios_backplane_policy.py",
    ]
    # #628 (Mac only except tests/fixtures/ and a Rust test: the fixture runs everything)
    PR_628_FIXTURES = [
        "macOS/Nostromo.xcodeproj/project.pbxproj",
        "macOS/Nostromo/Data/AppStore.swift",
        "macOS/Nostromo/Data/DeviceWire.swift",
        "macOS/Nostromo/UI/TabBarView.swift",
        "macOS/NostromoTests/DeviceAdminModelTests.swift",
        "tests/act_wire_golden.rs",
        "tests/fixtures/act/activity-vocabulary.json",
    ]
    # #653 (Rust, docs and tests/fixtures/standup/: only Mac tests read standup)
    PR_653_RUST_DOCS_FIXTURES = [
        "docs/standup-reports.md",
        "src/data/standup/contract.rs",
        "src/data/standup/folder.rs",
        "src/data/standup/mod.rs",
        "tests/fixtures/standup/README.md",
        "tests/fixtures/standup/expected.json",
        "tests/fixtures/standup/wire/day-f12b.json",
        "tests/standup_contract.rs",
        "tests/standup_folder.rs",
        "tests/standup_wire_golden.rs",
    ]
    # #633 (one Rust test file)
    PR_633_RUST_TEST_ONLY = ["tests/run_command.rs"]

    def groups(self, paths):
        return (mac_needed(paths), kit_needed(paths), ios_needed(paths))

    def test_mac_only_prs_run_only_the_mac_shards(self):
        for paths in (self.PR_655_MAC_ONLY, self.PR_649_MAC_ONLY):
            self.assertEqual(self.groups(paths), (True, False, False))

    def test_pr_654_runs_all_three(self):
        self.assertEqual(self.groups(self.PR_654_ALL), (True, True, True))

    def test_pr_628_runs_mac_and_kit_because_both_read_act_and_pr_653_only_mac_because_only_mac_reads_standup(self):
        # Kit tests read tests/fixtures/act/ since device approvals on the phone.
        self.assertEqual(self.groups(self.PR_628_FIXTURES), (True, True, False))
        self.assertEqual(self.groups(self.PR_653_RUST_DOCS_FIXTURES), (True, False, False))

    def test_pr_633_runs_none_of_the_three(self):
        self.assertEqual(self.groups(self.PR_633_RUST_TEST_ONLY), (False, False, False))
        self.assertIs(code_needed(self.PR_633_RUST_TEST_ONLY), True)


class PrefixLookalikeTests(unittest.TestCase):
    def test_docs_lookalike_directories_run_swift(self):
        for path in ["docs-old/x", "docsx/a.md", "docs.md"]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), True)

    def test_src_lookalike_directories_run_swift(self):
        for path in ["srcs/x.rs", "src-old/lib.rs", "src.rs"]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), True)

    def test_claude_lookalike_directories_run_swift(self):
        for path in [".claude-old/x", ".claudex/y.md", ".claude"]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), True)

    def test_tests_lookalike_directories_run_swift(self):
        for path in ["tests-old/x.rs", "testsx/a.rs"]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), True)

    def test_bare_directory_names_run_swift(self):
        for path in ["src", "docs", "tests"]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), True)

    def test_matching_is_case_sensitive(self):
        for path in ["Docs/readme.md", "SRC/lib.rs", "Src/lib.rs", "Tests/a.rs", ".Claude/x.md"]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), True)


# ---------------------------------------------------------------------------
# Traversal and odd paths: anything unusual runs Swift for the whole change.
# ---------------------------------------------------------------------------
class OddPathTests(unittest.TestCase):
    def test_traversal_out_of_docs_runs_swift(self):
        self.assertIs(swift_needed(["docs/../macOS/App.swift"]), True)

    def test_traversal_out_of_src_runs_swift(self):
        self.assertIs(swift_needed(["src/../Makefile"]), True)

    def test_parent_segment_anywhere_runs_swift(self):
        for path in ["../docs/x", "docs/x/..", "docs/..", "..", "tests/a/../fixtures/b.rs"]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), True)

    def test_absolute_path_runs_swift(self):
        self.assertIs(swift_needed(["/docs/x"]), True)
        self.assertIs(swift_needed(["/src/lib.rs"]), True)

    def test_leading_dot_slash_runs_swift(self):
        self.assertIs(swift_needed(["./docs/x"]), True)
        self.assertIs(swift_needed(["./src/lib.rs"]), True)

    def test_backslash_runs_swift(self):
        self.assertIs(swift_needed(["docs\\..\\macOS"]), True)
        self.assertIs(swift_needed(["docs\\x.md"]), True)
        self.assertIs(swift_needed(["docs/a\\b.md"]), True)

    def test_empty_path_runs_swift(self):
        self.assertIs(swift_needed([""]), True)
        self.assertIs(swift_needed(["docs/a.md", ""]), True)


# ---------------------------------------------------------------------------
# Whole-change semantics: any single relevant path wins.
# ---------------------------------------------------------------------------
class MixedChangeTests(unittest.TestCase):
    def test_docs_plus_one_mac_file_runs_swift(self):
        self.assertIs(
            swift_needed(["docs/a.md", "macOS/Nostromo/Data/AppStore.swift"]), True
        )

    def test_relevant_path_first_runs_swift(self):
        self.assertIs(swift_needed(["Makefile", "docs/a.md", "tests/foo.rs"]), True)

    def test_mixed_change_with_fixture_runs_swift(self):
        self.assertIs(
            swift_needed(["docs/a.md", "src/lib.rs", "tests/fixtures/x.json"]), True
        )

    def test_rename_into_docs_still_counts_old_path(self):
        # `git diff --name-only --no-renames` reports a rename as delete (old
        # path) plus add (new path). The old path lived in the Mac app.
        self.assertIs(
            swift_needed(["macOS/Nostromo/A.swift", "docs/A.swift"]), True
        )

    def test_rename_out_of_docs_still_counts_new_path(self):
        self.assertIs(
            swift_needed(["docs/A.swift", "macOS/Nostromo/A.swift"]), True
        )

    def test_rename_between_skippable_locations_skips_swift(self):
        self.assertIs(swift_needed(["docs/old.md", "docs/new.md"]), False)

    def test_input_list_is_not_mutated(self):
        paths = ["docs/a.md", "tests/foo.rs"]
        swift_needed(paths)
        self.assertEqual(paths, ["docs/a.md", "tests/foo.rs"])


class UnicodeAndScaleTests(unittest.TestCase):
    def test_unicode_and_spaces_in_skippable_paths_skip_swift(self):
        for path in [
            "docs/résumé 日本語.md",
            "docs/with space/a b.md",
            "tests/ünï/mod.rs",
            ".claude/notes/\U0001f680 launch.md",
        ]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), False)

    def test_unicode_and_spaces_in_relevant_paths_run_swift(self):
        for path in [
            "macOS/Nostromo/Vue é.swift",
            "Shared/NostromoKit/Sources/日本/A B.swift",
        ]:
            with self.subTest(path=path):
                self.assertIs(swift_needed([path]), True)

    def test_five_thousand_skippable_paths_skip_swift(self):
        paths = [f"docs/generated/page-{i}.md" for i in range(5000)]
        self.assertIs(swift_needed(paths), False)

    def test_five_thousand_skippable_paths_plus_one_mac_path_run_swift(self):
        paths = [f"docs/generated/page-{i}.md" for i in range(5000)]
        paths.append("macOS/Nostromo/Data/AppStore.swift")
        self.assertIs(swift_needed(paths), True)


# ---------------------------------------------------------------------------
# parse_nul_separated: `git diff -z --name-only --no-renames` output.
# ---------------------------------------------------------------------------
class ParseNulSeparatedTests(unittest.TestCase):
    def parse(self, data):
        return _mod().parse_nul_separated(data)

    def test_splits_on_nul_with_trailing_nul(self):
        self.assertEqual(self.parse(b"docs/a.md\0src/lib.rs\0"), ["docs/a.md", "src/lib.rs"])

    def test_splits_on_nul_without_trailing_nul(self):
        self.assertEqual(self.parse(b"docs/a.md\0src/lib.rs"), ["docs/a.md", "src/lib.rs"])

    def test_empty_bytes_yield_no_paths(self):
        self.assertEqual(self.parse(b""), [])

    def test_single_path_with_trailing_nul(self):
        self.assertEqual(self.parse(b"Makefile\0"), ["Makefile"])

    def test_embedded_newline_in_filename_is_preserved(self):
        self.assertEqual(self.parse(b"docs/a\nb.md\0Makefile\0"), ["docs/a\nb.md", "Makefile"])

    def test_utf8_filenames_are_decoded(self):
        self.assertEqual(
            self.parse("docs/résumé.md\0".encode("utf-8")),
            ["docs/résumé.md"],
        )

    def test_invalid_utf8_does_not_raise(self):
        result = self.parse(b"macOS/Nostromo/\xff\xfe.swift\0docs/a.md\0")
        self.assertEqual(len(result), 2)
        self.assertTrue(all(isinstance(p, str) for p in result))

    def test_invalid_utf8_path_under_mac_app_still_runs_swift(self):
        paths = self.parse(b"macOS/Nostromo/\xff\xfe.swift\0")
        self.assertIs(swift_needed(paths), True)


# ---------------------------------------------------------------------------
# The `rsmac` gate: `Rust macOS (platform code)`.
# ---------------------------------------------------------------------------
PR_664_RSMAC_PATHS = PR_664_PATHS  # touches src/bin/nostromd.rs, a listed platform file


def _reader(files):
    """A `read(path)` over `{path: text}`: a path not in it is a deleted file."""
    def read(path):
        if path not in files:
            raise FileNotFoundError(path)
        return files[path]
    return read


def _raises(exc):
    def read(path):
        raise exc
    return read


PLAIN = "pub fn f() {}\n"
PLATFORM = '#[cfg(target_os = "macos")]\npub fn f() {}\n'


def rsmac_gate_rows():
    """(name, paths, read, rsmac, code). `read` serves the PR's version of each file."""
    plain = _reader({"src/lib.rs": PLAIN, "tests/foo.rs": PLAIN})
    nothing = _reader({})
    rows = [
        ("docs only", ["docs/ci.md"], nothing, False, False),
        ("plain rust", ["src/lib.rs", "tests/foo.rs"], plain, False, True),
        ("PR 664 (touches the listed src/bin/nostromd.rs)", PR_664_RSMAC_PATHS, plain, True, True),
        ("PR 664 as filed touches README.md, an unknown root file", ["README.md"], plain, True, True),
        ("PR 664 without README.md and the listed file",
         [p for p in PR_664_RSMAC_PATHS if p not in ("src/bin/nostromd.rs", "README.md")], plain, False, True),
        ("orphans", ["src/ipc/orphans.rs"], nothing, True, True),
        ("gated child", ["src/data/keep_awake/macos.rs"], nothing, True, True),
        ("peer identity test", ["tests/peer_code_identity_macos.rs"], nothing, True, True),
        ("run extra", ["tests/run_orphan_sweep.rs"], nothing, True, True),
        ("run extra helper", ["tests/support/run_rig.rs"], nothing, True, True),
        ("new platform file", ["src/new_plat.rs"], _reader({"src/new_plat.rs": PLATFORM}), True, True),
        ("new plain file", ["src/new_plain.rs"], _reader({"src/new_plain.rs": PLAIN}), False, True),
        ("deleted unlisted file", ["src/gone.rs"], nothing, False, True),
        ("unreadable file", ["src/x.rs"], _raises(PermissionError("denied")), True, True),
        ("undecodable read error", ["tests/x.rs"], _raises(OSError("io")), True, True),
        ("Cargo.toml", ["Cargo.toml"], nothing, True, True),
        ("Cargo.lock", ["Cargo.lock"], nothing, True, True),
        ("build.rs", ["build.rs"], nothing, True, True),
        ("toolchain", ["rust-toolchain.toml"], nothing, True, True),
        (".cargo", [".cargo/config.toml"], nothing, True, True),
        ("workflow", [".github/workflows/ci.yml"], nothing, True, True),
        ("classifier", ["scripts/ci_changes.py"], nothing, True, True),
        ("runner", ["scripts/ci_rust_macos.py"], nothing, True, True),
        (".config", [".config/nextest.toml"], nothing, True, True),
        ("other scripts", ["scripts/ci_remote.py", "bin/nostromo-doctor", "tests/ci_policy/test_x.py"],
         nothing, False, True),
        ("swift and fixtures", ["macOS/Nostromo/X.swift", "iOS/Nostromo/X.swift", "Shared/NostromoKit/X.swift",
                                "tests/fixtures/standup/x.json"], nothing, False, True),
        ("README", ["README.md"], nothing, True, True),
        ("unknown root", ["Makefile"], nothing, True, True),
        ("unknown top-level directory", ["infra/x.tf"], nothing, True, True),
        ("empty", [], nothing, True, True),
        ("malformed", ["src/../x.rs"], nothing, True, True),
        ("PR 690", ["docs/terminal.md", "src/ipc/orphans.rs", "tests/orphan_sweep.rs", "tests/run_orphan_sweep.rs"],
         nothing, True, True),
        ("PR 662 (Mac app and fixtures)", PR_662_PATHS, nothing, False, True),
    ]
    return rows


class RsmacGateTableTests(unittest.TestCase):
    def test_every_row_gets_the_expected_rsmac_and_code_verdicts(self):
        for name, paths, read, rsmac, code in rsmac_gate_rows():
            with self.subTest(row=name):
                self.assertIs(rsmac_needed(paths, read), rsmac, "rsmac")
                self.assertIs(code_needed(paths), code, "code")

    def test_rsmac_implies_code_on_every_row(self):
        for name, paths, _read, rsmac, code in rsmac_gate_rows():
            with self.subTest(row=name):
                self.assertTrue(code or not rsmac, "the table itself has rsmac without code")

    def test_rsmac_implies_code_for_every_single_path_of_every_row(self):
        for name, paths, read, _rsmac, _code in rsmac_gate_rows():
            for path in paths:
                with self.subTest(row=name, path=path):
                    self.assertTrue(code_needed([path]) or not rsmac_needed([path], read))

    def test_one_relevant_path_among_skippable_ones_turns_it_on(self):
        skippable = ["docs/ci.md", "src/lib.rs", "macOS/Nostromo/X.swift", "tests/fixtures/a/b.json",
                     "scripts/ci_remote.py", "tests/ci_policy/test_x.py"]
        read = _reader({"src/lib.rs": PLAIN})
        self.assertIs(rsmac_needed(skippable, read), False)
        for needing in ("src/ipc/peer_verify.rs", "Cargo.lock", ".github/workflows/ci.yml", "README.md"):
            with self.subTest(path=needing):
                self.assertIs(rsmac_needed(skippable + [needing], read), True)
                self.assertIs(rsmac_needed([needing] + skippable, read), True)

    def test_every_listed_file_and_run_extra_turns_it_on_whatever_its_text(self):
        for path in sorted(_mod()._RUST_PLATFORM_FILES) + sorted(_mod()._RUST_MACOS_RUN_EXTRA):
            with self.subTest(path=path):
                self.assertIs(rsmac_needed([path], _reader({path: PLAIN})), True)

    def test_the_default_reader_reads_the_working_tree(self):
        old = os.getcwd()
        try:
            os.chdir(REPO_ROOT)
            self.assertIs(rsmac_needed(["src/ipc/mod.rs"]), False if not _has_cfg("src/ipc/mod.rs") else True)
            self.assertIs(rsmac_needed(["src/this_file_does_not_exist.rs"]), False)
        finally:
            os.chdir(old)

    def test_the_cli_prints_the_table_verdicts_on_the_sixth_line_for_rows_that_need_no_read(self):
        for name, paths, _read, rsmac, _code in rsmac_gate_rows():
            if name in ("new platform file", "new plain file", "unreadable file", "undecodable read error",
                        "plain rust", "PR 664 without README.md and the listed file", "deleted unlisted file"):
                continue  # these depend on the working tree, which the CLI reads
            with self.subTest(row=name):
                lines = run_cli(nul(*paths)).stdout.decode().splitlines()
                self.assertEqual(lines[5], "rsmac=" + ("true" if rsmac else "false"))

    def test_a_mutation_that_ignores_the_content_rule_is_caught(self):
        mutated = lambda paths, read: _mod().rsmac_jobs_needed(  # noqa: E731
            paths, lambda p: PLAIN if p == "src/new_plat.rs" else read(p))
        row = [r for r in rsmac_gate_rows() if r[0] == "new platform file"][0]
        self.assertIs(mutated(row[1], row[2]), False)
        self.assertIsNot(mutated(row[1], row[2]), row[3])


def _has_cfg(rel):
    with open(os.path.join(REPO_ROOT, rel), encoding="utf-8") as f:
        return _mod().has_platform_cfg(f.read())


# ---------------------------------------------------------------------------
# Drift guard, Rust side: every file with a target_os / target_vendor cfg (or gated by a parent's
# cfg'd `mod`) must be in `_RUST_PLATFORM_FILES`.
# ---------------------------------------------------------------------------
_GATED_MOD_RE = re.compile(
    r'((?:[ \t]*#\[[^\n]*\][ \t]*\n|[ \t]*\n)*)[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?mod[ \t]+(\w+)[ \t]*;'
)
_ATTR_RE = re.compile(r'#\[([^\n]*)\]')
_PATH_ATTR_RE = re.compile(r'path\s*=\s*"([^"]*)"')


def gated_module_files(rel, text, exists):
    """Files of modules declared in `rel` after a `#[cfg(...target_os...)]`, resolved relative to
    `rel` (honouring `#[path]`), and recursively their own submodules. `exists(path)` and the reader
    are supplied by `_Tree`."""
    return _Tree.gated_from(rel, text, exists)


class _Tree:
    """A source tree: a directory on disk or an in-memory {path: text}."""

    def __init__(self, files=None, root=None):
        self.files, self.root = files, root

    def exists(self, rel):
        return rel in self.files if self.files is not None else os.path.isfile(os.path.join(self.root, rel))

    def read(self, rel):
        if self.files is not None:
            return self.files[rel]
        with open(os.path.join(self.root, rel), encoding="utf-8", errors="replace") as f:
            return f.read()

    def rust_files(self):
        if self.files is not None:
            return sorted(p for p in self.files if p.endswith(".rs"))
        out = []
        for top in ("src", "tests"):
            for dirpath, _dirs, names in os.walk(os.path.join(self.root, top)):
                for n in names:
                    if n.endswith(".rs"):
                        out.append(os.path.relpath(os.path.join(dirpath, n), self.root).replace(os.sep, "/"))
        if os.path.isfile(os.path.join(self.root, "build.rs")):
            out.append("build.rs")
        return sorted(out)

    def gated_children(self, rel):
        text = self.read(rel)
        base = os.path.dirname(rel)
        stem = os.path.splitext(os.path.basename(rel))[0]
        # Children of src/a/b.rs live in src/a/b/; of src/a/mod.rs, lib.rs, main.rs in src/a/.
        child_dir = base if stem in ("mod", "lib", "main") else (base + "/" + stem if base else stem)
        found = []
        for m in _GATED_MOD_RE.finditer(text):
            attrs = _ATTR_RE.findall(m.group(1))
            if not any(_mod().has_platform_cfg(a) and a.lstrip().startswith("cfg") for a in attrs):
                continue
            target = None
            for a in attrs:
                pm = _PATH_ATTR_RE.search(a)
                if pm:
                    target = os.path.normpath(os.path.join(base, pm.group(1))).replace(os.sep, "/")
            if target is None:
                name = m.group(2)
                for cand in (child_dir + "/" + name + ".rs", child_dir + "/" + name + "/mod.rs"):
                    if self.exists(cand):
                        target = cand
                        break
            if target and self.exists(target):
                found.append(target)
        return found

    def derived_platform_files(self):
        derived = set()
        for rel in self.rust_files():
            if _mod().has_platform_cfg(self.read(rel)):
                derived.add(rel)
            stack = list(self.gated_children(rel))
            while stack:
                child = stack.pop()
                if child in derived:
                    continue
                derived.add(child)
                stack.extend(self._all_children(child))
        return derived

    def _all_children(self, rel):
        """Every module file declared in `rel` (all `mod x;` lines): a gated module's whole subtree is gated."""
        text = self.read(rel)
        base = os.path.dirname(rel)
        stem = os.path.splitext(os.path.basename(rel))[0]
        child_dir = base if stem in ("mod", "lib", "main") else (base + "/" + stem if base else stem)
        out = []
        for m in _GATED_MOD_RE.finditer(text):
            attrs = _ATTR_RE.findall(m.group(1))
            target = None
            for a in attrs:
                pm = _PATH_ATTR_RE.search(a)
                if pm:
                    target = os.path.normpath(os.path.join(base, pm.group(1))).replace(os.sep, "/")
            if target is None:
                for cand in (child_dir + "/" + m.group(2) + ".rs", child_dir + "/" + m.group(2) + "/mod.rs"):
                    if self.exists(cand):
                        target = cand
                        break
            if target and self.exists(target):
                out.append(target)
        return out


def missing_from_constant(tree, listed):
    return sorted(tree.derived_platform_files() - set(listed))


def fix_message(path):
    return ('%s has a target_os cfg but is not in _RUST_PLATFORM_FILES (scripts/ci_changes.py); add "%s",'
            % (path, path))


class RustPlatformFileTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tree = _Tree(root=REPO_ROOT)
        cls.derived = cls.tree.derived_platform_files()

    def test_every_derived_platform_file_is_listed(self):
        listed = _mod()._RUST_PLATFORM_FILES
        missing = missing_from_constant(self.tree, listed)
        self.assertEqual(missing, [], "\n".join(fix_message(p) for p in missing))

    def test_stale_entries_are_informational_only(self):
        stale = sorted(set(_mod()._RUST_PLATFORM_FILES) - self.derived)
        if stale:
            print("stale _RUST_PLATFORM_FILES entries (no platform cfg any more; harmless): %s" % ", ".join(stale))

    def test_run_extras_exist_and_have_reasons(self):
        for path, reason in _mod()._RUST_MACOS_RUN_EXTRA.items():
            with self.subTest(path=path):
                self.assertTrue(os.path.isfile(os.path.join(REPO_ROOT, path)), path)
                self.assertTrue(reason.strip())

    def test_no_listed_file_or_run_extra_reads_fixtures(self):
        for path in sorted(set(_mod()._RUST_PLATFORM_FILES) | set(_mod()._RUST_MACOS_RUN_EXTRA)):
            full = os.path.join(REPO_ROOT, path)
            if not os.path.isfile(full):
                continue
            with self.subTest(path=path):
                with open(full, encoding="utf-8", errors="replace") as f:
                    self.assertNotIn(
                        "tests/fixtures", f.read(),
                        "%s reads tests/fixtures: make tests/fixtures/** relevant for rsmac (or narrower) "
                        "in scripts/ci_changes.py" % path)

    def test_the_derivation_finds_the_files_that_matter(self):
        for path in ("src/ipc/orphans.rs", "src/ipc/peer_verify.rs", "tests/peer_code_identity_macos.rs",
                     "src/data/keep_awake/macos.rs"):
            self.assertIn(path, self.derived)


class RustPlatformBitesTests(unittest.TestCase):
    def test_a_new_unlisted_platform_file_fails_the_safety_test(self):
        tree = _Tree(files={"src/a.rs": '#[cfg(target_os = "macos")]\nfn f() {}\n', "src/lib.rs": "mod a;\n"})
        self.assertEqual(missing_from_constant(tree, ()), ["src/a.rs"])
        self.assertIn('add "src/a.rs",', fix_message("src/a.rs"))
        self.assertEqual(missing_from_constant(tree, ("src/a.rs",)), [])

    def test_every_cfg_spelling_is_detected_and_unix_is_not(self):
        has = _mod().has_platform_cfg
        for text in ('if cfg!(target_os = "macos") {}',
                     '#[cfg_attr(not(target_os = "macos"), allow(dead_code))]',
                     '#![cfg(target_vendor = "apple")]',
                     '#[cfg(not(target_os = "macos"))]',
                     '#[cfg(any(target_os = "macos", target_os = "linux"))]',
                     "[target.'cfg(target_os = \"macos\")'.dependencies]",
                     '#[cfg(target_os="linux")]'):
            with self.subTest(text=text):
                self.assertTrue(has(text))
        for text in ("#[cfg(unix)]", '#[cfg(target_family = "unix")]', "#[cfg(test)]", "fn target_os() {}"):
            with self.subTest(text=text):
                self.assertFalse(has(text))

    def test_a_gated_mod_with_a_path_attribute_resolves_and_so_does_its_submodule(self):
        files = {
            "src/lib.rs": '#[cfg(target_os = "macos")]\n#[path = "plat/m.rs"]\nmod m;\n',
            "src/plat/m.rs": "mod sub;\n",
            "src/plat/m/sub.rs": "fn g() {}\n",
            "src/other.rs": "fn h() {}\n",
        }
        derived = _Tree(files=files).derived_platform_files()
        self.assertIn("src/lib.rs", derived)
        self.assertIn("src/plat/m.rs", derived)
        self.assertIn("src/plat/m/sub.rs", derived)
        self.assertNotIn("src/other.rs", derived)

    def test_a_gated_mod_without_a_path_resolves_to_name_rs_or_name_mod_rs(self):
        files = {
            "src/data/mod.rs": '#[cfg(target_os = "macos")]\npub mod macos;\n\n#[cfg(target_os = "macos")]\n#[allow(dead_code)]\npub(crate) mod deep;\n',
            "src/data/macos.rs": "fn a() {}\n",
            "src/data/deep/mod.rs": "fn b() {}\n",
        }
        derived = _Tree(files=files).derived_platform_files()
        self.assertEqual(derived, {"src/data/mod.rs", "src/data/macos.rs", "src/data/deep/mod.rs"})

    def test_an_ungated_mod_is_not_derived(self):
        files = {"src/lib.rs": '#[cfg(unix)]\nmod u;\nmod plain;\n', "src/u.rs": "x\n", "src/plain.rs": "y\n"}
        self.assertEqual(_Tree(files=files).derived_platform_files(), set())

    def test_removing_the_gated_child_from_the_constant_fails_the_safety_test(self):
        tree = _Tree(root=REPO_ROOT)
        patched = set(_mod()._RUST_PLATFORM_FILES) - {"src/data/keep_awake/macos.rs"}
        self.assertEqual(missing_from_constant(tree, patched), ["src/data/keep_awake/macos.rs"])


# ---------------------------------------------------------------------------
# CLI: stdin NUL-separated paths -> exactly five lines (`mac=`, `kit=`, `ios=`, `code=`, `pymac=`), exit 0.
# ---------------------------------------------------------------------------
# ---------------------------------------------------------------------------
# The `bundle` and `archive` gates (docs/ci.md). Both are default-run.
# ---------------------------------------------------------------------------

_T, _F = True, False

# Changed to run both gates: the wiring of the classifier itself and of the jobs.
_GATE_WIRING = (
    ".github/workflows/ci.yml",
    ".github/workflows/ci-main-alert.yml",
    "scripts/ci_changes.py",
    "scripts/ci_mac_runner.py",
    "scripts/selfhosted/trust.py",
    "scripts/ci_push_base.py",
    "scripts/ci_main_runs.py",
)

# (changed paths, bundle, archive)
BUNDLE_ARCHIVE_ROWS = [
    # the table of the plan
    (["macOS/Nostromo/UI/X.swift"], _F, _F),
    (["iOS/Nostromo/Views/Y.swift"], _F, _F),
    (["iOS/Nostromo/Info.plist"], _F, _T),
    (["src/lib.rs"], _F, _F),
    (["src/bin/nostromd.rs"], _T, _F),
    (["Cargo.lock"], _T, _F),
    (["macOS/Nostromo.xcodeproj/project.pbxproj"], _T, _F),
    (["macOS/scripts/verify-bundle.sh"], _T, _F),
    (["Makefile"], _T, _F),
    ([".github/workflows/ci.yml"], _T, _T),
    (["docs/ci.md"], _F, _F),
    (["README.md"], _T, _T),
    ([], _T, _T),
    (["scripts/testflight.sh"], _F, _T),
] + [([path], _T, _T) for path in _GATE_WIRING] + [
    # Rust build inputs: bundle only
    ([path], _T, _F) for path in (
        "build.rs", "Cargo.toml", "rust-toolchain.toml", "src/bin/nostromo-guard/main.rs",
    )
] + [
    # not skipped by the iOS build, so the archive step (which needs `ios` too) stays on
    ([".cargo/config.toml"], _T, _T),
] + [
    ([path], _F, _T) for path in (
        "tests/fixtures/a.json", "scripts/mac_shards.py", "scripts/ci_mac_aggregate.py", "scripts/ci_watchos_sdk.sh",
    )
] + [
    # packaging: bundle only
    ([path], _T, _F) for path in (
        "macOS/scripts/bundle-daemon.sh",
        "macOS/LaunchAgents/dev.nostromo.nostromd.app.plist",
        "macOS/Nostromo/Info.plist",
        "macOS/signing/Nostromo.installed.entitlements",
    )
] + [
    (["scripts/build-identity.sh"], _T, _T),
] + [
    # skipped by both
    ([path], _F, _F) for path in (
        ".claude/notes/n.md",
        ".gitignore",
        "src/ipc/protocol.rs",
        "tests/foo.rs",
        "tests/ci_policy/test_x.py",
        "macOS/NostromoTests/XTests.swift",
        "macOS/icon/nostromo-icon.svg",
        "macOS/ci/mac-shards.json",
        "macOS/scripts/launch-smoke-validate.sh",
        "macOS/scripts/ps-time-seconds.awk",
        "macOS/scripts/transcript-load-report.py",
        "macOS/scripts/transcript-load-test.sh",
        "macOS/scripts/testdata/x.txt",
        "iOS/NostromoTests/XTests.swift",
        "Shared/NostromoKit/Sources/NostromoKit/Wire.swift",
        "scripts/ci_remote.py",
        "scripts/qa/lib/x.sh",
        "scripts/ci_scheduled_full.py",
        "scripts/ci_main_alert.py",
        "scripts/ci_main_unverified.py",
    )
] + [
    # packaging of the iOS archive: archive only
    ([path], _F, _T) for path in (
        "iOS/Nostromo.xcodeproj/project.pbxproj",
        "iOS/Version.xcconfig",
        "iOS/NostromoTV/Info.plist",
        "iOS/Nostromo/Nostromo.entitlements",
        "iOS/NostromoNotificationService/PrivacyInfo.xcprivacy",
        "Shared/NostromoKit/Package.swift",
        "Shared/A2UI/Package.swift",
        "Shared/A2UI/Sources/PrivacyInfo.xcprivacy",
        "scripts/ios_archive_check.py",
        "scripts/ios_without_watch.py",
        "scripts/ExportOptions.plist",
    )
] + [
    # unknown paths and lookalikes run both
    ([path], _T, _T) for path in (
        "bin/x", "dist/x", "brand-new-dir/x", "scripts/brand_new_script.py", "README.md.bak",
    )
] + [
    # an unknown file next to the bundle scripts runs the bundle: `macOS/` as a whole is not skippable
    (["macOS/scripts/brand_new_tool.sh"], _T, _F),
] + [
    # not plain repo paths: nothing is reasoned about
    ([path], _T, _T) for path in (
        "docs/../macOS/x", "/docs/a.md", "./docs/a.md", "docs//a.md", "docs\\a.md", "",
    )
] + [
    # one relevant path among skippable ones turns a gate on, in any position
    (["docs/a.md", "Cargo.lock", "src/lib.rs"], _T, _F),
    (["iOS/Nostromo/Info.plist", "docs/a.md"], _F, _T),
    (["docs/a.md", "macOS/Nostromo/X.swift", "iOS/Nostromo/Y.swift"], _F, _F),
    (["docs/a.md", "README.md"], _T, _T),
]


class BundleArchiveGateTableTests(unittest.TestCase):
    def test_every_row_gets_the_expected_bundle_and_archive_verdicts(self):
        for paths, bundle, archive in BUNDLE_ARCHIVE_ROWS:
            with self.subTest(paths=paths):
                self.assertEqual((bundle_needed(paths), archive_needed(paths)), (bundle, archive))

    def test_the_cli_prints_the_verdicts_on_the_seventh_and_eighth_lines(self):
        for paths, bundle, archive in BUNDLE_ARCHIVE_ROWS[:14]:
            if not paths:
                continue
            with self.subTest(paths=paths):
                lines = run_cli(nul(*paths)).stdout.decode().splitlines()
                self.assertEqual(
                    lines[6:], ["bundle=%s" % str(bundle).lower(), "archive=%s" % str(archive).lower()])

    def test_both_default_to_true_for_an_unknown_a_malformed_or_no_path_at_all(self):
        for paths in ([], ["brand-new-dir/x"], ["docs/a.md", "../x"]):
            with self.subTest(paths=paths):
                self.assertIs(bundle_needed(paths), True)
                self.assertIs(archive_needed(paths), True)

    def test_five_thousand_skippable_paths_skip_both_and_one_unknown_runs_both(self):
        paths = ["docs/p%d.md" % i for i in range(5000)]
        self.assertEqual((bundle_needed(paths), archive_needed(paths)), (False, False))
        self.assertEqual((bundle_needed(paths + ["zzz"]), archive_needed(paths + ["zzz"])), (True, True))


class MainRunScriptListTests(unittest.TestCase):
    """The `changes` job runs two of the `main` run scripts (a change to them runs everything); the others
    belong to their own workflows."""

    def test_the_scripts_the_changes_job_runs_are_swift_job_scripts(self):
        for path in ("scripts/ci_push_base.py", "scripts/ci_main_runs.py"):
            with self.subTest(path=path):
                self.assertIn(path, _mod()._SWIFT_JOB_SCRIPTS)

    def test_the_scripts_of_the_other_workflows_are_listed_as_not_read_by_swift(self):
        for path in ("scripts/ci_scheduled_full.py", "scripts/ci_main_alert.py", "scripts/ci_main_unverified.py"):
            with self.subTest(path=path):
                self.assertIn(path, _mod()._SCRIPTS_NOT_READ_BY_SWIFT)


# ---------------------------------------------------------------------------
# Drift guards for the two gates: what the bundle check and the archive step read
# is derived from the files that read it, and every such file must turn its gate on.
# ---------------------------------------------------------------------------
_PATH_TOKEN_RE = re.compile(r"[A-Za-z0-9_.$(){}/+-]+")
_SRCROOT_RE = re.compile(r"^\$[({]?SRCROOT[)}]?/")


def repo_paths_in(text, base, tracked):
    """The tracked files that the shell or recipe `text` names.

    A token is resolved against `base` (the directory its commands run in) and the repo root;
    `$SRCROOT/` means `base`; `<app>/Contents/...` names the file of that basename under macOS/ (the
    build copies it in); a `.xcodeproj` directory means its project file. Other variables are ignored.
    """
    found = set()
    text = "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))
    for token in _PATH_TOKEN_RE.findall(text):
        bases = (base, "")
        if _SRCROOT_RE.match(token):
            token, bases = _SRCROOT_RE.sub("", token), (base,)
        if "$" in token:
            if "/Contents/" in token:
                name = posixpath.basename(token)
                found.update(f for f in tracked if f.startswith("macOS/") and posixpath.basename(f) == name)
            continue
        token = token.strip("()")
        for root in bases:
            candidate = posixpath.normpath(posixpath.join(root, token))
            if candidate in tracked:
                found.add(candidate)
            elif candidate.endswith(".xcodeproj") and candidate + "/project.pbxproj" in tracked:
                found.add(candidate + "/project.pbxproj")
    return found


def makefile_recipe(makefile, target):
    m = re.search(r"(?m)^%s:.*\n((?:\t.*\n)+)" % re.escape(target), makefile)
    assert m, "no recipe for %s" % target
    return m.group(1)


def run_script_phases(pbxproj):
    """The shell text and input paths of every run-script build phase."""
    out = []
    for block in re.findall(r"isa = PBXShellScriptBuildPhase;(.*?)\n\t\t\};", pbxproj, re.S):
        inputs = re.search(r"inputPaths = \((.*?)\);", block, re.S)
        script = re.search(r'shellScript = "((?:[^"\\]|\\.)*)";', block)
        if inputs:
            out.append(inputs.group(1))
        if script:
            out.append(script.group(1).replace("\\n", "\n").replace('\\"', '"'))
    return "\n".join(out)


def _read_repo(rel):
    with open(os.path.join(REPO_ROOT, rel), encoding="utf-8") as f:
        return f.read()


def bundle_inputs(tracked, recipe=None):
    """Repo files the distributed-app bundle check reads, derived."""
    recipe = makefile_recipe(_read_repo("Makefile"), "mac-bundle-check") if recipe is None else recipe
    found = repo_paths_in(recipe, "macOS", tracked)
    for script in ("macOS/scripts/bundle-daemon.sh", "macOS/scripts/verify-bundle.sh"):
        found |= repo_paths_in(_read_repo(script), "macOS", tracked)
    for project in ("macOS", "iOS"):
        phases = run_script_phases(_read_repo(project + "/Nostromo.xcodeproj/project.pbxproj"))
        assert phases.strip(), "no run-script phase found in the %s project" % project
        found |= repo_paths_in(phases, project, tracked)
    return found


def archive_check_inputs(tracked, workflow):
    """Repo files `scripts/ios_archive_check.py` is run from or pointed at in the workflow."""
    lines = [l for l in workflow.splitlines() if "ios_archive_check.py" in l and not l.lstrip().startswith("#")]
    return repo_paths_in("\n".join(lines), "", tracked)


def unguarded(paths, needed):
    return sorted(p for p in paths if not needed([p]))


class BundleGateDriftTests(unittest.TestCase):
    def test_every_file_the_bundle_check_reads_is_a_bundle_trigger(self):
        found = bundle_inputs(set(tracked_files()))
        self.assertEqual(unguarded(found, bundle_needed), [], "add them to the bundle triggers in ci_changes.py")

    def test_the_derivation_finds_the_known_reads(self):
        found = bundle_inputs(set(tracked_files()))
        for path in (
            "macOS/Nostromo.xcodeproj/project.pbxproj",
            "macOS/scripts/bundle-daemon.sh",
            "macOS/scripts/verify-bundle.sh",
            "macOS/Nostromo/Info.plist",
            "macOS/LaunchAgents/dev.nostromo.nostromd.app.plist",
            "scripts/build-identity.sh",
        ):
            self.assertIn(path, found)

    def test_bites_when_the_recipe_starts_reading_a_skippable_file(self):
        tracked = set(tracked_files())
        recipe = "\tcd macOS && scripts/launch-smoke-validate.sh\n"
        found = bundle_inputs(tracked, recipe)
        self.assertIn("macOS/scripts/launch-smoke-validate.sh", found)
        self.assertEqual(unguarded(found, bundle_needed), ["macOS/scripts/launch-smoke-validate.sh"])

    def test_bites_when_a_read_file_stops_being_a_trigger(self):
        found = bundle_inputs(set(tracked_files()))
        lost = "macOS/scripts/verify-bundle.sh"
        self.assertEqual(unguarded(found, lambda paths: paths != [lost] and bundle_needed(paths)), [lost])


class ArchiveGateDriftTests(unittest.TestCase):
    def found(self, workflow=None):
        workflow = _read_repo(".github/workflows/ci.yml") if workflow is None else workflow
        return archive_check_inputs(set(tracked_files()), workflow)

    def test_every_file_the_archive_check_is_pointed_at_is_an_archive_trigger(self):
        found = self.found()
        self.assertIn("scripts/ios_archive_check.py", found)
        self.assertIn("iOS/Nostromo/Nostromo.entitlements", found)
        self.assertEqual(unguarded(found, archive_needed), [], "add them to the archive triggers in ci_changes.py")

    def test_bites_when_the_step_is_pointed_at_a_skippable_file(self):
        found = self.found("  python3 -I scripts/ios_archive_check.py entitlements-file docs/ci.md\n")
        self.assertEqual(unguarded(found, archive_needed), ["docs/ci.md"])


ALL_TRUE = "".join("%s=true\n" % name for name in CLI_OUTPUTS)


class InternalErrorFailSafeTests(unittest.TestCase):
    """Any exception inside the classifier must print BOTH gates `true` (run everything), never
    `false`. Nothing on the CLI path raises for ordinary bytes, so the failure is injected."""

    def run_main_with_failing(self, name):
        import contextlib
        import io
        from unittest import mock

        module = _mod()

        class FakeStdin:
            buffer = io.BytesIO(nul("docs/a.md"))

        def boom(*_args, **_kwargs):
            raise RuntimeError("injected")

        out = io.StringIO()
        with mock.patch.object(module, name, boom), mock.patch.object(sys, "stdin", FakeStdin()):
            with contextlib.redirect_stdout(out):
                status = module.main()
        return status, out.getvalue()

    def test_an_error_while_parsing_prints_all_true(self):
        self.assertEqual(self.run_main_with_failing("parse_nul_separated"), (0, ALL_TRUE))

    def test_an_error_in_any_swift_gate_prints_all_true(self):
        for name in ("mac_jobs_needed", "kit_jobs_needed", "ios_jobs_needed"):
            with self.subTest(gate=name):
                self.assertEqual(self.run_main_with_failing(name), (0, ALL_TRUE))

    def test_an_error_in_the_code_gate_prints_all_true_not_a_half_answer(self):
        # The swift gate already said `false` for a docs-only change: the error must still turn it back.
        self.assertEqual(self.run_main_with_failing("code_jobs_needed"), (0, ALL_TRUE))

    def test_an_error_in_the_bundle_gate_prints_all_eight_true_not_a_half_answer(self):
        self.assertEqual(self.run_main_with_failing("bundle_jobs_needed"), (0, ALL_TRUE))

    def test_an_error_in_the_archive_gate_prints_all_eight_true_not_a_half_answer(self):
        self.assertEqual(self.run_main_with_failing("archive_jobs_needed"), (0, ALL_TRUE))

    def test_an_error_in_the_rsmac_gate_prints_all_eight_true_not_a_half_answer(self):
        self.assertEqual(self.run_main_with_failing("rsmac_jobs_needed"), (0, ALL_TRUE))

    def test_an_error_in_the_pymac_gate_prints_all_eight_true_not_a_half_answer(self):
        # Every other gate already said `false` for this docs-only change; the error must turn them all back.
        self.assertEqual(self.run_main_with_failing("pymac_jobs_needed"), (0, ALL_TRUE))


class CliTests(unittest.TestCase):
    def assert_cli(self, stdin_bytes, swift, code, pymac=None, rsmac=None):
        """`swift` is one value for mac, kit and ios, or a (mac, kit, ios) tuple. `pymac` defaults to
        `code`'s value (pymac implies code, so only `code=true` rows need to say it is `false`)."""
        mac, kit, ios = swift if isinstance(swift, tuple) else (swift,) * 3
        pymac = code if pymac is None else pymac
        result = run_cli(stdin_bytes)
        self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace"))
        lines = result.stdout.decode("ascii").splitlines()
        self.assertEqual(lines[:5], ["mac=%s" % mac, "kit=%s" % kit, "ios=%s" % ios, "code=%s" % code, "pymac=%s" % pymac])
        self.assertEqual(len(lines), 8, lines)
        # The `bundle` and `archive` verdicts are in BundleArchiveGateTableTests; here they must be present.
        self.assertRegex(lines[6], r"^bundle=(true|false)$")
        self.assertRegex(lines[7], r"^archive=(true|false)$")
        # The `rsmac` rows are in RsmacGateTableTests; here it must be present, and `true` where asked.
        self.assertRegex(lines[5], r"^rsmac=(true|false)$")
        if rsmac is not None:
            self.assertEqual(lines[5], "rsmac=%s" % rsmac)

    def test_docs_only_input_prints_all_false(self):
        self.assert_cli(nul("docs/a.md"), "false", "false")

    def test_docs_and_claude_input_prints_all_false(self):
        self.assert_cli(nul("docs/a.md", ".claude/notes/n.md"), "false", "false")

    def test_skippable_mix_without_trailing_nul_prints_only_code_true(self):
        # tests/foo.rs and Cargo.lock are not Swift inputs, but they are Rust inputs.
        self.assert_cli(b"docs/a.md\0tests/foo.rs\0Cargo.lock", "false", "true", "false")

    def test_rust_only_input_prints_only_code_true(self):
        self.assert_cli(nul("src/lib.rs", "tests/foo.rs", "Cargo.lock"), "false", "true", "false")

    def test_docs_plus_src_input_prints_only_code_true(self):
        self.assert_cli(nul("docs/a.md", "src/lib.rs"), "false", "true", "false")

    def test_carved_out_doc_input_prints_only_code_true(self):
        self.assert_cli(nul("docs/terminal.md"), "false", "true", "false")
        self.assert_cli(nul("docs/mcp/tools.md", "docs/a.md"), "false", "true", "false")

    def test_mac_app_input_prints_mac_and_code_true(self):
        self.assert_cli(nul("macOS/Nostromo/Data/AppStore.swift"), ("true", "false", "false"), "true", "false")

    def test_docs_plus_fixture_input_prints_all_true_but_pymac(self):
        self.assert_cli(nul("docs/a.md", "tests/fixtures/x.json"), "true", "true", "false")

    def test_mixed_rust_and_swift_input_prints_mac_and_code_true(self):
        self.assert_cli(nul("src/lib.rs", "macOS/Nostromo/Data/AppStore.swift"), ("true", "false", "false"), "true", "false")

    def test_rename_out_of_macos_into_docs_prints_mac_and_code_true(self):
        self.assert_cli(nul("macOS/Nostromo/A.swift", "docs/A.swift"), ("true", "false", "false"), "true", "false")

    def test_group_specific_inputs(self):
        self.assert_cli(nul("iOS/Nostromo/Views/ActGrantSheet.swift"), ("false", "false", "true"), "true", "false")
        self.assert_cli(nul("macOS/Nostromo/UI/X.swift", "iOS/Nostromo/B.swift"), ("true", "false", "true"), "true", "false")
        self.assert_cli(nul("Shared/NostromoKit/Sources/NostromoKit/Wire.swift"), "true", "true", "false")
        self.assert_cli(nul("macOS/Nostromo/UI/MotherJobGrouping.swift"), ("true", "true", "false"), "true", "false")

    def test_a_registered_python_suite_input_prints_pymac_true(self):
        self.assert_cli(nul("tests/operator_pin/test_operator_pin.py"), "false", "true", "true")
        self.assert_cli(nul("src/lib.rs", "tests/python_platforms.py"), "false", "true", "true")

    def test_empty_stdin_prints_all_true(self):
        self.assert_cli(b"", "true", "true")

    def test_only_nul_bytes_print_all_true(self):
        self.assert_cli(b"\0\0\0", "true", "true")

    def test_malformed_path_prints_all_true(self):
        self.assert_cli(nul("docs/a.md", "docs/../macOS/A.swift"), "true", "true")
        self.assert_cli(nul("/docs/a.md"), "true", "true")

    def test_garbage_bytes_print_all_true_and_exit_zero(self):
        self.assert_cli(b"\xff\xfe\x00\x01\x80garbage\xc3\x28\x00\x00", "true", "true")

    def test_invalid_utf8_under_docs_still_skips(self):
        # Undecodable bytes in a docs path are just a docs path: nothing odd about it.
        self.assert_cli(b"docs/\xff\xfe.md\0", "false", "false")

    def test_output_is_exactly_eight_lines_in_a_fixed_order(self):
        for stdin_bytes in (nul("docs/a.md"), nul("src/lib.rs"), b"", nul("Makefile")):
            with self.subTest(stdin=stdin_bytes):
                lines = run_cli(stdin_bytes).stdout.decode("ascii").splitlines()
                self.assertEqual(len(lines), 8, lines)
                for line, name in zip(lines, CLI_OUTPUTS):
                    self.assertRegex(line, r"^%s=(true|false)$" % name)

    def test_five_thousand_docs_paths_on_stdin(self):
        data = nul(*[f"docs/generated/page-{i}.md" for i in range(5000)])
        self.assert_cli(data, "false", "false")
        self.assert_cli(data + nul("README.md"), "true", "true")


# ---------------------------------------------------------------------------
# Drift guard, Swift side: Swift sources must not read repo files the Swift
# gate skips.
#
# If a Swift test starts reading e.g. `docs/x.md`, `tests/helper.rs` or the Rust
# sources under `src/`, a change to that file would be classified skippable and
# the Swift job that reads it would silently not run. This scans the Swift
# sources for repo-relative reads and asserts the classifier treats each one as
# NOT skippable.
#
# Three kinds of read are recognised (comments and multi-line strings are blanked
# first, so prose and JSON test data never count):
#   1. a literal passed straight to appendingPathComponent( / URL(fileURLWithPath:
#   2. a bare "docs" / "tests" / ".claude" literal in a `for x in [...]` walk
#   3. in a file that derives the repo root from its own location or a repo-root
#      helper (any `#filePath` / `#file` / `#fileID`, including the `file: StaticString =
#      #filePath` default-argument idiom that `fv4RepoRoot(file:)` and others use, or a
#      call to something named `...RepoRoot`/`repoRoot`),
#      ANY string literal that names `src`, `src/...`, `build.rs`, `Cargo.toml`,
#      `Cargo.lock` or `rust-toolchain.toml`: that catches the helper-call shapes
#      `sources(under: "src/mcp", ...)`, `("src/ipc", ["rs"])`,
#      `try source("src/ipc/protocol.rs")` and `for dir in [..., "src"]`.
#      The same literal in a file with no such derivation (`path: "src/main.rs"`
#      wire test data) is not a read of the repo. In such a file a literal that starts
#      with `tests/` (a fixture or a Python suite path) is a read too.
#   4. fixtures: see `fixture_keys_read` below (same-file relative names resolve helper
#      shapes such as `golden("act/x.json")`).
# Known blind spots (Perri), not widened by the fixture rule: pieces built from
# non-literals (`"i" + "OS"`), and a literal in a file with no root hint
# (`base + "/iOS/x.swift"`). Also: a walk of the whole `macOS` root (`sources(under: "macOS")`) is not asked
# about `macOS/icon/x`: a bare `"macOS"` literal is how two Mac tests build a base URL for `Nostromo/...`
# reads, so treating it as a walk of the icon sources would flag both (`FocusActivityWiringTests`,
# `TerminalFitnessTests`). No test walks the root today; one that did would need the carve-out removed.
# ---------------------------------------------------------------------------
SWIFT_ROOTS = ["macOS", "iOS", "Shared"]
SKIP_DIR_NAMES = {"build", ".build"}

# A string literal passed to appendingPathComponent( or URL(fileURLWithPath:.
# Whitespace (including newlines) is allowed between the paren and the literal.
READ_LITERAL_RE = re.compile(
    r'(?:appendingPathComponent\(|appendPathComponent\(|URL\(fileURLWithPath:)\s*"((?:[^"\\]|\\.)*)"',
    re.DOTALL,
)

# `.claude` is deliberately absent here: Swift legitimately reads `.claude/...`
# under the user's home directory (not the repo), so only the narrower
# `for x in [...]` walk heuristic below treats a bare ".claude" as a repo read.
SKIPPABLE_DIR_NAMES = ("src", "tests", "docs", "scripts")
# Bare directory names that, inside `for x in [...]`, mean a directory walk.
WALKED_DIR_NAMES = ("docs", "tests", ".claude", "scripts")
STRING_LITERAL_RE = re.compile(r'"((?:[^"\\]|\\.)*)"')
SKIPPABLE_FILE_NAMES = ("build.rs", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "README.md", ".gitignore")
# The repo root derived from the test file's own location.
FILE_PATH_ROOT_RE = re.compile(
    r'URL\(\s*fileURLWithPath:\s*(?:#filePath\b|"\\\(#filePath\)")'
)


def _blank(chunk):
    return "".join(c if c == "\n" else " " for c in chunk)


_SWIFT_TOKEN_RE = re.compile(r'//|/\*|#*"')
_SWIFT_NESTED_TOKEN_RE = re.compile(r'//|/\*|#*"|[()]')  # inside `\(...)`: parentheses count too
_BLOCK_COMMENT_TOKEN_RE = re.compile(r"/\*|\*/")


def _end_of_block_comment(text, i):
    """Index just past the (nestable) block comment that starts at `i`."""
    level = 0
    for m in _BLOCK_COMMENT_TOKEN_RE.finditer(text, i):
        level += 1 if m.group() == "/*" else -1
        if level == 0:
            return m.end()
    return len(text)


def scan_swift(text):
    """`(code, literals)` for Swift source `text`.

    `code` is `text` with comments and multi-line (triple-quoted) strings blanked
    (same length, newlines kept); single-line string literals stay. `literals` is
    the raw text between the quotes of every single-line string literal, in
    order (escapes and `\\(...)` interpolations intact). String-aware, so `//`
    inside a literal (a URL) is not a comment and a quote inside a comment does
    not open a string.
    """
    n = len(text)
    out = []
    literals = []

    def string(i, hashes):
        start = i
        quote = i + hashes
        multiline = text.startswith('"""', quote)
        closer = ('"""' if multiline else '"') + "#" * hashes
        esc = "\\" + "#" * hashes
        j = quote + (3 if multiline else 1)
        if multiline:
            while j < n:
                if text.startswith(esc, j):
                    j += len(esc) + 1
                elif text.startswith(closer, j):
                    j += len(closer)
                    break
                else:
                    j += 1
            j = min(j, n)
            out.append(_blank(text[start:j]))
            return j
        content = j
        out.append(text[start:j])
        while j < n:
            if text.startswith(esc + "(", j):
                out.append(text[j : j + len(esc) + 1])
                j = code(j + len(esc) + 1, True)
                if j < n:
                    out.append(")")
                    j += 1
            elif text.startswith(esc, j):
                out.append(text[j : j + len(esc) + 1])
                j += len(esc) + 1
            elif text.startswith(closer, j):
                literals.append(text[content:j])
                out.append(closer)
                return j + len(closer)
            elif text[j] == "\n":
                break  # unterminated: do not swallow the rest of the file
            else:
                out.append(text[j])
                j += 1
        return j

    def code(i, nested):
        depth = 0
        while i < n:
            m = (_SWIFT_NESTED_TOKEN_RE if nested else _SWIFT_TOKEN_RE).search(text, i)
            if m is None:
                out.append(text[i:])
                return n
            if m.start() > i:
                out.append(text[i : m.start()])
            i = m.start()
            token = m.group()
            if token == "//":
                j = text.find("\n", i)
                j = n if j < 0 else j
                out.append(_blank(text[i:j]))
                i = j
            elif token == "/*":
                j = _end_of_block_comment(text, i)
                out.append(_blank(text[i:j]))
                i = j
            elif token.endswith('"'):
                i = string(i, len(token) - 1)
            else:
                if nested and token == ")":
                    if depth == 0:
                        return i
                    depth -= 1
                elif nested:
                    depth += 1
                out.append(token)
                i += 1
        return i

    code(0, False)
    return "".join(out), literals


def _literal_targets_skippable_area(value):
    if value in SKIPPABLE_DIR_NAMES or value in SKIPPABLE_FILE_NAMES:
        return True
    return any(value.startswith(d + "/") for d in SKIPPABLE_DIR_NAMES)


# Another app area, named as a literal: `macOS`, `iOS` or anything under them. A Swift file in one
# area reading these means the reading file's own job group must run when that path changes.
APP_AREA_NAMES = ("macOS", "iOS")


def _names_an_app_area(value):
    value = _without_dot_segments(value)
    return any(value == a or value.startswith(a + "/") for a in APP_AREA_NAMES)


def _without_dot_segments(value):
    """`value` without leading `./` and `../` segments (`"../src/mcp"` from a nested directory is
    still `src/mcp`)."""
    while value.startswith(("./", "../")):
        value = value[2:] if value.startswith("./") else value[3:]
    return value


def _names_a_tests_path(value):
    """`tests/...` (a fixture or a Python suite path) when the root comes from `#filePath`."""
    value = _without_dot_segments(value)
    return value == "tests" or value.startswith("tests/")


def _names_a_rust_source(value):
    """The literals that read the Rust side when the root comes from `#filePath`."""
    value = _without_dot_segments(value)
    return value == "src" or value.startswith("src/") or value in SKIPPABLE_FILE_NAMES


def _names_a_script(value):
    """`scripts` or `scripts/...` when the root comes from `#filePath`."""
    value = _without_dot_segments(value)
    return value == "scripts" or value.startswith("scripts/")


def _text_after_first_interpolation(value):
    """The literal text after the first `\\(...)` closes (nesting-aware), or "" if there is none."""
    start = value.find("\\(")
    if start == -1:
        return ""
    depth = 0
    for i in range(start + 1, len(value)):
        if value[i] == "(":
            depth += 1
        elif value[i] == ")":
            depth -= 1
            if depth == 0:
                return value[i + 1 :]
    return ""


def _literal_pieces(value):
    """The path-like pieces of one literal: the text before its first interpolation, and (for
    `"\\(root.path)/src/x.rs"`, where the first piece is empty) the text after it with the joining
    `/` stripped. `root.path + "/src/x.rs"` is the same shape: a leading `/` never names a repo path."""
    cut = value.find("\\(")
    pieces = [value if cut == -1 else value[:cut], _text_after_first_interpolation(value)]
    return [p.lstrip("/") for p in pieces if p.lstrip("/")]


def _candidates(value):
    """Concrete repo paths to ask the classifier about for one literal."""
    if value.rstrip("/") in APP_AREA_NAMES:
        directory = value.rstrip("/")
        return [directory, directory + "/x", directory + "/x.swift"]
    if value.rstrip("/") == "scripts":
        # A walk of all of scripts/ reads every script: ask about each skippable entry too.
        entries = sorted(_mod()._SCRIPTS_NOT_READ_BY_SWIFT)
        return ["scripts", "scripts/x"] + [e + "x" if e.endswith("/") else e for e in entries]
    if value.endswith("/"):
        directory = value.rstrip("/")
        return [directory, directory + "/x", directory + "/x.rs"]
    if value in SKIPPABLE_DIR_NAMES or value in WALKED_DIR_NAMES:
        return [value, value + "/x", value + "/x.rs"]
    if value.startswith("scripts/"):
        # `scripts/qa` may be a directory read: ask about a member too (an unlisted one runs, so a file
        # named like that is no false alarm)
        return [value, value + "/x"]
    return [value]


# Any use of the file's own location, or a call to a repo-root helper (`fv4RepoRoot()`, `Self.repoRoot()`,
# `repoRoot` properties): ten Swift test files get the root through `file: StaticString = #filePath` and
# `URL(fileURLWithPath: "\(file)")`, and others call a shared helper, so matching only the literal
# `URL(fileURLWithPath: #filePath` form would miss every read they make. Over-matching is cheap: the
# only effect is that the file's `src`-ish literals count as reads, and no file in the real tree
# has such a literal as plain data.
REPO_ROOT_HINT_RE = re.compile(r"#file(?:Path|ID)?\b|\b(?:[A-Za-z0-9_]*[Rr]epoRoot)\b")


def derives_repo_root_from_file_path(code):
    return FILE_PATH_ROOT_RE.search(code) is not None or REPO_ROOT_HINT_RE.search(code) is not None


def find_directory_walk_literals(code, names=WALKED_DIR_NAMES):
    """Bare "docs" / "tests" / ".claude" literals (or, with `names=APP_AREA_NAMES`, bare "macOS" /
    "iOS") inside an array literal on a `for ... in [` line: the shape of a directory walk such as
    `for dir in ["macOS/Nostromo", "docs"]`."""
    found = []
    for line in code.splitlines():
        if "for " not in line or " in [" not in line:
            continue
        array_part = line[line.index(" in [") + len(" in ["):]
        for match in STRING_LITERAL_RE.finditer(array_part):
            if match.group(1) in names:
                found.append(match.group(1))
    return found


def find_repo_relative_reads(swift_text):
    """Literals in `swift_text` that point into src/, tests/, docs/, .claude/ or
    the Cargo / build / toolchain files (see the block comment above for what
    counts as a read). Interpolations are cut at the first `\\(`. Each value is
    reported once, in order of first appearance."""
    code, literals = scan_swift(swift_text)
    reads = []
    for match in READ_LITERAL_RE.finditer(code):
        for value in _literal_pieces(match.group(1)):
            if _literal_targets_skippable_area(value):
                reads.append(value)
    reads.extend(find_directory_walk_literals(code))
    reads.extend(find_directory_walk_literals(code, APP_AREA_NAMES))
    for match in READ_LITERAL_RE.finditer(code):
        for value in _literal_pieces(match.group(1)):
            if _names_an_app_area(value):
                reads.append(_without_dot_segments(value))
    if derives_repo_root_from_file_path(code):
        for raw in literals:
            for value in _literal_pieces(raw):
                if (
                    _names_a_rust_source(value)
                    or _names_a_script(value)
                    or _names_an_app_area(value)
                    or _names_a_tests_path(value)
                ):
                    reads.append(_without_dot_segments(value))
    return list(dict.fromkeys(reads))


FIXTURES_DIR = "tests/fixtures"
REAL_FIXTURE_ENTRIES = frozenset(os.listdir(os.path.join(REPO_ROOT, FIXTURES_DIR)))
REAL_FIXTURE_FILES = frozenset(
    e for e in REAL_FIXTURE_ENTRIES if os.path.isfile(os.path.join(REPO_ROOT, FIXTURES_DIR, e))
)


def _fixture_read_values(swift_text):
    """The `tests/fixtures...` literal pieces this file reads (dot segments removed)."""
    code, literals = scan_swift(swift_text)
    values = []
    for match in READ_LITERAL_RE.finditer(code):
        values.extend(_literal_pieces(match.group(1)))
    if derives_repo_root_from_file_path(code):
        for raw in literals:
            values.extend(_literal_pieces(raw))
    values = (_without_dot_segments(v) for v in values)
    return [v for v in values if v == FIXTURES_DIR or v.startswith(FIXTURES_DIR + "/")]


def _relative_fixture_keys(swift_text):
    """G3: in a file that reads fixtures, a literal naming `<existing dir>/...` or an existing
    root-level fixture file also names a key. Bare directory names are wire tags, not reads."""
    _, literals = scan_swift(swift_text)
    keys = set()
    for raw in literals:
        for piece in _literal_pieces(raw):
            first = piece.split("/", 1)[0]
            if "/" in piece and first in REAL_FIXTURE_ENTRIES:
                keys.add(first)
            elif piece in REAL_FIXTURE_FILES:
                keys.add(piece)
    return keys


def _direct_fixture_keys(values):
    keys = set()
    for value in values:
        rest = value[len(FIXTURES_DIR) :].strip("/")
        if rest:
            keys.add(rest.split("/", 1)[0])
    return keys


def fixture_keys_read(swift_text):
    """The fixture keys (first segment under tests/fixtures/) the Swift file reads."""
    values = _fixture_read_values(swift_text)
    if not values:
        return set()
    return _direct_fixture_keys(values) | _relative_fixture_keys(swift_text)


def reads_unresolvable_fixture_root(swift_text):
    """A read of the bare `tests/fixtures` root in a file that names no fixture directory."""
    values = _fixture_read_values(swift_text)
    has_root_read = any(v.rstrip("/") == FIXTURES_DIR for v in values)
    return has_root_read and not fixture_keys_read(swift_text)


def fixture_violations(swift_text, rel_path, classifiers=None):
    """Fixture reads whose key is classified without one of the reading file's groups, and root
    reads the guard cannot resolve to a key."""
    violations = []
    if reads_unresolvable_fixture_root(swift_text):
        violations.append(
            f"{rel_path}: reads the tests/fixtures root but names no fixture directory; "
            "read tests/fixtures/<dir> or name the files relative to it in this file"
        )
    reads = ["%s/%s/x" % (FIXTURES_DIR, key) for key in sorted(fixture_keys_read(swift_text))]
    return violations + group_violations(reads, rel_path, classifiers)


def find_violations(swift_text, needed, label="<snippet>"):
    """Reads that the classifier would consider skippable (a drift bug)."""
    return _violations_for_reads(find_repo_relative_reads(swift_text), needed, label)


def _violations_for_reads(reads, needed, label):
    violations = []
    for value in reads:
        for candidate in _candidates(value):
            if needed([candidate]) is not True:
                violations.append(
                    f"{label}: reads {value!r} but classifier treats {candidate!r} as skippable"
                )
                break
    return violations


def reading_groups(rel_path):
    """The job groups that must run for a change to a path read by the Swift file `rel_path`."""
    if rel_path.startswith("macOS/"):
        return ("mac",)
    if rel_path.startswith("iOS/"):
        return ("ios",)
    if rel_path.startswith("Shared/NostromoKit/Tests/"):
        return ("kit",)
    return ("mac", "kit", "ios")  # the rest of Shared/ is compiled into every target


def _group_classifiers():
    module = _mod()
    return {
        "mac": module.mac_jobs_needed,
        "kit": module.kit_jobs_needed,
        "ios": module.ios_jobs_needed,
    }


def group_violations(reads, rel_path, classifiers=None):
    """Reads that one of the reading file's own groups would skip (a drift bug)."""
    classifiers = classifiers or _group_classifiers()
    violations = []
    for value in reads:
        for candidate in _candidates(value):
            for group in reading_groups(rel_path):
                if classifiers[group]([candidate]) is not True:
                    violations.append(
                        f"{rel_path}: reads {value} but {group} jobs would be skipped for {candidate}"
                    )
    return violations


def iter_swift_files(root=REPO_ROOT):
    for top in SWIFT_ROOTS:
        for dirpath, dirnames, filenames in os.walk(os.path.join(root, top)):
            dirnames[:] = [d for d in dirnames if d not in SKIP_DIR_NAMES]
            for name in filenames:
                if name.endswith(".swift"):
                    yield os.path.join(dirpath, name)


def _read(path):
    with open(path, encoding="utf-8", errors="replace") as handle:
        return handle.read()


_SWIFT_READS_BY_FILE = None


def _real_swift_reads_by_file():
    """`{relative path: reads}` over the real Swift tree (scanned once)."""
    global _SWIFT_READS_BY_FILE
    if _SWIFT_READS_BY_FILE is None:
        _SWIFT_READS_BY_FILE = {
            os.path.relpath(path, REPO_ROOT): find_repo_relative_reads(_read(path))
            for path in iter_swift_files()
        }
    return _SWIFT_READS_BY_FILE


class SwiftSourcesDoNotReadSkippablePathsTests(unittest.TestCase):
    def test_no_swift_source_reads_a_path_the_classifier_would_skip(self):
        needed = _mod().swift_jobs_needed
        violations = []
        for rel, reads in _real_swift_reads_by_file().items():
            violations.extend(_violations_for_reads(reads, needed, label=rel))
        self.assertEqual(
            violations,
            [],
            "Swift sources read repo files that ci_changes.py would let CI skip. "
            "Either carve the path out of the skippable set in scripts/ci_changes.py "
            "or stop reading it from Swift:\n" + "\n".join(violations),
        )

    def test_scanner_finds_the_known_repo_reads(self):
        # Vacuity guard: if the scan silently finds nothing, the test above
        # proves nothing. These reads exist today (the tests/fixtures ones are
        # permanent: the classifier never skips them).
        found = set()
        for reads in _real_swift_reads_by_file().values():
            found.update(reads)
        for expected in [
            "tests/fixtures/work_query_cases.json",
            "tests/fixtures/mother-contract",
        ]:
            self.assertIn(expected, found)
        self.assertTrue(any(v.startswith("tests/fixtures/tracker/") for v in found), found)
        self.assertTrue(any(v.startswith("tests/fixtures/approvals/") for v in found), found)

    def test_scanner_finds_the_read_shapes_in_self_contained_snippets(self):
        # Vacuity guard that does not depend on what the tree reads today: one
        # snippet per shape, each must be found.
        root = "let root = URL(fileURLWithPath: #filePath)\n"
        shapes = {
            'sources(under: "src/mcp", extensions: ["rs"])': "src/mcp",
            'let dirs = [("src/ipc", ["rs"])]': "src/ipc",
            'let text = try source("src/ipc/protocol.rs")': "src/ipc/protocol.rs",
            'for dir in ["macOS/Nostromo", "src"] {': "src",
            'let u = base.appendingPathComponent("src")': "src",
            'let b = base.appendingPathComponent("build.rs")': "build.rs",
            'let m = base.appendingPathComponent("Cargo.toml")': "Cargo.toml",
            'let t = try source("rust-toolchain.toml")': "rust-toolchain.toml",
        }
        for line, expected in shapes.items():
            with self.subTest(line=line):
                self.assertIn(expected, find_repo_relative_reads(root + line + "\n"))

    def test_scanner_finds_the_read_shapes_when_the_root_is_an_interpolated_file_path(self):
        snippet = (
            'var root = URL(fileURLWithPath: "\\(#filePath)")\n'
            'let text = try source("src/ipc/protocol.rs")\n'
        )
        self.assertEqual(find_repo_relative_reads(snippet), ["src/ipc/protocol.rs"])


class SwiftSourcesDoNotReadPathsTheirOwnGroupSkipsTests(unittest.TestCase):
    PANE_TEST = "macOS/NostromoTests/PaneContentViewForEachIdentityTests.swift"
    PERRI = "iOS/Nostromo/Views/PerriView.swift"
    KIT_TEST = "Shared/NostromoKit/Tests/NostromoKitTests/QueueStateGroupsTests.swift"
    GROUPING = "macOS/Nostromo/UI/MotherJobGrouping.swift"

    def real_violations(self):
        violations = []
        for rel, reads in _real_swift_reads_by_file().items():
            violations.extend(group_violations(reads, rel))
        return violations

    def test_no_swift_source_reads_a_path_its_own_job_group_would_skip(self):
        violations = self.real_violations()
        self.assertEqual(
            violations,
            [],
            "A Swift file reads a path of another area (or a skippable one) that its own job group "
            "would skip. Carve the exact file out in scripts/ci_changes.py (_MAC_READS_FROM_IOS, "
            "_KIT_READS_FROM_APPS, _IOS_READS_FROM_MAC) or stop reading it:\n" + "\n".join(violations),
        )

    def test_scanner_finds_the_known_cross_area_reads(self):
        reads = _real_swift_reads_by_file()
        self.assertIn(self.PERRI, reads[self.PANE_TEST])
        self.assertIn(self.GROUPING, reads[self.KIT_TEST])

    def test_the_carve_outs_are_what_make_the_real_reads_pass(self):
        module = _mod()
        bidi_test = "Shared/NostromoKit/Tests/NostromoKitTests/ApprovalBidiTests.swift"
        tv_test = "Shared/NostromoKit/Tests/NostromoKitTests/TvOSSurfaceTests.swift"
        tv_wall_test = "Shared/NostromoKit/Tests/NostromoKitTests/TvThemeContrastTests.swift"
        composer_test = "Shared/NostromoKit/Tests/NostromoKitTests/ComposerDraftIsolationTests.swift"
        for attr, readers in (
            ("_MAC_READS_FROM_IOS", {self.PANE_TEST}),
            ("_KIT_READS_FROM_APPS", {self.KIT_TEST, bidi_test, tv_test, tv_wall_test, composer_test}),
        ):
            original = getattr(module, attr)
            setattr(module, attr, frozenset())
            try:
                files = {v.split(": reads ")[0] for v in self.real_violations()}
            finally:
                setattr(module, attr, original)
            self.assertEqual(files, readers, attr)
        self.assertEqual(self.real_violations(), [])

    def test_the_verdict_follows_the_classifier(self):
        snippet = 'let u = root.appendingPathComponent("iOS/Nostromo/App.swift")\n'
        reads = find_repo_relative_reads(snippet)
        never = {"mac": lambda p: False, "kit": lambda p: False, "ios": lambda p: False}
        always = {"mac": lambda p: True, "kit": lambda p: True, "ios": lambda p: True}
        label = "macOS/NostromoTests/T.swift"
        self.assertTrue(group_violations(reads, label, never))
        self.assertEqual(group_violations(reads, label, always), [])


class SwiftCrossAreaReadScannerBitesTests(unittest.TestCase):
    ROOT = "let root = URL(fileURLWithPath: #filePath)\n"
    MAC = "macOS/NostromoTests/T.swift"
    KIT = "Shared/NostromoKit/Tests/NostromoKitTests/T.swift"
    IOS = "iOS/NostromoTests/T.swift"
    SHARED = "Shared/NostromoKit/Sources/NostromoKit/X.swift"

    def violations(self, snippet, label):
        return group_violations(find_repo_relative_reads(snippet), label)

    def test_mac_test_reading_an_ios_file_is_reported(self):
        snippet = 'let u = root.appendingPathComponent("iOS/Nostromo/App.swift")\n'
        self.assertEqual(len(self.violations(snippet, self.MAC)), 1)

    def test_mac_test_walking_all_ios_sources_is_reported(self):
        snippet = self.ROOT + 'all.merge(try Self.sources(under: "iOS", extensions: ["swift"])) { a, _ in a }\n'
        self.assertTrue(self.violations(snippet, self.MAC))

    def test_mac_test_with_ios_in_a_directory_walk_is_reported(self):
        self.assertTrue(self.violations('for dir in ["macOS/Nostromo", "iOS"] {\n', self.MAC))

    def test_mac_test_with_root_and_dot_dot_ios_path_is_reported(self):
        self.assertTrue(self.violations(self.ROOT + 'let p = "../iOS/Nostromo/X.swift"\n', self.MAC))

    def test_mac_test_with_interpolated_ios_path_is_reported(self):
        self.assertTrue(self.violations(self.ROOT + 'let p = "\\(root.path)/iOS/X.swift"\n', self.MAC))

    def test_kit_test_reading_a_mac_or_ios_file_is_reported(self):
        self.assertTrue(self.violations(self.ROOT + 'let p = "macOS/Nostromo/Data/AppStore.swift"\n', self.KIT))
        self.assertTrue(self.violations(self.ROOT + 'let p = "iOS/Nostromo/X.swift"\n', self.KIT))

    def test_ios_test_reading_a_mac_file_is_reported(self):
        self.assertTrue(self.violations(self.ROOT + 'let p = "macOS/Nostromo/X.swift"\n', self.IOS))

    def test_shared_source_reading_a_mac_file_violates_kit_and_ios(self):
        found = self.violations(self.ROOT + 'let p = "macOS/x.swift"\n', self.SHARED)
        self.assertEqual(sorted(v.split(" jobs would")[0].split()[-1] for v in found), ["ios", "kit"])

    def test_reads_inside_the_readers_own_area_are_fine(self):
        self.assertEqual(self.violations(self.ROOT + 'let p = "macOS/Nostromo/UI/X.swift"\n', self.MAC), [])
        self.assertEqual(self.violations(self.ROOT + 'let p = "iOS/Nostromo/X.swift"\n', self.IOS), [])

    def test_the_carved_out_files_are_fine_for_their_readers(self):
        self.assertEqual(
            self.violations(self.ROOT + 'let p = "iOS/Nostromo/Views/PerriView.swift"\n', self.MAC), [])
        self.assertEqual(
            self.violations(self.ROOT + 'let p = "macOS/Nostromo/UI/MotherJobGrouping.swift"\n', self.KIT), [])

    def test_fixtures_and_shared_reads_are_fine_for_every_group(self):
        for label in (self.MAC, self.KIT, self.IOS):
            self.assertEqual(self.violations(self.ROOT + 'let p = "tests/fixtures/x.json"\n', label), [])
            self.assertEqual(self.violations(self.ROOT + 'let p = "Shared/NostromoKit/Package.swift"\n', label), [])

    def test_a_bare_ios_literal_with_no_root_and_no_walk_is_not_a_read(self):
        snippet = 'XCTAssertTrue(["iOS", "iPadOS"].contains(platform))\n'
        self.assertEqual(self.violations(snippet, self.MAC), [])
        self.assertEqual(self.violations(snippet, self.KIT), [])

    def test_macos_text_in_comments_and_prose_is_not_a_read(self):
        snippet = (
            self.ROOT
            + '// reads macOS/Nostromo/X.swift and "iOS/y"\n'
            + 'let m = "could not find macOS/... above \\(#filePath)"\n'
        )
        self.assertEqual(self.violations(snippet, self.KIT), [])


class SwiftReadScannerBitesTests(unittest.TestCase):
    """The scanner must be able to fail, or the guard above proves nothing."""

    ROOT = "let root = URL(fileURLWithPath: #filePath)\n"

    def violations(self, snippet):
        return find_violations(snippet, _mod().swift_jobs_needed)

    def test_reports_a_src_read_in_a_file_whose_root_comes_from_the_file_default_argument_idiom(self):
        # `fv4RepoRoot(file: StaticString = #filePath)` + `URL(fileURLWithPath: "\(file)")`: ten
        # Swift test files get their root this way, not through `URL(fileURLWithPath: #filePath`.
        snippet = (
            "func fv4RepoRoot(file: StaticString = #filePath) -> URL {\n"
            '    var url = URL(fileURLWithPath: "\\(file)")\n'
            "    return url\n"
            "}\n"
            'func probe() throws { _ = try source("src/mcp/mod.rs") }\n'
        )
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_a_src_read_in_a_file_that_only_calls_a_shared_repo_root_helper(self):
        for helper in ("fv4RepoRoot()", "Self.repoRoot()", "TestPaths.repoRoot"):
            with self.subTest(helper=helper):
                snippet = 'let u = %s.appendingPathComponent(rel)\nlet p = "src/ipc/protocol.rs"\n' % helper
                self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_a_src_path_held_in_a_variable_before_it_is_used(self):
        snippet = (
            "let root = URL(fileURLWithPath: #filePath)\n"
            'let rustFile = "src/activity/store.rs"\n'
            "let u = root.appendingPathComponent(rustFile)\n"
        )
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_every_spelling_that_builds_a_repo_path_from_the_file_path_root(self):
        root = "let root = URL(fileURLWithPath: #filePath)\n"
        spellings = [
            'let p = "src/activity/store.rs"\n',
            'let p = "\\(root.path)/src/activity/store.rs"\n',
            'let p = root.path + "/src/activity/store.rs"\n',
            'let p = "\\(root.path)/Cargo.toml"\n',
            'let p = root.path + "/Cargo.toml"\n',
            'let u = URL(fileURLWithPath: "\\(root.path)/src/ipc/protocol.rs")\n',
            'let p = "/src/activity/store.rs"\n',
        ]
        for spelling in spellings:
            with self.subTest(spelling=spelling):
                self.assertEqual(len(self.violations(root + spelling)), 1)

    def test_reports_dot_and_dot_dot_prefixed_src_paths(self):
        for literal in ("../src/mcp", "./src/lib.rs", "../../src/ipc/protocol.rs"):
            with self.subTest(literal=literal):
                snippet = 'let r = URL(fileURLWithPath: #filePath)\nlet p = "%s"\n' % literal
                self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_a_src_read_in_a_file_using_file_id_or_file(self):
        for token in ("#file", "#fileID"):
            with self.subTest(token=token):
                snippet = 'let r = URL(fileURLWithPath: %s)\nlet p = "src/lib.rs"\n' % token
                self.assertEqual(len(self.violations(snippet)), 1)

    def test_does_not_report_src_literals_in_a_file_with_no_root_derivation(self):
        snippet = 'let diff = FileDiff(path: "src/main.rs")\nlet other = "src/auth.rs"\n'
        self.assertEqual(self.violations(snippet), [])

    def test_reports_read_of_skippable_docs_file(self):
        snippet = 'let u = root.appendingPathComponent("docs/ci.md")\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_read_of_skippable_rust_test_helper(self):
        snippet = 'let u = root.appendingPathComponent("tests/helper.rs")\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_read_of_cargo_manifest(self):
        snippet = 'let u = root.appendingPathComponent("Cargo.toml")\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_read_when_literal_is_on_the_following_line(self):
        snippet = (
            "let u = root\n"
            "    .appendingPathComponent(\n"
            '        "docs/ci.md"\n'
            "    )\n"
        )
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_read_via_url_file_url_with_path(self):
        snippet = 'let u = URL(fileURLWithPath: "docs/architecture.md")\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_read_of_skippable_directory(self):
        snippet = 'let d = root.appendingPathComponent("docs/")\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_read_of_skippable_directory_without_trailing_slash(self):
        snippet = 'let d = root.appendingPathComponent("tests")\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_bare_skippable_directory_in_for_in_array_walk(self):
        for name in ["docs", "tests", ".claude"]:
            with self.subTest(name=name):
                snippet = f'for dir in ["macOS/Nostromo", "{name}"] {{\n'
                self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_src_in_for_in_array_walk_when_the_root_is_from_file_path(self):
        # The StatusBarPostureWindowsTests shape: src/** is skippable now.
        snippet = self.ROOT + '        for dir in ["macOS/Nostromo", "src"] {\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_src_passed_to_a_helper_with_an_extensions_argument(self):
        snippet = self.ROOT + 'let files = try sources(under: "src/mcp", extensions: ["rs"])\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_src_in_a_tuple_of_directory_and_extensions(self):
        snippet = self.ROOT + 'let scans: [(String, [String])] = [\n    ("src/ipc", ["rs"]),\n]\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_src_file_passed_to_a_source_helper(self):
        snippet = self.ROOT + 'let rust = try source("src/ipc/protocol.rs")\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_src_directory_appended_to_the_root(self):
        snippet = self.ROOT + 'let src = repoRoot().appendingPathComponent("src")\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_src_read_when_the_root_is_an_interpolated_file_path(self):
        snippet = 'var root = URL(fileURLWithPath: "\\(#filePath)")\nlet r = try source("src/ipc/protocol.rs")\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_src_read_with_an_interpolated_tail(self):
        snippet = self.ROOT + 'let r = try source("src/\\(name).rs")\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_build_script_and_toolchain_files_from_the_root(self):
        for name in ["build.rs", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml"]:
            with self.subTest(name=name):
                snippet = self.ROOT + f'let r = try source("{name}")\n'
                self.assertEqual(len(self.violations(snippet)), 1)

    def test_reports_each_distinct_src_literal_once_per_value(self):
        snippet = self.ROOT + 'a("src/a.rs")\nb("src/b.rs")\nc("src/a.rs")\n'
        self.assertEqual(len(self.violations(snippet)), 2)

    def test_a_read_that_survives_a_trailing_comment_is_still_reported(self):
        snippet = self.ROOT + 'let r = try source("src/ipc/protocol.rs")  // the wire enum\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_does_not_report_src_literals_in_a_file_without_a_file_path_root(self):
        snippet = (
            'let payload = CodePayload(path: "src/main.rs", revision: "deadbeef")\n'
            'XCTAssertEqual(doc.path, "src/main.rs")\n'
            'let names = ["src", "build.rs", "Cargo.toml"]\n'
            'for dir in ["macOS/Nostromo", "src"] {\n'
            'let r = try source("src/ipc/protocol.rs")\n'
        )
        self.assertEqual(self.violations(snippet), [])

    def test_the_static_string_default_argument_counts_as_a_possible_repo_root(self):
        # `file: StaticString = #filePath` is how `fv4RepoRoot(file:)` and nine other files get the
        # repo root, and from the text alone it cannot be told apart from an assert helper's
        # default argument. The guard errs toward reporting: a `src` literal next to it is a read
        # until proven otherwise (no file in the real tree has one as plain data).
        snippet = (
            "func fail(_ message: String, file: StaticString = #filePath, line: UInt = #line) {}\n"
            'let r = try source("src/ipc/protocol.rs")\n'
        )
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_does_not_report_src_literals_that_only_appear_in_comments(self):
        snippet = (
            self.ROOT
            + '// the wire enum lives in "src/ipc/protocol.rs" and ("src/ipc", ["rs"])\n'
            + '/* try source("src/ipc/protocol.rs")\n   for dir in ["macOS", "src"] */\n'
            + '/// `appendingPathComponent("src")` would be a read\n'
            + 'let ok = 1 // source("src/lib.rs")\n'
        )
        self.assertEqual(self.violations(snippet), [])

    def test_does_not_report_src_text_inside_a_multi_line_string(self):
        snippet = (
            self.ROOT
            + 'let json = """\n{"path": "src/main.rs", "old": "build.rs"}\n"""\n'
            + 'let raw = #"{"path": "x"}"#\n'
        )
        self.assertEqual(self.violations(snippet), [])

    def test_a_slash_slash_inside_a_string_is_not_a_comment(self):
        # If it were, the read after it on the same line would be blanked and missed.
        snippet = self.ROOT + 'let r = f("https://example.com", try source("src/ipc/protocol.rs"))\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_lookalike_literals_from_the_root_are_not_reads(self):
        snippet = (
            self.ROOT
            + 'a("srcs/x.rs")\nb("source")\nc("mysrc")\nd("src.rs")\ne("macOS/src/x")\nf("build.rs.bak")\ng("sub/Cargo.toml")\n'
        )
        self.assertEqual(self.violations(snippet), [])

    def test_does_not_report_bare_directory_literal_outside_a_for_in_walk(self):
        snippet = 'let names = ["docs", "tests"]\n'
        self.assertEqual(self.violations(snippet), [])

    def test_does_not_report_read_of_mac_app_source(self):
        snippet = 'let u = root.appendingPathComponent("macOS/Nostromo/Data/AppStore.swift")\n'
        self.assertEqual(self.violations(snippet), [])

    def test_does_not_report_known_carved_out_reads(self):
        snippet = (
            'b.appendingPathComponent("tests/fixtures/tracker/\\(name)")\n'
            'c.appendingPathComponent("tests/fixtures/mother-contract")\n'
        )
        self.assertEqual(self.violations(snippet), [])

    def test_the_verdict_follows_the_classifier_not_a_hardcoded_list(self):
        # With a classifier that still treats src/ as Swift-relevant (the old
        # behaviour) the same snippet is fine: the guard defers to it.
        def old_classifier(paths):
            return any(p.startswith("src/") or p == "src" or p == "build.rs" for p in paths) or _mod().swift_jobs_needed(paths)

        snippet = (
            self.ROOT
            + 'let r = try source("src/ipc/protocol.rs")\n'
            + 'let s = repoRoot().appendingPathComponent("src")\n'
            + 'let b = try source("build.rs")\n'
        )
        self.assertEqual(find_violations(snippet, old_classifier), [])
        self.assertEqual(len(find_violations(snippet, _mod().swift_jobs_needed)), 3)


_FIXTURE_FIX_HINT = (
    "Fix: a Swift file reads a fixture directory that scripts/ci_changes.py classifies WITHOUT the "
    "file's job group. Add the group to that key's line in _FIXTURE_READERS (for example "
    '"standup": frozenset(("mac", "kit")),) or stop reading the directory from that file. '
    "A directory in neither constant needs nothing: it runs every Swift job."
)

_DERIVED_FIXTURE_READERS = None


def derived_fixture_readers():
    """`{key: {group: [reading files]}}` over the real Swift tree (scanned once)."""
    global _DERIVED_FIXTURE_READERS
    if _DERIVED_FIXTURE_READERS is None:
        derived = {}
        for path in iter_swift_files():
            rel = os.path.relpath(path, REPO_ROOT)
            for key in fixture_keys_read(_read(path)):
                for group in reading_groups(rel):
                    derived.setdefault(key, {}).setdefault(group, []).append(rel)
        _DERIVED_FIXTURE_READERS = derived
    return _DERIVED_FIXTURE_READERS


def fixture_map_gaps(derived, readers):
    """Messages for every mapped key that Swift reads from a group the map lacks."""
    gaps = []
    for key, groups in sorted(derived.items()):
        if key not in readers:
            continue
        for group, files in sorted(groups.items()):
            if group not in readers[key]:
                gaps.append("%s: read by %s (%s) but not mapped" % (key, group, ", ".join(sorted(files))))
    return gaps


class FixtureReadMapTests(unittest.TestCase):
    def test_the_fixture_map_covers_what_swift_reads(self):
        gaps = fixture_map_gaps(derived_fixture_readers(), _mod()._FIXTURE_READERS)
        self.assertEqual(gaps, [], _FIXTURE_FIX_HINT + "\n" + "\n".join(gaps))

    def test_the_gap_check_bites_when_a_group_is_removed_from_the_map(self):
        readers = {k: set(v) for k, v in _mod()._FIXTURE_READERS.items()}
        readers["a2ui"].discard("kit")
        self.assertTrue(any(g.startswith("a2ui: read by kit") for g in fixture_map_gaps(derived_fixture_readers(), readers)))
        readers = {k: set(v) for k, v in _mod()._FIXTURE_READERS.items()}
        readers["standup"].discard("mac")
        self.assertTrue(any(g.startswith("standup: read by mac") for g in fixture_map_gaps(derived_fixture_readers(), readers)))

    def test_the_gap_check_ignores_unclassified_keys_and_wider_mappings(self):
        derived = {"brand_new": {"mac": ["macOS/NostromoTests/T.swift"]}, "standup": {"mac": ["macOS/x.swift"]}}
        readers = {"standup": {"mac", "kit", "ios"}}
        self.assertEqual(fixture_map_gaps(derived, readers), [])

    def test_no_swift_file_reads_a_key_listed_as_unread(self):
        clash = set(derived_fixture_readers()) & set(_mod()._FIXTURES_NOT_READ_BY_SWIFT)
        self.assertEqual(clash, set(), "Swift reads keys listed in _FIXTURES_NOT_READ_BY_SWIFT: %s" % sorted(clash))

    def test_every_existing_fixture_key_is_in_at_most_one_constant(self):
        module = _mod()
        for entry in sorted(REAL_FIXTURE_ENTRIES):
            with self.subTest(entry=entry):
                self.assertFalse(entry in module._FIXTURE_READERS and entry in module._FIXTURES_NOT_READ_BY_SWIFT)
        unclassified = sorted(
            REAL_FIXTURE_ENTRIES - set(module._FIXTURE_READERS) - set(module._FIXTURES_NOT_READ_BY_SWIFT)
        )
        print("unclassified fixture keys present on disk (conservative): %s" % ", ".join(unclassified))

    def test_the_constants_name_no_key_that_is_gone_from_the_tree(self):
        # A typo in a key would silently leave the real directory conservative.
        module = _mod()
        missing = (set(module._FIXTURE_READERS) | set(module._FIXTURES_NOT_READ_BY_SWIFT)) - REAL_FIXTURE_ENTRIES
        self.assertEqual(missing, set(), sorted(missing))

    def test_information_lines(self):
        module = _mod()
        derived = derived_fixture_readers()
        unclassified = sorted(set(derived) - set(module._FIXTURE_READERS) - set(module._FIXTURES_NOT_READ_BY_SWIFT))
        print("unclassified fixture keys read by Swift (conservative): %s" % ", ".join(unclassified))
        wider = sorted(
            "%s(%s)" % (k, ",".join(sorted(set(g) - set(derived.get(k, {})))))
            for k, g in module._FIXTURE_READERS.items()
            if set(g) - set(derived.get(k, {}))
        )
        print("fixture keys mapped wider than read: %s" % ", ".join(wider))

    def test_vacuity_the_derivation_finds_the_known_readers(self):
        derived = derived_fixture_readers()
        groups = lambda key: set(derived.get(key, {}))
        self.assertEqual(groups("a2ui"), {"mac", "kit"})
        self.assertEqual(groups("standup"), {"mac"})
        self.assertEqual(groups("mother-contract"), {"mac", "kit"})
        self.assertLessEqual({"kit"}, groups("hosts"))
        self.assertLessEqual({"mac"}, groups("act"))  # resolved through the golden(_:) helper (G3)
        with_reads = [p for p in iter_swift_files() if fixture_keys_read(_read(p))]
        self.assertGreaterEqual(len(with_reads), 40)

    def test_no_real_swift_file_reads_a_fixture_key_its_groups_would_skip(self):
        violations = []
        for path in iter_swift_files():
            violations.extend(fixture_violations(_read(path), os.path.relpath(path, REPO_ROOT)))
        self.assertEqual(violations, [], _FIXTURE_FIX_HINT + "\n" + "\n".join(violations))


class FixtureReadScannerBitesTests(unittest.TestCase):
    ROOT = "let root = URL(fileURLWithPath: #filePath)\n"
    MAC = "macOS/NostromoTests/T.swift"
    KIT = "Shared/NostromoKit/Tests/NostromoKitTests/T.swift"
    IOS = "iOS/NostromoTests/T.swift"

    def violations(self, snippet, label):
        return fixture_violations(snippet, label)

    def test_a_kit_file_reading_a_mac_only_key_is_reported(self):
        snippet = 'let u = url.appendPathComponent("tests/fixtures/standup/x.json")\n'
        self.assertEqual(len(self.violations(snippet, self.KIT)), 1)

    def test_a_mac_file_reading_a_kit_only_key_is_reported(self):
        snippet = 'let u = root.appendingPathComponent("tests/fixtures/approvals/q.json")\n'
        self.assertEqual(len(self.violations(snippet, self.MAC)), 1)

    def test_a_root_deriving_file_with_a_fixture_literal_is_reported(self):
        snippet = self.ROOT + 'let p = "tests/fixtures/push-vocab/reason_phrases.json"\n'
        self.assertEqual(len(self.violations(snippet, self.MAC)), 1)

    def test_an_interpolated_path_to_an_unread_key_is_reported(self):
        snippet = self.ROOT + 'let p = "\\(root.path)/tests/fixtures/huey/x.json"\n'
        self.assertEqual(len(self.violations(snippet, self.MAC)), 1)

    def test_a_root_read_plus_a_relative_name_resolves_to_its_key(self):
        snippet = 'let r = root.appendingPathComponent("tests/fixtures")\nlet d = golden("approvals/q.json")\n'
        self.assertEqual(fixture_keys_read(snippet), {"approvals"})
        self.assertEqual(len(self.violations(snippet, self.MAC)), 1)

    def test_a_root_read_with_only_bare_wire_tags_is_the_unresolvable_violation(self):
        snippet = 'let r = root.appendingPathComponent("tests/fixtures")\nlet tag = "approvals"\n'
        found = self.violations(snippet, self.MAC)
        self.assertEqual(len(found), 1)
        self.assertIn("reads the tests/fixtures root but names no fixture directory", found[0])

    def test_an_ios_file_reading_a2ui_is_reported(self):
        snippet = 'let u = root.appendingPathComponent("tests/fixtures/a2ui/x.json")\n'
        self.assertEqual(len(self.violations(snippet, self.IOS)), 1)

    def test_a_dot_dot_prefix_does_not_hide_the_read(self):
        snippet = 'let u = base.appendingPathComponent("../../tests/fixtures/standup/x")\n'
        self.assertEqual(len(self.violations(snippet, self.KIT)), 1)

    def test_a_relative_root_file_name_is_a_key(self):
        snippet = 'let r = root.appendingPathComponent("tests/fixtures")\nlet f = path("work_query_cases.json")\n'
        self.assertEqual(fixture_keys_read(snippet), {"work_query_cases.json"})

    def test_reads_of_the_readers_own_keys_are_not_reported(self):
        for snippet, label in (
            ('let u = root.appendingPathComponent("tests/fixtures/standup/copy/x.txt")\n', self.MAC),
            ('let u = url.appendPathComponent("tests/fixtures/hosts/\\(name).json")\n', self.KIT),
        ):
            with self.subTest(snippet=snippet):
                self.assertEqual(self.violations(snippet, label), [])

    def test_bare_wire_tags_without_a_fixture_read_are_not_reads(self):
        snippet = 'let kinds = ["presence", "huey", "approvals", "act"]\nlet s = "presence"\n'
        self.assertEqual(fixture_keys_read(snippet), set())
        self.assertEqual(self.violations(snippet, self.MAC), [])

    def test_comments_and_multiline_strings_are_not_reads(self):
        snippet = (
            '// reads tests/fixtures/huey/x.json\n'
            '/* appendingPathComponent("tests/fixtures/huey/x.json") */\n'
            'let doc = """\n    root.appendingPathComponent("tests/fixtures/huey/x.json")\n    """\n'
        )
        self.assertEqual(fixture_keys_read(snippet), set())
        self.assertEqual(self.violations(snippet, self.MAC), [])

    def test_an_unclassified_key_is_conservative_and_not_a_violation(self):
        snippet = 'let u = root.appendingPathComponent("tests/fixtures/brand_new/x.json")\n'
        module = _mod()
        self.assertNotIn("brand_new", module._FIXTURE_READERS)
        self.assertNotIn("brand_new", module._FIXTURES_NOT_READ_BY_SWIFT)
        self.assertEqual(fixture_keys_read(snippet), {"brand_new"})
        self.assertEqual(self.violations(snippet, self.MAC), [])
        self.assertEqual(fixture_map_gaps({"brand_new": {"mac": [self.MAC]}}, module._FIXTURE_READERS), [])

    def test_the_verdict_follows_the_map(self):
        snippet = 'let u = url.appendPathComponent("tests/fixtures/standup/x.json")\n'
        self.assertEqual(len(self.violations(snippet, self.KIT)), 1)
        module = _mod()
        original = module._FIXTURE_READERS
        module._FIXTURE_READERS = dict(original, standup=frozenset(("mac", "kit")))
        try:
            self.assertEqual(self.violations(snippet, self.KIT), [])
        finally:
            module._FIXTURE_READERS = original

    def test_a_mac_file_reading_a_python_suite_path_is_reported(self):
        snippet = 'let u = root.appendingPathComponent("tests/ios_policy/data.json")\n'
        self.assertEqual(len(group_violations(find_repo_relative_reads(snippet), self.MAC)), 1)

    def test_a_root_deriving_file_with_a_suite_literal_is_reported(self):
        snippet = self.ROOT + 'let p = "tests/ci_policy/x.py"\n'
        self.assertEqual(len(group_violations(find_repo_relative_reads(snippet), self.KIT)), 1)


class SwiftScannerLexingTests(unittest.TestCase):
    """The comment and string stripper the scanner stands on."""

    def test_line_comment_is_blanked_and_newlines_are_kept(self):
        code, literals = scan_swift('let a = 1 // "x"\nlet b = "y"\n')
        self.assertEqual(code.count("\n"), 2)
        self.assertNotIn('"x"', code)
        self.assertEqual(literals, ["y"])

    def test_nested_block_comment_is_blanked(self):
        code, literals = scan_swift('/* a /* "x" */ "y" */ let z = "w"\n')
        self.assertEqual(literals, ["w"])
        self.assertNotIn("x", code.replace("let", "").replace("w", ""))

    def test_url_in_a_string_is_not_a_comment(self):
        _, literals = scan_swift('let u = "https://x.test/a"  // tail\nlet v = "after"\n')
        self.assertEqual(literals, ["https://x.test/a", "after"])

    def test_escaped_quote_does_not_end_the_string(self):
        _, literals = scan_swift('let s = "a \\" // not a comment"\nlet t = "b"\n')
        self.assertEqual(literals, ['a \\" // not a comment', "b"])

    def test_interpolation_keeps_the_raw_text_and_finds_nested_literals(self):
        _, literals = scan_swift('let s = "x/\\(name + "src")/y"\n')
        self.assertIn("x/\\(name + \"src\")/y", literals)
        self.assertIn("src", literals)

    def test_raw_string_with_hashes(self):
        _, literals = scan_swift('let r = #"a "quoted" \\(b)"#\nlet t = "c"\n')
        self.assertEqual(literals, ['a "quoted" \\(b)', "c"])

    def test_pound_directives_are_not_strings(self):
        _, literals = scan_swift('#if DEBUG\nlet a = "x"\n#endif\nlet f = #filePath\n')
        self.assertEqual(literals, ["x"])

    def test_multi_line_string_is_blanked_not_listed(self):
        code, literals = scan_swift('let j = """\n  "src/a.rs"\n"""\nlet k = "z"\n')
        self.assertEqual(literals, ["z"])
        self.assertNotIn("src/a.rs", code)

    def test_unterminated_string_does_not_swallow_the_next_line(self):
        _, literals = scan_swift('let broken = "abc\nlet fine = "def"\n')
        self.assertEqual(literals, ["def"])

    def test_output_has_the_same_length_as_the_input(self):
        text = 'a /* b */ "c \\(d) e" // f\n#"g"# """\nh\n""" i\n'
        code, _ = scan_swift(text)
        self.assertEqual(len(code), len(text))


# ---------------------------------------------------------------------------
# Drift guard, Rust and Python side: tests that read repo docs.
#
# The `code` gate skips docs/** and .claude/** except two carved-out docs. If a
# Rust or Python test starts reading another doc, a change to that doc would skip
# the very job that reads it. This scans for such reads and asserts the `code`
# classifier does not skip any.
#
# Rust (tests/ and src/, comments blanked, string contents masked so a macro
# spelled inside a string is not code). A repo doc read is one of:
#   (a) include_str!/include_bytes! whose argument names a docs/.claude path
#   (b) an `env!("CARGO_MANIFEST_DIR")` expression: the macro's enclosing
#       `concat!(...)` / `format!(...)` / `Path::new(...)` argument list plus any
#       `.join(...)` calls chained right after it, when the path they spell starts
#       at docs/ or .claude/
#   (c) a relative read: read_to_string / read_dir / File::open / fs::read /
#       Path::new / PathBuf::from of a literal starting `docs/` or `.claude/`
# "Starts at" means the first path segment after dropping `..`, `.`, empty and
# `{}` placeholder segments, so `tests/fixtures/docs/a.md` is not a docs read and
# `home.join(".claude")` (no CARGO_MANIFEST_DIR, no relative read) is not seen.
#
# Python (ast): os.path.join / Path(...) / `/` / .joinpath / f-string over a
# repo-root name (REPO_ROOT, ROOT, REPO, ROOT_DIR, repo_root) whose first path
# component is docs or .claude.
# ---------------------------------------------------------------------------
DOC_ROOT_SEGMENTS = ("docs", ".claude")
RUST_SCAN_ROOTS = ("tests", "src")
PYTHON_ROOT_NAMES = ("REPO_ROOT", "ROOT", "REPO", "ROOT_DIR", "repo_root")
SCAN_SKIP_DIRS = {"target", ".git", "node_modules", "__pycache__", ".build", "build"}
_RUST_RAW_STRING_RE = re.compile(r'b?r(#*)"')
# The only places the lexer has to stop: comments, quotes, brackets, a string
# prefix at the start of a word (`b"`, `r"`, `r#"`, `br#"`) and any plain quote.
_RUST_TOKEN_RE = re.compile(r'//|/\*|[()\[\]{}\']|(?<![A-Za-z0-9_])b?r#*"|(?<![A-Za-z0-9_])b"|"')
_RUST_INCLUDE_RE = re.compile(r"\binclude_(?:str|bytes)!\s*\(")
_RUST_ENV_RE = re.compile(r'\benv!\s*\(\s*"')
_RUST_JOIN_RE = re.compile(r"\s*\.\s*(?:join|joinpath|push)\s*\(")
_RUST_RELATIVE_READ_RE = re.compile(
    r'(?:\bread_to_string|\bread_dir|\bFile::open|\bfs::read|\bPath::new|\bPathBuf::from)\s*\(\s*(?:&\s*)?"'
)


class RustSource:
    """One Rust file lexed: `masked` is the text with comments blanked and string
    contents blanked (same length); `strings` is `[(start, end, value)]`; `pairs`
    maps each open bracket to its close; `parent` maps each open bracket to the
    open bracket enclosing it (or None)."""

    def __init__(self, text):
        n = len(text)
        masked, strings, pairs, parent, stack = [], [], {}, {}, []
        i = 0
        while i < n:
            m = _RUST_TOKEN_RE.search(text, i)
            if m is None:
                masked.append(text[i:])
                break
            if m.start() > i:
                masked.append(text[i : m.start()])
            i = m.start()
            token = m.group()
            if token == "//":
                j = text.find("\n", i)
                j = n if j < 0 else j
                masked.append(_blank(text[i:j]))
                i = j
            elif token == "/*":
                j = _end_of_block_comment(text, i)
                masked.append(_blank(text[i:j]))
                i = j
            elif token == "'":
                if text.startswith("\\", i + 1):
                    j = text.find("'", i + 3)
                    end = n if j < 0 else j + 1
                    masked.append(_blank(text[i:end]))
                    i = end
                elif text.startswith("'", i + 2):
                    masked.append(_blank(text[i : i + 3]))
                    i += 3
                else:  # a lifetime
                    masked.append("'")
                    i += 1
            elif token in "([{":
                parent[i] = stack[-1] if stack else None
                stack.append(i)
                masked.append(token)
                i += 1
            elif token in ")]}":
                if stack:
                    pairs[stack.pop()] = i
                masked.append(token)
                i += 1
            elif "r" in token:  # a raw string: r"..", r#".."#, br#".."#
                raw = _RUST_RAW_STRING_RE.match(text, i)
                closer = '"' + raw.group(1)
                j = text.find(closer, raw.end())
                content_end = n if j < 0 else j
                end = n if j < 0 else j + len(closer)
                value = text[raw.end() : content_end]
                strings.append((i, end, value))
                masked.append(text[i : raw.end()] + _blank(value) + text[content_end:end])
                i = end
            else:  # a (byte) string with escapes
                q = i + len(token)
                j = q
                while j < n and text[j] != '"':
                    j += 2 if text[j] == "\\" else 1
                j = min(j, n)
                end = min(j + 1, n)
                value = text[q:j]
                strings.append((i, end, value))
                masked.append(text[i:q] + _blank(value) + text[j:end])
                i = end
        self.masked = "".join(masked)
        self.strings = strings
        self.by_start = {s: (e, v) for s, e, v in strings}
        self.pairs = pairs
        self.parent = parent

    def literals_between(self, lo, hi, exclude=None):
        """Concatenated values of the string literals inside (lo, hi), skipping any
        inside the (lo2, hi2) span `exclude`."""
        values = []
        for start, _end, value in self.strings:
            if lo < start < hi and not (exclude and exclude[0] < start < exclude[1]):
                values.append(value)
        return "".join(values)


def repo_doc_path(path_text):
    """`docs/...` or `.claude/...` when `path_text` starts at one of them (after
    dropping `..`, `.`, empty and `{}` placeholder segments), else None."""
    segments = [s for s in path_text.split("/") if s not in ("", ".", "..")]
    while segments and re.fullmatch(r"\{[^}]*\}", segments[0]):
        segments.pop(0)
    if segments and segments[0] in DOC_ROOT_SEGMENTS:
        return "/".join(segments)
    return None


def find_rust_doc_reads(rust_text):
    """Repo-relative docs paths a Rust source reads (see the block comment above)."""
    if "docs" not in rust_text and ".claude" not in rust_text:
        return set()  # every read shape needs one of these in a literal: skip the slow lexing
    src = RustSource(rust_text)
    reads = set()

    for m in _RUST_INCLUDE_RE.finditer(src.masked):
        open_paren = m.end() - 1
        close = src.pairs.get(open_paren)
        if close is None:
            continue
        spelled = "".join(
            v for s, _e, v in src.strings if open_paren < s < close and v != "CARGO_MANIFEST_DIR"
        )
        path = repo_doc_path(spelled)
        if path:
            reads.add(path)

    for m in _RUST_ENV_RE.finditer(src.masked):
        if src.by_start.get(m.end() - 1, (0, ""))[1] != "CARGO_MANIFEST_DIR":
            continue
        env_open = src.masked.index("(", m.start())
        env_close = src.pairs.get(env_open)
        if env_close is None:
            continue
        outer = src.parent.get(env_open)
        components = [""]
        after = env_close + 1
        if outer is not None and src.masked[outer] == "(" and outer in src.pairs:
            components = [src.literals_between(outer, src.pairs[outer], exclude=(env_open, env_close))]
            after = src.pairs[outer] + 1
        while True:
            join = _RUST_JOIN_RE.match(src.masked, after)
            if join is None:
                break
            open_paren = join.end() - 1
            close = src.pairs.get(open_paren)
            if close is None:
                break
            components.append(src.literals_between(open_paren, close))
            after = close + 1
        path = repo_doc_path("/".join(components))
        if path:
            reads.add(path)

    for m in _RUST_RELATIVE_READ_RE.finditer(src.masked):
        value = src.by_start.get(m.end() - 1, (0, ""))[1]
        if not value.startswith("/"):
            path = repo_doc_path(value)
            if path:
                reads.add(path)
    return reads


def _repo_root_name(node):
    return (isinstance(node, ast.Name) and node.id in PYTHON_ROOT_NAMES) or (
        isinstance(node, ast.Attribute) and node.attr in PYTHON_ROOT_NAMES
    )


def _string_constants(nodes):
    return [n.value for n in nodes if isinstance(n, ast.Constant) and isinstance(n.value, str)]


def _rooted_components(node):
    """`[components]` when `node` spells a path under a repo-root name
    (`ROOT / "a" / "b"`, `os.path.join(ROOT, "a")`, `Path(ROOT, "a")`,
    `ROOT.joinpath("a")`, `f"{ROOT}/a"`), else None."""
    if _repo_root_name(node):
        return []
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
        left = _rooted_components(node.left)
        if left is None:
            return None
        return left + _string_constants([node.right])
    if isinstance(node, ast.Call):
        func = node.func
        name = func.attr if isinstance(func, ast.Attribute) else getattr(func, "id", None)
        if name == "joinpath" and isinstance(func, ast.Attribute):
            base = _rooted_components(func.value)
            return None if base is None else base + _string_constants(node.args)
        if name in ("join", "Path", "PurePath") and node.args:
            base = _rooted_components(node.args[0])
            return None if base is None else base + _string_constants(node.args[1:])
        return None
    if isinstance(node, ast.JoinedStr):
        parts = node.values
        for index, part in enumerate(parts):
            if isinstance(part, ast.FormattedValue) and _rooted_components(part.value) is not None:
                tail = _string_constants(parts[index + 1 :])
                return ["".join(tail)]
    return None


def _chain_links(node):
    """The sub-expression of a rooted path expression that is itself a rooted path."""
    if isinstance(node, ast.BinOp):
        return [node.left]
    if isinstance(node, ast.Call):
        if isinstance(node.func, ast.Attribute) and node.func.attr == "joinpath":
            return [node.func.value]
        return node.args[:1]
    return []


def find_python_doc_reads(python_text):
    """Repo-relative docs paths a Python source builds from a repo-root name."""
    reads = set()
    inner = set()  # the shorter chains inside a longer one: `ROOT / "docs"` in `ROOT / "docs" / "x"`
    for node in ast.walk(ast.parse(python_text)):  # parents are visited before their children
        if id(node) in inner:
            inner.update(id(child) for child in _chain_links(node))
            continue
        components = _rooted_components(node)
        if components:
            for child in _chain_links(node):
                inner.add(id(child))
            path = repo_doc_path("/".join(components))
            if path:
                reads.add(path)
    return reads


def _doc_read_candidates(path):
    """Concrete repo paths to ask the classifier about for one docs read. A
    directory read (`docs`, `.claude`, `docs/mcp`) stands for every file under it."""
    path = path.rstrip("/")
    last = path.rsplit("/", 1)[-1]
    if path in DOC_ROOT_SEGMENTS or "." not in last.lstrip("."):
        return [path, path + "/x", path + "/x.md"]
    return [path]


def find_doc_read_violations(reads, needed, label="<snippet>"):
    """Reads that the `code` classifier would consider skippable (a drift bug)."""
    violations = []
    for path in sorted(reads):
        for candidate in _doc_read_candidates(path):
            if needed([candidate]) is not True:
                violations.append(
                    f"{label}: reads {path!r} but the code gate treats {candidate!r} as skippable"
                )
                break
    return violations


def _iter_files(roots, suffix, root=REPO_ROOT):
    for top in roots:
        for dirpath, dirnames, filenames in os.walk(os.path.join(root, top)):
            dirnames[:] = sorted(d for d in dirnames if d not in SCAN_SKIP_DIRS)
            for name in sorted(filenames):
                if name.endswith(suffix):
                    yield os.path.join(dirpath, name)


def iter_rust_files(root=REPO_ROOT):
    return _iter_files(RUST_SCAN_ROOTS, ".rs", root)


def iter_python_test_files(root=REPO_ROOT):
    for path in _iter_files(["tests"], ".py", root):
        yield path
    for dirpath, dirnames, filenames in os.walk(os.path.join(root, "scripts")):
        dirnames[:] = sorted(d for d in dirnames if d not in SCAN_SKIP_DIRS)
        rel = os.path.relpath(dirpath, os.path.join(root, "scripts")).split(os.sep)
        if "tests" in rel:
            for name in sorted(filenames):
                if name.endswith(".py"):
                    yield os.path.join(dirpath, name)


_RUST_READS_BY_FILE = None


def _real_rust_doc_reads_by_file():
    """`{relative path: set of docs read}` over the real tree (scanned once: the
    lexer is the slow part of this module)."""
    global _RUST_READS_BY_FILE
    if _RUST_READS_BY_FILE is None:
        _RUST_READS_BY_FILE = {
            os.path.relpath(path, REPO_ROOT): find_rust_doc_reads(_read(path))
            for path in iter_rust_files()
        }
    return _RUST_READS_BY_FILE


def _all_rust_doc_reads():
    """`{doc: [files that read it]}` over the real tree."""
    found = {}
    for rel, docs in _real_rust_doc_reads_by_file().items():
        for doc in docs:
            found.setdefault(doc, []).append(rel)
    return found


class RustAndPythonTestsDoNotReadSkippableDocsTests(unittest.TestCase):
    def test_no_rust_test_reads_a_doc_the_code_gate_skips(self):
        needed = _mod().code_jobs_needed
        violations = []
        for rel, docs in _real_rust_doc_reads_by_file().items():
            violations.extend(find_doc_read_violations(docs, needed, rel))
        self.assertEqual(
            violations,
            [],
            "Rust sources read docs that ci_changes.py would let CI skip. Either carve "
            "the doc out of the skippable set in scripts/ci_changes.py (code_jobs_needed) "
            "or stop reading it from Rust:\n" + "\n".join(violations),
        )

    def test_no_python_test_reads_a_doc_the_code_gate_skips(self):
        needed = _mod().code_jobs_needed
        violations = []
        for path in iter_python_test_files():
            rel = os.path.relpath(path, REPO_ROOT)
            try:
                reads = find_python_doc_reads(_read(path))
            except SyntaxError as error:
                violations.append(f"{rel}: cannot be parsed to scan for doc reads: {error}")
                continue
            violations.extend(find_doc_read_violations(reads, needed, rel))
        self.assertEqual(
            violations,
            [],
            "Python tests read docs that ci_changes.py would let CI skip:\n" + "\n".join(violations),
        )

    def test_rust_scanner_finds_the_known_docs_reads(self):
        # Vacuity guard: the two docs the code gate carves out are read by these
        # tests today; a scan that finds nothing would prove nothing.
        found = _all_rust_doc_reads()
        self.assertIn("tests/terminal_agent_guide_docs.rs", found.get("docs/terminal.md", []))
        self.assertIn("tests/terminal_staging_tools.rs", found.get("docs/terminal.md", []))
        self.assertIn("tests/terminal_staging_tools.rs", found.get("docs/mcp/tools.md", []))

    def test_every_doc_read_by_rust_today_is_a_carved_out_doc(self):
        # What makes the guard pass: the classifier's carve-out list is exactly the
        # set of docs Rust reads. A new read must be added there, or the guard above fails.
        self.assertEqual(sorted(_all_rust_doc_reads()), sorted(CARVED_OUT_DOCS))

    def test_the_carve_out_list_is_what_makes_the_real_reads_pass(self):
        def skips_all_docs(paths):
            return not all(p.startswith(("docs/", ".claude/")) for p in paths)

        violations = []
        for rel, docs in _real_rust_doc_reads_by_file().items():
            violations.extend(find_doc_read_violations(docs, skips_all_docs, rel))
        joined = "\n".join(violations)
        self.assertIn("'docs/terminal.md'", joined)
        self.assertIn("'docs/mcp/tools.md'", joined)
        self.assertIn("tests/terminal_staging_tools.rs", joined)
        self.assertIn("tests/terminal_agent_guide_docs.rs", joined)

    def test_the_classifier_stays_the_judge_for_python_reads_too(self):
        def skips_all_docs(paths):
            return not all(p.startswith(("docs/", ".claude/")) for p in paths)

        reads = find_python_doc_reads('x = os.path.join(REPO_ROOT, "docs", "terminal.md")\n')
        self.assertEqual(find_doc_read_violations(reads, _mod().code_jobs_needed), [])
        self.assertEqual(len(find_doc_read_violations(reads, skips_all_docs)), 1)

    def test_every_python_test_file_in_the_tree_parses(self):
        files = list(iter_python_test_files())
        self.assertGreater(len(files), 20)
        for path in files:
            with self.subTest(path=os.path.relpath(path, REPO_ROOT)):
                ast.parse(_read(path))


class RustDocReadScannerBitesTests(unittest.TestCase):
    """The Rust scanner must be able to fail, and must stay quiet on what is not a repo doc read."""

    def reads(self, snippet):
        return find_rust_doc_reads(snippet)

    def violations(self, snippet):
        return find_doc_read_violations(self.reads(snippet), _mod().code_jobs_needed)

    def test_finds_every_read_shape_in_self_contained_snippets(self):
        shapes = {
            'std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/other.md")).unwrap();': "docs/other.md",
            'let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/other.md");': "docs/other.md",
            'let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs").join("other.md");': "docs/other.md",
            'let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".claude/prds/x.md");': ".claude/prds/x.md",
            'let p = format!("{}/docs/other.md", env!("CARGO_MANIFEST_DIR"));': "docs/other.md",
            'let t = include_str!("../docs/other.md");': "docs/other.md",
            'let t = include_str!("../../../.claude/prds/x.md");': ".claude/prds/x.md",
            'let t = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/other.md"));': "docs/other.md",
            'let t = std::fs::read_to_string("docs/other.md").unwrap();': "docs/other.md",
            'let f = File::open("docs/other.md")?;': "docs/other.md",
            'let b = fs::read("docs/other.md")?;': "docs/other.md",
            'let p = Path::new("docs/other.md");': "docs/other.md",
            'let p = PathBuf::from(".claude/notes/n.md");': ".claude/notes/n.md",
            'for e in std::fs::read_dir("docs")? {}': "docs",
            'let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");': "docs",
        }
        for snippet, expected in shapes.items():
            with self.subTest(snippet=snippet):
                self.assertEqual(self.reads(snippet), {expected})

    def test_finds_a_read_spread_over_several_lines(self):
        snippet = (
            "let guide =\n"
            "    std::fs::read_to_string(\n"
            "        std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\"))\n"
            "            .join(\"docs\")\n"
            "            .join(\"other.md\"),\n"
            "    )\n"
            "    .unwrap();\n"
        )
        self.assertEqual(self.reads(snippet), {"docs/other.md"})

    def test_a_read_of_an_ordinary_doc_is_a_violation(self):
        snippet = 'let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/other.md")).unwrap();\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_a_read_of_a_claude_file_is_a_violation(self):
        snippet = 'let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".claude").join("prds").join("x.md");\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_a_directory_walk_of_docs_is_a_violation(self):
        snippet = 'let d = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/docs")).unwrap();\n'
        self.assertEqual(len(self.violations(snippet)), 1)

    def test_mutating_a_carved_out_read_to_another_doc_turns_it_into_a_violation(self):
        real = 'let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/terminal.md")).unwrap();\n'
        self.assertEqual(self.reads(real), {"docs/terminal.md"})
        self.assertEqual(self.violations(real), [])
        mutated = real.replace("terminal.md", "other.md")
        self.assertEqual(self.reads(mutated), {"docs/other.md"})
        self.assertEqual(len(self.violations(mutated)), 1)
        tools = 'let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/mcp/tools.md")).unwrap();\n'
        self.assertEqual(self.violations(tools), [])
        self.assertEqual(len(self.violations(tools.replace("tools.md", "tracker.md"))), 1)

    def test_carved_out_reads_are_found_but_not_violations(self):
        for doc in CARVED_OUT_DOCS:
            snippet = f'let t = include_str!("../{doc}");\n'
            with self.subTest(doc=doc):
                self.assertEqual(self.reads(snippet), {doc})
                self.assertEqual(self.violations(snippet), [])

    def test_home_directory_claude_reads_are_not_repo_reads(self):
        snippet = (
            'let a = home.join(".claude");\n'
            'let b = home().join(".claude").join("projects");\n'
            'let c = home.join(".claude/settings.json");\n'
            'let d = dir.path().join(".claude/settings.json");\n'
            'let e = dirs_next::home_dir().map(|h| h.join(".claude").join("agents"));\n'
            'std::fs::create_dir_all(root.join(".claude/ideas")).unwrap();\n'
            'let f = tmp.path().join("docs").join("a.md");\n'
            'for name in [".claude/settings.json", ".claude/settings.local.json"] {}\n'
        )
        self.assertEqual(self.reads(snippet), set())

    def test_docs_and_claude_literals_that_are_test_data_are_not_reads(self):
        snippet = (
            'let args = json!({ "path": "docs/a.md", "repo": "Carefeed/x", "revision": "abc" });\n'
            'let files = vec!["docs/a.md", ".claude/wip/topic/index.md"];\n'
            'assert!(board.ends_with(".claude/wip/work/index.md"));\n'
            'assert!(!src.contains(".claude"));\n'
        )
        self.assertEqual(self.reads(snippet), set())

    def test_fixture_and_source_reads_under_the_manifest_dir_are_not_docs_reads(self):
        snippet = (
            'let a = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/docs/a.md");\n'
            'let b = concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs");\n'
            'let c = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src").join("docs");\n'
            'let d = include_str!("../tests/fixtures/docs/a.md");\n'
            'let e = std::fs::read_to_string("tests/fixtures/docs/a.md");\n'
            'let f = format!("{}/scripts/docs/x", env!("CARGO_MANIFEST_DIR"));\n'
        )
        self.assertEqual(self.reads(snippet), set())

    def test_comments_are_not_reads(self):
        snippet = (
            '// reads concat!(env!("CARGO_MANIFEST_DIR"), "/docs/other.md")\n'
            '/// see include_str!("../docs/other.md")\n'
            '/* let x = std::fs::read_to_string("docs/other.md");\n'
            '   File::open(".claude/x.md") */\n'
            'let ok = 1; // Path::new("docs/other.md")\n'
        )
        self.assertEqual(self.reads(snippet), set())

    def test_macro_text_inside_a_string_is_not_a_read(self):
        snippet = (
            'let sample = "include_str!(\\"../docs/other.md\\")";\n'
            'let sample2 = r#"concat!(env!("CARGO_MANIFEST_DIR"), "/docs/other.md")"#;\n'
            'let sample3 = "std::fs::read_to_string(\\"docs/other.md\\")";\n'
        )
        self.assertEqual(self.reads(snippet), set())

    def test_a_comment_marker_inside_a_string_does_not_hide_a_later_read(self):
        snippet = (
            'let u = "https://example.test/a"; let t = include_str!("../docs/other.md");\n'
        )
        self.assertEqual(self.reads(snippet), {"docs/other.md"})

    def test_char_literals_and_lifetimes_do_not_derail_the_lexer(self):
        snippet = (
            "fn f<'a>(s: &'a str) -> char { let q = '\"'; let b = '\\''; s.chars().next().unwrap_or(q) }\n"
            'let t = include_str!("../docs/other.md");\n'
        )
        self.assertEqual(self.reads(snippet), {"docs/other.md"})

    def test_lexer_keeps_the_source_length(self):
        text = 'a /* b */ "c" r#"d"# \'x\' // e\n'
        self.assertEqual(len(RustSource(text).masked), len(text))


class PythonDocReadScannerBitesTests(unittest.TestCase):
    def reads(self, snippet):
        return find_python_doc_reads(snippet)

    def violations(self, snippet):
        return find_doc_read_violations(self.reads(snippet), _mod().code_jobs_needed)

    def test_finds_every_read_shape_in_self_contained_snippets(self):
        shapes = {
            'text = open(os.path.join(REPO_ROOT, "docs", "other.md")).read()': "docs/other.md",
            'text = open(os.path.join(ROOT, "docs/other.md")).read()': "docs/other.md",
            'text = (REPO_ROOT / "docs" / "other.md").read_text()': "docs/other.md",
            'text = Path(REPO_ROOT, ".claude", "prds", "x.md").read_text()': ".claude/prds/x.md",
            'text = (Path(ROOT) / ".claude/prds/x.md").read_text()': ".claude/prds/x.md",
            'text = REPO.joinpath("docs", "other.md").read_text()': "docs/other.md",
            'text = open(os.path.join(ROOT_DIR, "docs", "other.md"))': "docs/other.md",
            'text = (repo_root / "docs/other.md").read_text(encoding="utf-8")': "docs/other.md",
            'text = open(f"{REPO_ROOT}/docs/other.md").read()': "docs/other.md",
            'text = d.REPO_ROOT.joinpath("docs", "other.md").read_text()': "docs/other.md",
            'listing = os.listdir(os.path.join(REPO_ROOT, "docs"))': "docs",
        }
        for snippet, expected in shapes.items():
            with self.subTest(snippet=snippet):
                self.assertEqual(self.reads(snippet + "\n"), {expected})

    def test_a_read_of_an_ordinary_doc_is_a_violation(self):
        self.assertEqual(len(self.violations('open(os.path.join(REPO_ROOT, "docs", "other.md"))\n')), 1)

    def test_a_read_of_a_claude_file_is_a_violation(self):
        self.assertEqual(len(self.violations('(REPO_ROOT / ".claude" / "plans" / "x.md").read_text()\n')), 1)

    def test_mutating_a_carved_out_read_to_another_doc_turns_it_into_a_violation(self):
        real = 'open(os.path.join(REPO_ROOT, "docs", "mcp", "tools.md")).read()\n'
        self.assertEqual(self.reads(real), {"docs/mcp/tools.md"})
        self.assertEqual(self.violations(real), [])
        self.assertEqual(len(self.violations(real.replace("tools.md", "tracker.md"))), 1)

    def test_other_roots_and_other_directories_are_not_doc_reads(self):
        snippet = (
            'a = os.path.join(REPO_ROOT, "scripts", "ci_changes.py")\n'
            'b = REPO_ROOT / "tests" / "docs" / "a.md"\n'
            'c = os.path.join(home, ".claude", "settings.json")\n'
            'd = Path(__file__).parent / "docs"\n'
            'e = Path.home() / ".claude" / "projects"\n'
            'f = os.path.join(REPO_ROOT, "tests", "fixtures", ".claude")\n'
            'g = os.path.join(tmp, "docs", "a.md")\n'
            'h = open(os.path.join(HOME, ".claude/settings.json"))\n'
        )
        self.assertEqual(self.reads(snippet), set())

    def test_comments_docstrings_and_plain_strings_are_not_reads(self):
        snippet = (
            '"""Reads os.path.join(REPO_ROOT, "docs", "other.md") in the docstring."""\n'
            '# open(os.path.join(REPO_ROOT, "docs", "other.md"))\n'
            'message = \'REPO_ROOT / "docs" / "other.md"\'\n'
            'path = "docs/other.md"\n'
            'ok = ["docs/a.md", ".claude/b.md"]\n'
        )
        self.assertEqual(self.reads(snippet), set())

    def test_a_syntax_error_is_not_swallowed(self):
        with self.assertRaises(SyntaxError):
            find_python_doc_reads("def broken(:\n")



# ---------------------------------------------------------------------------
# The scripts a Swift job runs or reads, DERIVED from what the jobs execute, and checked against the
# classifier's explicit "not read by Swift" list (`_SCRIPTS_NOT_READ_BY_SWIFT`). The classifier only
# skips a script that is on that list, so this guard is what keeps the list honest: if a job starts
# running a listed script (a new `run:` line, a make recipe, an Xcode run-script phase, a manifest, or
# another script that calls it) the test below fails and names the file and the one-line fix.
# ---------------------------------------------------------------------------
# `changes` runs the gate itself (scripts/ci_changes.py) that decides all four Swift jobs: a change to it
# must run every one of them.
SWIFT_JOBS = ("changes", "swift-tests-mac-shard", "swift-tests-mac", "swift-tests-kit", "ios-simulator-build")
SWIFT_MAKE_TARGETS = ("mac-test", "kit-test", "kit-build-watchos", "ios-test")
WORKFLOW_PATH = ".github/workflows/ci.yml"
# Scripts whose own text is not followed: the classifier holds every path it classifies as string data
# (`scripts/ci_rust_macos.py`, the skippable list), and opens nothing under scripts/.
LEAF_SCRIPTS = frozenset(("scripts/ci_changes.py",))
SWIFT_BUILD_CONFIG_SUFFIXES = (".pbxproj", ".xcscheme", ".xcconfig")

# A `scripts/...` mention; `_is_repo_scripts_mention` decides whose scripts/ directory it is.
_SCRIPT_MENTION_RE = re.compile(r"scripts(?:/[A-Za-z0-9_][A-Za-z0-9_.+-]*)+/?")
# `$SRCROOT/scripts` is the app project's own directory, not the repo's.
_PROJECT_RELATIVE_RE = re.compile(r"^\$[({]?(?:SRCROOT|PROJECT_DIR)[)}]?$")
# Any script-looking file name in a script's code. A name that matches a tracked script anywhere under
# scripts/ counts as a reference (over-approximate on purpose: the failure is a loud "add it to
# _SWIFT_JOB_SCRIPTS", never a silent skip), whatever way the path is spelled (`$HERE/lib/x.sh`,
# `${BASH_SOURCE%/*}/x.sh`, `os.path.join(ROOT, "scripts", "qa", "x.sh")`).
_FILE_TOKEN_RE = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.+-]*\.(?:py|sh|plist)\b")
_BLOCK_SCALAR = ("|", "|-", "|+", ">", ">-", ">+")


def tracked_files(root=REPO_ROOT):
    """`git ls-files`; a walk of the Swift and scripts directories when there is no git checkout."""
    try:
        out = subprocess.run(
            ["git", "-C", root, "ls-files", "-z"], capture_output=True, timeout=60, check=True
        ).stdout
        names = [n for n in out.decode("utf-8", errors="surrogateescape").split("\0") if n]
        if names:
            return sorted(names)
    except (OSError, subprocess.SubprocessError):
        pass
    found = []
    for top in ("scripts", "macOS", "iOS", "Shared"):
        for dirpath, dirnames, filenames in os.walk(os.path.join(root, top)):
            dirnames[:] = [d for d in dirnames if d not in ("build", ".build", "__pycache__")]
            found.extend(
                os.path.relpath(os.path.join(dirpath, n), root).replace(os.sep, "/") for n in filenames
            )
    return sorted(found + [n for n in ("Makefile", WORKFLOW_PATH) if os.path.isfile(os.path.join(root, n))])


def workflow_job_lines(workflow_text, job):
    """The lines of one top-level job of a workflow (`  <job>:` up to the next job)."""
    lines = workflow_text.splitlines()
    start = next((i for i, line in enumerate(lines) if line.rstrip() == "  %s:" % job), None)
    if start is None:
        raise AssertionError("job %r not found in the workflow: rename it in SWIFT_JOBS too" % job)
    end = next(
        (i for i in range(start + 1, len(lines)) if re.match(r"^(?:  [A-Za-z0-9_-]+:\s*$|\S)", lines[i])),
        len(lines),
    )
    return lines[start:end]


def run_texts(job_lines):
    """The shell text of every `run:` of a job (inline or block scalar), shell comment lines dropped."""
    texts = []
    i = 0
    while i < len(job_lines):
        m = re.match(r"^(\s*)(- )?run:\s*(.*?)\s*$", job_lines[i])
        i += 1
        if not m:
            continue
        key_column = len(m.group(1)) + (2 if m.group(2) else 0)
        value = m.group(3)
        if value not in _BLOCK_SCALAR:
            texts.append(value)
            continue
        block = []
        while i < len(job_lines):
            line = job_lines[i]
            if line.strip() and len(line) - len(line.lstrip()) <= key_column:
                break
            block.append(line)
            i += 1
        texts.append("\n".join(l for l in block if not l.strip().startswith("#")))
    return texts


def local_action_uses(job_lines):
    """`uses: ./...` steps: a local action's own scripts are invisible to this derivation."""
    return [l.strip() for l in job_lines if re.match(r"^\s*(?:- )?uses:\s*\./", l)]


def parse_makefile(text):
    """`({target: (dependencies, recipe text)}, {variable: value})`; recipe comment lines dropped."""
    rules, variables, current = {}, {}, None
    for line in text.splitlines():
        if line.startswith("\t"):
            if current is not None and not line.strip().startswith("#"):
                rules[current][1].append(line.strip())
            continue
        var = re.match(r"^([A-Za-z_][A-Za-z0-9_]*)\s*(?:::|:|\?|\+|!)?=\s*(.*)$", line)
        if var:
            variables[var.group(1)] = var.group(2)
            current = None
            continue
        rule = re.match(r"^([A-Za-z0-9_][A-Za-z0-9_. -]*?)\s*:(?!=)\s*([^#;]*)", line)
        if rule and not rule.group(1).startswith("."):
            deps = rule.group(2).split()
            for name in rule.group(1).split():
                rules.setdefault(name, (deps, []))
                current = name
            continue
        if line.strip() and not line.startswith("#"):
            current = None
    return {t: (deps, "\n".join(body)) for t, (deps, body) in rules.items()}, variables


def makefile_parse_time_texts(text):
    """Makefile text that runs on EVERY `make` invocation, before any recipe: `$(shell ...)` and `!=`
    outside recipes. An `include` is refused: this guard cannot follow it. The one exception is
    `-include local.mk`, the optional, git-ignored per-machine override (signing identity): it is
    never in the tree or in CI, so it cannot add a script reference."""
    texts = []
    for line in text.splitlines():
        if re.match(r"^-?s?include\s", line) and line.strip() != "-include local.mk":
            raise AssertionError(
                "the Makefile includes another file (%s): this guard cannot follow it" % line.strip()
            )
        if not line.startswith("\t") and (
            "$(shell" in line or re.match(r"^[A-Za-z_][A-Za-z0-9_]*\s*!=", line)
        ):
            texts.append(line)
    return texts


def _expand_variables(text, variables):
    """`text` plus the value of every make variable it mentions (until nothing new appears)."""
    seen, pending = set(), [text]
    out = [text]
    while pending:
        for name in re.findall(r"\$[({]([A-Za-z_][A-Za-z0-9_]*)[)}]", pending.pop()):
            if name in variables and name not in seen:
                seen.add(name)
                out.append(variables[name])
                pending.append(variables[name])
    return "\n".join(out)


def make_targets_called(text, known_targets):
    """Targets a shell text asks `make` (or `$(MAKE)`) for."""
    called = set()
    for match in re.finditer(r"(?:^|[\s;&|(`])(?:make\b|\$\(MAKE\))([^\n;&|]*)", text):
        called.update(t for t in match.group(1).split() if t in known_targets)
    return called


def make_recipe_texts(makefile_text, roots):
    """The recipe text (variables expanded) of each root target and of every target it depends on or
    calls, transitively."""
    rules, variables = parse_makefile(makefile_text)
    missing = [t for t in roots if t not in rules]
    if missing:
        raise AssertionError("make targets %s not found in the Makefile: rename them in SWIFT_MAKE_TARGETS" % missing)
    todo, seen, texts = list(roots), set(), []
    while todo:
        target = todo.pop()
        if target in seen or target not in rules:
            continue
        seen.add(target)
        deps, recipe = rules[target]
        recipe = _expand_variables(recipe, variables)
        texts.append(recipe)
        todo.extend(deps)
        todo.extend(make_targets_called(recipe, rules))
    return texts


def _resolve_script_ref(ref, script_files):
    """A `scripts/...` mention as a tracked file, a `scripts/<dir>/` prefix, or (if it names neither) as written."""
    bare = ref.rstrip("/")
    if bare in script_files:
        return bare
    if any(f.startswith(bare + "/") for f in script_files):
        return bare + "/"
    return bare


def _is_repo_scripts_mention(text, start):
    """`scripts/...` at `start` names the repo's scripts/ unless it is part of a longer name (`myscripts/`)
    or sits under another literal directory (`macOS/scripts/`, `$SRCROOT/scripts/`, an absolute `/scripts/`).
    Behind `./`, `../`, `$VAR/`, `${{ github.workspace }}/` or `$(CURDIR)/` it is the repo's."""
    if start == 0:
        return True
    previous = text[start - 1]
    if previous != "/":
        return re.match(r"[\w.-]", previous) is None
    before = text[max(0, start - 200):start - 1].rstrip("\"'")  # `"$ROOT"/scripts`: the quote closes the variable
    found = re.search(r"([^\s/\"'`;&|<>=,:]*)$", before)
    segment = found.group(1) if found else ""
    if _PROJECT_RELATIVE_RE.match(segment):
        return False
    return segment in (".", "..") or "$" in segment or segment.endswith(("}", ")"))


def script_refs(text, script_files):
    return {
        _resolve_script_ref(m.group(0).rstrip("."), script_files)
        for m in _SCRIPT_MENTION_RE.finditer(text)
        if _is_repo_scripts_mention(text, m.start())
    }


def python_code_strings(source):
    """Every string constant of a Python file except docstrings, and its (non-relative) imports."""
    tree = ast.parse(source)
    docstrings = set()
    for node in ast.walk(tree):
        if isinstance(node, (ast.Module, ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            first = node.body[0] if node.body else None
            if isinstance(first, ast.Expr) and isinstance(first.value, ast.Constant):
                docstrings.add(id(first.value))
    strings, imports = [], set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, str) and id(node) not in docstrings:
            strings.append(node.value)
        elif isinstance(node, ast.Import):
            imports.update(alias.name.split(".")[0] for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.module:
            imports.add(node.module.split(".")[0])
    return "\n".join(strings), imports


def scripts_referenced_by_script(rel, text, script_files):
    """Other scripts a script runs or reads: `scripts/<name>` in its code, a sibling Python module it
    imports, and any script-looking file name in its code or strings that matches a tracked script's name
    (see `_FILE_TOKEN_RE`). Comments and docstrings are not references."""
    base = posixpath.dirname(rel)
    by_name = {}
    for f in script_files:
        by_name.setdefault(posixpath.basename(f), set()).add(f)
    found = set()
    if rel.endswith(".py"):
        code, imports = python_code_strings(text)
        found.update(base + "/" + name + ".py" for name in imports if base + "/" + name + ".py" in script_files)
    elif rel.endswith(".sh"):
        code = "\n".join(l for l in text.splitlines() if not l.strip().startswith("#"))
    else:
        return set()
    for token in _FILE_TOKEN_RE.findall(code):
        found.update(by_name.get(token, ()))
    found.update(script_refs(code, script_files))
    found.discard(rel)
    return found


def _swift_build_config_text(rel, text):
    if rel.endswith(".xcconfig"):
        return re.sub(r"//.*", "", text)
    if rel.endswith("Package.swift"):
        return "\n".join(scan_swift(text)[1])
    return text


def derived_swift_job_script_refs(read, files):
    """The `scripts/` paths the Swift jobs run or read, derived from:
      (a) the `run:` text of the four Swift jobs of ci.yml and of the `changes` job that gates them;
      (b) the recipes of the make targets they call, and of every target those depend on or call;
      (c) the Xcode projects and schemes (run-script phases), `.xcconfig` files and every `Package.swift`;
      (e) transitively, whatever those scripts run or read in turn.
    `read(rel)` returns a file's text; `files` is the list of tracked paths."""
    script_files = {f for f in files if f.startswith("scripts/")}
    texts = []
    workflow = read(WORKFLOW_PATH)
    for job in SWIFT_JOBS:
        lines = workflow_job_lines(workflow, job)
        uses = local_action_uses(lines)
        if uses:
            raise AssertionError("%s runs a local action %s: this guard cannot see inside it" % (job, uses))
        texts.extend(run_texts(lines))
    makefile = read("Makefile")
    rules, _variables = parse_makefile(makefile)
    called = set(SWIFT_MAKE_TARGETS)
    for text in list(texts):
        called |= make_targets_called(text, rules)
    texts.extend(make_recipe_texts(makefile, sorted(called)))
    texts.extend(makefile_parse_time_texts(makefile))
    for rel in files:
        if rel.endswith(SWIFT_BUILD_CONFIG_SUFFIXES) or posixpath.basename(rel) == "Package.swift":
            if rel.startswith(("macOS/", "iOS/", "Shared/")):
                texts.append(_swift_build_config_text(rel, read(rel)))
    derived, todo = set(), []
    for text in texts:
        todo.extend(script_refs(text, script_files))
    while todo:
        ref = todo.pop()
        if ref in derived:
            continue
        derived.add(ref)
        if ref in script_files and ref not in LEAF_SCRIPTS:
            todo.extend(scripts_referenced_by_script(ref, read(ref), script_files))
    return derived


def stale_allow_list_entries(entries, files):
    """Entries that name no tracked file (or, with a trailing slash, no file under the directory)."""
    return sorted(
        e for e in entries
        if not (any(f.startswith(e) for f in files) if e.endswith("/") else e in files)
    )


def swift_job_script_failures(derived, job_scripts, is_skippable):
    """Human-readable problems between the derived set, the documented set and the skippable list."""
    problems = []
    for path in sorted(derived):
        if is_skippable(path):
            problems.append(
                "%s is run or read by a Swift job but scripts/ci_changes.py lets CI skip every Swift job "
                "for it: remove it from _SCRIPTS_NOT_READ_BY_SWIFT (and, for a directory entry, "
                "replace the entry by the files in it that no Swift job reads)" % path
            )
    for path in sorted(derived - set(job_scripts)):
        problems.append("%s is run or read by a Swift job: add it to _SWIFT_JOB_SCRIPTS" % path)
    for path in sorted(set(job_scripts) - derived):
        problems.append(
            "%s is in _SWIFT_JOB_SCRIPTS but no Swift job references it any more: remove it "
            "(and consider listing it in _SCRIPTS_NOT_READ_BY_SWIFT)" % path
        )
    return problems


_REAL_GUARD_INPUTS = None


def _real_guard_inputs():
    global _REAL_GUARD_INPUTS
    if _REAL_GUARD_INPUTS is None:
        files = tracked_files()
        _REAL_GUARD_INPUTS = (files, lambda rel: _read(os.path.join(REPO_ROOT, rel)))
    return _REAL_GUARD_INPUTS


KNOWN_SWIFT_JOB_SCRIPTS = frozenset(
    (
        "scripts/ci_changes.py",
        "scripts/mac_shards.py",
        "scripts/ci_mac_aggregate.py",
        "scripts/build-identity.sh",
        "scripts/ci_watchos_sdk.sh",
        "scripts/ios_archive_check.py",
        "scripts/ios_without_watch.py",
        # run by the `changes` job on a push (the second through the first)
        "scripts/ci_push_base.py",
        "scripts/ci_main_runs.py",
    )
)


class SwiftJobScriptDerivationTests(unittest.TestCase):
    """Every script a Swift job runs or reads is found, and none of them is skippable."""

    def derived(self):
        files, read = _real_guard_inputs()
        return derived_swift_job_script_refs(read, files)

    def test_the_derivation_finds_the_known_scripts_and_nothing_the_classifier_skips(self):
        derived = self.derived()
        # Vacuity guard: a derivation that silently found nothing would pass the checks below.
        self.assertGreaterEqual(derived, KNOWN_SWIFT_JOB_SCRIPTS, sorted(KNOWN_SWIFT_JOB_SCRIPTS - derived))
        module = _mod()
        problems = swift_job_script_failures(
            derived, module._SWIFT_JOB_SCRIPTS, module._script_not_read_by_swift
        )
        self.assertEqual(problems, [], "\n".join(problems))

    def test_the_documented_set_is_exactly_the_derived_set(self):
        self.assertEqual(self.derived(), set(_mod()._SWIFT_JOB_SCRIPTS))

    def test_no_derived_script_is_in_any_group_skippable_by_the_classifier(self):
        for path in sorted(self.derived()):
            with self.subTest(path=path):
                self.assertEqual((mac_needed([path]), kit_needed([path]), ios_needed([path])), (True, True, True))

    def test_every_derivation_input_exists(self):
        files, _read_file = _real_guard_inputs()
        for rel in (WORKFLOW_PATH, "Makefile", "macOS/Nostromo.xcodeproj/project.pbxproj",
                    "iOS/Nostromo.xcodeproj/project.pbxproj", "Shared/NostromoKit/Package.swift",
                    "Shared/A2UI/Package.swift"):
            self.assertIn(rel, files)

    def test_the_run_script_phases_and_make_recipes_are_what_names_two_of_the_scripts(self):
        # The vacuity check per source: each source names what it is known to name today.
        files, read = _real_guard_inputs()
        script_files = {f for f in files if f.startswith("scripts/")}
        for rel in ("macOS/Nostromo.xcodeproj/project.pbxproj", "iOS/Nostromo.xcodeproj/project.pbxproj"):
            self.assertIn("scripts/build-identity.sh", script_refs(read(rel), script_files), rel)
        recipes = "\n".join(make_recipe_texts(read("Makefile"), SWIFT_MAKE_TARGETS))
        self.assertIn("scripts/mac_shards.py", script_refs(recipes, script_files))
        workflow = read(WORKFLOW_PATH)
        refs = set()
        for job in SWIFT_JOBS:
            for text in run_texts(workflow_job_lines(workflow, job)):
                refs |= script_refs(text, script_files)
        self.assertGreaterEqual(
            refs,
            {"scripts/ci_watchos_sdk.sh", "scripts/ios_archive_check.py", "scripts/mac_shards.py",
             "scripts/ci_mac_aggregate.py"},
        )


class SwiftJobScriptDerivationBitesTests(unittest.TestCase):
    """The derivation and the check on it can fail: each source, alone, is enough to find a script."""

    WORKFLOW = (
        "jobs:\n"
        "  changes:\n"
        "    steps:\n"
        "      - run: python3 scripts/the_gate.py\n"
        "  other-job:\n"
        "    steps:\n"
        "      - run: scripts/not_a_swift_job.sh\n"
        "  swift-tests-mac-shard:\n"
        "    steps:\n"
        "      # scripts/commented.sh is a comment, not a reference\n"
        "      - run: python3 scripts/inline.py --x\n"
        "      - name: block\n"
        "        run: |\n"
        "          # scripts/shell_comment.sh\n"
        "          set -e\n"
        "          scripts/block_script.sh arg\n"
        "          make some-target SHARD=1 2>&1 | tee log\n"
        "        env:\n"
        "          NOT_RUN: scripts/in_env.sh\n"
        "      - uses: actions/checkout@abc\n"
        "  swift-tests-mac:\n"
        "    steps: []\n"
        "  swift-tests-kit:\n"
        "    steps: []\n"
        "  ios-simulator-build:\n"
        "    steps: []\n"
    )
    MAKEFILE = (
        "FLAGS := --x scripts/from_variable.sh\n"
        "mac-test: prepare\n"
        "\t@echo hi\n"
        "\tscripts/in_mac_test.sh $(FLAGS)\n"
        "prepare:\n"
        "\t# scripts/comment_in_recipe.sh\n"
        "\tscripts/in_dependency.sh\n"
        "\t$(MAKE) nested\n"
        "nested:\n"
        "\tscripts/in_nested_make.sh\n"
        "kit-test:\n\tswift test\n"
        "kit-build-watchos:\n\ttrue\n"
        "ios-test:\n\ttrue\n"
        "some-target:\n\tscripts/in_run_target.sh\n"
        "unrelated:\n\tscripts/not_run.sh\n"
    )

    def derive(self, extra=None, workflow=None, makefile=None):
        files = {
            ".github/workflows/ci.yml": self.WORKFLOW if workflow is None else workflow,
            "Makefile": self.MAKEFILE if makefile is None else makefile,
        }
        for name in ("the_gate.py", "inline.py", "block_script.sh", "in_mac_test.sh", "in_dependency.sh", "in_nested_make.sh",
                     "in_run_target.sh", "from_variable.sh", "not_run.sh", "commented.sh", "shell_comment.sh",
                     "in_env.sh", "not_a_swift_job.sh", "comment_in_recipe.sh"):
            files["scripts/" + name] = ""
        files.update(extra or {})
        return derived_swift_job_script_refs(lambda rel: files[rel], sorted(files))

    def test_run_text_make_recipes_variables_and_dependencies_are_followed(self):
        self.assertEqual(
            self.derive(),
            {
                "scripts/the_gate.py", "scripts/inline.py", "scripts/block_script.sh", "scripts/in_mac_test.sh",
                "scripts/in_dependency.sh", "scripts/in_nested_make.sh", "scripts/in_run_target.sh",
                "scripts/from_variable.sh",
            },
        )

    def test_comments_other_jobs_env_values_and_uncalled_targets_are_not_references(self):
        derived = self.derive()
        for name in ("commented.sh", "shell_comment.sh", "in_env.sh", "not_a_swift_job.sh", "not_run.sh",
                     "comment_in_recipe.sh"):
            self.assertNotIn("scripts/" + name, derived)

    def test_a_project_run_script_phase_names_a_script(self):
        project = 'shellScript = "\\"$SRCROOT/../scripts/phase.sh\\" apply";\n'
        derived = self.derive({"macOS/X.xcodeproj/project.pbxproj": project, "scripts/phase.sh": ""})
        self.assertIn("scripts/phase.sh", derived)

    def test_a_script_under_the_apps_own_scripts_directory_is_not_a_repo_script(self):
        project = 'shellScript = "\\"$SRCROOT/scripts/own.sh\\" macOS/scripts/other.sh";\n'
        derived = self.derive({"macOS/X.xcodeproj/project.pbxproj": project, "scripts/own.sh": "", "scripts/other.sh": ""})
        self.assertNotIn("scripts/own.sh", derived)
        self.assertNotIn("scripts/other.sh", derived)

    def test_a_package_manifest_string_names_a_script_but_its_comments_do_not(self):
        manifest = (
            "// scripts/comment_only.sh\n"
            'let x = Package(name: "P", path: "../../scripts/manifest.sh")\n'
        )
        derived = self.derive(
            {"Shared/P/Package.swift": manifest, "scripts/manifest.sh": "", "scripts/comment_only.sh": ""}
        )
        self.assertIn("scripts/manifest.sh", derived)
        self.assertNotIn("scripts/comment_only.sh", derived)

    def test_an_xcconfig_names_a_script_outside_comments(self):
        derived = self.derive(
            {"iOS/V.xcconfig": "// scripts/c.sh\nFOO = scripts/x.sh\n", "scripts/x.sh": "", "scripts/c.sh": ""}
        )
        self.assertIn("scripts/x.sh", derived)
        self.assertNotIn("scripts/c.sh", derived)

    def test_a_script_referenced_by_a_script_is_followed_transitively(self):
        extra = {
            "scripts/inline.py": '"""Docstring mentioning scripts/doc_only.py"""\nimport helper_mod\nrun("scripts/via_path.sh")\n',
            "scripts/helper_mod.py": "import deeper\n",
            "scripts/deeper.py": "X = 'sibling.sh'\n",
            "scripts/sibling.sh": "",
            "scripts/via_path.sh": '# scripts/not_this.sh\nsource "$(dirname "$0")/lib/inc.sh"\n"$HERE"/other.sh\n',
            "scripts/lib/inc.sh": "",
            "scripts/other.sh": "",
            "scripts/doc_only.py": "",
            "scripts/not_this.sh": "",
        }
        derived = self.derive(extra)
        for name in ("helper_mod.py", "deeper.py", "sibling.sh", "via_path.sh", "lib/inc.sh", "other.sh"):
            self.assertIn("scripts/" + name, derived)
        self.assertNotIn("scripts/doc_only.py", derived)
        self.assertNotIn("scripts/not_this.sh", derived)

    def test_a_directory_mention_is_a_directory_entry(self):
        derived = self.derive({"scripts/inline.py": 'x = "scripts/qa"\n', "scripts/qa/a.sh": ""})
        self.assertIn("scripts/qa/", derived)

    def test_a_local_action_in_a_swift_job_fails_loudly(self):
        workflow = self.WORKFLOW.replace("      - uses: actions/checkout@abc\n", "      - uses: ./.github/actions/x\n")
        with self.assertRaises(AssertionError):
            self.derive(workflow=workflow)

    def test_a_renamed_job_or_make_target_fails_loudly(self):
        with self.assertRaises(AssertionError):
            self.derive(workflow=self.WORKFLOW.replace("swift-tests-kit:", "swift-tests-kit-renamed:"))
        with self.assertRaises(AssertionError):
            self.derive(makefile=self.MAKEFILE.replace("kit-test:", "kit-tests:"))

    def test_every_usual_way_of_calling_a_script_is_a_reference(self):
        files = {"scripts/qa/helper.sh", "scripts/lib/x.sh"}
        for text in (
            "./scripts/qa/helper.sh",
            "../scripts/qa/helper.sh",
            '"$GITHUB_WORKSPACE/scripts/qa/helper.sh"',
            "${{ github.workspace }}/scripts/qa/helper.sh",
            "$(CURDIR)/scripts/qa/helper.sh",
            '"$ROOT"/scripts/qa/helper.sh',
            '"${SRCROOT}/../scripts/qa/helper.sh"',
            "python3 -I scripts/qa/helper.sh --x",
            "bash -c 'scripts/qa/helper.sh'",
            "scripts/qa/helper.sh.",
        ):
            with self.subTest(text=text):
                self.assertEqual(script_refs(text, files), {"scripts/qa/helper.sh"})
        self.assertEqual(script_refs("scripts/lib", files), {"scripts/lib/"})

    def test_another_directorys_scripts_and_longer_names_are_not_references(self):
        files = {"scripts/qa/helper.sh"}
        for text in (
            "macOS/scripts/qa/helper.sh",
            "iOS/scripts/qa/helper.sh",
            "$SRCROOT/scripts/qa/helper.sh",
            '"${SRCROOT}/scripts/qa/helper.sh"',
            "$(PROJECT_DIR)/scripts/qa/helper.sh",
            "myscripts/qa/helper.sh",
            "/scripts/qa/helper.sh",
            "the scripts are here",
            "scripts/",
        ):
            with self.subTest(text=text):
                self.assertEqual(script_refs(text, files), set(), text)

    def test_a_script_named_by_any_spelling_of_its_path_in_a_job_script_is_followed(self):
        extra = {
            "scripts/inline.py": (
                'import os\n'
                'p = os.path.join(ROOT, "scripts", "qa", "helper.sh")\n'
                'q = os.path.join(os.path.dirname(__file__), "lib", "x.sh")\n'
            ),
            "scripts/block_script.sh": (
                'source "${BASH_SOURCE%/*}/lib/y.sh"\n'
                'DIR="$(cd "$(dirname "$0")" && pwd)"; . "$DIR/lib/z.sh"\n'
                '"$ROOT/scripts/lib/w.sh"\n'
            ),
            "scripts/qa/helper.sh": "",
            "scripts/lib/x.sh": "",
            "scripts/lib/y.sh": "",
            "scripts/lib/z.sh": "",
            "scripts/lib/w.sh": "",
        }
        derived = self.derive(extra)
        for name in ("qa/helper.sh", "lib/x.sh", "lib/y.sh", "lib/z.sh", "lib/w.sh"):
            self.assertIn("scripts/" + name, derived)

    def test_makefile_code_that_runs_at_parse_time_is_followed(self):
        for line in ("HELPER := $(shell scripts/in_parse_time.sh)\n", "HELPER != scripts/in_parse_time.sh\n",
                     "all: $(shell scripts/in_parse_time.sh)\n"):
            with self.subTest(line=line):
                derived = self.derive(
                    {"scripts/in_parse_time.sh": ""}, makefile=line + self.MAKEFILE
                )
                self.assertIn("scripts/in_parse_time.sh", derived)

    def test_a_makefile_include_fails_loudly(self):
        for line in ("include other.mk\n", "-include other.mk\n", "sinclude other.mk\n"):
            with self.subTest(line=line):
                with self.assertRaises(AssertionError):
                    self.derive(makefile=line + self.MAKEFILE)

    def test_the_failure_check_reports_a_derived_script_that_is_skippable(self):
        module = _mod()
        original = module._SCRIPTS_NOT_READ_BY_SWIFT
        module._SCRIPTS_NOT_READ_BY_SWIFT = original | {"scripts/mac_shards.py"}
        try:
            problems = swift_job_script_failures(
                set(module._SWIFT_JOB_SCRIPTS), module._SWIFT_JOB_SCRIPTS, module._script_not_read_by_swift
            )
        finally:
            module._SCRIPTS_NOT_READ_BY_SWIFT = original
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("scripts/mac_shards.py", problems[0])
        self.assertIn("remove it from _SCRIPTS_NOT_READ_BY_SWIFT", problems[0])

    def test_the_failure_check_reports_a_directory_entry_that_covers_a_derived_script(self):
        module = _mod()
        original = module._SCRIPTS_NOT_READ_BY_SWIFT
        module._SCRIPTS_NOT_READ_BY_SWIFT = original | {"scripts/"}
        try:
            problems = swift_job_script_failures(
                {"scripts/ci_watchos_sdk.sh"}, module._SWIFT_JOB_SCRIPTS, module._script_not_read_by_swift
            )
        finally:
            module._SCRIPTS_NOT_READ_BY_SWIFT = original
        self.assertTrue(any("scripts/ci_watchos_sdk.sh is run or read" in p for p in problems), problems)

    def test_the_failure_check_reports_an_undocumented_and_a_stale_job_script(self):
        module = _mod()
        problems = swift_job_script_failures(
            {"scripts/new_one.sh"}, {"scripts/old_one.sh"}, module._script_not_read_by_swift
        )
        self.assertEqual(len(problems), 2, problems)
        self.assertTrue(any("scripts/new_one.sh" in p and "_SWIFT_JOB_SCRIPTS" in p for p in problems))
        self.assertTrue(any("scripts/old_one.sh" in p and "no Swift job references" in p for p in problems))

    def test_the_failure_check_is_quiet_when_everything_agrees(self):
        module = _mod()
        self.assertEqual(
            swift_job_script_failures(
                set(module._SWIFT_JOB_SCRIPTS), module._SWIFT_JOB_SCRIPTS, module._script_not_read_by_swift
            ),
            [],
        )


class ScriptAllowListTests(unittest.TestCase):
    """`_SCRIPTS_NOT_READ_BY_SWIFT` is an explicit list that cannot rot."""

    def setUp(self):
        self.module = _mod()
        self.files = tracked_files()

    def test_every_entry_exists_in_the_tree(self):
        stale = stale_allow_list_entries(self.module._SCRIPTS_NOT_READ_BY_SWIFT, self.files)
        self.assertEqual(
            stale, [],
            "no such file in `git ls-files`: remove the entry from _SCRIPTS_NOT_READ_BY_SWIFT so the list "
            "cannot start covering a future file of the same name: %s" % stale,
        )

    def test_the_stale_entry_check_can_fail(self):
        files = ["scripts/a.sh", "scripts/qa/b.sh"]
        self.assertEqual(stale_allow_list_entries(["scripts/a.sh", "scripts/qa/"], files), [])
        self.assertEqual(
            stale_allow_list_entries(["scripts/gone.sh", "scripts/gone/", "scripts/q/", "scripts/a.sh"], files),
            ["scripts/gone.sh", "scripts/gone/", "scripts/q/"],
        )
        self.assertEqual(stale_allow_list_entries(["scripts/a"], files), ["scripts/a"])

    def test_every_entry_is_under_scripts_and_a_directory_entry_ends_with_a_slash(self):
        for entry in self.module._SCRIPTS_NOT_READ_BY_SWIFT:
            with self.subTest(entry=entry):
                self.assertTrue(entry.startswith("scripts/") and len(entry) > len("scripts/"))
                self.assertNotIn("//", entry)
                self.assertNotIn("*", entry)

    def test_no_entry_is_a_prefix_of_a_swift_job_script(self):
        for entry in self.module._SCRIPTS_NOT_READ_BY_SWIFT:
            for script in self.module._SWIFT_JOB_SCRIPTS:
                with self.subTest(entry=entry, script=script):
                    self.assertFalse(script == entry or (entry.endswith("/") and script.startswith(entry)))

    def test_every_swift_job_script_exists_and_is_under_scripts(self):
        for script in self.module._SWIFT_JOB_SCRIPTS:
            with self.subTest(script=script):
                self.assertIn(script, self.files)
                self.assertTrue(script.startswith("scripts/"))
                # Top-level, except the runner-pool rules the `changes` job imports by path
                # (scripts/selfhosted/trust.py); none may be skippable by the classifier.
                if "/" in script[len("scripts/"):]:
                    self.assertEqual(script, "scripts/selfhosted/trust.py", "a Swift job script is a top-level script")
                self.assertFalse(self.module._script_not_read_by_swift(script))

    def test_the_classifier_function_matches_exact_files_and_slash_terminated_directories_only(self):
        fn = self.module._script_not_read_by_swift
        self.assertTrue(fn("scripts/ci_remote.py"))
        self.assertTrue(fn("scripts/qa/x.sh"))
        self.assertTrue(fn("scripts/qa/a/b/c.sh"))
        for path in ("scripts/qa", "scripts/qax/x.sh", "scripts/qa-old/x.sh", "scripts/ci_remote.py.bak",
                     "scripts/ci_remote.pyc", "scripts/Ci_remote.py", "scripts/sub/ci_remote.py",
                     "scripts/ci_remote.py/x", "scripts", "scripts/", "scripts/__pycache__/ci_remote.pyc",
                     "macOS/scripts/ci_remote.py", "xscripts/ci_remote.py", "scripts/brand_new.py"):
            with self.subTest(path=path):
                self.assertFalse(fn(path))



class SwiftGateCarveOutTests(unittest.TestCase):
    """The script, icon and `.gitignore` carve-outs for the three Swift groups, and the proof that
    `code`, `pymac` and `rsmac` did not move. Each row is (changed paths, mac, kit, ios, code, pymac,
    rsmac); code, pymac and rsmac are the verdicts `origin/main` gave for the same paths before the
    carve-outs, so a change to those three gates fails here."""

    T, F = True, False
    ROWS = [
        (["scripts/ci_remote.py"], F, F, F, T, T, F),
        (["scripts/qa/lib/x.sh"], F, F, F, T, T, F),
        (["scripts/tracker/tests/test_x.py"], F, F, F, T, F, F),
        (["scripts/ci_rust_macos.py"], F, F, F, T, T, T),
        (["scripts/ci_changes.py"], T, T, T, T, T, T),
        (["scripts/mac_shards.py"], T, T, T, T, T, F),
        (["scripts/ci_mac_aggregate.py"], T, T, T, T, T, F),
        (["scripts/build-identity.sh"], T, T, T, T, T, F),
        (["scripts/ci_watchos_sdk.sh"], T, T, T, T, T, F),
        (["scripts/ios_archive_check.py"], T, T, T, T, T, F),
        (["scripts/brand_new_script.py"], T, T, T, T, T, F),
        (["scripts/newdir/x.sh"], T, T, T, T, T, F),
        (["scripts"], T, T, T, T, T, T),
        (["Scripts/ci_remote.py"], T, T, T, T, T, T),
        (["scripts/qa"], T, T, T, T, T, F),
        (["macOS/icon/nostromo-icon.svg"], F, F, F, T, T, F),
        (["macOS/icon"], T, F, F, T, T, F),
        (["macOS/iconx/a"], T, F, F, T, T, F),
        (["README.md"], T, T, T, T, T, T),
        ([".gitignore"], F, F, F, T, T, T),
        (["macOS/.gitignore"], T, F, F, T, T, F),
        (["README.md.bak"], T, T, T, T, T, T),
        (["readme.md"], T, T, T, T, T, T),
        (["scripts/ci_remote.py", "macOS/Nostromo/X.swift"], T, F, F, T, T, F),
        (["README.md", "Shared/NostromoKit/Sources/X.swift"], T, T, T, T, T, T),
        (["macOS/icon/x.svg", "iOS/Nostromo/X.swift"], F, F, T, T, T, F),
        ([".gitignore", "scripts/ci_remote.py", "scripts/debug/space-watch.sh"], F, F, F, T, T, T),
    ]
    def verdicts(self, paths):
        return (mac_needed(paths), kit_needed(paths), ios_needed(paths), code_needed(paths),
                pymac_needed(paths), rsmac_needed(paths))

    def test_every_row_gets_the_expected_verdicts(self):
        for paths, *want in self.ROWS:
            with self.subTest(paths=paths):
                self.assertEqual(self.verdicts(paths), tuple(want))

    def test_the_cli_agrees_with_the_functions_on_every_row(self):
        for paths, *want in self.ROWS:
            with self.subTest(paths=paths):
                out = run_cli(nul(*paths)).stdout.decode().splitlines()
                verdicts = list(want) + [bundle_needed(paths), archive_needed(paths)]
                self.assertEqual(out, ["%s=%s" % (n, "true" if v else "false") for n, v in zip(CLI_OUTPUTS, verdicts)])

    def test_each_script_a_swift_job_runs_runs_every_swift_group_alone_and_in_a_crowd(self):
        for script in sorted(_mod()._SWIFT_JOB_SCRIPTS):
            with self.subTest(script=script):
                self.assertEqual(self.verdicts([script])[:4], (True, True, True, True))
                crowd = ["scripts/ci_remote.py", "scripts/qa/x.sh", ".gitignore", "macOS/icon/x.svg", script]
                self.assertEqual(self.verdicts(crowd)[:3], (True, True, True))
        self.assertEqual(self.verdicts(["scripts/ci_changes.py"]), (True,) * 6)

    def test_every_listed_script_skips_every_swift_group_and_still_runs_the_code_jobs(self):
        for entry in sorted(_mod()._SCRIPTS_NOT_READ_BY_SWIFT):
            paths = [entry + "deep/er/x.sh", entry + "x.py"] if entry.endswith("/") else [entry]
            for path in paths:
                with self.subTest(path=path):
                    self.assertEqual(self.verdicts([path])[:4], (False, False, False, True))

    def test_a_lookalike_of_every_listed_script_runs_every_swift_group(self):
        for entry in sorted(_mod()._SCRIPTS_NOT_READ_BY_SWIFT):
            bare = entry.rstrip("/")
            name = bare[len("scripts/"):]
            if entry.endswith("/"):
                lookalikes = [bare, bare + "x/y.sh", bare.upper() + "/y.sh", "scripts/sub/" + name + "/y.sh",
                              "x" + bare + "/y.sh", bare + "-old/y.sh", "scripts/__pycache__/" + name + "/y.sh"]
            else:
                lookalikes = [bare + ".bak", bare + ".pyc", bare + "/x", bare.upper(), "scripts/sub/" + name,
                              "scripts/__pycache__/" + name, "x" + bare, bare + "x"]
            for path in lookalikes:
                with self.subTest(entry=entry, path=path):
                    self.assertEqual(self.verdicts([path])[:3], (True, True, True))

    def test_the_apps_own_scripts_directory_is_not_the_repo_scripts_directory(self):
        # macOS/scripts/** is read by Mac tests; the carve-out is for the root scripts/ only.
        for entry in sorted(_mod()._SCRIPTS_NOT_READ_BY_SWIFT):
            path = "macOS/" + (entry + "x.sh" if entry.endswith("/") else entry)
            with self.subTest(path=path):
                self.assertTrue(mac_needed([path]))

    def test_a_skippable_script_among_unskippable_paths_does_not_turn_a_group_off(self):
        for other, groups in (
            ("macOS/Nostromo/X.swift", (True, False, False)),
            ("iOS/Nostromo/X.swift", (False, False, True)),
            ("Shared/NostromoKit/Sources/X.swift", (True, True, True)),
            ("Makefile", (True, True, True)),
            ("bin/x", (True, True, True)),
            ("scripts/brand_new_script.py", (True, True, True)),
            ("README.md", (True, True, True)),
        ):
            with self.subTest(other=other):
                paths = ["scripts/ci_remote.py", ".gitignore", "macOS/icon/x.svg", other]
                self.assertEqual(self.verdicts(paths)[:3], groups)

    def test_the_rule_is_an_allow_list_not_a_scripts_prefix(self):
        # If the rule were "everything under scripts/", a new script would skip every Swift job.
        for path in ("scripts/brand_new_script.py", "scripts/another.sh", "scripts/newdir/x.sh"):
            with self.subTest(path=path):
                self.assertEqual(self.verdicts([path])[:3], (True, True, True))
        self.assertFalse(any(not e.startswith("scripts/") for e in _mod()._SCRIPTS_NOT_READ_BY_SWIFT))
        self.assertNotIn("scripts/", _mod()._SCRIPTS_NOT_READ_BY_SWIFT)

    def test_only_the_gitignore_at_the_root_is_a_skippable_root_file(self):
        self.assertEqual(_mod()._SWIFT_SKIPPABLE_ROOT_FILES, frozenset((".gitignore",)))

    def test_only_macos_icon_is_newly_skippable_for_mac(self):
        self.assertEqual(_mod()._MAC_SKIPPABLE_PREFIXES, ("macOS/icon/",))
        for path in ("macOS/icon/icon_tools.py", "macOS/icon/preview/small-sizes-8x.png",
                     "macOS/icon/icon-manifest.json"):
            with self.subTest(path=path):
                self.assertEqual(self.verdicts([path])[:4], (False, False, False, True))
        # The generated catalogs the app builds from are not under icon/.
        for path in ("macOS/Nostromo/Assets.xcassets/AppIcon.appiconset/Contents.json",
                     "iOS/Nostromo/Assets.xcassets/AppIcon.appiconset/Contents.json"):
            with self.subTest(path=path):
                self.assertTrue(mac_needed([path]) or ios_needed([path]))

    def test_the_gate_script_reads_no_other_script(self):
        # The guard does not follow scripts/ci_changes.py (LEAF_SCRIPTS): it holds paths as data.
        code, imports = python_code_strings(_read(CI_CHANGES_PATH))
        self.assertEqual(LEAF_SCRIPTS, frozenset(("scripts/ci_changes.py",)))
        self.assertTrue(imports <= {"re", "sys"}, imports)
        text = _read(CI_CHANGES_PATH)
        self.assertNotIn("subprocess", text)
        self.assertNotIn("os.system", text)


class SwiftScriptAndRootFileReadScannerTests(unittest.TestCase):
    """The Swift read scanner treats `scripts/...`, `.gitignore` and `README.md` literals like `src/...`,
    and `macOS/icon/...` is caught as a Mac-area read. Every case is a snippet that must be flagged."""

    ROOT = "let root = URL(fileURLWithPath: #filePath)\n"
    MAC = "macOS/NostromoTests/T.swift"
    KIT = "Shared/NostromoKit/Tests/NostromoKitTests/T.swift"
    IOS = "iOS/NostromoTests/T.swift"

    def violations(self, snippet):
        return find_violations(snippet, _mod().swift_jobs_needed)

    def test_a_swift_read_of_a_skippable_script_is_flagged(self):
        snippet = 'let u = URL(fileURLWithPath: base).appendingPathComponent("scripts/ci_remote.py")\n'
        self.assertEqual(len(self.violations(snippet)), 1)
        self.assertEqual(find_repo_relative_reads(snippet), ["scripts/ci_remote.py"])

    def test_every_literal_shape_that_reads_a_script_is_flagged(self):
        for line in (
            'let u = root.appendingPathComponent("scripts/qa/lib/x.sh")\n',
            'let u = root.appendingPathComponent("scripts/qa")\n',
            'let u = root.appendingPathComponent("scripts/gates/")\n',
            'let u = URL(fileURLWithPath: "scripts/debug/space-watch.sh")\n',
            'for dir in ["macOS/Nostromo", "scripts"] {\n',
            self.ROOT + 'let p = "scripts/ci_remote.py"\n',
            self.ROOT + 'let p = "\\(root.path)/scripts/tracker/token_bench.py"\n',
            self.ROOT + 'let p = root.path + "/scripts/lib/operator-app-checks.sh"\n',
            self.ROOT + 'let p = "../scripts/testflight.sh"\n',
            self.ROOT + 'let all = try Self.sources(under: "scripts", extensions: ["sh"])\n',
        ):
            with self.subTest(line=line):
                self.assertTrue(self.violations(line), line)

    def test_a_read_of_a_script_a_swift_job_runs_or_of_an_unlisted_one_is_not_a_violation(self):
        for line in (
            'let u = root.appendingPathComponent("scripts/mac_shards.py")\n',
            'let u = root.appendingPathComponent("scripts/build-identity.sh")\n',
            'let u = root.appendingPathComponent("scripts/ci_changes.py")\n',
            'let u = root.appendingPathComponent("scripts/brand_new.sh")\n',
            'let u = root.appendingPathComponent("scripts/newdir/x.sh")\n',
        ):
            with self.subTest(line=line):
                self.assertEqual(self.violations(line), [], line)

    def test_scripts_text_in_comments_prose_and_unrooted_literals_is_not_a_read(self):
        snippet = (
            "// reads scripts/ci_remote.py\n"
            '/// `scripts/qa/x.sh` documents this\n'
            'let message = "see scripts/ci_remote.py"\n'
            'let wire = Item(path: "scripts/ci_remote.py")\n'
        )
        self.assertEqual(find_repo_relative_reads(snippet), [])

    def test_a_read_of_gitignore_is_flagged(self):
        for snippet in ('let u = root.appendingPathComponent(".gitignore")\n',
                        self.ROOT + 'let p = ".gitignore"\n',
                        self.ROOT + 'let p = "\\(root.path)/.gitignore"\n'):
            with self.subTest(snippet=snippet):
                self.assertEqual(len(self.violations(snippet)), 1)

    def test_a_read_of_readme_is_seen_and_flagged_for_a_classifier_that_would_skip_it(self):
        snippet = self.ROOT + 'let p = "README.md"\n'
        self.assertEqual(find_repo_relative_reads(snippet), ["README.md"])
        # The real classifier keeps README.md on every group, so the read is no violation today ...
        self.assertEqual(self.violations(snippet), [])
        # ... and it is one for a classifier that carves README.md out.
        self.assertEqual(len(find_violations(snippet, lambda paths: paths != ["README.md"])), 1)

    def test_readme_is_not_carved_out_because_a_swift_test_names_it_in_a_file_that_reads_the_repo_root(self):
        reads = _real_swift_reads_by_file()
        readers = sorted(rel for rel, found in reads.items() if "README.md" in found)
        self.assertEqual(readers, ["macOS/NostromoTests/TranscriptLinkPolicyTests.swift"])
        self.assertEqual((mac_needed(["README.md"]), kit_needed(["README.md"]), ios_needed(["README.md"])),
                         (True, True, True))
        # Carving it out anyway makes the real-tree guard fail; there is no per-file exemption.
        module = _mod()
        original = module._SWIFT_SKIPPABLE_ROOT_FILES
        module._SWIFT_SKIPPABLE_ROOT_FILES = original | {"README.md"}
        try:
            violations = []
            for rel, found in reads.items():
                violations.extend(group_violations(found, rel))
        finally:
            module._SWIFT_SKIPPABLE_ROOT_FILES = original
        self.assertEqual([v.split(": reads ")[0] for v in violations], readers)

    def test_a_mac_test_reading_the_icon_sources_is_a_violation(self):
        for line in ('let u = root.appendingPathComponent("macOS/icon/icon-manifest.json")\n',
                     self.ROOT + 'let p = "macOS/icon/icon_tools.py"\n',
                     self.ROOT + 'let p = "\\(root.path)/macOS/icon/nostromo-icon.svg"\n'):
            with self.subTest(line=line):
                self.assertTrue(group_violations(find_repo_relative_reads(line), self.MAC), line)

    def test_a_kit_or_ios_test_reading_the_icon_sources_is_a_violation(self):
        line = self.ROOT + 'let p = "macOS/icon/nostromo-icon.svg"\n'
        for label in (self.KIT, self.IOS):
            with self.subTest(label=label):
                self.assertTrue(group_violations(find_repo_relative_reads(line), label))

    def test_the_icon_read_becomes_fine_again_when_the_carve_out_is_removed(self):
        line = 'let u = root.appendingPathComponent("macOS/icon/icon-manifest.json")\n'
        module = _mod()
        original = module._MAC_SKIPPABLE_PREFIXES
        module._MAC_SKIPPABLE_PREFIXES = ()
        try:
            self.assertEqual(group_violations(find_repo_relative_reads(line), self.MAC), [])
        finally:
            module._MAC_SKIPPABLE_PREFIXES = original
        self.assertTrue(group_violations(find_repo_relative_reads(line), self.MAC))

    def test_the_real_tree_reads_no_script_gitignore_or_icon_path(self):
        found = {v for reads in _real_swift_reads_by_file().values() for v in reads}
        self.assertFalse([v for v in found if v.startswith(("scripts", "macOS/icon")) or v == ".gitignore"], found)


if __name__ == "__main__":
    unittest.main()
