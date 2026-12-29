"""The `Classify changed paths` step of the `changes` job in `.github/workflows/ci.yml`, run for real.

`scripts/ci_changes.py` is unit-tested on its own (`test_ci_changes.py`); this file runs the workflow
step that CALLS it: the shell around the script decides which paths it sees and what happens when the
script misbehaves. The step's `run:` block is extracted from the real `ci.yml` and executed with
`bash -e` (the default shell of a `run:` step) in a throwaway git repo that has the real
`scripts/ci_changes.py` copied in, a base commit, and a PR head merged into it with `--no-ff`, so that
`HEAD^1` is the base and `HEAD^2` exists, exactly like the checkout a `pull_request` event gets.
`EVENT_NAME` and `GITHUB_OUTPUT` are set as the runner sets them; the outputs are read back from the
`GITHUB_OUTPUT` file.

What must hold:

  * a pull request skips a group only when the classifier says so: `mac`, `kit`, `ios`, `code`, `pymac`,
    `rsmac`, `bundle` and `archive` each come from their own exact `<name>=false` line (an old-format
    `swift=false` line, or an older format that has no `pymac=` line, skips nothing it does not name);
  * a push is classified over `base..HEAD`, where `base` comes only from a single exact `base=<40 hex>`
    line of `scripts/ci_push_base.py` (exit 0) and is an ancestor of `HEAD`; anything else, including a
    repo with no such script, runs everything;
  * everything else runs everything: dispatches, unknown events, a checkout that is not a merge commit, an
    empty diff, a classifier that exits non-zero, crashes, is missing or prints anything unexpected;
  * the pull request diff is `HEAD^1..HEAD` with `--no-renames` (both sides of a rename), NUL-separated;
  * a pull request without the `run-macos` label (`RUN_MACOS` is not exactly `true`) takes no macOS work:
    every macOS output is `false` and a ninth output, `deferred`, is `true` when something was dropped.
    `code` is never touched, and pushes and dispatches ignore `RUN_MACOS`. Rows that are about the
    classification itself run with `RUN_MACOS=true`.

Needs only git, bash and python3. The repo is built with an isolated git configuration (no global or
system config, a throwaway HOME) so it never reads or writes the user's.

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_changes_job_classify_step.py' -v
"""

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import test_rust_test_hang_guard as hg

ROOT = Path(__file__).resolve().parents[2]
CI_YML = ROOT / ".github" / "workflows" / "ci.yml"
CLASSIFIER = ROOT / "scripts" / "ci_changes.py"

BASE_FILES = {
    "README.md": "base\n",
    "Cargo.toml": "[package]\n",
    "docs/a.md": "base\n",
    "docs/terminal.md": "base\n",
    "docs/mcp/tools.md": "base\n",
    "src/lib.rs": "base\n",
    "tests/x.rs": "base\n",
    "macOS/x.swift": "base\n",
    "iOS/y.swift": "base\n",
    "Shared/k.swift": "base\n",
}

# Every output of the step, in the classifier's line order.
OUTPUT_NAMES = ("mac", "kit", "ios", "code", "pymac", "rsmac", "bundle", "archive")
# The five older gates that `v()` and `Run.verdicts` speak about.
GATE_NAMES = OUTPUT_NAMES[:5]
ALL_TRUE_LINES = ["%s=true" % n for n in OUTPUT_NAMES] + ["deferred=false"]
# The outputs a pull request without the `run-macos` label loses: everything but `code`.
MACOS_OUTPUTS = tuple(n for n in OUTPUT_NAMES if n != "code")


def expand(swift_):
    """One verdict for all three Swift groups, or an explicit (mac, kit, ios) tuple."""
    return swift_ if isinstance(swift_, tuple) else (swift_,) * 3


def v(swift_, code, pymac=None):
    """The five verdicts (mac, kit, ios, code, pymac) for a Swift verdict, a code verdict and a pymac
    verdict (default: the code verdict; pymac implies code, so only rows where code is `true` and
    pymac is `false` have to say so)."""
    return expand(swift_) + (code, code if pymac is None else pymac)


def step_script():
    text = CI_YML.read_text()
    return hg._run_script(hg._step(hg._job(text, "changes"), "Classify changed paths"))


def _git_env(home):
    return {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": home,
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_CONFIG_SYSTEM": os.devnull,
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_TERMINAL_PROMPT": "0",
        "PYTHONDONTWRITEBYTECODE": "1",
    }


class Run:
    """The result of running the step: its outputs, exit status and streams."""

    def __init__(self, completed, output_text):
        self.returncode = completed.returncode
        self.stdout = completed.stdout
        self.stderr = completed.stderr
        self.output_lines = output_text.splitlines()
        self.outputs = dict(line.split("=", 1) for line in self.output_lines)

    @property
    def verdicts(self):
        return tuple(self.outputs.get(name) for name in GATE_NAMES)

    @property
    def rsmac(self):
        """The sixth output, `Rust macOS (platform code)`. Kept apart from `verdicts` (the five older gates)."""
        return self.outputs.get("rsmac")


def _quote_path(path):
    """A path as `git fast-import` wants it: C-quoted only when it could not be written bare."""
    if "\n" in path or path.startswith('"') or "\\" in path:
        return '"' + path.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n") + '"'
    return path


def _apply_ops(tree, ops):
    """`{path: text or None}` (None = deleted) the ops change, updating `tree` in place."""
    changes = {}
    for op in ops:
        if op[0] == "write":
            tree[op[1]] = changes[op[1]] = op[2]
        elif op[0] == "delete":
            del tree[op[1]]
            changes[op[1]] = None
        elif op[0] == "mv":
            tree[op[2]] = changes[op[2]] = tree.pop(op[1])
            changes[op[1]] = None
        else:
            raise AssertionError(op)
    return changes


def _fast_import_stream(commits):
    """`git fast-import` input for `commits`: dicts with `ref`, `mark`, `message`, optional `from_`
    and `merge` marks, and `changes` ({path: text or None})."""
    out = []
    clock = 1_700_000_000
    for commit in commits:
        clock += 60
        message = commit["message"].encode()
        out.append(("commit %s\nmark :%d\n" % (commit["ref"], commit["mark"])).encode())
        ident = ("redd <redd@example.invalid> %d +0000\n" % clock).encode()
        out.append(b"author " + ident + b"committer " + ident)
        out.append(b"data %d\n%s\n" % (len(message), message))
        if "from_" in commit:
            out.append(b"from :%d\n" % commit["from_"])
        if "merge" in commit:
            out.append(b"merge :%d\n" % commit["merge"])
        for path, text in commit["changes"].items():
            if text is None:
                out.append(b"D " + _quote_path(path).encode() + b"\n")
            else:
                data = text.encode()
                out.append(b"M 100644 inline " + _quote_path(path).encode() + b"\n")
                out.append(b"data %d\n%s\n" % (len(data), data))
        out.append(b"\n")
    return b"".join(out)


def _git(repo, env, *args, stdin=None):
    subprocess.run(
        [
            "git",
            "-c", "user.email=redd@example.invalid",
            "-c", "user.name=redd",
            "-c", "commit.gpgsign=false",
            "-c", "init.defaultBranch=main",
            *args,
        ],
        cwd=repo, env=env, check=True, capture_output=True, input=stdin,
    )


