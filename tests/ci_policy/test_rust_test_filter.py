"""`scripts/ci_rust_test_filter.py`: which cargo test binaries `Rust tests` runs on a pull request.

The rule that matters is "when in doubt, the full suite". Three layers:

  * the script on synthetic trees and on the real one (what is selected, what forces everything);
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

    def assert_selects(self, paths, tests, lib=False):
        args, reason, names = self.select(*paths)
        expected = ["--lib", "--bins"] if lib else []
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
    "src/alpha/data.json": "{}\n",
    "tests/foo.rs": "#[test]\nfn t() {}\n",
    "tests/foo-bar.rs": "#[test]\nfn t() {}\n",
    "tests/uses_widget.rs": "use nostromo::Widget;\n",
    "tests/support/orphan.rs": "pub fn f() {}\n",
    "tests/support/data.txt": "x\n",
    "tests/fixtures/x.json": "{}\n",
    "tests/fixtures/y.rs": "\n",
    "tests/ci_policy/test_x.py": "\n",
    "docs/terminal.md": "x\n",
    "docs/x.md": "x\n",
    "Cargo.toml": "[package]\n",
}


class FullSuiteTests(Tree):
    FILES = FULL_FILES

    def test_controls_without_a_trigger_the_same_tree_gives_a_selection(self):
        self.assert_selects([SRC], ["uses_widget"], lib=True)
        self.assert_selects(["tests/foo.rs"], ["foo"])

    def test_an_empty_change_list_runs_everything(self):
        self.assert_full()

    def test_a_change_the_code_gate_ignores_entirely_runs_everything(self):
        self.assert_full("docs/x.md")
        self.assert_full(".claude/prds/x.md", "docs/x.md")

    def test_any_path_outside_the_rust_sources_and_tests_runs_everything(self):
        for path in (
            "Cargo.toml", "Cargo.lock", "build.rs", "rust-toolchain.toml", ".config/nextest.toml",
            ".cargo/config.toml", ".github/workflows/ci.yml", "scripts/ci_changes.py",
            "tests/fixtures/x.json", "tests/fixtures/y.rs", "tests/ci_policy/test_x.py",
            "tests/support/data.txt", "src/alpha/data.json", "docs/terminal.md", "src/lib.rs",
            "src/bin/nostromd.rs", "src/bin/nostromo/extra.rs", "newdir/x.txt",
        ):
            with self.subTest(path=path):
                self.assert_full(path)
                self.assert_full(SRC, path)
                self.assert_full("tests/foo.rs", path)

    def test_a_path_that_is_not_plainly_inside_the_repo_runs_everything(self):
        for path in ("../x.rs", "tests/../Cargo.toml", "/etc/passwd", "docs/../src/lib.rs", "./tests/foo.rs",
                     "tests\\foo.rs"):
            with self.subTest(path=path):
                self.assert_full(SRC, path)

    def test_a_deleted_or_renamed_away_source_file_runs_everything(self):
        self.assert_full("src/alpha/gone.rs")
        self.assert_full(SRC, "src/alpha/gone.rs")

    def test_a_support_file_no_test_includes_runs_everything(self):
        self.assert_full("tests/support/orphan.rs")
        self.assert_full("tests/foo.rs", "tests/support/orphan.rs")

    def test_deleting_the_only_changed_test_runs_everything(self):
        self.assert_full("tests/gone.rs")

    def test_a_deleted_test_beside_a_live_one_selects_the_live_one(self):
        self.assert_selects(["tests/gone.rs", "tests/foo.rs"], ["foo"])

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
    "tests/helpers/deep.rs": "pub fn f() {}\n",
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
        for path in ("tests/helpers/mod.rs", "tests/helpers/deep.rs", "tests/helpers/again/mod.rs"):
            with self.subTest(path=path):
                self.assert_selects([path], ["via_mod"])

    def test_files_that_include_each_other_still_resolve(self):
        self.assert_selects(["tests/cycle/b.rs"], ["via_cycle"])


SRC_TESTS = {
    "tests/by_path.rs": "use nostromo::alpha::beta::Widget;\n",
    "tests/by_reexport.rs": "use nostromo::Widget;\n",
    "tests/by_module.rs": "use nostromo::beta;\n",
    "tests/by_dir.rs": "use nostromo::alpha;\n",
    "tests/by_fn.rs": "use nostromo::frobnicate;\n",
    "tests/by_macro.rs": "fn t() { nostromo::gadget!(); }\n",
    "tests/spawns.rs": 'const BIN: &str = env!("CARGO_BIN_EXE_nostromd");\n',
    "tests/reads_source.rs": 'fn t() { std::fs::read_to_string("src/alpha/beta.rs").unwrap(); }\n',
    "tests/reads_src_dir.rs": 'fn t(root: &std::path::Path) { root.join("src"); }\n',
    "tests/spawns_via_support.rs": '#[path = "support/spawn.rs"]\nmod spawn;\n',
    "tests/support/spawn.rs": 'pub const BIN: &str = env!("CARGO_BIN_EXE_nostromd");\n',
    "tests/unrelated.rs": "use nostromo::other::Thing;\nmod inner {}\n",
    "tests/substring.rs": "use nostromo::{Widgets, betamax, alphabet};\n",
    "tests/not_the_crate.rs": "struct Widget;\nfn beta() {}\n",
    "tests/private_names.rs": "use nostromo::x::{indented_helper, private_thing};\n",
}

# Whatever source file changes: these spawn the binaries or read the source text.
ALWAYS = ["spawns", "reads_source", "reads_src_dir", "spawns_via_support"]
BETA_USERS = ["by_path", "by_reexport", "by_module", "by_fn", "by_macro"]

SRC_FILES = {
    **fillers(30),
    **SRC_TESTS,
    "src/alpha/beta.rs": (
        "pub struct Widget;\npub(crate) async fn frobnicate() {}\n"
        "#[macro_export]\nmacro_rules! gadget {\n    () => {};\n}\n"
        "impl Widget {\n    pub fn indented_helper() {}\n}\nfn private_thing() {}\n"
    ),
    "src/alpha/mod.rs": "pub mod beta;\n",
}


class SourceSelectionTests(Tree):
    FILES = SRC_FILES

    def test_a_source_change_selects_lib_bins_its_users_and_the_tests_that_always_run(self):
        self.assert_selects(["src/alpha/beta.rs"], BETA_USERS + ALWAYS, lib=True)

    def test_a_mod_rs_is_known_by_its_directory_name_and_the_modules_it_declares(self):
        # `by_path` and `by_dir` say `alpha`; `beta` is declared `pub mod` in it.
        self.assert_selects(["src/alpha/mod.rs"], ["by_path", "by_dir", "by_module"] + ALWAYS, lib=True)

    def test_source_and_test_changes_are_merged(self):
        self.assert_selects(
            ["tests/unrelated.rs", "src/alpha/beta.rs"], ["unrelated"] + BETA_USERS + ALWAYS, lib=True)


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
    script = hg._run_script(hg._step(hg._job(CI_YML.read_text(), "rust-test"), "Select Rust tests"))
    found = re.search(r"(?m)^re='(.*)'$", script)
    assert found, "the step defines no re='...'"
    return found.group(1)


class MainTests(Tree):
    FILES = {**SRC_FILES, **INCLUDE_FILES, **fillers(30)}

    def test_a_selection_is_one_line_of_lib_bins_then_tests_sorted_by_name(self):
        code, out, err = run_main(nul("tests/foo.rs", "tests/brand_new.rs"), self.root)
        self.assertEqual((code, out), (0, "--test brand_new --test foo\n"), err)
        self.assertTrue(err.strip())
        code, out, err = run_main(nul("src/alpha/beta.rs"), self.root)
        tests = " ".join("--test " + n for n in sorted(BETA_USERS + ALWAYS))
        self.assertEqual((code, out), (0, "--lib --bins " + tests + "\n"), err)

    def test_the_full_suite_prints_nothing_and_explains_on_stderr(self):
        for data in (b"", nul("Cargo.toml"), b"\xff\x00", nul("tests/foo.rs") + b"\xff\x00"):
            with self.subTest(data=data):
                code, out, err = run_main(data, self.root)
                self.assertEqual((code, out), (0, ""), err)
                self.assertTrue(err.strip())

    def test_every_printed_line_is_within_the_workflows_vocabulary_and_narrows_nothing_else(self):
        vocabulary = workflow_args_regex()
        for paths in (
            ["tests/foo.rs"], ["tests/brand_new.rs"], ["docs/x.md", "tests/foo.rs"], ["tests/support/rig.rs"],
            ["tests/helpers/mod.rs"], ["src/alpha/beta.rs"], ["src/alpha/mod.rs"],
            ["src/alpha/beta.rs", "tests/unrelated.rs"],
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
        self.assertRegex(text, r"Rust tests: 1 of \d+ test binaries selected \(.+\)")
        self.assertRegex(text, r"\bfoo\b")
        self.assertRegex(text, r"Rust tests: full suite \(.+\)")


# ----------------------------------------------------------------------------------- real tree

class RealTreeTests(unittest.TestCase):
    ALL = sorted(p.stem for p in (ROOT / "tests").glob("*.rs"))

    def test_a_graph_client_change_runs_its_tests_and_under_half_of_the_binaries(self):
        args, reason, names = flt().select(["src/data/graph_client.rs"], ROOT)
        self.assertIsNotNone(args, reason)
        self.assertIn("--lib", args)
        self.assertIn("graph_client", names)
        self.assertIn("graph_connect_timeout", names)
        self.assertLess(len(names), len(self.ALL) / 2)
        # The control: a snapshot test with no tie to the graph client (verified when planning).
        self.assertIn("a2ui_json_snapshot_golden", self.ALL)
        self.assertNotIn("a2ui_json_snapshot_golden", names)

    def test_a_protocol_change_runs_most_of_the_suite(self):
        args, reason, names = flt().select(["src/ipc/protocol.rs"], ROOT)
        if args is not None:
            self.assertGreaterEqual(len(names), 150, reason)

    def test_the_ci_docs_page_is_one_the_code_gate_skips(self):
        self.assertFalse(_script("ci_changes").code_jobs_needed(["docs/ci.md"]))


# ----------------------------------------------------------------------------------- wiring

def check_checkout_depth(job):
    step = re.search(r"(?m)^      - uses: actions/checkout@.*\n(?:        .*\n|\n)*", job)
    if step and re.search(r"(?m)^        with:\n(?:          .*\n)*?          fetch-depth: 2\s*$", step.group(0)):
        return []
    return ["the rust-test checkout must set `fetch-depth: 2`, or there is no HEAD^1 to diff against"]


def check_select_step(job):
    names = re.findall(r"(?m)^      - name: (.*)$", job)
    if "Select Rust tests" not in names or "Test" not in names:
        return ["rust-test needs a `Select Rust tests` step and a `Test` step"]
    out = []
    if not names.index("Install cargo-nextest") < names.index("Select Rust tests") < names.index("Test"):
        out.append("`Select Rust tests` must come after `Install cargo-nextest` and before `Test`")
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
        self.job = hg._job(CI_YML.read_text(), "rust-test")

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
        script = hg._run_script(hg._step(hg._job(CI_YML.read_text(), "rust-test"), "Select Rust tests"))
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
