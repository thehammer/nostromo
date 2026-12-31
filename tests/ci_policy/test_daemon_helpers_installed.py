"""Every helper program the daemon can spawn is built, installed, removed and bundled.

The daemon looks for its helpers beside its own executable, so a helper left out of an install path or of the
app bundle is a feature that fails only on installed machines. The set of helpers is derived from the sources,
so a new one cannot be added without also being shipped. Text checks only: nothing is built or installed.

Run with:  python3 -m unittest discover -s tests/ci_policy -p 'test_daemon_helpers_installed.py' -v
"""
import re
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]

# Binary names that appear as string literals in the daemon's sources but are not spawned by it.
NOT_SPAWNED = {
    "nostromo": "used as a directory and product name in strings",
    "nostromo-activity-hook": "only matched in the user's Claude settings; Claude Code runs it, not the daemon",
}


def read(path):
    return (REPO / path).read_text()


def cargo_bins():
    return set(re.findall(r'^\[\[bin\]\]\s*\nname\s*=\s*"([^"]+)"', read("Cargo.toml"), re.M))


def spawnable_helpers():
    bin_dir = REPO / "src" / "bin"
    code = "\n".join(
        line
        for path in sorted((REPO / "src").rglob("*.rs")) if bin_dir not in path.parents
        for line in path.read_text().splitlines() if not line.lstrip().startswith("//")
    )
    return {b for b in cargo_bins() if f'"{b}"' in code} - set(NOT_SPAWNED)


def recipe(target, occurrence=0):
    """The command lines of a Makefile rule (comments dropped). `install-daemon` has a Linux alias rule
    with no commands, so rules without a recipe are skipped."""
    lines = read("Makefile").splitlines()
    found = []
    for i, line in enumerate(lines):
        if re.match(rf"{re.escape(target)}:(?!=)", line):
            body = []
            for following in lines[i + 1:]:
                if not following.startswith("\t"):
                    break
                if not following.lstrip().startswith(("#", "@#")):
                    body.append(following)
            if body:
                found.append("\n".join(body))
    assert len(found) > occurrence, f"no recipe for {target}"
    return found[occurrence]


def words(pattern, text):
    m = re.search(pattern, text, re.M)
    assert m, f"not found: {pattern}"
    return m.group(1).split()


class DaemonHelpersAreShipped(unittest.TestCase):
    def assert_all_helpers(self, present, where):
        missing = sorted(b for b in spawnable_helpers() if not present(b))
        self.assertEqual(missing, [], f"helpers the daemon spawns are missing from {where}")

    def test_the_derived_helper_set_is_not_vacuous(self):
        self.assertLessEqual({"nostromo-guard", "nostromo-mcp-bridge", "nostromo-visual-encode"},
                             spawnable_helpers())

    def test_the_daemon_target_builds_every_helper(self):
        built = re.findall(r"--bin\s+([\w-]+)", recipe("daemon"))
        self.assert_all_helpers(lambda b: b in built, "`make daemon`")

    def test_install_daemon_copies_and_signs_every_helper(self):
        text = recipe("install-daemon")
        self.assert_all_helpers(lambda b: f'/release/{b}"' in text, "the install-daemon copies")
        self.assert_all_helpers(lambda b: re.search(rf"--identifier {re.escape(b)}(?![\w-])", text),
                                "the install-daemon signatures")

    def test_install_daemon_linux_copies_every_helper(self):
        text = recipe("install-daemon-linux")
        self.assert_all_helpers(lambda b: f'/release/{b}"' in text, "install-daemon-linux")

    def test_both_uninstall_targets_remove_every_helper(self):
        for target in ("uninstall-daemon", "uninstall-daemon-linux"):
            with self.subTest(target=target):
                removals = "\n".join(l for l in recipe(target).splitlines() if "rm -f" in l)
                self.assert_all_helpers(lambda b: f'/{b}"' in removals, target)

    def test_the_bundle_check_builds_every_helper(self):
        built = re.findall(r"--bin\s+([\w-]+)", recipe("mac-bundle-check"))
        self.assert_all_helpers(lambda b: b in built, "`make mac-bundle-check`")

    def test_the_app_bundle_copies_and_verifies_every_helper(self):
        bundled = words(r'^BINARIES="([^"]*)"', read("macOS/scripts/bundle-daemon.sh"))
        self.assert_all_helpers(lambda b: b in bundled, "bundle-daemon.sh BINARIES")
        verified = words(r"^for b in ([^;$]+); do", read("macOS/scripts/verify-bundle.sh"))
        self.assert_all_helpers(lambda b: b in verified, "verify-bundle.sh")

    def test_the_mac_release_builds_and_lists_every_helper(self):
        text = read("scripts/release/mac-release.sh")
        listed = words(r'^BINARIES="([^"]*)"', text)
        self.assert_all_helpers(lambda b: b in listed, "mac-release.sh BINARIES")
        builds = re.findall(r"cargo build --release[^\n]*--manifest-path[^\n]*\\\n([^\n]*)", text)
        self.assertEqual(len(builds), 1, "expected one cargo build command in mac-release.sh")
        built = re.findall(r"--bin\s+([\w-]+)", builds[0])
        self.assert_all_helpers(lambda b: b in built, "the mac-release.sh cargo build")


if __name__ == "__main__":
    unittest.main()
