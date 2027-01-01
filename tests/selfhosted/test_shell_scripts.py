"""The shell scripts that run inside the self-hosted pool's VM image (scripts/selfhosted/vm/).

Static rules every script follows (strict mode, never `set -x` because the JIT config passes
through them), shellcheck, and the job-started hook: on a refused job it must never hand control
back to the runner (a fork's `if: always()` steps would run), so it powers the VM off, kills the
job's worker and blocks. The hook is also run for real under bash with its absolute paths
redirected into a temp directory and `sudo`, `sleep` and `kill` replaced by recorders.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import glob
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest

import selfhosted_fakes as fk

STRICT_MODES = ("set -eu", "set -euo pipefail")
REQUIRED = ("provision.sh", "verify-image.sh", "runner-agent.sh")


def shell_files():
    files = set(glob.glob(os.path.join(fk.VM_DIR, "*.sh")))
    files.update(p for p in glob.glob(os.path.join(fk.VM_DIR, "job-started*")) if os.path.isfile(p))
    return sorted(files)


def hook_file():
    found = [p for p in shell_files() if os.path.basename(p).startswith("job-started")]
    return found[0] if found else None


def read(path):
    with open(path, "r", encoding="utf-8") as f:
        return f.read()


def logical_lines(text):
    """Non-comment, non-blank lines with backslash continuations joined."""
    out, pending = [], ""
    for raw in text.splitlines():
        stripped = raw.strip()
        if not pending and (not stripped or stripped.startswith("#")):
            continue
        if stripped.endswith("\\"):
            pending += stripped[:-1].strip() + " "
            continue
        out.append((pending + stripped).strip())
        pending = ""
    return out


class VmScriptRuleTests(unittest.TestCase):
    def test_the_expected_scripts_exist(self):
        names = [os.path.basename(p) for p in shell_files()]
        for expected in REQUIRED:
            self.assertIn(expected, names)
        self.assertIsNotNone(hook_file(), "no job-started hook in scripts/selfhosted/vm")

    def test_every_script_has_a_shebang_and_starts_in_strict_mode(self):
        for path in shell_files():
            with self.subTest(script=os.path.basename(path)):
                text = read(path)
                self.assertTrue(text.startswith("#!"), "no shebang")
                lines = logical_lines(text)
                self.assertTrue(lines)
                self.assertIn(lines[0], STRICT_MODES, "first command must be `set -eu` or `set -euo pipefail`")

    def test_no_script_ever_traces_its_commands(self):
        for path in shell_files():
            with self.subTest(script=os.path.basename(path)):
                text = read(path)
                self.assertIsNone(re.search(r"^#!.*\s-[A-Za-z]*x", text.splitlines()[0]), "traces via the shebang")
                for line in logical_lines(text):
                    self.assertIsNone(re.search(r"\bset\s+-[A-Za-z]*x", line), line)
                    self.assertIsNone(re.search(r"xtrace", line), line)
                    self.assertIsNone(re.search(r"\b(ba|z|da)?sh\s+-[A-Za-z]*x", line), line)

    def test_shellcheck_passes_on_every_script(self):
        exe = shutil.which("shellcheck")
        if exe is None:
            self.fail("shellcheck is not installed on this machine; install it (brew install shellcheck). "
                      "It is on both PR-check runners, so this must not be skipped.")
        # SC2337 is newer than the 0.11.0 the Linux PR checks pin; a newer host must not fail what they accept.
        result = subprocess.run([exe, "-x", "-e", "SC2337"] + [os.path.basename(p) for p in shell_files()],
                                cwd=fk.VM_DIR, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                                timeout=120)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


class JobStartedHookShapeTests(unittest.TestCase):
    def setUp(self):
        path = hook_file()
        self.assertIsNotNone(path, "no job-started hook in scripts/selfhosted/vm")
        self.text = read(path)
        self.lines = logical_lines(self.text)
        self.code = "\n".join(self.lines)

    def test_it_runs_the_trust_check_with_the_system_python_and_absolute_paths(self):
        calls = [l for l in self.lines if "trust.py" in l]
        self.assertEqual(len(calls), 1, calls)
        self.assertRegex(calls[0], r'(^|\s)/usr/bin/python3\s+(-[A-Za-z]+\s+)*"?/[^\s"]+/trust\.py"?\s+hook\b')
        self.assertIn("--expected-repo", calls[0])

    def test_it_never_execs_and_never_exits_non_zero(self):
        self.assertIsNone(re.search(r"(^|[;&|(]\s*|\s)exec\s", self.code), "exec would hand control back")
        exits = re.findall(r"\bexit\b[ \t]*([^\s;&|]*)", self.code)
        self.assertTrue(exits, "the hook must exit 0 for an accepted job")
        for status in exits:
            self.assertEqual(status, "0", "the only exit is `exit 0`, on success")

    def test_a_refusal_powers_the_vm_off_kills_the_worker_and_blocks_forever(self):
        code = self.code
        python = code.index("trust.py")
        accept = code.index("exit 0")
        shutdown = re.search(r"sudo\s+-n\s+/sbin/shutdown\s+-h\s+now", code)
        kill = re.search(r'kill\s+-(KILL|9)\s+"?\$PPID"?', code)
        loop = re.search(r"while\s+(:|true)(?=[;\s])", code)
        self.assertTrue(shutdown, "no `sudo -n /sbin/shutdown -h now`")
        self.assertTrue(kill, "no `kill -KILL \"$PPID\"` fallback")
        self.assertTrue(loop, "no infinite loop to block on")
        self.assertLess(python, accept)
        self.assertLess(accept, shutdown.start())
        self.assertLess(shutdown.start(), kill.start())
        self.assertLess(kill.start(), loop.start())
        self.assertIn("sleep", code[loop.start():])
        self.assertEqual(self.lines[-1], "done", "nothing may run after the blocking loop")


class JobStartedHookRunTests(unittest.TestCase):
    """Run the real hook under bash; its absolute paths point into a temp directory."""

    def setUp(self):
        self.path = hook_file()
        self.assertIsNotNone(self.path, "no job-started hook in scripts/selfhosted/vm")
        self.dir = tempfile.mkdtemp(prefix="selfhosted-hook-run-")
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)
        self.ci = os.path.join(self.dir, "ci")
        self.bin = os.path.join(self.dir, "bin")
        self.log = os.path.join(self.dir, "calls.log")
        os.mkdir(self.ci)
        os.mkdir(self.bin)
        shutil.copy(os.path.join(fk.SELFHOSTED_DIR, "trust.py"), self.ci)
        with open(os.path.join(self.ci, "repo"), "w") as f:
            f.write("acme/widgets\n")
        script = read(self.path)
        script = script.replace("/usr/bin/python3", shlex.quote(sys.executable))
        script = script.replace("/usr/local/nostromo-ci", self.ci)
        self.assertNotIn("/usr/local/nostromo-ci", script)
        self.script = os.path.join(self.dir, "hook.sh")
        with open(self.script, "w") as f:
            f.write(script)
        # `sudo` records and succeeds. `sleep` records and ends the script by signalling its parent
        # (the hook's bash), so a hook that keeps looping shows up as "killed by SIGTERM".
        self.stub("sudo", 'echo "sudo $*" >> "%s"\nexit 0\n' % self.log)
        self.stub("sleep", 'echo "sleep $*" >> "%s"\nkill -TERM "$PPID"\nexit 0\n' % self.log)
        self.bash_env = os.path.join(self.dir, "bash_env")
        with open(self.bash_env, "w") as f:  # a function shadows the builtin: no real kill is sent
            f.write('kill() { echo "kill $*" >> "%s"; }\n' % self.log)

    def stub(self, name, body):
        path = os.path.join(self.bin, name)
        with open(path, "w") as f:
            f.write("#!/bin/sh\n" + body)
        os.chmod(path, 0o755)

    def run_hook(self, event, env_):
        child = {"PATH": self.bin + os.pathsep + "/usr/bin" + os.pathsep + "/bin",
                 "BASH_ENV": self.bash_env, "HOME": self.dir,
                 "GITHUB_EVENT_PATH": os.path.join(fk.FIXTURES, event + ".json")}
        child.update(env_)
        p = subprocess.run(["bash", self.script], stdin=subprocess.DEVNULL, capture_output=True, text=True,
                           env=child, timeout=60)
        calls = read(self.log).splitlines() if os.path.exists(self.log) else []
        return p.returncode, calls, p.stderr

    def env(self, name, ref, repo="acme/widgets", actor="alice"):
        return {"GITHUB_EVENT_NAME": name, "GITHUB_REF": ref, "GITHUB_REPOSITORY": repo, "GITHUB_ACTOR": actor,
                "GITHUB_WORKFLOW_REF": "%s/.github/workflows/ci.yml@refs/heads/main" % repo}

    def test_an_accepted_job_returns_zero_and_touches_nothing(self):
        code, calls, err = self.run_hook("pr_same_repo", self.env("pull_request", "refs/pull/12/merge"))
        self.assertEqual(code, 0, err)
        self.assertEqual(calls, [])

    def test_a_refused_job_powers_off_kills_the_worker_and_never_returns(self):
        cases = {
            "a fork pull request": ("pr_fork", self.env("pull_request", "refs/pull/12/merge", actor="mallory")),
            "another repository": ("pr_same_repo", self.env("pull_request", "refs/pull/12/merge", repo="evil/x")),
            "a Dependabot push": ("push_main", self.env("push", "refs/heads/main", actor="dependabot[bot]")),
        }
        for name, (event, env_) in cases.items():
            with self.subTest(refused=name):
                if os.path.exists(self.log):
                    os.unlink(self.log)
                code, calls, err = self.run_hook(event, env_)
                self.assertEqual(code, -15, "the hook returned (%r) instead of blocking; stderr: %s" % (code, err))
                text = "\n".join(calls)
                self.assertRegex(text, r"sudo -n /sbin/shutdown -h now")
                self.assertRegex(text, r"kill -(KILL|9) %d" % os.getpid())
                self.assertIn("sleep", text)

    def test_a_job_with_no_event_file_is_refused_the_same_way(self):
        code, calls, _err = self.run_hook("does-not-exist", self.env("pull_request", "refs/pull/12/merge"))
        self.assertEqual(code, -15)
        self.assertTrue(any("shutdown" in c for c in calls))


if __name__ == "__main__":
    unittest.main()
