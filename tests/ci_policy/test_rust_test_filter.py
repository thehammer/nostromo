"""`scripts/ci_rust_test_filter.py`: which cargo test binaries `Rust tests` runs on a pull request.

The rule that matters is "when in doubt, the full suite". Anything under `src/` runs everything; a
selection narrows only a change under `tests/`, and always keeps the binaries that read the tests tree
(they can fail on any such change). Four layers:

  * the script on synthetic trees and on the real one (what is selected, what forces everything);
  * policy on the real tree, so that a new file which reads other test sources, or a new kind of test
    binary, is noticed here instead of being skipped on some later pull request;
  * the wiring in `.github/workflows/ci.yml` (checkout depth, the `Select Rust tests` step, `Test`);
  * that step's `run:` block, executed with `bash -e` in a throwaway merge checkout.

Never runs cargo.

    python3 -I -m unittest discover -s tests/ci_policy -p 'test_rust_test_filter.py' -v
"""

import contextlib
import functools
import importlib.util
import io
import os
import posixpath
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import test_changes_job_classify_step as cs
import test_rust_test_hang_guard as hg

ROOT = Path(__file__).resolve().parents[2]
CI_YML = ROOT / ".github" / "workflows" / "ci.yml"


def _load_path(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@functools.lru_cache(maxsize=None)
def _script(name):
    # Loaded on first use, so the wiring tests report on their own if the script is broken.
    return _load_path(name, str(ROOT / "scripts" / (name + ".py")))


def flt():
    return _script("ci_rust_test_filter")


FORBIDDEN_FLAGS = _load_path(
    "nextest_pin_for_filter", str(ROOT / "tests" / "ci_policy" / "test_nextest_pin.py")
).FORBIDDEN_FLAGS


def fillers(count):
    """Unrelated test binaries, so a selection stays under the run-everything share."""
    return {"tests/filler_%02d.rs" % i: "#[test]\nfn t() {}\n" for i in range(count)}


def write_tree(root, files):
    for rel, text in files.items():
        target = Path(root) / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)


class Tree(unittest.TestCase):
    """A synthetic repo per test class, plus the two things every case asks of it."""

    FILES = {}

    @classmethod
    def setUpClass(cls):
        cls._tmp = tempfile.TemporaryDirectory()
        cls.root = cls._tmp.name
        write_tree(cls.root, cls.FILES)

    @classmethod
    def tearDownClass(cls):
        cls._tmp.cleanup()

    def select(self, *paths):
        return flt().select(list(paths), Path(self.root))

    def assert_full(self, *paths):
        args, reason, _ = self.select(*paths)
        self.assertIsNone(args, "%r should run the full suite, got %r" % (paths, args))
        self.assertIsInstance(reason, str)
        self.assertTrue(reason.strip(), paths)

    def assert_selects(self, paths, tests):
        args, reason, names = self.select(*paths)
        expected = []
        for name in sorted(tests):
            expected += ["--test", name]
        self.assertEqual(args, expected, "%r: %s" % (paths, reason))
        self.assertEqual(names, sorted(tests))
        self.assertTrue(reason.strip())


# ---------------------------------------------------------------------------------- full suite

SRC = "src/alpha/beta.rs"

FULL_FILES = {
    **fillers(20),
    SRC: "pub struct Widget;\n",
    "src/lib.rs": "pub mod alpha;\n",
    "src/bin/nostromd.rs": "fn main() {}\n",
    "src/bin/nostromo/extra.rs": "pub fn f() {}\n",
    "src/alpha/mod.rs": "pub mod beta;\n",
    "src/alpha/data.json": "{}\n",
    "tests/foo.rs": "#[test]\nfn t() {}\n",
    "tests/foo-bar.rs": "#[test]\nfn t() {}\n",
    "tests/support/orphan.rs": "pub fn f() {}\n",
    "tests/support/data.txt": "x\n",
    "tests/fixtures/x.json": "{}\n",
    "tests/fixtures/y.rs": "\n",
    "tests/uses_fixture.rs": 'include!("fixtures/y.rs");\n',
    "tests/ci_policy/test_x.py": "\n",
    "docs/terminal.md": "x\n",
    "docs/x.md": "x\n",
    "Cargo.toml": "[package]\n",
}


class FullSuiteTests(Tree):
    FILES = FULL_FILES

    def test_control_without_a_trigger_the_same_tree_gives_a_selection(self):
        self.assert_selects(["tests/foo.rs"], ["foo"])

    def test_an_empty_change_list_runs_everything(self):
        self.assert_full()

    def test_a_change_the_code_gate_ignores_entirely_runs_everything(self):
        self.assert_full("docs/x.md")
        self.assert_full(".claude/prds/x.md", "docs/x.md")

    def test_any_path_under_src_runs_everything_alone_or_beside_a_test_change(self):
        for path in (
            SRC, "src/alpha/gone.rs", "src/alpha/mod.rs", "src/lib.rs", "src/bin/nostromd.rs",
            "src/bin/nostromo/extra.rs", "src/alpha/data.json",
        ):
            with self.subTest(path=path):
                self.assert_full(path)
                self.assert_full("tests/foo.rs", path)

    def test_any_other_path_outside_the_tests_sources_runs_everything(self):
        for path in (
            "Cargo.toml", "Cargo.lock", "build.rs", "rust-toolchain.toml", "Makefile", "README.md",
            ".config/nextest.toml", ".cargo/config.toml", ".rwx/sandbox.yml", ".github/workflows/ci.yml",
            "scripts/ci_changes.py", "docs/terminal.md", "docs/mcp/tools.md", "macOS/Nostromo/App.swift",
            "Shared/NostromoKit/Sources/NostromoKit/Wire.swift", "iOS/Nostromo/AppSession.swift",
            "dist/systemd/nostromd.service", "bin/nostromo-shim", "newdir/x.txt", "tests/fixtures/x.json",
            "tests/fixtures/y.rs", "tests/ci_policy/test_x.py", "tests/support/x.py",
            "tests/support/data.txt",
        ):
            with self.subTest(path=path):
                self.assert_full(path)
                self.assert_full("tests/foo.rs", path)

    def test_a_path_that_is_not_plainly_inside_the_repo_runs_everything(self):
        for path in ("../x.rs", "tests/../Cargo.toml", "/etc/passwd", "docs/../src/lib.rs", "./tests/foo.rs",
                     "tests\\foo.rs"):
            with self.subTest(path=path):
                self.assert_full("tests/foo.rs", path)

    def test_a_support_file_no_test_includes_runs_everything(self):
        self.assert_full("tests/support/orphan.rs")
        self.assert_full("tests/foo.rs", "tests/support/orphan.rs")

    def test_deleting_the_only_changed_test_runs_everything(self):
        self.assert_full("tests/gone.rs")

    def test_a_deleted_test_beside_a_live_one_selects_the_live_one(self):
        self.assert_selects(["tests/gone.rs", "tests/foo.rs"], ["foo"])

    def test_an_exception_while_selecting_runs_everything(self):
        with mock.patch.object(flt(), "_load_tests", side_effect=OSError("boom")):
            self.assert_full("tests/foo.rs")
        self.assertIsNone(flt().select(["tests/foo.rs"], Path(self.root, "nowhere"))[0])

    def test_a_test_name_the_workflow_would_reject_runs_everything(self):
        self.assert_full("tests/foo-bar.rs")
        self.assert_full("tests/foo.rs", "tests/foo-bar.rs")