def _apply_on_disk(repo, env, ops):
    for op in ops:
        if op[0] == "write":
            target = repo / op[1]
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(op[2])
        elif op[0] == "delete":
            (repo / op[1]).unlink()
        elif op[0] == "mv":
            (repo / op[2]).parent.mkdir(parents=True, exist_ok=True)
            (repo / op[1]).rename(repo / op[2])
        else:
            raise AssertionError(op)
    _git(repo, env, "add", "-A")


def build_repo(repo, env, ops, *, merge, base_moves_on, single_commit, real_merge):
    """Create the history in `repo`: a base commit and, unless `single_commit`, the PR on top of it
    (a merge commit of the PR head into the base when `merge`, else a plain commit).

    By default the history is written with one `git fast-import`: a merge commit whose first parent
    is the base tip and whose second parent is the PR head, the same graph `git merge --no-ff` makes,
    at a fraction of the process spawns (the step only reads commits). With `real_merge` it is built
    with add, commit and `git merge --no-ff`, as GitHub builds the checkout.
    """
    _git(repo, env, "init", "-q")
    moved = base_moves_on or [("write", "moved-on.txt", "x\n")]
    if real_merge:
        _apply_on_disk(repo, env, [("write", path, text) for path, text in BASE_FILES.items()])
        _git(repo, env, "commit", "-q", "-m", "base")
        if single_commit:
            return
        if merge:
            _git(repo, env, "checkout", "-q", "-b", "pr")
            _apply_on_disk(repo, env, ops)
            _git(repo, env, "commit", "-q", "--allow-empty", "-m", "pr")
            _git(repo, env, "checkout", "-q", "main")
            # The base moved on after the PR branched: the PR diff is HEAD^1..HEAD, not main..pr.
            _apply_on_disk(repo, env, moved)
            _git(repo, env, "commit", "-q", "-m", "base moved")
            _git(repo, env, "merge", "-q", "--no-ff", "-m", "merge", "pr")
        else:
            _apply_on_disk(repo, env, ops)
            _git(repo, env, "commit", "-q", "--allow-empty", "-m", "plain")
        return
    commits = [{"ref": "refs/heads/main", "mark": 1, "message": "base", "changes": dict(BASE_FILES)}]
    tree = dict(BASE_FILES)
    if single_commit:
        pass
    elif merge:
        pr_tree = dict(tree)
        pr_changes = _apply_ops(pr_tree, ops)
        commits.append({"ref": "refs/heads/pr", "mark": 2, "from_": 1, "message": "pr",
                        "changes": pr_changes})
        commits.append({"ref": "refs/heads/main", "mark": 3, "message": "base moved",
                        "changes": _apply_ops(tree, moved)})
        # A merge commit lists, relative to its first parent, what the PR changed.
        commits.append({"ref": "refs/heads/main", "mark": 4, "merge": 2, "message": "merge",
                        "changes": pr_changes})
    else:
        commits.append({"ref": "refs/heads/main", "mark": 2, "message": "plain",
                        "changes": _apply_ops(tree, ops)})
    _git(repo, env, "fast-import", "--quiet", stdin=_fast_import_stream(commits))


class Scenario:
    """One throwaway repo (built once) in which the step can be run any number of times.

    `ops` is the pull request's change: `("write", path, text)`, `("delete", path)` or
    `("mv", old, new)`. With `merge` the checked-out HEAD is the merge commit of the PR head into
    the base (GitHub's pull_request checkout), otherwise a plain commit on top of the base.
    `base_moves_on` is an op list applied to the base after the PR branched off.

    The classifier lives only in the working tree (the step runs the checked-out copy; it is not part
    of the history, so it never shows up in the diff). `run(classifier=...)` swaps it per run.
    """

    def __init__(self, ops=(), *, merge=True, base_moves_on=None, single_commit=False, real_merge=False):
        self.args = dict(merge=merge, base_moves_on=base_moves_on, single_commit=single_commit,
                         real_merge=real_merge)
        self.ops = list(ops)

    def __enter__(self):
        self._tmp = tempfile.TemporaryDirectory()
        tmp = Path(self._tmp.name)
        (tmp / "home").mkdir()
        self.repo = tmp / "repo"
        self.repo.mkdir()
        self.env = _git_env(str(tmp / "home"))
        self.out_file = tmp / "github_output"
        build_repo(self.repo, self.env, self.ops, **self.args)
        # The step reads files from the checkout (`rsmac` looks inside changed `.rs` files); a fast-import
        # history has no working tree, so populate it the way `actions/checkout` does.
        _git(self.repo, self.env, "reset", "-q", "--hard", "HEAD")
        return self

    def __exit__(self, *exc):
        self._tmp.cleanup()

    def run(self, event="pull_request", *, classifier=None, shell=("bash", "-e"), script=None, run_macos="true"):
        """Run the step. `classifier` is the source to install as scripts/ci_changes.py (default:
        the real one; `False` installs none). `script` overrides the extracted step (for mutation proofs).
        `run_macos` is the `RUN_MACOS` variable (`None` leaves it unset)."""
        script = step_script() if script is None else script
        target = self.repo / "scripts" / "ci_changes.py"
        if target.exists():
            target.unlink()
        if classifier is not False:
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(CLASSIFIER.read_text() if classifier is None else classifier)
        self.out_file.write_text("")
        env = {**self.env, "EVENT_NAME": event, "GITHUB_OUTPUT": str(self.out_file)}
        if run_macos is not None:
            env["RUN_MACOS"] = run_macos
        completed = subprocess.run(
            [*shell, "-c", script],
            cwd=self.repo,
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
        )
        return Run(completed, self.out_file.read_text())


def run_step(event, ops=(), *, classifier=None, shell=("bash", "-e"), script=None, run_macos="true", **scenario):
    """Build a repo for one run and run the step in it once."""
    with Scenario(ops, **scenario) as s:
        return s.run(event, classifier=classifier, shell=shell, script=script, run_macos=run_macos)


def pr(ops, **kwargs):
    return run_step("pull_request", ops, **kwargs)


def doc(path="docs/a.md"):
    return [("write", path, "changed\n")]


def src():
    return [("write", "src/lib.rs", "changed\n")]


def swift():
    return [("write", "macOS/x.swift", "changed\n")]


def assert_step_ok(test, run, swift_, code, pymac=None, rsmac=None):
    """The step exited 0, wrote exactly the eight `<name>=` lines in `OUTPUT_NAMES` order, then
    `deferred=false` (nothing is deferred in these rows: they run with `RUN_MACOS=true`), and logged them.
    `pymac` defaults to `code`; `rsmac` is asserted only when given (the rows of this file are about the
    five older gates; the `rsmac` rows are in `ClassifyStepRustMacosTests`)."""
    mac, kit, ios = expand(swift_)
    pymac = code if pymac is None else pymac
    test.assertEqual(run.returncode, 0, run.stderr)
    test.assertEqual(run.verdicts, (mac, kit, ios, code, pymac), run.stdout + run.stderr)
    test.assertEqual(
        run.output_lines[:5], ["mac=" + mac, "kit=" + kit, "ios=" + ios, "code=" + code, "pymac=" + pymac])
    test.assertEqual(
        [l.split("=", 1)[0] for l in run.output_lines], list(OUTPUT_NAMES) + ["deferred"], run.output_lines)
    test.assertEqual(run.outputs.get("deferred"), "false", run.stdout + run.stderr)
    test.assertIn(run.rsmac, ("true", "false"))
    if rsmac is not None:
        test.assertEqual(run.rsmac, rsmac, run.stdout + run.stderr)
        test.assertIn("Rust macOS job needed: " + rsmac, run.stdout)
    test.assertIn("Mac shards needed: " + mac, run.stdout)
    test.assertIn("NostromoKit tests needed: " + kit, run.stdout)
    test.assertIn("iOS build needed: " + ios, run.stdout)
    test.assertIn("Rust and Python jobs needed: " + code, run.stdout)
    test.assertIn("Python macOS-only set needed: " + pymac, run.stdout)


