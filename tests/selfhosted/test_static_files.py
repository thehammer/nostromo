"""Static contracts of the self-hosted macOS pool's files: Python 3.9 syntax (the host's and the
VM's /usr/bin/python3), the pinned runner version file, the LaunchAgent template and the in-VM
LaunchAgent plist.

Run with:
    python3 -I -m unittest discover -s tests/selfhosted -v
"""

import ast
import glob
import os
import plistlib
import unittest

import selfhosted_fakes as fk

TEMPLATE = os.path.join(fk.SELFHOSTED_DIR, "launchd", "dev.nostromo.ci-runner-supervisor.plist.template")


def python_sources():
    found = []
    for base, _dirs, files in os.walk(fk.SELFHOSTED_DIR):
        for name in files:
            if name.endswith(".py"):
                found.append(os.path.join(base, name))
    found.append(os.path.join(fk.SELFHOSTED_DIR, "runnerctl"))
    return sorted(found)


class Python39SyntaxTests(unittest.TestCase):
    def test_the_expected_scripts_are_covered(self):
        names = [os.path.basename(p) for p in python_sources()]
        for expected in ("supervisor.py", "trust.py", "runnerctl"):
            self.assertIn(expected, names)

    def test_every_python_file_parses_as_python_3_9(self):
        for path in python_sources():
            with self.subTest(file=os.path.relpath(path, fk.REPO_ROOT)):
                with open(path, "r", encoding="utf-8") as f:
                    source = f.read()
                try:
                    ast.parse(source, filename=path, feature_version=(3, 9))
                except SyntaxError as exc:
                    self.fail("not valid Python 3.9: %s" % exc)


class RunnerVersionTests(unittest.TestCase):
    def test_runner_version_env_pins_a_version_and_a_sha256(self):
        path = os.path.join(fk.SELFHOSTED_DIR, "runner-version.env")
        values = {}
        with open(path, "r", encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if not line or line.startswith("#"):
                    continue
                self.assertRegex(line, r"^[A-Z0-9_]+=[^\s\"'$`]+$", "not a plain KEY=VALUE line: %r" % line)
                key, _, value = line.partition("=")
                values[key] = value
        self.assertEqual(sorted(values), ["RUNNER_SHA256", "RUNNER_VERSION"])
        self.assertRegex(values["RUNNER_VERSION"], r"^[0-9]+\.[0-9]+\.[0-9]+$")
        self.assertRegex(values["RUNNER_SHA256"], r"^[0-9a-f]{64}$")


class PlistTests(unittest.TestCase):
    def test_the_supervisor_template_has_every_placeholder_the_renderer_fills(self):
        with open(TEMPLATE, "r", encoding="utf-8") as f:
            text = f.read()
        for placeholder in ("{{LABEL}}", "{{RUNNERCTL}}", "{{LOG_DIR}}"):
            self.assertIn(placeholder, text)

    def test_the_vm_runner_agent_plist_is_a_valid_launch_agent(self):
        paths = glob.glob(os.path.join(fk.VM_DIR, "*.plist"))
        self.assertTrue(paths, "no plist in scripts/selfhosted/vm")
        for path in paths:
            with self.subTest(plist=os.path.basename(path)):
                with open(path, "rb") as f:
                    plist = plistlib.load(f)
                stem = os.path.basename(path)[:-len(".plist")]
                self.assertEqual(plist["Label"], stem)
                self.assertTrue(plist["ProgramArguments"][0].startswith("/"))
                self.assertIs(plist.get("RunAtLoad"), True)


if __name__ == "__main__":
    unittest.main()