class ShareTests(Tree):
    FILES = fillers(12)

    def changed(self, count):
        return ["tests/filler_%02d.rs" % i for i in range(count)]

    def test_the_share_is_three_quarters(self):
        self.assertEqual(flt().RUN_ALL_SHARE, 0.75)

    def test_just_under_the_share_is_still_a_selection(self):
        self.assert_selects(self.changed(8), ["filler_%02d" % i for i in range(8)])

    def test_reaching_the_share_runs_everything(self):
        self.assert_full(*self.changed(9))
        self.assert_full(*self.changed(12))


# ----------------------------------------------------------------------------------- selection

RIG_USERS = ["via_path", "via_include", "via_nested"]

INCLUDE_FILES = {
    **fillers(20),
    "tests/foo.rs": "#[test]\nfn t() {}\n",
    "tests/brand_new.rs": "#[test]\nfn t() {}\n",
    "tests/via_path.rs": '#[path = "support/rig.rs"]\nmod rig;\n',
    "tests/via_include.rs": 'include!("support/rig.rs");\n',
    "tests/via_nested.rs": '#[path = "support/hub.rs"]\nmod hub;\n',
    "tests/support/hub.rs": '#[path = "rig.rs"]\nmod rig;\n',
    "tests/support/rig.rs": "pub fn rig() {}\n",
    "tests/commented.rs": (
        '// #[path = "support/rig.rs"]\n// mod rig;\n    // include!("support/rig.rs");\n// mod helpers;\n'
        "mod helpers_inline {}\n"
    ),
    "tests/via_mod.rs": "mod helpers;\n",
    "tests/helpers/mod.rs": "pub mod deep;\nmod again;\n",
    "tests/helpers/deep.rs": "mod leaf;\n",
    "tests/helpers/deep/leaf.rs": "pub fn f() {}\n",
    "tests/helpers/again/mod.rs": "pub fn f() {}\n",
    "tests/via_cycle.rs": '#[path = "cycle/a.rs"]\nmod a;\n',
    "tests/cycle/a.rs": 'include!("b.rs");\n',
    "tests/cycle/b.rs": 'include!("a.rs");\n',
    "docs/x.md": "x\n",
}


class TestOnlySelectionTests(Tree):
    FILES = INCLUDE_FILES

    def test_a_changed_test_selects_only_itself_and_no_lib_or_bins(self):
        self.assert_selects(["tests/foo.rs"], ["foo"])

    def test_a_new_test_nothing_else_matches_is_selected(self):
        self.assert_selects(["tests/brand_new.rs"], ["brand_new"])

    def test_docs_beside_a_test_do_not_widen_the_selection(self):
        self.assert_selects(["docs/x.md", "tests/foo.rs"], ["foo"])

    def test_a_support_file_selects_exactly_the_tests_that_include_it_directly_or_indirectly(self):
        self.assert_selects(["tests/support/rig.rs"], RIG_USERS)

    def test_a_file_reached_through_mod_declarations_selects_its_test(self):
        for path in (
            "tests/helpers/mod.rs", "tests/helpers/deep.rs", "tests/helpers/deep/leaf.rs",
            "tests/helpers/again/mod.rs",
        ):
            with self.subTest(path=path):
                self.assert_selects([path], ["via_mod"])

    def test_files_that_include_each_other_still_resolve(self):
        self.assert_selects(["tests/cycle/b.rs"], ["via_cycle"])


# ------------------------------------------------------------------------- tests-tree readers

# Each can fail when any file under `tests/` changes, so every narrowed selection holds them.
READERS = {
    "joins_tests": 'fn t(r: &Path) { r.join("tests"); }\n',
    "lists_tests": 'fn t() { std::fs::read_dir("tests"); }\n',
    "names_a_test": 'fn t() { std::fs::read_to_string("tests/foo.rs"); }\n',
    "names_a_directory": 'fn t(r: &Path) { r.join("tests/support"); }\n',
    "climbs_to_tests": 'fn t() { std::fs::read_dir("../tests/support"); }\n',
    "concats_a_test": 'const P: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/rig.rs");\n',
    "splits_to_support": 'fn t(r: &Path) { r.join("tests").join("support"); }\n',
    "fixtures_and_then_tests": 'const F: &str = "tests/fixtures/x.json";\nconst T: &str = "tests";\n',
    "root_function": 'fn root() -> &\'static Path { Path::new(env!("CARGO_MANIFEST_DIR")) }\n',
    "root_const": 'const ROOT: &str = env!("CARGO_MANIFEST_DIR");\n',
    "root_formatted": 'fn t(rel: &str) { format!("{}/{rel}", env!("CARGO_MANIFEST_DIR")); }\n',
    "root_joined_to_a_variable": 'fn t(rel: &str) { Path::new(env!("CARGO_MANIFEST_DIR")).join(rel); }\n',
    "root_joined_to_a_formatted_variable": (
        'fn t(rel: &str) { Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("{rel}/x")); }\n'
    ),
    "root_and_a_slash": 'const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/");\n',
    "root_from_the_environment": 'fn t() { std::env::var("CARGO_MANIFEST_DIR"); }\n',
    "root_beside_a_subpath": (
        'const S: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/x");\n'
        'const ROOT: &str = env!("CARGO_MANIFEST_DIR");\n'
    ),
    "current_dir": "fn t() { std::env::current_dir(); }\n",
    "own_file": "const ME: &str = file!();\n",
    "dot_path": 'fn t() { Path::new("."); }\n',
    "dot_path_buf": 'fn t() { PathBuf::from("."); }\n',
    "dot_listing": 'fn t() { std::fs::read_dir("."); }\n',
    "via_walker": '#[path = "support/walker.rs"]\nmod walker;\n',
}