class ClassifyStepOnPullRequestsTests(unittest.TestCase):
    def assert_verdicts(self, run, swift_, code, pymac=None):
        assert_step_ok(self, run, swift_, code, pymac)

    def test_a_docs_only_pull_request_skips_every_group(self):
        self.assert_verdicts(pr(doc()), "false", "false")

    def test_a_claude_dir_only_pull_request_skips_both_groups(self):
        self.assert_verdicts(pr([("write", ".claude/prds/x.md", "new\n")]), "false", "false")

    def test_new_docs_files_in_new_directories_skip_both_groups(self):
        self.assert_verdicts(pr([("write", "docs/plans/new/deep/plan.md", "new\n")]), "false", "false")

    def test_a_rust_only_pull_request_skips_swift_and_runs_code(self):
        ops = [
            ("write", "src/lib.rs", "changed\n"),
            ("write", "tests/x.rs", "changed\n"),
            ("write", "Cargo.lock", "new\n"),
        ]
        self.assert_verdicts(pr(ops), "false", "true", "false")

    def test_a_mac_source_change_runs_only_the_mac_shards_and_code(self):
        self.assert_verdicts(pr(swift()), ("true", "false", "false"), "true")

    def test_an_ios_change_runs_only_ios_and_code(self):
        self.assert_verdicts(pr([("write", "iOS/y.swift", "changed\n")]), ("false", "false", "true"), "true", "false")

    def test_a_shared_change_runs_every_swift_group(self):
        self.assert_verdicts(pr([("write", "Shared/k.swift", "changed\n")]), "true", "true", "false")

    def test_docs_plus_src_skips_swift_and_runs_code(self):
        self.assert_verdicts(pr(doc() + src()), "false", "true", "false")

    def test_docs_plus_a_mac_change_runs_the_mac_shards(self):
        self.assert_verdicts(pr(doc() + swift()), ("true", "false", "false"), "true")

    def test_a_carved_out_doc_skips_swift_and_runs_code(self):
        self.assert_verdicts(pr(doc("docs/terminal.md")), "false", "true", "false")
        self.assert_verdicts(pr(doc("docs/mcp/tools.md")), "false", "true", "false")

    def test_a_carved_out_doc_among_other_docs_runs_code(self):
        self.assert_verdicts(pr(doc("docs/a.md") + doc("docs/mcp/tools.md")), "false", "true", "false")

    def test_a_lookalike_of_a_carved_out_doc_is_an_ordinary_doc(self):
        self.assert_verdicts(pr([("write", "docs/terminal.md.bak", "x\n")]), "false", "false")

    def test_a_fixture_change_runs_swift(self):
        # mother-v2 is read by Mac and Kit tests; an unclassified fixture directory runs all three.
        self.assert_verdicts(
            pr([("write", "tests/fixtures/mother-v2/jobs.json", "{}\n")]), ("true", "true", "false"), "true", "false"
        )
        self.assert_verdicts(pr([("write", "tests/fixtures/brand_new/jobs.json", "{}\n")]), "true", "true", "false")

    def test_a_workflow_change_runs_both_groups(self):
        self.assert_verdicts(pr([("write", ".github/workflows/ci.yml", "x\n")]), "true", "true")

    def test_a_change_to_a_registered_python_suite_runs_the_macos_only_set(self):
        with Scenario([("write", "tests/operator_pin/test_operator_pin.py", "x\n")]) as s:
            assert_step_ok(self, s.run(), "false", "true", "true")

    def test_a_change_to_an_unregistered_python_suite_leaves_the_macos_only_set_off(self):
        with Scenario([("write", "tests/ci_policy/test_x.py", "x\n")]) as s:
            assert_step_ok(self, s.run(), "false", "true", "false")

    def test_a_new_top_level_directory_runs_both_groups(self):
        self.assert_verdicts(pr([("write", "newdir/x.txt", "x\n")]), "true", "true")

    def test_a_deletion_is_a_change_too(self):
        self.assert_verdicts(pr([("delete", "macOS/x.swift")]), ("true", "false", "false"), "true")
        self.assert_verdicts(pr([("delete", "docs/a.md")]), "false", "false")
        self.assert_verdicts(pr([("delete", "src/lib.rs")]), "false", "true", "false")

    def test_a_rename_out_of_macos_into_docs_runs_the_mac_shards(self):
        # `--no-renames` reports the deleted macOS path as well as the new docs path.
        self.assert_verdicts(pr([("mv", "macOS/x.swift", "docs/x.swift")]), ("true", "false", "false"), "true")

    def test_a_rename_from_macos_into_ios_runs_the_mac_shards_and_ios(self):
        self.assert_verdicts(pr([("mv", "macOS/x.swift", "iOS/x.swift")]), ("true", "false", "true"), "true")

    def test_a_rename_within_docs_skips_both_groups(self):
        self.assert_verdicts(pr([("mv", "docs/a.md", "docs/b.md")]), "false", "false")

    def test_a_rename_out_of_src_into_docs_skips_swift_and_runs_code(self):
        self.assert_verdicts(pr([("mv", "src/lib.rs", "docs/lib.rs.md")]), "false", "true", "false")

    def test_odd_file_names_are_passed_through_unquoted(self):
        # -z keeps unicode, spaces and even a newline in a name intact: one docs-only PR with all of them.
        names = ["docs/ünï cödé/a b.md", "docs/with\nnewline.md", "docs/日本語/résumé.md"]
        self.assert_verdicts(pr([("write", name, "x\n") for name in names]), "false", "false")
        self.assert_verdicts(pr([("write", "macOS/Vue é.swift", "x\n")]), ("true", "false", "false"), "true")

    def test_the_diff_is_the_prs_own_changes_even_when_the_base_moved_on(self):
        # The base gained a Mac change after the PR branched; it is not the PR's change.
        run = pr(doc(), base_moves_on=[("write", "macOS/other.swift", "x\n")])
        self.assert_verdicts(run, "false", "false")

    def test_an_empty_diff_runs_both_groups(self):
        # A merge that changes nothing: the classifier sees an empty list, which means run.
        # (The base moved on with another file, so HEAD^1..HEAD is the PR's own, empty, change.)
        self.assert_verdicts(pr([], base_moves_on=[("write", "moved-on.txt", "x\n")]), "true", "true")

    def test_a_large_docs_only_pull_request_still_skips(self):
        ops = [("write", f"docs/generated/page-{i}.md", "x\n") for i in range(600)]
        self.assert_verdicts(pr(ops), "false", "false")
        self.assert_verdicts(pr(ops + src()), "false", "true", "false")

    def test_pipefail_does_not_change_any_verdict(self):
        shell = ("bash", "--noprofile", "--norc", "-eo", "pipefail")
        with Scenario(doc()) as docs_only:
            self.assert_verdicts(docs_only.run(), "false", "false")
            self.assert_verdicts(docs_only.run(shell=shell), "false", "false")
            self.assert_verdicts(docs_only.run(classifier=EXITS_NON_ZERO, shell=shell), "true", "true", "true")
        with Scenario(src()) as rust_only:
            self.assert_verdicts(rust_only.run(shell=shell), "false", "true", "false")


