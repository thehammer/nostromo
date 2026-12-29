"""Which commit a push to `main` is classified against (`scripts/ci_push_base.py`).

The base is the head of the closest green `main` run (push or scheduled full) that is an ancestor of
the pushed commit; every doubt gives no base (the workflow then runs everything). `main()` runs
against real git: a bare `origin` over `file://` and clones of it (depth 2, as the `changes` job's
checkout, or complete, as an operator's), with an isolated git configuration and a fake API.

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_ci_push_base.py' -v
"""

import contextlib
import io
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import test_ci_main_runs as mrt
from test_ci_main_runs import REPO, SCRIPTS, RunsApi, full, run

SCRIPT = Path(SCRIPTS) / "ci_push_base.py"
ABSENT = "1234567890123456789012345678901234567890"
ZERO = "0" * 40


def git_env(home):
    return {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": home,
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_CONFIG_SYSTEM": os.devnull,
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_TERMINAL_PROMPT": "0",
        "PYTHONDONTWRITEBYTECODE": "1",
    }


def git(cwd, env, *args, stdin=None):
    return subprocess.run(
        ["git", *args], cwd=cwd, env=env, check=True, capture_output=True, input=stdin
    ).stdout.decode().strip()


class Origin:
    """A bare origin: `main` is c1..cN, `side` branches from c2 with one commit."""

    def __init__(self, length):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        (self.tmp / "home").mkdir()
        self.env = git_env(str(self.tmp / "home"))
        self.path = self.tmp / "origin.git"
        git(self.tmp, self.env, "init", "-q", "--bare", str(self.path))
        git(self.path, self.env, "symbolic-ref", "HEAD", "refs/heads/main")
        git(self.path, self.env, "config", "uploadpack.allowFilter", "true")
        git(self.path, self.env, "config", "uploadpack.allowAnySHA1InWant", "true")
        stream = []

        def commit(ref, mark, parent):
            who = "redd <redd@example.invalid> %d +0000" % (1_700_000_000 + mark * 60)
            msg = "c%d" % mark
            stream.append("commit %s\nmark :%d\nauthor %s\ncommitter %s\ndata %d\n%s\n" % (
                ref, mark, who, who, len(msg), msg))
            if parent:
                stream.append("from :%d\n" % parent)
            stream.append("M 100644 inline f%d.txt\ndata 2\nx\n\n" % mark)

        for n in range(1, length + 1):
            commit("refs/heads/main", n, n - 1)
        commit("refs/heads/side", length + 1, 2)
        git(self.path, self.env, "fast-import", "--quiet", stdin="".join(stream).encode())
        newest_first = git(self.path, self.env, "rev-list", "main").split()
        self.main = list(reversed(newest_first))
        self.head = self.main[-1]
        self.side = git(self.path, self.env, "rev-parse", "side")
        self._clones = 0

    def c(self, n):
        return self.main[n - 1]

    def clone(self, depth=None):
        self._clones += 1
        dest = self.tmp / ("clone%d" % self._clones)
        extra = [] if depth is None else ["--depth", str(depth)]
        git(self.tmp, self.env, "clone", "-q", *extra, "file://%s" % self.path, str(dest))
        return dest

    def cleanup(self):
        self._tmp.cleanup()


class GitCase(unittest.TestCase):
    LENGTH = 8

    @classmethod
    def setUpClass(cls):
        cls.origin = Origin(cls.LENGTH)

    @classmethod
    def tearDownClass(cls):
        cls.origin.cleanup()

    def push_env(self, **over):
        env = dict(self.origin.env)
        env.update(REPO=REPO, GH_TOKEN="tok", HEAD_SHA=self.origin.head,
                   BEFORE=self.origin.c(self.LENGTH - 1), FORCED="false")
        env.update(over)
        return {k: v for k, v in env.items() if v is not None}

    def call(self, runs=(), *, clone=None, argv=(), env=None, api=None):
        clone = clone or self.origin.clone(depth=2)
        env = env if env is not None else self.push_env()
        api = api if api is not None else RunsApi(runs)
        out, err = io.StringIO(), io.StringIO()
        mod = mrt.load("ci_push_base")
        with mock.patch.dict(os.environ, self.origin.env, clear=True), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = mod.main(list(argv), env=env, api=api, cwd=str(clone))
        return code, out.getvalue(), err.getvalue(), api

    def assert_base(self, runs, expected, **kw):
        code, out, err, _ = self.call(runs, **kw)
        self.assertEqual((code, out), (0, "base=%s\n" % expected), err)

    def assert_no_base(self, runs, **kw):
        code, out, err, api = self.call(runs, **kw)
        self.assertEqual((code, out), (0, ""), err)
        return api

    def shallow(self, clone):
        return git(clone, self.origin.env, "rev-parse", "--is-shallow-repository")