NOT_READERS = {
    "fixture_path": 'const F: &str = "tests/fixtures/x.json";\n',
    "fixture_join": 'fn t(r: &Path) { r.join("tests/fixtures/act"); }\n',
    "split_fixtures": 'fn t(r: &Path) { r.join("tests").join("fixtures"); }\n',
    "split_fixtures_over_lines": (
        'fn t() {\n    Path::new(env!("CARGO_MANIFEST_DIR"))\n        .join("tests")\n'
        '        .join("fixtures")\n        .join("mother");\n}\n'
    ),
    "a_script": 'const P: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fake_claude.py");\n',
    "joins_src": 'fn t() { Path::new(env!("CARGO_MANIFEST_DIR")).join("src"); }\n',
    "joins_src_over_lines": (
        'fn t() {\n    PathBuf::from(env!("CARGO_MANIFEST_DIR"))\n        .join("src/ipc");\n}\n'
    ),
    "joins_a_formatted_fixture": (
        'fn t(x: &str) {\n    PathBuf::from(env!("CARGO_MANIFEST_DIR"))\n'
        '        .join(format!("tests/fixtures/{x}.json"));\n}\n'
    ),
    "concats_src": 'const P: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/push");\n',
    "concats_over_lines": (
        'const P: &str = include_str!(concat!(\n    env!("CARGO_MANIFEST_DIR"),\n'
        '    "/src/ipc/x.jsonl"\n));\n'
    ),
    "comments_only": (
        '// r.join("tests");\n    //! CARGO_MANIFEST_DIR\n/// current_dir() file!() Path::new(".")\n'
    ),
    "the_daemon": 'const BIN: &str = env!("CARGO_BIN_EXE_nostromd");\n',
    "dots_and_words": (
        'const MSG: &str = "run the tests";\nconst A: &str = "latests/x";\nconst B: &str = "tests_dir";\n'
        'fn t(v: &[&str]) { v.join("."); "a.b".split("."); }\n'
    ),
}

WALKER = 'pub fn all(repo: &Path) { repo.join("tests"); }\n'


class ReaderTests(Tree):
    FILES = {
        **fillers(40),
        "tests/foo.rs": "#[test]\nfn t() {}\n",
        "tests/support/walker.rs": WALKER,
        **{"tests/%s.rs" % name: text for name, text in {**READERS, **NOT_READERS}.items()},
    }

    def test_each_way_of_reading_the_tests_tree_is_recognised(self):
        for name, text in {**READERS, "via_walker": WALKER}.items():
            with self.subTest(shape=name):
                self.assertTrue(flt().tests_tree_reads(text), text)

    def test_fixtures_scripts_source_paths_and_comments_are_not_reads_of_the_tests_tree(self):
        for name, text in NOT_READERS.items():
            with self.subTest(shape=name):
                self.assertEqual(flt().tests_tree_reads(text), [], text)

    def test_an_unrelated_test_change_also_selects_every_reader_and_nothing_else(self):
        args, reason, names = self.select("tests/foo.rs")
        self.assertIsNotNone(args, reason)
        for name in READERS:
            with self.subTest(reader=name):
                self.assertIn(name, names)
        for name in NOT_READERS:
            with self.subTest(not_reader=name):
                self.assertNotIn(name, names)
        self.assert_selects(["tests/foo.rs"], ["foo", *READERS])

    def test_readers_alone_never_make_a_selection_out_of_nothing(self):
        self.assert_full("tests/gone.rs")


class ReaderShareTests(Tree):
    FILES = {
        **fillers(4),
        "tests/foo.rs": "#[test]\nfn t() {}\n",
        **{"tests/reader_%d.rs" % i: READERS["joins_tests"] for i in range(7)},
    }

    def test_readers_count_toward_the_share(self):
        self.assert_selects(["tests/foo.rs"], ["foo"] + ["reader_%d" % i for i in range(7)])
        self.assert_full("tests/foo.rs", "tests/filler_00.rs")


# -------------------------------------------------------------------- tests that include tests

INCLUDERS = ["by_path", "by_mod", "by_include", "by_str", "by_bytes", "by_support"]
GONE_INCLUDERS = ["gone_by_path", "gone_by_include", "gone_by_str", "gone_by_bytes"]


