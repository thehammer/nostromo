"""The in-VM job-started hook (`trust.py hook`): which jobs a self-hosted pool VM may run.

Accepts only the CI workflow of the expected repository, triggered by `push` to main,
`workflow_dispatch`, or a `pull_request` from a branch of the same repository that Dependabot did
not author or trigger. Everything else, and anything missing or unreadable, is refused (fail
closed) with exactly one line on stderr.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr

import selfhosted_fakes as fk
from selfhosted_fakes import trust

EXPECTED = "acme/widgets"
WORKFLOW = "acme/widgets/.github/workflows/ci.yml@refs/heads/main"
TRUST_PY = os.path.join(fk.SELFHOSTED_DIR, "trust.py")


def fixture(name):
    with open(os.path.join(fk.FIXTURES, name + ".json"), "r", encoding="utf-8") as f:
        return f.read()


def env(event_name, ref, repo=EXPECTED, workflow=WORKFLOW, actor="alice"):
    return {"GITHUB_EVENT_NAME": event_name, "GITHUB_REF": ref, "GITHUB_REPOSITORY": repo,
            "GITHUB_WORKFLOW_REF": workflow, "GITHUB_ACTOR": actor}


PR_ENV = env("pull_request", "refs/pull/12/merge")
PUSH_MAIN_ENV = env("push", "refs/heads/main")

# name -> (event fixture, environment)
ACCEPTED = {
    "a pull request from a branch of the same repository": ("pr_same_repo", PR_ENV),
    "a push to main": ("push_main", PUSH_MAIN_ENV),
    "a manual dispatch": ("workflow_dispatch", env("workflow_dispatch", "refs/heads/main")),
    "a dispatch from a feature branch": ("workflow_dispatch", env("workflow_dispatch", "refs/heads/feature/x")),
}

REFUSED = {
    "a pull request from a fork": ("pr_fork", env("pull_request", "refs/pull/12/merge", actor="mallory")),
    "a pull request whose fork was deleted": ("pr_fork_deleted_head_repo", PR_ENV),
    "a pull request authored by Dependabot": ("pr_dependabot_author", PR_ENV),
    "a pull request event sent by Dependabot": ("pr_dependabot_sender", PR_ENV),
    "a pull request triggered by the Dependabot actor": (
        "pr_same_repo", env("pull_request", "refs/pull/12/merge", actor="dependabot[bot]")),
    "a push to main by the Dependabot actor": (
        "push_main", env("push", "refs/heads/main", actor="dependabot[bot]")),
    "a push to another branch": ("push_branch", env("push", "refs/heads/feature/x")),
    "a push whose event ref disagrees with GITHUB_REF": ("push_branch", PUSH_MAIN_ENV),
    "another repository in GITHUB_REPOSITORY": (
        "pr_same_repo", env("pull_request", "refs/pull/12/merge", repo="evil/widgets",
                            workflow="evil/widgets/.github/workflows/ci.yml@refs/heads/main")),
    "another repository in the event payload": ("push_main_other_repo", PUSH_MAIN_ENV),
    "another workflow file": ("push_main", env(
        "push", "refs/heads/main", workflow="acme/widgets/.github/workflows/deep-fuzz.yml@refs/heads/main")),
    "a workflow file that only starts like ci.yml": ("push_main", env(
        "push", "refs/heads/main", workflow="acme/widgets/.github/workflows/ci.yml.bak@refs/heads/main")),
    "ci.yml of another repository": ("push_main", env(
        "push", "refs/heads/main", workflow="evil/widgets/.github/workflows/ci.yml@refs/heads/main")),
    "no workflow ref": ("push_main", {k: v for k, v in PUSH_MAIN_ENV.items() if k != "GITHUB_WORKFLOW_REF"}),
    "pull_request_target": ("pull_request_target", env("pull_request_target", "refs/heads/main")),
    "issue_comment": ("issue_comment", env("issue_comment", "refs/heads/main")),
    "an unknown event": ("push_main", env("schedule", "refs/heads/main")),
    "merge_group": ("push_main", env("merge_group", "refs/heads/gh-readonly-queue/main/pr-1")),
    "no event name": ("push_main", {k: v for k, v in PUSH_MAIN_ENV.items() if k != "GITHUB_EVENT_NAME"}),
}

BROKEN_EVENT_FILES = {
    "a missing event file": None,
    "corrupt JSON": "{not json",
    "an empty file": "",
    "a JSON array": "[]",
    "a JSON string": '"push"',
    "JSON null": "null",
}


def run_hook(env_, event_text, expected=EXPECTED):
    err = io.StringIO()
    with redirect_stderr(err):
        code = trust.hook_main(env_, event_text, expected)
    return code, err.getvalue()


class HookDecisionTests(unittest.TestCase):
    def assert_one_line(self, text):
        self.assertEqual(len(text.splitlines()), 1, "expected exactly one stderr line, got %r" % text)
        self.assertTrue(text.endswith("\n"))

    def test_trusted_jobs_are_accepted(self):
        for name, (event, env_) in ACCEPTED.items():
            with self.subTest(job=name):
                code, err = run_hook(env_, fixture(event))
                self.assertEqual(code, 0, err)
                self.assertLessEqual(len(err.splitlines()), 1)

    def test_untrusted_jobs_are_refused_with_one_stderr_line(self):
        for name, (event, env_) in REFUSED.items():
            with self.subTest(job=name):
                code, err = run_hook(env_, fixture(event))
                self.assertEqual(code, 1, "accepted %s" % name)
                self.assert_one_line(err)

    def test_a_missing_or_unreadable_event_file_fails_closed(self):
        for name, text in BROKEN_EVENT_FILES.items():
            for label, env_ in (("pull_request", PR_ENV), ("push to main", PUSH_MAIN_ENV)):
                with self.subTest(event_file=name, event=label):
                    code, err = run_hook(env_, text)
                    self.assertEqual(code, 1)
                    self.assert_one_line(err)

    def test_an_empty_or_malformed_expected_repository_refuses_everything(self):
        for expected in ("", "   ", "nonsense", "a/b/c", None):
            for name, (event, env_) in ACCEPTED.items():
                with self.subTest(expected=expected, job=name):
                    code, err = run_hook(env_, fixture(event), expected)
                    self.assertEqual(code, 1)
                    self.assert_one_line(err)

    def test_an_empty_environment_refuses(self):
        code, err = run_hook({}, fixture("push_main"))
        self.assertEqual(code, 1)
        self.assert_one_line(err)

    def test_the_refusal_names_a_reason(self):
        _code, err = run_hook(env("pull_request", "refs/pull/12/merge", actor="mallory"), fixture("pr_fork"))
        self.assertIn("fork", err.lower())


class HookCommandLineTests(unittest.TestCase):
    """`python3 trust.py hook --expected-repo R`, as the job-started script runs it."""

    def setUp(self):
        self.dir = tempfile.mkdtemp(prefix="selfhosted-hook-")
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)

    def hook(self, env_=None, event_text=None, expected=EXPECTED, event_path=None, args=None):
        child_env = {"PATH": os.environ.get("PATH", ""), "HOME": self.dir}
        child_env.update(env_ or {})
        if event_text is not None:
            event_path = os.path.join(self.dir, "event.json")
            with open(event_path, "w", encoding="utf-8") as f:
                f.write(event_text)
        if event_path is not None:
            child_env["GITHUB_EVENT_PATH"] = event_path
        argv = [sys.executable, "-I", TRUST_PY] + (args if args is not None else ["hook", "--expected-repo", expected])
        p = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, text=True, env=child_env,
                           timeout=60)
        return p.returncode, p.stderr, p.stdout

    CLI_ACCEPTED = ("a pull request from a branch of the same repository", "a push to main", "a manual dispatch")
    CLI_REFUSED = ("a pull request from a fork", "a pull request authored by Dependabot",
                   "a push to another branch", "another workflow file", "pull_request_target",
                   "another repository in the event payload")

    def test_accepts_and_refuses_like_the_function(self):
        for name in self.CLI_ACCEPTED + self.CLI_REFUSED:
            event, env_ = (ACCEPTED.get(name) or REFUSED[name])
            with self.subTest(job=name):
                code, err, _out = self.hook(env_, fixture(event))
                expected = 0 if name in self.CLI_ACCEPTED else 1
                self.assertEqual(code, expected, err)
                if expected == 1:
                    self.assertEqual(len(err.splitlines()), 1, err)

    def test_no_event_path_variable_is_refused(self):
        code, err, _out = self.hook(PR_ENV)
        self.assertEqual(code, 1)
        self.assertEqual(len(err.splitlines()), 1, err)

    def test_a_nonexistent_event_file_is_refused(self):
        code, err, _out = self.hook(PR_ENV, event_path=os.path.join(self.dir, "nope.json"))
        self.assertEqual(code, 1)
        self.assertEqual(len(err.splitlines()), 1, err)

    def test_corrupt_and_non_object_event_files_are_refused(self):
        for name, text in BROKEN_EVENT_FILES.items():
            if text is None:
                continue
            with self.subTest(event_file=name):
                code, err, _out = self.hook(PR_ENV, text)
                self.assertEqual(code, 1)
                self.assertEqual(len(err.splitlines()), 1, err)

    def test_an_empty_expected_repo_is_refused(self):
        code, err, _out = self.hook(PR_ENV, fixture("pr_same_repo"), expected="")
        self.assertEqual(code, 1)
        self.assertEqual(len(err.splitlines()), 1, err)

    def test_a_missing_expected_repo_argument_or_subcommand_never_accepts(self):
        for args in (["hook"], [], ["check"]):
            with self.subTest(args=args):
                code, _err, _out = self.hook(PR_ENV, fixture("pr_same_repo"), args=args)
                self.assertNotEqual(code, 0)

    def test_the_cli_refuses_a_repository_other_than_the_expected_one(self):
        code, err, _out = self.hook(env("pull_request", "refs/pull/12/merge", repo="evil/widgets"),
                                    fixture("pr_same_repo"))
        self.assertEqual(code, 1, err)


class FixtureSanityTests(unittest.TestCase):
    def test_every_fixture_is_a_json_object(self):
        names = [n for n in os.listdir(fk.FIXTURES) if n.endswith(".json")]
        self.assertTrue(names)
        for name in names:
            with self.subTest(fixture=name):
                with open(os.path.join(fk.FIXTURES, name), "r", encoding="utf-8") as f:
                    self.assertIsInstance(json.load(f), dict)


if __name__ == "__main__":
    unittest.main()