class ClassifyStepGitFailureTests(unittest.TestCase):
    """`git diff | classifier` runs in a pipeline: the step sets pipefail so that a `git diff` which dies
    after printing only SOME paths (the classifier would see a partial, docs-only list and say `false`)
    leaves both groups running. Without pipefail the classifier's exit status alone decides."""

    def run_with_dying_git_diff(self):
        with Scenario(doc()) as s, tempfile.TemporaryDirectory() as shim:
            real_git = shutil.which("git")
            fake = Path(shim) / "git"
            fake.write_text(
                "#!/bin/bash\n"
                'if [ "$1" = diff ]; then printf \'docs/a.md\\0\'; exit 128; fi\n'
                'exec "%s" "$@"\n' % real_git
            )
            fake.chmod(0o755)
            s.env["PATH"] = shim + os.pathsep + s.env["PATH"]
            return s.run()

    def test_a_git_diff_that_dies_after_printing_some_paths_runs_both_groups(self):
        run = self.run_with_dying_git_diff()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(run.verdicts, v("true", "true"), run.stdout + run.stderr)

    def test_without_pipefail_the_same_failure_would_have_skipped_both_groups(self):
        # Proves the test above bites: take pipefail out of the real script and the partial
        # list "docs/a.md" is classified docs-only.
        script = step_script()
        self.assertIn("set -o pipefail", script)
        weakened = script.replace("set -o pipefail", "true")
        with Scenario(doc()) as s, tempfile.TemporaryDirectory() as shim:
            real_git = shutil.which("git")
            fake = Path(shim) / "git"
            fake.write_text(
                "#!/bin/bash\n"
                'if [ "$1" = diff ]; then printf \'docs/a.md\\0\'; exit 128; fi\n'
                'exec "%s" "$@"\n' % real_git
            )
            fake.chmod(0o755)
            s.env["PATH"] = shim + os.pathsep + s.env["PATH"]
            self.assertEqual(s.run(script=weakened).verdicts, v("false", "false"))


def plain_rs():
    return [("write", "src/plain.rs", "pub fn f() {}\n")]


def platform_rs():
    return [("write", "src/plat.rs", '#[cfg(target_os = "macos")]\npub fn f() {}\n')]


class ClassifyStepRustMacosTests(unittest.TestCase):
    """`rsmac` through the real step: the classifier reads the PR's version of each `.rs` file from the
    checkout, so a new or unlisted platform file runs the macOS job and a plain one does not."""

    def test_a_plain_rust_file_leaves_rsmac_false(self):
        assert_step_ok(self, pr(plain_rs()), "false", "true", "false", "false")

    def test_a_rust_file_with_a_target_os_cfg_sets_rsmac_true_even_when_unlisted(self):
        assert_step_ok(self, pr(platform_rs()), "false", "true", "false", "true")

    def test_a_docs_only_pull_request_leaves_rsmac_false(self):
        assert_step_ok(self, pr(doc()), "false", "false", "false", "false")

    def test_a_listed_platform_file_sets_rsmac_true_even_with_plain_text(self):
        ops = [("write", "src/ipc/orphans.rs", "plain\n")]
        assert_step_ok(self, pr(ops), "false", "true", "false", "true")

    def test_a_workflow_change_sets_rsmac_true(self):
        ops = [("write", ".github/workflows/ci.yml", "x\n")]
        self.assertEqual(pr(ops).rsmac, "true")

    def test_a_push_with_no_base_script_and_a_dispatch_run_it(self):
        with Scenario(plain_rs()) as s:
            for event in ("push", "workflow_dispatch"):
                self.assertEqual(s.run(event).rsmac, "true", event)

    def test_the_old_five_line_classifier_leaves_rsmac_true(self):
        run = pr(plain_rs(), classifier=FIVE_FALSE)
        self.assertEqual(run.verdicts, v("false", "false"))
        self.assertEqual(run.rsmac, "true")

    def test_only_an_exact_rsmac_false_line_skips(self):
        run = pr(plain_rs(), classifier=READS_STDIN + "print('rsmac=false')\n")
        self.assertEqual(run.rsmac, "false")
        for text in ("rsmac=False", " rsmac=false", "rsmac=false x", "rsmac = false", "rsmac=true"):
            with self.subTest(text=text):
                run = pr(plain_rs(), classifier=READS_STDIN + "print(%r)\n" % text)
                self.assertEqual(run.rsmac, "true")

    def test_the_step_logs_the_verdict_and_the_workflow_reads_only_the_exact_line(self):
        script = step_script()
        self.assertIn("rsmac=true", script)
        self.assertIn("grep -qx 'rsmac=false' && rsmac=false", script)
        self.assertIn('echo "rsmac=$rsmac" >> "$GITHUB_OUTPUT"', script)
        # `cat` reads the pipe: a bare `true` can exit first, and pipefail then aborts the step on SIGPIPE.
        weakened = script.replace("grep -qx 'rsmac=false' && rsmac=false", "cat >/dev/null")
        run = pr(plain_rs(), script=weakened)
        self.assertEqual(run.rsmac, "true")  # the weakened step never skips: it differs from the real one
        self.assertEqual(pr(plain_rs()).rsmac, "false")


class ClassifyStepRunsEverythingByDefaultTests(unittest.TestCase):
    """Anything but a pull request merge checkout with a clean `false` verdict runs both groups."""

    def assert_runs_everything(self, run):
        assert_step_ok(self, run, "true", "true")

    def test_a_push_or_dispatch_with_a_docs_only_diff_runs_everything(self):
        for merge in (True, False):
            with self.subTest(merge=merge), Scenario(doc(), merge=merge) as docs_only:
                for event in ("push", "workflow_dispatch"):
                    self.assert_runs_everything(docs_only.run(event))

    def test_an_unknown_event_runs_everything(self):
        with Scenario(doc()) as docs_only:
            for event in ("schedule", "", "pull_request_target", "Pull_Request", "pull_request "):
                with self.subTest(event=event):
                    self.assert_runs_everything(docs_only.run(event))

    def test_a_pull_request_checkout_that_is_not_a_merge_commit_runs_everything(self):
        self.assert_runs_everything(pr(doc(), merge=False))

    def test_a_single_root_commit_runs_everything_and_does_not_fail(self):
        with Scenario(single_commit=True) as root_only:
            self.assert_runs_everything(root_only.run("push"))
            self.assert_runs_everything(root_only.run("pull_request"))

    def test_the_default_does_not_depend_on_what_changed(self):
        self.assert_runs_everything(run_step("push", src()))