class ChoiceTests(GitCase):
    def test_a_green_push_run_gives_its_head_as_the_base(self):
        self.assert_base([run(1, head_sha=self.origin.c(7))], self.origin.c(7))

    def test_a_base_deeper_than_the_depth_2_checkout_is_found_after_fetching(self):
        clone = self.origin.clone(depth=2)
        self.assertEqual(git(clone, self.origin.env, "rev-list", "--count", "HEAD"), "2")
        self.assert_base([run(1, head_sha=self.origin.c(1))], self.origin.c(1), clone=clone)

    def test_the_closer_of_the_green_push_and_full_runs_wins_whichever_kind_or_age_it_is(self):
        o = self.origin
        with self.subTest("full run closer, though older"):
            self.assert_base([full(1, head_sha=o.c(6)), run(2, head_sha=o.c(3))], o.c(6))
        with self.subTest("push run closer"):
            self.assert_base([full(2, head_sha=o.c(3)), run(1, head_sha=o.c(6))], o.c(6))

    def test_runs_that_are_not_green_main_runs_are_never_the_base(self):
        o = self.origin
        self.assert_base(
            [
                run(1, head_sha=o.c(3)),
                run(2, head_sha=o.c(5), conclusion="failure"),
                run(3, head_sha=o.c(6), conclusion="cancelled"),
                full(4, head_sha=o.c(7), actor="thehammer"),
                run(5, head_sha=o.c(7), status="in_progress"),
            ],
            o.c(3),
        )

    def test_a_green_run_on_another_history_is_skipped_for_an_ancestor(self):
        o = self.origin
        self.assert_base([run(2, head_sha=o.side), full(1, head_sha=o.c(4))], o.c(4))

    def test_ancestry_is_judged_against_the_pushed_commit_not_the_checkout(self):
        o = self.origin
        self.assert_base(
            [run(2, head_sha=o.c(7)), full(1, head_sha=o.c(3))], o.c(3),
            clone=o.clone(), env=self.push_env(HEAD_SHA=o.c(5), BEFORE=o.c(4)),
        )

    def test_stdout_is_exactly_one_line_at_the_process_level(self):
        o = self.origin
        clone = o.clone(depth=2)
        program = (
            "import sys; sys.path.insert(0, %r)\n"
            "import ci_push_base\n"
            "def api(method, path, body=None):\n"
            "    return {'workflow_runs': %r if 'event=push' in path else []}\n"
            "sys.exit(ci_push_base.main([], api=api, cwd=%r))\n"
        ) % (SCRIPTS, [run(1, head_sha=o.c(2))], str(clone))
        done = subprocess.run([sys.executable, "-I", "-c", program], env=self.push_env(),
                              capture_output=True, text=True, timeout=60)
        self.assertEqual((done.returncode, done.stdout), (0, "base=%s\n" % o.c(2)), done.stderr)