class IncluderTests(Tree):
    FILES = {
        **fillers(40),
        "tests/target.rs": "#[test]\nfn t() {}\n",
        "tests/walks.rs": WALKER,
        "tests/by_path.rs": '#[path = "target.rs"]\nmod target;\n',
        "tests/by_mod.rs": "mod target;\n",
        "tests/by_include.rs": 'include!("target.rs");\n',
        "tests/by_str.rs": 'const S: &str = include_str!("target.rs");\n',
        "tests/by_bytes.rs": 'const B: &[u8] = include_bytes!("target.rs");\n',
        "tests/by_support.rs": '#[path = "support/peek.rs"]\nmod peek;\n',
        "tests/support/peek.rs": 'pub const S: &str = include_str!("../target.rs");\n',
        "tests/commented.rs": '// const S: &str = include_str!("target.rs");\n',
        "tests/as_text.rs": 'const S: &str = include_str!("support/text_only.rs");\n',
        "tests/support/text_only.rs": "pub fn f() {}\n",
        "tests/gone_by_path.rs": '#[path = "gone.rs"]\nmod gone;\n',
        "tests/gone_by_include.rs": 'include!("gone.rs");\n',
        "tests/gone_by_str.rs": 'const S: &str = include_str!("gone.rs");\n',
        "tests/gone_by_bytes.rs": 'const B: &[u8] = include_bytes!("gone.rs");\n',
        "tests/wants_deleted.rs": '#[path = "support/deleted.rs"]\nmod deleted;\n',
        "tests/wants_erased.rs": 'const S: &str = include_str!("support/erased.rs");\n',
    }

    def test_a_changed_test_selects_itself_and_every_test_that_pulls_it_in(self):
        self.assert_selects(["tests/target.rs"], ["target", "walks", *INCLUDERS])

    def test_a_support_file_read_only_as_text_selects_its_reader(self):
        self.assert_selects(["tests/support/text_only.rs"], ["as_text", "walks"])

    def test_a_deleted_test_selects_the_tests_that_still_name_it(self):
        self.assert_selects(["tests/gone.rs"], ["walks", *GONE_INCLUDERS])

    def test_a_deleted_support_file_runs_everything_even_when_still_named(self):
        for path in ("tests/support/deleted.rs", "tests/support/erased.rs", "tests/support/unnamed.rs"):
            with self.subTest(path=path):
                self.assert_full(path)
                self.assert_full("tests/target.rs", path)


# ------------------------------------------------------------------------ awkward change sets

class AwkwardChangeSetTests(Tree):
    FILES = {
        **fillers(20),
        "tests/foo.rs": "#[test]\nfn t() {}\n",
        "tests/renamed_to.rs": "#[test]\nfn t() {}\n",
        "tests/new_file.rs": "#[test]\nfn t() {}\n",
        "tests/has space.rs": "#[test]\nfn t() {}\n",
        "tests/walks.rs": WALKER,
        "tests/uses_rig.rs": '#[path = "support/rig.rs"]\nmod rig;\n',
        "tests/support/rig.rs": "pub fn rig() {}\n",
        "tests/uses_spaced.rs": '#[path = "support/a rig.rs"]\nmod rig;\n',
        "tests/support/a rig.rs": "pub fn rig() {}\n",
    }

    def test_a_renamed_test_selects_its_new_name(self):
        self.assert_selects(["tests/renamed_from.rs", "tests/renamed_to.rs"], ["renamed_to", "walks"])

    def test_a_brand_new_test_is_selected(self):
        self.assert_selects(["tests/new_file.rs"], ["new_file", "walks"])

    def test_a_changed_support_file_selects_its_users_and_the_readers(self):
        self.assert_selects(["tests/support/rig.rs"], ["uses_rig", "walks"])
        self.assert_selects(["tests/support/a rig.rs"], ["uses_spaced", "walks"])

    def test_paths_with_spaces_never_reach_the_command_line(self):
        self.assert_full("tests/has space.rs")
        self.assert_full("tests/foo.rs", "tests/has space.rs")
        self.assert_full("tests/foo.rs", "my notes/a b.txt")

    def test_hundreds_of_paths_are_handled(self):
        gone = ["tests/gone_%d.rs" % i for i in range(500)]
        self.assert_selects(gone + ["tests/foo.rs"], ["foo", "walks"])
        self.assert_full(*gone)
        self.assert_full(*["tests/support/gone_%d.rs" % i for i in range(500)])
        self.assert_full(*(["tests/foo.rs"] * 500 + ["src/gone.rs"]))


# ----------------------------------------------------------------------------------- main()

def run_main(data, root, summary=None):
    """(exit status, stdout, stderr) of `main` fed `data` on stdin."""
    argv = ["--root", str(root)] + ([] if summary is None else ["--summary", str(summary)])
    module = flt()
    out, err = io.StringIO(), io.StringIO()
    stdin = mock.Mock(buffer=io.BytesIO(data))
    with mock.patch.object(sys, "stdin", stdin), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = module.main(argv)
    return code, out.getvalue(), err.getvalue()


def nul(*paths):
    return b"".join(p.encode() + b"\0" for p in paths)


def workflow_args_regex():
    """The `re=` the `Select Rust tests` step holds the script's line to."""
    script = hg._run_script(hg._step(hg._job(CI_YML.read_text(), "rust-test-shard"), "Select Rust tests"))
    found = re.search(r"(?m)^re='(.*)'$", script)
    assert found, "the step defines no re='...'"
    return found.group(1)


class MainTests(Tree):
    FILES = {**INCLUDE_FILES, **fillers(30), "tests/walks.rs": WALKER, SRC: "pub struct Widget;\n"}

    def test_a_selection_is_one_line_of_tests_sorted_by_name(self):
        code, out, err = run_main(nul("tests/foo.rs", "tests/brand_new.rs"), self.root)
        self.assertEqual((code, out), (0, "--test brand_new --test foo --test walks\n"), err)
        self.assertTrue(err.strip())

    def test_the_full_suite_prints_nothing_and_explains_on_stderr(self):
        for data in (
            b"", nul("Cargo.toml"), nul(SRC), nul("tests/foo.rs", SRC), b"\xff\x00",
            nul("tests/foo.rs") + b"\xff\x00",
        ):
            with self.subTest(data=data):
                code, out, err = run_main(data, self.root)
                self.assertEqual((code, out), (0, ""), err)
                self.assertTrue(err.strip())

    def test_every_printed_line_is_within_the_workflows_vocabulary_and_narrows_nothing_else(self):
        vocabulary = workflow_args_regex()
        for paths in (
            ["tests/foo.rs"], ["tests/brand_new.rs"], ["docs/x.md", "tests/foo.rs"], ["tests/support/rig.rs"],
            ["tests/helpers/mod.rs"], ["tests/walks.rs"],
        ):
            with self.subTest(paths=paths):
                code, out, err = run_main(nul(*paths), self.root)
                self.assertEqual(code, 0, err)
                line = out[:-1]
                self.assertRegex(line, r"\A(?:%s)\Z" % vocabulary.strip("^$"))
                self.assertEqual(FORBIDDEN_FLAGS.findall(line), [])

    def test_an_internal_error_fails_with_nothing_on_stdout(self):
        with mock.patch.object(flt(), "select", side_effect=RuntimeError("boom")):
            code, out, err = run_main(nul("tests/foo.rs"), self.root)
        self.assertEqual((code, out), (1, ""))
        self.assertIn("boom", err)

    def test_the_summary_is_appended_to_never_truncated(self):
        with tempfile.TemporaryDirectory() as tmp:
            summary = Path(tmp) / "summary.md"
            summary.write_text("earlier step\n")
            run_main(nul("tests/foo.rs"), self.root, summary)
            run_main(nul("Cargo.toml"), self.root, summary)
            text = summary.read_text()
        self.assertTrue(text.startswith("earlier step\n"), text)
        self.assertRegex(text, r"Rust tests: 2 of \d+ test binaries selected \(.+\)")
        self.assertRegex(text, r"\bfoo\b")
        self.assertRegex(text, r"Rust tests: full suite \(.+\)")