# Classifier stand-ins. Each is installed as scripts/ci_changes.py in place of the real one.
#
# A stand-in that is expected to SKIP a group must read its stdin first, as the real classifier does. The step
# runs `git diff ... | python3 scripts/ci_changes.py` under `set -o pipefail`: a stand-in that exits without
# reading can close the pipe before `git diff` has written its paths, git then dies of SIGPIPE, the pipeline
# fails and the step (correctly) falls back to `true` for everything. That made the `false`-expecting tests
# below fail now and then (seen on PR #671's first run), in the safe direction but for no reason of theirs.
READS_STDIN = "import sys\nsys.stdin.buffer.read()\n"
FOUR_FALSE = READS_STDIN + "print('mac=false')\nprint('kit=false')\nprint('ios=false')\nprint('code=false')\n"
FIVE_FALSE = FOUR_FALSE + "print('pymac=false')\n"
EXITS_NON_ZERO = "import sys\n" + FIVE_FALSE + "sys.exit(1)\n"
CRASHES_AFTER_PRINTING = FIVE_FALSE + "raise RuntimeError('boom')\n"
# A crash before reading models a classifier that dies before it reads anything, so these two do not read stdin
# (CRASHES_BEFORE_PRINTING here, PRINTS_SYNTAX_ERROR below). The stand-ins that are expected to yield `true`
# because of what they PRINT do read it first: if the pipe closed early the step would fall back to `true`
# through SIGPIPE and the test would pass without exercising the `grep -x` exact-line check it is about.
CRASHES_BEFORE_PRINTING = "raise RuntimeError('boom')\n"
PRINTS_GARBAGE = READS_STDIN + "print('hello world')\nprint('\\x00\\xff???')\n"
PRINTS_NOTHING = READS_STDIN + "pass\n"
# The old two-line format: `swift=false` is not a line any group reads.
PRINTS_OLD_FORMAT = READS_STDIN + "print('swift=false')\nprint('code=false')\n"
# The four-line format of the classifier before `pymac` existed: it names no `pymac=` line.
PRINTS_OLD_FOUR_LINE_FORMAT = FOUR_FALSE
PRINTS_ONLY_MAC = READS_STDIN + "print('mac=false')\n"
PRINTS_ONLY_CODE = READS_STDIN + "print('code=false')\n"
PRINTS_ONLY_PYMAC = READS_STDIN + "print('pymac=false')\n"
PRINTS_ALL_FALSE = FIVE_FALSE
PRINTS_ALL_FALSE_NO_TRAILING_NEWLINE = (
    READS_STDIN + "sys.stdout.write('mac=false\\nkit=false\\nios=false\\ncode=false\\npymac=false')\n")
PRINTS_SYNTAX_ERROR = "def broken(:\n"
# Records what it was fed (stderr), prints `false` for a non-empty all-docs list.
ECHOES_ITS_INPUT = (
    "import sys\n"
    "paths = sorted(p.decode() for p in sys.stdin.buffer.read().split(b'\\0') if p)\n"
    "sys.stderr.write('SEEN:' + ','.join(paths) + '\\n')\n"
    "ok = bool(paths) and all(p.startswith('docs/') for p in paths)\n"
    "for name in ('mac', 'kit', 'ios', 'code', 'pymac'):\n"
    "    print('%s=%s' % (name, 'false' if ok else 'true'))\n"
)


class ClassifyStepFailSafeTests(unittest.TestCase):
    """The shell around the classifier fails safe: only an exact `<name>=false` line from a script that
    exited 0 skips a group, so a broken or misbehaving classifier can never skip a job by accident.
    Every case here runs in one docs-only merge repo, where the real classifier would skip both."""

    @classmethod
    def setUpClass(cls):
        cls.scenario = Scenario(doc()).__enter__()

    @classmethod
    def tearDownClass(cls):
        cls.scenario.__exit__(None, None, None)

    def run_with(self, classifier, event="pull_request"):
        return self.scenario.run(event, classifier=classifier)

    def assert_verdicts(self, run, swift_, code, pymac=None):
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(run.verdicts, v(swift_, code, pymac), run.stdout + run.stderr)

    def test_control_the_real_classifier_skips_both_groups_here(self):
        # Without this control the fail-safe cases below would pass for any step that never skips.
        assert_step_ok(self, self.scenario.run(), "false", "false")

    def test_control_a_well_behaved_classifier_printing_all_false_skips_every_group(self):
        self.assert_verdicts(self.run_with(PRINTS_ALL_FALSE), "false", "false")
        self.assert_verdicts(self.run_with(PRINTS_ALL_FALSE_NO_TRAILING_NEWLINE), "false", "false")

    def test_a_non_zero_exit_runs_every_group_even_after_printing_false(self):
        self.assert_verdicts(self.run_with(EXITS_NON_ZERO), "true", "true")

    def test_a_classifier_failure_leaves_all_eight_outputs_true(self):
        for classifier in (EXITS_NON_ZERO, CRASHES_AFTER_PRINTING, CRASHES_BEFORE_PRINTING, PRINTS_SYNTAX_ERROR,
                           PRINTS_GARBAGE, PRINTS_NOTHING, False):
            with self.subTest(classifier=str(classifier)[:40]):
                run = self.run_with(classifier)
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertEqual(run.verdicts, ("true",) * 5)
                self.assertEqual(run.rsmac, "true")
                self.assertEqual(run.output_lines, ALL_TRUE_LINES)

    def test_a_crash_runs_both_groups(self):
        self.assert_verdicts(self.run_with(CRASHES_AFTER_PRINTING), "true", "true")
        self.assert_verdicts(self.run_with(CRASHES_BEFORE_PRINTING), "true", "true")
        self.assert_verdicts(self.run_with(PRINTS_SYNTAX_ERROR), "true", "true")

    def test_a_missing_classifier_runs_both_groups(self):
        self.assert_verdicts(self.run_with(False), "true", "true")

    def test_garbage_output_runs_both_groups(self):
        self.assert_verdicts(self.run_with(PRINTS_GARBAGE), "true", "true")

    def test_no_output_runs_both_groups(self):
        self.assert_verdicts(self.run_with(PRINTS_NOTHING), "true", "true")

    def test_a_classifier_printing_the_old_two_line_format_leaves_every_swift_group_and_pymac_true(self):
        # `swift=false` is not read: mac, kit and ios stay true, and so does pymac, which the old
        # format never names. The `code=false` line still counts.
        self.assert_verdicts(self.run_with(PRINTS_OLD_FORMAT), "true", "false", "true")

    def test_a_classifier_printing_the_old_four_line_format_leaves_pymac_true(self):
        # The four-line output of the classifier before `pymac` existed: every line it prints still
        # counts, and the one it does not print stays `true`, so the macOS job runs.
        self.assert_verdicts(self.run_with(PRINTS_OLD_FOUR_LINE_FORMAT), "false", "false", "true")

    def test_every_output_is_taken_from_its_own_line_alone(self):
        for name in OUTPUT_NAMES:
            printed = READS_STDIN + "print('%s=false')\n" % name
            with self.subTest(only=name):
                run = self.run_with(printed)
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertEqual(
                    run.output_lines,
                    ["%s=%s" % (n, "false" if n == name else "true") for n in OUTPUT_NAMES] + ["deferred=false"])

    def test_a_classifier_that_prints_mac_false_and_then_exits_1_runs_everything(self):
        source = "import sys\nprint('mac=false')\nsys.exit(1)\n"
        self.assert_verdicts(self.run_with(source), "true", "true")

    def test_a_missing_line_leaves_that_output_true(self):
        self.assert_verdicts(self.run_with(PRINTS_ONLY_MAC), ("false", "true", "true"), "true")
        self.assert_verdicts(self.run_with(PRINTS_ONLY_CODE), "true", "false", "true")
        self.assert_verdicts(self.run_with(PRINTS_ONLY_PYMAC), "true", "true", "false")

    def test_only_an_exact_false_line_skips(self):
        for template in [
            "{n}=False",
            "{N}=false",
            " {n}=false",
            "{n}=false ",
            "{n}=false extra",
            "{n} = false",
            "{n}=falsey",
            "{n}: false",
            "{n}=",
            "x{n}=false",
            "{n}=true",
        ]:
            printed = "\n".join(template.format(n=n, N=n.upper()) for n in OUTPUT_NAMES)
            with self.subTest(printed=printed):
                source = READS_STDIN + "sys.stdout.write(%r + '\\n')\n" % printed
                self.assert_verdicts(self.run_with(source), "true", "true")

    def test_a_false_line_amid_other_output_still_counts(self):
        # grep -x matches whole lines wherever they are: the contract is lines, not the whole output.
        source = "print('note: scanning')\n" + FIVE_FALSE + "print('done')\n"
        self.assert_verdicts(self.run_with(source), "false", "false")

    def test_the_shell_does_not_trust_the_classifier_for_pushes_and_dispatches(self):
        for event in ("push", "workflow_dispatch"):
            with self.subTest(event=event):
                self.assert_verdicts(self.run_with(PRINTS_ALL_FALSE, event), "true", "true")
        self.assertEqual(pr(doc(), classifier=PRINTS_ALL_FALSE, merge=False).verdicts, v("true", "true"))
        self.assertEqual(len(v("true", "true")), 5)

    def test_the_classifier_receives_the_diff_on_stdin_as_nul_separated_paths(self):
        run = self.run_with(ECHOES_ITS_INPUT)
        self.assertIn("SEEN:docs/a.md\n", run.stderr)
        self.assert_verdicts(run, "false", "false")

    def test_the_classifier_is_fed_exactly_the_prs_own_paths_and_both_sides_of_a_rename(self):
        # The base moved on with a Mac change after the PR branched; it must not be in the feed.
        ops = doc() + src() + [("mv", "iOS/y.swift", "docs/y.swift")]
        run = pr(ops, classifier=ECHOES_ITS_INPUT, base_moves_on=[("write", "macOS/later.swift", "x\n")])
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn("SEEN:docs/a.md,docs/y.swift,iOS/y.swift,src/lib.rs\n", run.stderr)
        self.assert_verdicts(run, "true", "true")