class NoBaseTests(GitCase):
    def test_no_green_run_gives_no_base(self):
        self.assert_no_base([])
        self.assert_no_base([run(1, head_sha=self.origin.c(5), conclusion="failure")])

    def test_a_non_ancestor_gives_no_base_whether_or_not_it_is_present_locally(self):
        with self.subTest("present but on another branch"):
            self.assert_no_base([run(1, head_sha=self.origin.side)], clone=self.origin.clone())
        with self.subTest("not in the shallow checkout"):
            self.assert_no_base([run(1, head_sha=self.origin.side)])
        with self.subTest("rewritten away by a force push"):
            self.assert_no_base([run(1, head_sha=ABSENT)])

    def test_a_forced_or_unreadable_push_gives_no_base_and_asks_the_api_nothing(self):
        o = self.origin
        rows = [
            ("forced", {"FORCED": "true"}),
            ("forced empty", {"FORCED": ""}),
            ("forced missing", {"FORCED": None}),
            ("forced other spelling", {"FORCED": "False"}),
            ("zero before", {"BEFORE": ZERO}),
            ("empty before", {"BEFORE": ""}),
            ("missing before", {"BEFORE": None}),
            ("short before", {"BEFORE": "a" * 39}),
            ("non-hex before", {"BEFORE": "g" * 40}),
            ("long before", {"BEFORE": "a" * 41}),
            ("two-line before", {"BEFORE": "a" * 40 + "\nx"}),
            ("empty head", {"HEAD_SHA": ""}),
            ("missing head", {"HEAD_SHA": None}),
            ("head is a ref name", {"HEAD_SHA": "main"}),
            ("head is an option", {"HEAD_SHA": "--upload-pack=x"}),
        ]
        clone = o.clone(depth=2)
        for name, over in rows:
            with self.subTest(name):
                api = self.assert_no_base(
                    [run(1, head_sha=o.c(7))], clone=clone, env=self.push_env(**over))
                self.assertEqual(api.calls, [])

    def test_an_api_error_exits_1_with_nothing_on_stdout(self):
        def broken(method, path, body=None):
            raise OSError("boom")

        def broken_on_dispatches(method, path, body=None):
            if "workflow_dispatch" in path:
                raise OSError("boom")
            return {"workflow_runs": [run(1, head_sha=self.origin.c(7))]}

        for name, api in (("every call", broken), ("the second kind only", broken_on_dispatches)):
            with self.subTest(name):
                code, out, err, _ = self.call(api=api)
                self.assertEqual((code, out), (1, ""), err)
                self.assertTrue(err.strip())

    def test_an_unexpected_api_shape_exits_1_with_nothing_on_stdout(self):
        code, out, _, _ = self.call(api=lambda method, path, body=None: {"message": "rate limited"})
        self.assertEqual((code, out), (1, ""))

    def test_a_failing_git_fetch_never_prints_a_base(self):
        clone = self.origin.clone(depth=2)
        git(clone, self.origin.env, "remote", "set-url", "origin", "file:///nonexistent/origin.git")
        code, out, _, _ = self.call([run(1, head_sha=self.origin.c(7))], clone=clone)
        self.assertIn(code, (0, 1))
        self.assertEqual(out, "")

    def test_the_command_line_falls_back_under_isolated_python_from_any_directory(self):
        done = subprocess.run(
            [sys.executable, "-I", str(SCRIPT)], cwd=self.origin.tmp, env=self.push_env(FORCED="true"),
            capture_output=True, text=True, timeout=60)
        self.assertEqual((done.returncode, done.stdout), (0, ""), done.stderr)


class DeepHistoryTests(GitCase):
    """A history longer than the fetch depth of 300."""

    LENGTH = 320

    def test_a_green_commit_beyond_the_fetched_history_gives_no_base(self):
        self.assert_no_base([run(1, head_sha=self.origin.c(5))])

    def test_a_green_commit_within_the_fetched_history_is_found(self):
        self.assert_base([run(1, head_sha=self.origin.c(60))], self.origin.c(60))

    def test_a_complete_clone_is_never_made_shallow(self):
        o = self.origin
        runs = [run(1, head_sha=o.c(5))]
        dry_env = dict(o.env, REPO=REPO, GH_TOKEN="tok")
        for name, argv, env in (("push", [], None), ("dry run", ["--dry-run", "--head", o.head], dry_env)):
            with self.subTest(name):
                clone = o.clone()
                self.assertEqual(self.shallow(clone), "false")
                code, out, err, _ = self.call(runs, clone=clone, argv=argv, env=env)
                self.assertEqual(code, 0, err)
                self.assertEqual(self.shallow(clone), "false")
                self.assertFalse((clone / ".git" / "shallow").exists())
                # The complete history is still usable: the deep commit is found.
                self.assertIn(o.c(5)[:7], out)


class DryRunTests(GitCase):
    def dry(self, runs, **extra):
        env = dict(self.origin.env, REPO=REPO, GH_TOKEN="tok", **extra)
        return self.call(runs, argv=["--dry-run", "--head", self.origin.head], env=env)

    def test_a_dry_run_names_the_candidates_and_the_choice_and_writes_nothing(self):
        o = self.origin
        code, out, err, api = self.dry([run(1, head_sha=o.c(3)), full(2, head_sha=o.c(6))])
        self.assertEqual(code, 0, err)
        self.assertIn(o.c(3)[:7], out)
        self.assertIn(o.c(6)[:7], out)
        self.assertEqual(api.writes(), [])

    def test_a_dry_run_ignores_the_push_inputs(self):
        o = self.origin
        code, out, err, api = self.dry(
            [run(1, head_sha=o.c(3))], HEAD_SHA="nonsense", BEFORE=ZERO, FORCED="true")
        self.assertEqual(code, 0, err)
        self.assertIn(o.c(3)[:7], out)
        self.assertTrue(api.calls)

    def test_a_dry_run_with_no_green_run_says_something_and_exits_0(self):
        code, out, err, _ = self.dry([])
        self.assertEqual(code, 0, err)
        self.assertTrue((out + err).strip())


if __name__ == "__main__":
    unittest.main()