# ----------------------------------------------------------------------------------- real tree

class RealTreeTests(unittest.TestCase):
    ALL = sorted(p.stem for p in (ROOT / "tests").glob("*.rs"))
    SOURCES = sorted(p.relative_to(ROOT).as_posix() for p in (ROOT / "src").rglob("*.rs"))
    # Binaries that read every `.rs` file under `tests/`.
    SCANNERS = {"claude_login", "huey_eval_guard"}

    def load_the_tree_once(self):
        """One load costs about a second; the loops below make hundreds of selections."""
        cached = functools.lru_cache(maxsize=None)(flt()._load_tests)
        patcher = mock.patch.object(flt(), "_load_tests", cached)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_a_module_reached_only_through_another_runs_everything(self):
        self.assertIn("src/sensitive_text.rs", self.SOURCES)
        args, reason, names = flt().select(["src/sensitive_text.rs"], ROOT)
        self.assertIsNone(args, "%s: %d binaries, %s" % (reason, len(names), names[:5]))

    def test_a_source_change_beside_a_test_change_runs_everything(self):
        args, reason, names = flt().select(["src/sensitive_text.rs", "tests/slack_wire.rs"], ROOT)
        self.assertIsNone(args, "%s: %d binaries" % (reason, len(names)))

    def test_every_source_file_runs_everything(self):
        self.load_the_tree_once()
        self.assertTrue(self.SOURCES)
        narrowed = [path for path in self.SOURCES if flt().select([path], ROOT)[0] is not None]
        self.assertEqual(narrowed[:10], [], "%d of %d narrowed" % (len(narrowed), len(self.SOURCES)))

    def test_every_test_change_runs_everything_or_keeps_itself_and_the_readers(self):
        self.load_the_tree_once()
        _, readers = flt()._load_tests(str(ROOT))
        self.assertEqual(self.SCANNERS - set(readers), set())
        missing = {}
        for test in self.ALL:
            args, _, names = flt().select(["tests/%s.rs" % test], ROOT)
            lost = ({test} | self.SCANNERS | set(readers)) - set(names)
            if args is not None and lost:
                missing[test] = sorted(lost)
        self.assertEqual(missing, {})

    def test_a_single_test_change_really_is_narrowed_and_keeps_the_scanners(self):
        args, reason, names = flt().select(["tests/slack_wire.rs"], ROOT)
        self.assertIsNotNone(args, reason)
        self.assertLessEqual(self.SCANNERS | {"slack_wire"}, set(names))
        self.assertLess(len(names), len(self.ALL) / 4)
        self.assertEqual(args, [word for name in names for word in ("--test", name)])

    def test_the_ci_docs_page_is_one_the_code_gate_skips(self):
        self.assertFalse(_script("ci_changes").code_jobs_needed(["docs/ci.md"]))


# ------------------------------------------------------------------------- policy on the tree

# Files under `tests/` that list a directory (or include another test) but read no other test source, so a
# change elsewhere under `tests/` cannot fail them. Anything else they read forces the full suite itself.
READS_ONLY_OTHER_PATHS = {
    "tests/act_approvals_golden.rs": "lists tests/fixtures/act",
    "tests/act_decide_golden.rs": "lists tests/fixtures/act",
    "tests/act_perri_golden.rs": "lists tests/fixtures/act",
    "tests/act_wire_golden.rs": "lists tests/fixtures/act and tests/fixtures/hosts/act",
    "tests/agent_visuals_fixtures.rs": "lists tests/fixtures/agent_visuals",
    "tests/approvals_audit.rs": "lists temp audit dirs; reads src/approvals/audit.rs by name",
    "tests/approvals_display.rs": "lists tests/fixtures/approvals",
    "tests/approvals_guard.rs": "lists tests/fixtures/approvals/guard and a temp audit dir",
    "tests/approvals_persisted_rules.rs": "lists temp .claude dirs; reads src/approvals/persisted.rs by name",
    "tests/approvals_preview.rs": "passes the preview's read_dir through to temp dirs",
    "tests/approvals_request.rs": "lists a temp home and cwd",
    "tests/approvals_review_fixups.rs": "lists a temp audit dir",
    "tests/approvals_session_rules.rs": "lists src/ and a temp approvals dir",
    "tests/approvals_shell.rs": "lists tests/fixtures/approvals",
    "tests/approvals_wire.rs": "lists tests/fixtures/approvals",
    "tests/device_admin_wire_golden.rs": "lists tests/fixtures/device-admin",
    "tests/device_sharing_wire_golden.rs": "lists tests/fixtures/device_sharing",
    "tests/env_access_tunnels.rs": "lists tests/fixtures/env_access and a temp audit dir",
    "tests/focus_activity_wire.rs": "lists src/mcp",
    "tests/huey_curate.rs": 'lists temp dirs; its "src/..." strings are files it writes there',
    "tests/huey_fetch.rs": "lists src/huey/sources",
    "tests/huey_run.rs": "lists temp state dirs",
    "tests/lambert_link_sources.rs": "copies tests/fixtures/lambert/mother_root to a temp dir",
    "tests/lambert_pr_contents.rs": 'lists a temp contents dir; its "src/..." strings are file names in fake pull requests',
    "tests/linux_startup.rs": "lists a temp log dir; reads dist/systemd/nostromd.service by name",
    "tests/mcp_create_focus_item.rs": "lists temp fake-mother plan dirs; reads the model catalogue fixture by name",
    "tests/mcp_tracker.rs": "lists temp board dirs; includes fixture text",
    "tests/model_switch.rs": "lists temp store dirs",
    "tests/mother_origin.rs": "lists src/ipc/session_manager and temp backup dirs",
    "tests/new_session_from_devices.rs": "lists a temp spaces root; reads the model catalogue fixture by name",
    "tests/pane_own_focus.rs": "lists src/",
    "tests/perri_auto.rs": "lists a temp HOME's log dir",
    "tests/perri_decisions_store.rs": "lists a temp store dir",
    "tests/perri_decisions_wire.rs": "lists tests/fixtures/perri_decisions",
    "tests/phi_single_resolution.rs": "lists src/",
    "tests/push_apns.rs": "lists a temp key dir; includes src/push/apns.rs",
    "tests/push_wire.rs": "lists tests/fixtures/presence and src/push; includes src/push sources",
    "tests/session_sharing_privacy.rs": "lists the primary's temp dir",
    "tests/slack_source.rs": "lists src/ and a temp folder",
    "tests/standup_contract.rs": "lists tests/fixtures/standup/reports",
    "tests/standup_send.rs": "lists a temp mother plans dir",
    "tests/standup_wire_golden.rs": "lists tests/fixtures/standup/wire",
    "tests/stream_json_unreadable_control_request.rs": "lists tests/fixtures/approvals",
    "tests/support/act_images_world.rs": "lists temp staging dirs",
    "tests/support/agent_visuals_world.rs": "lists temp store and primary dirs",
    "tests/support/dispatched_tools.rs": "lists src/; includes src/mcp/tools/mod.rs",
    "tests/tls_uplink.rs": "lists a temp HOME",
    "tests/tracker_engine.rs": "lists src/tracker",
    "tests/uplink_chat.rs": "lists the primary's temp dir",
    "tests/watch_wire_golden.rs": "lists tests/fixtures/watch",
}