def bundle_archive(run):
    return (run.outputs.get("bundle"), run.outputs.get("archive"))


class ClassifyStepBundleAndArchiveTests(unittest.TestCase):
    """`bundle` and `archive` through the real step and the real classifier."""

    def assert_pr(self, ops, bundle, archive):
        run = pr(ops)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(bundle_archive(run), (bundle, archive), run.stdout + run.stderr)
        self.assertIn("Distributed app bundle needed: " + bundle, run.stdout)
        self.assertIn("iOS archive check needed: " + archive, run.stdout)

    def test_a_docs_only_pull_request_skips_both(self):
        self.assert_pr(doc(), "false", "false")

    def test_a_mac_view_change_skips_both(self):
        self.assert_pr([("write", "macOS/Nostromo/UI/X.swift", "x\n")], "false", "false")

    def test_a_cargo_lock_change_runs_the_bundle_only(self):
        self.assert_pr([("write", "Cargo.lock", "new\n")], "true", "false")

    def test_an_ios_info_plist_change_runs_the_archive_only(self):
        self.assert_pr([("write", "iOS/Nostromo/Info.plist", "x\n")], "false", "true")

    def test_a_workflow_change_runs_both(self):
        self.assert_pr([("write", ".github/workflows/ci.yml", "x\n")], "true", "true")

    def test_an_older_classifier_without_the_lines_leaves_both_true(self):
        run = pr(doc(), classifier=FIVE_FALSE + "print('rsmac=false')\n")
        self.assertEqual(bundle_archive(run), ("true", "true"))


# ---------------------------------------------------------------------------
# Pushes: classified over `base..HEAD`, `base` from scripts/ci_push_base.py
# ---------------------------------------------------------------------------

def _rev(repo, env, ref):
    return subprocess.run(
        ["git", "rev-parse", ref], cwd=repo, env=env, check=True, capture_output=True, text=True
    ).stdout.strip()


def stub_printing(text, status=0):
    """A stand-in for scripts/ci_push_base.py that writes exactly `text` to stdout and exits `status`."""
    return "import sys\nsys.stdout.write(%r)\nsys.exit(%d)\n" % (text, status)


class PushRepo:
    """`base` -> `A` (a Mac view change) -> `B` (a Rust-only change, HEAD), and `side`: a commit on top
    of `A` that is not an ancestor of HEAD. The stub and the classifier live only in the working tree."""

    def __enter__(self):
        self._tmp = tempfile.TemporaryDirectory()
        tmp = Path(self._tmp.name)
        (tmp / "home").mkdir()
        self.repo = tmp / "repo"
        self.repo.mkdir()
        self.env = _git_env(str(tmp / "home"))
        self.out_file = tmp / "github_output"
        _git(self.repo, self.env, "init", "-q")
        self.base = self._commit("base", [("write", p, t) for p, t in BASE_FILES.items()])
        self.a = self._commit("A", [("write", "macOS/x.swift", "A\n")])
        _git(self.repo, self.env, "checkout", "-q", "-b", "side")
        self.side = self._commit("side", [("write", "docs/side.md", "side\n")])
        _git(self.repo, self.env, "checkout", "-q", "main")
        self.b = self._commit("B", [("write", "src/lib.rs", "B\n")])
        return self

    def __exit__(self, *exc):
        self._tmp.cleanup()

    def _commit(self, message, ops):
        _apply_on_disk(self.repo, self.env, ops)
        _git(self.repo, self.env, "commit", "-q", "-m", message)
        return _rev(self.repo, self.env, "HEAD")

    def run(self, stub, event="push", classifier=None, run_macos="false"):
        scripts = self.repo / "scripts"
        scripts.mkdir(exist_ok=True)
        (scripts / "ci_changes.py").write_text(CLASSIFIER.read_text() if classifier is None else classifier)
        (scripts / "ci_push_base.py").write_text(stub)
        self.out_file.write_text("")
        env = dict(self.env, EVENT_NAME=event, GITHUB_OUTPUT=str(self.out_file), REPO="o/r",
                   GH_TOKEN="x", HEAD_SHA=self.b, BEFORE=self.a, FORCED="false")
        if run_macos is not None:
            env["RUN_MACOS"] = run_macos
        completed = subprocess.run(
            ["bash", "-e", "-c", step_script()], cwd=self.repo, env=env, capture_output=True, text=True,
            timeout=120,
        )
        return Run(completed, self.out_file.read_text())


class ClassifyStepOnPushesTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.repo = PushRepo().__enter__()

    @classmethod
    def tearDownClass(cls):
        cls.repo.__exit__(None, None, None)

    def outputs_for(self, stub, **kwargs):
        run = self.repo.run(stub, **kwargs)
        self.assertEqual(run.returncode, 0, run.stderr)
        return run

    def base_line(self, sha):
        return stub_printing("base=%s\n" % sha)

    def test_a_push_is_classified_from_the_base_so_earlier_commits_stay_in_range(self):
        run = self.outputs_for(self.base_line(self.repo.base))
        self.assertEqual(run.outputs.get("mac"), "true", run.stdout + run.stderr)
        self.assertEqual(run.outputs.get("code"), "true")
        self.assertEqual(run.outputs.get("kit"), "false")
        self.assertIn(self.repo.base, run.stdout)
        self.assertIn("macOS/x.swift", run.stdout)

    def test_a_base_right_before_a_rust_only_commit_skips_the_apple_work(self):
        run = self.outputs_for(self.base_line(self.repo.a))
        want = {"mac": "false", "kit": "false", "ios": "false", "code": "true", "pymac": "false",
                "rsmac": "false", "bundle": "false", "archive": "false", "deferred": "false"}
        self.assertEqual(run.outputs, want, run.stdout + run.stderr)
        self.assertIn("src/lib.rs", run.stdout)
        self.assertNotIn("macOS/x.swift", run.stdout)

    def assert_everything(self, stub, **kwargs):
        run = self.outputs_for(stub, **kwargs)
        self.assertEqual(run.output_lines, ALL_TRUE_LINES, run.stdout + run.stderr)

    def test_anything_but_one_exact_base_line_from_a_clean_exit_runs_everything(self):
        a = self.repo.a
        for label, stub in (
            ("prints nothing", stub_printing("")),
            ("exits 1", stub_printing("", 1)),
            ("exits 1 after a good line", stub_printing("base=%s\n" % a, 1)),
            ("crashes after a good line", "print('base=%s', flush=True)\nraise RuntimeError('x')\n" % a),
            ("is not Python", "def broken(:\n"),
            ("garbage", stub_printing("hello\n")),
            ("two good lines", stub_printing("base=%s\nbase=%s\n" % (a, a))),
            ("a note before the line", stub_printing("note\nbase=%s\n" % a)),
            ("39 hex digits", stub_printing("base=%s\n" % a[:39])),
            ("41 hex digits", stub_printing("base=%s0\n" % a)),
            ("upper case hex", stub_printing("base=%s\n" % a.upper())),
            ("a leading space", stub_printing(" base=%s\n" % a)),
            ("trailing text", stub_printing("base=%s x\n" % a)),
            ("a ref name", stub_printing("base=HEAD~1\n")),
            ("no prefix", stub_printing(a + "\n")),
        ):
            with self.subTest(label):
                self.assert_everything(stub)

    def test_a_base_that_is_not_an_ancestor_of_head_runs_everything(self):
        # `side..HEAD` holds only docs and src paths: a step that trusted it would skip the Mac shards.
        self.assert_everything(self.base_line(self.repo.side))

    def test_a_base_that_is_not_in_the_repository_runs_everything(self):
        self.assert_everything(self.base_line("0123456789" * 4))

    def test_a_classifier_that_crashes_runs_everything(self):
        self.assert_everything(self.base_line(self.repo.a), classifier=CRASHES_AFTER_PRINTING)
        self.assert_everything(self.base_line(self.repo.a), classifier=EXITS_NON_ZERO)

    def test_a_dispatch_or_unknown_event_runs_everything_whatever_the_base_script_says(self):
        for event in ("workflow_dispatch", "schedule", ""):
            with self.subTest(event=event):
                self.assert_everything(self.base_line(self.repo.a), event=event)


PROBE = (
    "import subprocess, sys\n"
    "def run(*a):\n"
    "    return subprocess.run(['git', *a], capture_output=True, text=True).stdout\n"
    "sys.stdin.buffer.read()\n"
    "parents = run('rev-list', '--parents', '-n', '1', 'HEAD').split()[1:]\n"
    "first = run('rev-parse', 'HEAD^1').strip()\n"
    "second = run('rev-parse', '--verify', '--quiet', 'HEAD^2').strip()\n"
    "names = run('diff', '--no-renames', '--name-only', 'HEAD^1', 'HEAD').split()\n"
    "sys.stderr.write('PROBE parents=%d first_is_parent=%s second_is_parent=%s names=%s\\n' % (\n"
    "    len(parents), first == parents[0], second == parents[1], ','.join(sorted(names))))\n"
    "print('mac=true')\nprint('kit=true')\nprint('ios=true')\nprint('code=true')\nprint('pymac=true')\n"
)


class RealGitMergeTests(unittest.TestCase):
    """The same scenarios with the history built by `git merge --no-ff`, as GitHub builds the
    `pull_request` checkout. The rest of this file builds an identical graph with one `git
    fast-import` to stay fast; these prove the two agree."""

    def run_real(self, ops, **kwargs):
        run = pr(ops, real_merge=True, **kwargs)
        self.assertEqual(run.returncode, 0, run.stderr)
        return run.verdicts

    def test_docs_only(self):
        self.assertEqual(self.run_real(doc()), v("false", "false"))

    def test_rust_only(self):
        self.assertEqual(self.run_real(src() + [("write", "tests/x.rs", "changed\n")]), v("false", "true", "false"))

    def test_a_rename_out_of_macos_into_docs(self):
        self.assertEqual(self.run_real([("mv", "macOS/x.swift", "docs/x.swift")]), v(("true", "false", "false"), "true"))

    def test_the_base_moving_on_does_not_leak_into_the_diff(self):
        verdicts = self.run_real(doc(), base_moves_on=[("write", "macOS/other.swift", "x\n")])
        self.assertEqual(verdicts, v("false", "false"))

    def test_push_and_dispatch_run_everything(self):
        with Scenario(doc(), real_merge=True) as docs_only:
            for event in ("push", "workflow_dispatch"):
                with self.subTest(event=event):
                    self.assertEqual(docs_only.run(event).verdicts, v("true", "true"))

    def test_the_fast_history_has_the_same_graph_and_diff_as_a_real_merge(self):
        ops = doc() + src() + [("mv", "macOS/x.swift", "docs/x.swift")]
        probes = []
        for real in (False, True):
            run = pr(ops, classifier=PROBE, real_merge=real, base_moves_on=[("write", "iOS/moved.swift", "x\n")])
            self.assertEqual(run.returncode, 0, run.stderr)
            probe = [line for line in run.stderr.splitlines() if line.startswith("PROBE")]
            self.assertEqual(len(probe), 1, run.stderr)
            probes.append(probe[0])
        self.assertEqual(probes[0], probes[1])
        self.assertIn("parents=2 first_is_parent=True second_is_parent=True", probes[0])
        self.assertIn("names=docs/a.md,docs/x.swift,macOS/x.swift,src/lib.rs", probes[0])


# ---------------------------------------------------------------------------
# Pull requests take no macOS runner unless labelled `run-macos`
# ---------------------------------------------------------------------------