# Files under `src/` that look as if they name a path under `tests/` and do not.
SRC_HARMLESS = {
    "src/terminal/staging/tests.rs": "`tests/destructive.rs` and `differential.rs` are beside it, under src/",
    "src/ipc/uplink_jobs_cap_tests.rs": '"tests" is the name of a review lens',
    "src/data/power_source.rs": "formats tests/fixtures/slack/{name} after the manifest dir",
}

_LISTING_RE = re.compile(r"read_dir|walkdir|WalkDir|glob\(|glob::")
_ANCHOR_RE = re.compile(
    r'CARGO_MANIFEST_DIR|current_dir\(\)|file!\(\)|"(?:(?:\.\./)+|\./|/)?(?:tests|src)(?:/[^"\n]*)?"'
    r'|(?:Path::new|PathBuf::from|read_dir)\(\s*"\."\s*\)'
)
_INCLUDED_RE = re.compile(r'\binclude(?:_str|_bytes)?!\s*\(\s*"([^"]+)"')
_TESTS_LITERAL_RE = re.compile(r'"(?:(?:\.\./)+|\./|/)?(tests(?:/[^"\n]*)?)"')
# The manifest dir not completed at once by a literal subpath, so: the repo root itself.
_BARE_ROOT_RE = re.compile(
    r'CARGO_MANIFEST_DIR(?!"\s*\)(?:\s*\))*\s*(?:\.\s*join\s*\(\s*&?\s*(?:format!\s*\(\s*)?"|,\s*"/))'
)


def rust_code(root, top):
    """`(relative path, text without whole-line comments)` of each `.rs` under `top`, fixtures excluded."""
    for path in sorted(Path(root, top).rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        if not rel.startswith("tests/fixtures/"):
            lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
            yield rel, "\n".join(line for line in lines if not line.strip().startswith("//"))


def walks_or_includes_a_test(rel, code):
    if _LISTING_RE.search(code) and _ANCHOR_RE.search(code):
        return True
    here = posixpath.dirname(rel)
    targets = (posixpath.normpath(posixpath.join(here, x)) for x in _INCLUDED_RE.findall(code))
    return any(posixpath.dirname(target) == "tests" and target != rel for target in targets)


def check_tests_tree_walkers(root, listed):
    closures, readers = flt()._load_tests(str(root))
    flagged = set()
    for rel, code in rust_code(root, "tests"):
        if walks_or_includes_a_test(rel, code):
            holders = {n for n, paths in closures.items() if rel in paths or rel == "tests/%s.rs" % n}
            if not (holders and holders <= set(readers)):
                flagged.add(rel)
    return [
        "%s lists the tree or includes a test and is not always selected: make the selector see it as a "
        "reader, or add it to READS_ONLY_OTHER_PATHS with what it lists" % rel
        for rel in sorted(flagged - set(listed))
    ] + ["%s is a stale READS_ONLY_OTHER_PATHS entry" % rel for rel in sorted(set(listed) - flagged)]


def names_the_tests_tree(code):
    for found in _TESTS_LITERAL_RE.finditer(code):
        path = found.group(1)
        if path.startswith("tests/fixtures") or re.search(r"\.(?!rs$)[A-Za-z0-9]+$", path):
            continue
        if path == "tests" and re.match(r'\s*\)\s*\.\s*join\(\s*"fixtures', code[found.end():]):
            continue
        return True
    return bool(_BARE_ROOT_RE.search(code))


def check_src_leaves_tests_alone(root, listed):
    flagged = {rel for rel, code in rust_code(root, "src") if names_the_tests_tree(code)}
    return [
        "%s can read the tests tree, but unit tests do not run on a tests-only change: move the check to "
        "tests/, or add it to SRC_HARMLESS with the reason it is safe" % rel
        for rel in sorted(flagged - set(listed))
    ] + ["%s is a stale SRC_HARMLESS entry" % rel for rel in sorted(set(listed) - flagged)]


def check_no_unknown_test_binaries(root):
    """Cargo also builds `tests/<dir>/main.rs` and `[[test]]` targets; the selector knows neither."""
    out = ["%s is a test binary the selector does not know" % p.relative_to(root).as_posix()
           for p in sorted(Path(root, "tests").glob("*/main.rs"))]
    if re.search(r"(?m)^\s*\[\[\s*test\s*\]\]", Path(root, "Cargo.toml").read_text()):
        out.append("Cargo.toml declares a [[test]] target the selector does not know")
    return out


class TreePolicyTests(unittest.TestCase):
    def test_every_file_that_can_read_other_tests_is_always_selected_or_explained(self):
        self.assertEqual(check_tests_tree_walkers(ROOT, READS_ONLY_OTHER_PATHS), [])

    def test_no_unit_test_reads_the_tests_tree(self):
        self.assertEqual(check_src_leaves_tests_alone(ROOT, SRC_HARMLESS), [])

    def test_cargo_builds_no_test_binary_the_selector_cannot_see(self):
        self.assertEqual(check_no_unknown_test_binaries(ROOT), [])


class TreePolicyBitesTests(unittest.TestCase):
    def tree(self, files):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        write_tree(tmp.name, files)
        return tmp.name

    def assert_names(self, problems, paths):
        self.assertEqual(len(problems), len(paths), problems)
        for path, problem in zip(sorted(paths), sorted(problems)):
            self.assertIn(path, problem)

    def test_a_new_unlisted_walker_fails_by_name_and_a_stale_entry_fails(self):
        walk = 'fn t() { std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/push")); }\n'
        root = self.tree({
            "tests/walker.rs": walk,
            "tests/temp.rs": "fn t(tmp: &Path) { std::fs::read_dir(tmp); }\n",
            "tests/scans.rs": 'fn t(r: &Path) { std::fs::read_dir(r.join("tests")); }\n'
                              '#[path = "support/shared.rs"]\nmod shared;\n',
            "tests/borrows.rs": 'const S: &str = include_str!("temp.rs");\n#[path = "support/shared.rs"]\n'
                                "mod shared;\n",
            "tests/quiet.rs": "// " + walk,
            "tests/support/shared.rs": walk,
            "tests/fixtures/sample.rs": walk,
        })
        flagged = ["tests/borrows.rs", "tests/support/shared.rs", "tests/walker.rs"]
        self.assert_names(check_tests_tree_walkers(root, {}), flagged)
        listed = dict.fromkeys(flagged, "why")
        self.assertEqual(check_tests_tree_walkers(root, listed), [])
        for stale in ("tests/deleted.rs", "tests/temp.rs", "tests/scans.rs"):
            with self.subTest(stale=stale):
                self.assert_names(check_tests_tree_walkers(root, {**listed, stale: "why"}), [stale])

    def test_a_unit_test_that_reads_the_tests_tree_fails_by_name(self):
        root = self.tree({
            "src/scans.rs": 'fn t(r: &Path) { r.join("tests"); }\n',
            "src/rooted.rs": 'const ROOT: &str = env!("CARGO_MANIFEST_DIR");\n',
            "src/fine.rs": NOT_READERS["split_fixtures_over_lines"] + NOT_READERS["joins_src"]
                           + 'fn t() { std::env::current_dir(); Path::new("."); }\n',
        })
        self.assert_names(check_src_leaves_tests_alone(root, {}), ["src/rooted.rs", "src/scans.rs"])
        listed = {"src/rooted.rs": "why", "src/scans.rs": "why"}
        self.assertEqual(check_src_leaves_tests_alone(root, listed), [])
        stale = {**listed, "src/fine.rs": "why"}
        self.assert_names(check_src_leaves_tests_alone(root, stale), ["src/fine.rs"])

    def test_a_hidden_test_binary_fails(self):
        root = self.tree({"Cargo.toml": '[package]\n\n[[test]]\nname = "x"\n', "tests/group/main.rs": "\n"})
        self.assert_names(check_no_unknown_test_binaries(root), ["Cargo.toml", "tests/group/main.rs"])


# ----------------------------------------------------------------------------------- wiring

def check_checkout_depth(job):
    step = re.search(r"(?m)^      - uses: actions/checkout@.*\n(?:        .*\n|\n)*", job)
    if step and re.search(r"(?m)^        with:\n(?:          .*\n)*?          fetch-depth: 2\s*$", step.group(0)):
        return []
    return ["the rust-test-shard checkout must set `fetch-depth: 2`, or there is no HEAD^1 to diff against"]


def check_select_step(job):
    names = re.findall(r"(?m)^      - name: (.*)$", job)
    if "Select Rust tests" not in names or "Test" not in names:
        return ["rust-test-shard needs a `Select Rust tests` step and a `Test` step"]
    out = []
    if not names.index("Select Rust tests") < names.index("Install Rust toolchain") < names.index("Test"):
        out.append("`Select Rust tests` must come before the toolchain install (an idle shard skips it) and `Test`")
    step = hg._step(job, "Select Rust tests")
    if hg._step_key(step, "id") != "select":
        out.append("the step must have `id: select`")
    if hg._step_key(step, "if") != "needs.changes.outputs.code == 'true'":
        out.append("the step's `if:` must be exactly `needs.changes.outputs.code == 'true'`")
    if not re.search(r"(?m)^          EVENT_NAME: \$\{\{ github\.event_name \}\}$", step):
        out.append("the step must take EVENT_NAME from github.event_name")
    code = "\n".join(line for line in step.splitlines() if not line.lstrip().startswith("#"))
    for needle in ('"$EVENT_NAME" = pull_request', "HEAD^2"):
        if needle not in code:
            out.append("the step must check %r before narrowing" % needle)
    return out


def check_test_step_takes_the_selection(job):
    step = hg._step(job, "Test")
    out = []
    if not re.search(r"(?m)^          RUST_TEST_ARGS: \$\{\{ steps\.select\.outputs\.args \}\}$", step):
        out.append("`Test` must set RUST_TEST_ARGS from steps.select.outputs.args")
    run = hg._step_key(step, "run") or ""
    if "$RUST_TEST_ARGS" not in run:
        out.append("`Test` must pass $RUST_TEST_ARGS to nextest")
    if '"$RUST_TEST_ARGS"' in run:
        out.append("$RUST_TEST_ARGS must be unquoted: it is several arguments, or none")
    return out + hg.check_test_step_cannot_swallow_nextests_exit_status(step)


class WiringTests(unittest.TestCase):
    def setUp(self):
        self.job = hg._job(CI_YML.read_text(), "rust-test-shard")

    def assert_bites(self, check, old, new):
        self.assertEqual(check(self.job), [])
        self.assertIn(old, self.job)
        self.assertTrue(check(self.job.replace(old, new)), "%r -> %r went unnoticed" % (old, new))

    def test_the_checkout_fetches_the_merge_parents(self):
        self.assertEqual(check_checkout_depth(self.job), [])

    def test_the_checkout_check_bites(self):
        self.assert_bites(check_checkout_depth, "fetch-depth: 2", "fetch-depth: 1")
        self.assert_bites(check_checkout_depth, "          fetch-depth: 2\n", "")

    def test_the_select_step_narrows_only_a_pull_request_merge_checkout(self):
        self.assertEqual(check_select_step(self.job), [])

    def test_the_select_step_check_bites(self):
        for old, new in (
            ("- name: Select Rust tests", "- name: Pick tests"),
            ("        id: select\n", ""),
            ("        id: select\n", "        id: pick\n"),
            ("EVENT_NAME: ${{ github.event_name }}", "EVENT_NAME: pull_request"),
            ('"$EVENT_NAME" = pull_request', '-n "$EVENT_NAME"'),
            ("HEAD^2", "HEAD^1"),
        ):
            with self.subTest(old=old, new=new):
                self.assert_bites(check_select_step, old, new)
        step = hg._step(self.job, "Select Rust tests")
        widened = step.replace("code == 'true'\n", "code == 'true' && always()\n", 1)
        self.assertNotEqual(widened, step)
        self.assertTrue(check_select_step(self.job.replace(step, widened)))

    def test_the_test_step_runs_what_was_selected(self):
        self.assertEqual(check_test_step_takes_the_selection(self.job), [])

    def test_the_test_step_check_bites(self):
        for old, new in (
            ("steps.select.outputs.args", "steps.selected.outputs.args"),
            (" $RUST_TEST_ARGS ", " "),
            (" $RUST_TEST_ARGS ", ' "$RUST_TEST_ARGS" '),
        ):
            with self.subTest(old=old, new=new):
                self.assert_bites(check_test_step_takes_the_selection, old, new)


# ----------------------------------------------------------------------------------- the step, run

READS = "import sys\nsys.stdin.buffer.read()\n"


class SelectStepRunTests(unittest.TestCase):
    """The real `run:` block in a repo holding the real scripts, a base commit and a PR head merged
    `--no-ff` (as a `pull_request` checkout is). `HEAD^2` (the PR head) checked out is the non-merge case."""

    @classmethod
    def setUpClass(cls):
        cls._tmp = tempfile.TemporaryDirectory()
        tmp = Path(cls._tmp.name)
        (tmp / "home").mkdir()
        cls.repo = tmp / "repo"
        cls.repo.mkdir()
        cls.env = cs._git_env(str(tmp / "home"))
        cls.output = tmp / "github_output"
        cls.summary = tmp / "summary.md"
        git = functools.partial(cs._git, cls.repo, cls.env)
        git("init", "-q")
        write_tree(cls.repo, {**fillers(10), "tests/foo.rs": "base\n", "tests/bar.rs": "base\n"})
        (cls.repo / "scripts").mkdir()
        for name in ("ci_rust_test_filter.py", "ci_changes.py"):
            source = ROOT / "scripts" / name
            if source.exists():
                shutil.copy(source, cls.repo / "scripts" / name)
        git("add", "-A")
        git("commit", "-q", "-m", "base")
        git("checkout", "-q", "-b", "pr")
        (cls.repo / "tests" / "foo.rs").write_text("changed\n")
        git("commit", "-q", "-am", "pr")
        git("checkout", "-q", "main")
        git("merge", "-q", "--no-ff", "-m", "merge", "pr")

    @classmethod
    def tearDownClass(cls):
        cls._tmp.cleanup()

    def run_step(self, event="pull_request", stub=None):
        """The `args=` lines the step wrote."""
        script = hg._run_script(hg._step(hg._job(CI_YML.read_text(), "rust-test-shard"), "Select Rust tests"))
        filter_path = self.repo / "scripts" / "ci_rust_test_filter.py"
        if stub is not None:
            original = filter_path.read_text() if filter_path.exists() else None
            filter_path.write_text(stub)
            self.addCleanup(filter_path.unlink if original is None else
                            functools.partial(filter_path.write_text, original))
        self.output.write_text("")
        self.summary.write_text("")
        done = subprocess.run(
            ["bash", "-e", "-c", script], cwd=self.repo, capture_output=True, text=True, timeout=60,
            env={**self.env, "EVENT_NAME": event, "GITHUB_OUTPUT": str(self.output),
                 "GITHUB_STEP_SUMMARY": str(self.summary)},
        )
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        return self.output.read_text().splitlines()

    def test_a_pull_request_gets_its_selection_and_a_summary(self):
        self.assertEqual(self.run_step(), ["args=--test foo"])
        self.assertIn("Rust tests: 1 of 12 test binaries selected", self.summary.read_text())

    def test_a_push_or_dispatch_runs_the_full_suite(self):
        for event in ("push", "workflow_dispatch"):
            with self.subTest(event=event):
                self.assertEqual(self.run_step(event), ["args="])

    def test_a_checkout_that_is_not_a_merge_commit_runs_the_full_suite(self):
        cs._git(self.repo, self.env, "checkout", "-q", "pr")
        self.addCleanup(cs._git, self.repo, self.env, "checkout", "-q", "main")
        self.assertEqual(self.run_step(), ["args="])

    def test_control_a_stand_in_filter_with_a_valid_line_is_believed(self):
        self.assertEqual(self.run_step(stub=READS + "print('--lib')\n"), ["args=--lib"])

    def test_a_misbehaving_filter_runs_the_full_suite(self):
        for stub in (
            READS + "print('--test foo')\nsys.exit(1)\n",
            READS + "print('--lib; rm -rf x')\n",
            READS + "print('--lib')\nprint('--test foo')\n",
        ):
            with self.subTest(stub=stub):
                self.assertEqual(self.run_step(stub=stub), ["args="])


if __name__ == "__main__":
    unittest.main()