# Changes that need macOS work today.
MACOS_CHANGES = (
    ("macOS source", swift()),
    ("iOS source", [("write", "iOS/y.swift", "changed\n")]),
    ("Shared source", [("write", "Shared/k.swift", "changed\n")]),
    ("platform .rs file", platform_rs()),
    ("Cargo.lock", [("write", "Cargo.lock", "new\n")]),
    ("ci.yml", [("write", ".github/workflows/ci.yml", "x\n")]),
)
NOT_OPTED_IN = ("false", "", "True", "TRUE", "1", " true", "true ", None)


class ClassifyStepMacosDeferralTests(unittest.TestCase):
    def assert_deferred(self, run, code, deferred="true"):
        """Every macOS output is `false`, `code` is `code` and `deferred` is the ninth, last line."""
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(
            {n: run.outputs.get(n) for n in MACOS_OUTPUTS}, {n: "false" for n in MACOS_OUTPUTS},
            run.stdout + run.stderr)
        self.assertEqual(run.outputs.get("code"), code, run.stdout + run.stderr)
        self.assertEqual(
            [l.split("=", 1)[0] for l in run.output_lines], list(OUTPUT_NAMES) + ["deferred"], run.output_lines)
        self.assertEqual(run.outputs.get("deferred"), deferred, run.stdout + run.stderr)

    def test_pmm1_an_unlabelled_pull_request_defers_every_macos_output_and_keeps_code(self):
        for name, ops in MACOS_CHANGES:
            with self.subTest(change=name), Scenario(ops) as s:
                today = s.run(run_macos="true")
                self.assertIn("true", [today.outputs[n] for n in MACOS_OUTPUTS], "control: macOS work today")
                self.assert_deferred(s.run(run_macos="false"), today.outputs["code"])

    def test_pmm1_the_log_reports_what_the_jobs_will_actually_do(self):
        run = pr(swift(), run_macos="false")
        self.assertIn("Mac shards needed: false", run.stdout)
        self.assertNotIn("Mac shards needed: true", run.stdout)

    def test_pmm2_an_unlabelled_docs_only_pull_request_defers_nothing(self):
        self.assert_deferred(pr(doc(), run_macos="false"), "false", deferred="false")

    def test_pmm2_an_unlabelled_pull_request_with_no_macos_work_defers_nothing(self):
        self.assert_deferred(pr(plain_rs(), run_macos="false"), "true", deferred="false")

    def test_pmm2_a_crashing_or_missing_classifier_still_takes_no_macos_runner_and_runs_code(self):
        with Scenario(doc()) as s:
            for name, classifier in (("crashes", CRASHES_AFTER_PRINTING), ("exits 1", EXITS_NON_ZERO),
                                     ("is missing", False)):
                with self.subTest(classifier=name):
                    self.assert_deferred(s.run(classifier=classifier, run_macos="false"), "true")

    def test_an_unlabelled_pull_request_that_is_not_a_merge_checkout_defers_too(self):
        self.assert_deferred(pr(doc(), merge=False, run_macos="false"), "true")

    def test_pmm3_the_label_gives_the_outputs_of_today(self):
        expected = {
            "macOS source": ("true", "false", "false", "true"),
            "iOS source": ("false", "false", "true", "true"),
            "Shared source": ("true", "true", "true", "true"),
            "ci.yml": ("true", "true", "true", "true"),
        }
        for name, ops in MACOS_CHANGES:
            with self.subTest(change=name):
                run = pr(ops, run_macos="true")
                self.assertEqual(run.outputs.get("deferred"), "false", run.stdout + run.stderr)
                self.assertIn("true", [run.outputs[n] for n in MACOS_OUTPUTS], run.output_lines)
                if name in expected:
                    self.assertEqual(run.verdicts[:4], expected[name], run.stdout + run.stderr)

    def test_pmm3_only_the_exact_string_true_opts_in(self):
        with Scenario(swift()) as s:
            for value in NOT_OPTED_IN:
                with self.subTest(run_macos=value):
                    self.assert_deferred(s.run(run_macos=value), "true")

    def test_pmm4_a_push_ignores_run_macos(self):
        with PushRepo() as repo:
            for label, stub in (("classified", stub_printing("base=%s\n" % repo.base)),
                                ("unclassified", stub_printing(""))):
                today = repo.run(stub, run_macos="true")
                self.assertEqual(today.outputs.get("mac"), "true", today.stdout + today.stderr)
                for value in ("false", "", "True", None):
                    with self.subTest(label, run_macos=value):
                        run = repo.run(stub, run_macos=value)
                        self.assertEqual(run.returncode, 0, run.stderr)
                        self.assertEqual(run.output_lines, today.output_lines)
                        self.assertEqual(run.outputs.get("deferred"), "false")

    def test_pmm4_a_dispatch_ignores_run_macos(self):
        with Scenario(doc()) as s:
            for value in ("true", "false", "", None):
                with self.subTest(run_macos=value):
                    run = s.run("workflow_dispatch", run_macos=value)
                    self.assertEqual(run.returncode, 0, run.stderr)
                    self.assertEqual(run.output_lines, ALL_TRUE_LINES, run.stdout + run.stderr)


class ClassifyStepScriptShapeTests(unittest.TestCase):
    """Cheap guards that the extraction found the right step, so the behavioural tests are not vacuous."""

    def test_the_extracted_script_is_the_classify_step_and_calls_the_classifier(self):
        script = step_script()
        self.assertIn("scripts/ci_changes.py", script)
        self.assertIn("HEAD^2", script)
        self.assertIn("--no-renames", script)
        for name in OUTPUT_NAMES:
            self.assertIn('echo "%s=$%s" >> "$GITHUB_OUTPUT"' % (name, name), script)
            self.assertIn("grep -qx '%s=false'" % name, script)
        self.assertNotIn("swift=", script)

    def test_the_step_takes_its_inputs_through_env_only(self):
        step = hg._step(hg._job(CI_YML.read_text(), "changes"), "Classify changed paths")
        for name, want in (
            ("EVENT_NAME", "${{ github.event_name }}"),
            ("REPO", "${{ github.repository }}"),
            ("GH_TOKEN", "${{ github.token }}"),
            ("HEAD_SHA", "${{ github.sha }}"),
            ("BEFORE", "${{ github.event.before }}"),
            ("FORCED", "${{ github.event.forced }}"),
        ):
            with self.subTest(name=name):
                self.assertIn("\n          %s: %s\n" % (name, want), step)
        self.assertNotIn("${{", step_script())

    def test_the_step_logs_the_bundle_and_archive_verdicts(self):
        script = step_script()
        self.assertIn('echo "Distributed app bundle needed: $bundle"', script)
        self.assertIn('echo "iOS archive check needed: $archive"', script)

    def test_the_step_defaults_every_output_to_true_before_any_decision(self):
        script = step_script()
        for name in OUTPUT_NAMES:
            self.assertLess(script.index("%s=true" % name), script.index("scripts/ci_changes.py"))

    def test_a_mutated_step_that_always_skips_is_caught_by_the_behavioural_tests(self):
        # Proves the harness can fail: a step that forgot the pull_request / merge guard and always
        # trusts the classifier would skip on a push.
        script = step_script()
        broken = script.replace('[ "$EVENT_NAME" = pull_request ] && ', "")
        self.assertNotEqual(broken, script)
        run = run_step("push", doc(), script=broken)
        self.assertEqual(run.verdicts, v("false", "false"), "the mutation should have skipped on a push")


if __name__ == "__main__":
    unittest.main()
