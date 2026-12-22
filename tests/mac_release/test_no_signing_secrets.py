"""DM4-5: no signing identity, Apple ID or notary profile name is committed.

Scans every tracked file plus untracked-not-ignored ones (so a new file is checked before it is committed).
Credentials live only in the environment (NOSTROMO_DEVELOPER_ID, NOSTROMO_NOTARY_PROFILE).

Run with:  python3 -m unittest discover -s tests/mac_release -v
"""
import os
import re
import subprocess
import unittest

from _helpers import REPO

# This file holds positive samples of each pattern on purpose.
SELF = "tests/mac_release/test_no_signing_secrets.py"

DEV_ID = re.compile(r"Developer ID Application:\s*\S")
APPLE_ID_EMAIL = re.compile(r"apple[ _-]?id\b[^\n]{0,60}?[\w.+-]+@[\w-]+(?:\.[\w-]+)+", re.I)
APPLE_ID_FLAG = re.compile(r"--apple-id[ =]+(?P<v>\S+)")
KEYCHAIN_PROFILE = re.compile(r"--keychain-profile[ =]+(?P<v>\S+)")
# NAME=value assignments (shell, env file, doc). A Python keyword argument (`f(NAME=x, ...)`) is not an assignment.
ENV_ASSIGN = re.compile(r"\b(?P<name>NOSTROMO_NOTARY_PROFILE|NOSTROMO_DEVELOPER_ID)=(?P<v>[^\s,)]+)")
STORE_CREDENTIALS = re.compile(r"notarytool\s+store-credentials\s+(?P<v>\S+)")


def is_reference(value):
    """A $VAR, "$VAR", \\"\\$VAR\\", ${VAR}, <placeholder> or an elided `...` is not a literal value."""
    v = value.lstrip("\\\"'`(")
    return v.startswith(("$", "<")) or v.startswith("...") or v.startswith("\u2026")


def literal_env_assignments(line):
    for m in ENV_ASSIGN.finditer(line):
        if line[:m.start()].rstrip().endswith((",", "(")):
            continue
        if not is_reference(m.group("v")):
            yield m


def violations(line):
    found = []
    if DEV_ID.search(line):
        found.append("Developer ID Application: <name>")
    if APPLE_ID_EMAIL.search(line):
        found.append("Apple ID email")
    m = APPLE_ID_FLAG.search(line)
    if m and not is_reference(m.group("v")):
        found.append("literal --apple-id value")
    for m in KEYCHAIN_PROFILE.finditer(line):
        if not is_reference(m.group("v")):
            found.append("literal --keychain-profile name")
    for m in literal_env_assignments(line):
        found.append("literal %s value" % m.group("name"))
    m = STORE_CREDENTIALS.search(line)
    if m and not m.group("v").startswith("-") and not is_reference(m.group("v")):
        found.append("literal notarytool store-credentials profile name")
    return found


def candidate_files():
    def ls(*args):
        out = subprocess.run(["git", "ls-files", "-z"] + list(args), cwd=REPO, capture_output=True, check=True).stdout
        return [p for p in out.decode().split("\0") if p]
    return sorted(set(ls()) | set(ls("--others", "--exclude-standard")))


class PatternSelfTests(unittest.TestCase):
    """The scanners must catch what they claim to catch, or the policy test below is decoration."""

    def test_flags_a_named_developer_id(self):
        self.assertTrue(violations('CODE_SIGN_IDENTITY="Developer ID Application: Jane Doe (ABCDE12345)"'))
        self.assertTrue(violations("export NOSTROMO_DEVELOPER_ID='Developer ID Application:Jane'"))

    def test_allows_the_bare_phrase(self):
        self.assertEqual(violations("create a **Developer ID Application** certificate"), [])

    def test_flags_an_apple_id_email(self):
        self.assertTrue(violations("Apple ID: jane@example.com"))
        self.assertTrue(violations("xcrun notarytool submit x.zip --apple-id jane@example.com --wait"))
        self.assertTrue(violations("notarytool --apple-id=jane@example.com"))

    def test_allows_an_apple_id_reference(self):
        self.assertEqual(violations('notarytool submit --apple-id "$APPLE_ID"'), [])
        self.assertEqual(violations("sign in with your Apple ID"), [])

    def test_flags_a_literal_keychain_profile(self):
        self.assertTrue(violations("notarytool submit x.zip --keychain-profile my-notary --wait"))
        self.assertTrue(violations('notarytool submit x.zip --keychain-profile "my-notary"'))

    def test_allows_keychain_profile_references(self):
        for v in ('"$NOSTROMO_NOTARY_PROFILE"', "$NOSTROMO_NOTARY_PROFILE", '\\"\\$NOSTROMO_NOTARY_PROFILE\\"',
                  '"${NOSTROMO_NOTARY_PROFILE:-}"', "<profile>", "..."):
            self.assertEqual(violations("notarytool submit x.zip --keychain-profile %s --wait" % v), [], v)

    def test_flags_a_literal_notary_profile_assignment(self):
        self.assertTrue(violations("export NOSTROMO_NOTARY_PROFILE=my-notary"))
        self.assertTrue(violations('NOSTROMO_NOTARY_PROFILE="my-notary" run-it'))

    def test_flags_a_literal_developer_id_assignment(self):
        self.assertTrue(violations("export NOSTROMO_DEVELOPER_ID=JaneDoe"))
        self.assertTrue(violations("NOSTROMO_DEVELOPER_ID=0123456789ABCDEF0123456789ABCDEF01234567 run-it"))
        self.assertTrue(violations("export NOSTROMO_DEVELOPER_ID='Jane Doe'"))

    def test_allows_env_assignment_placeholders_and_python_keywords(self):
        for line in ("export NOSTROMO_NOTARY_PROFILE=<profile>", "export NOSTROMO_DEVELOPER_ID=<certificate common name>",
                     'NOSTROMO_NOTARY_PROFILE="$PROFILE"', "NOSTROMO_DEVELOPER_ID=$ID", "NOSTROMO_DEVELOPER_ID=",
                     "env(a, NOSTROMO_DEVELOPER_ID=SENTINEL_ID)", "f(NOSTROMO_NOTARY_PROFILE=SENTINEL)"):
            self.assertEqual(violations(line), [], line)

    def test_flags_a_literal_store_credentials_profile(self):
        self.assertTrue(violations("xcrun notarytool store-credentials my-notary --apple-id $APPLE_ID"))
        self.assertTrue(violations('xcrun notarytool store-credentials "my-notary"'))

    def test_allows_store_credentials_placeholders(self):
        for line in ("Run `xcrun notarytool store-credentials <profile>` with a password",
                     "xcrun notarytool store-credentials $NOSTROMO_NOTARY_PROFILE",
                     'xcrun notarytool store-credentials "$NOSTROMO_NOTARY_PROFILE"',
                     "xcrun notarytool store-credentials --help"):
            self.assertEqual(violations(line), [], line)


class NoSigningSecretsTests(unittest.TestCase):
    def test_no_file_commits_a_signing_identity_apple_id_or_notary_profile(self):
        offenders = []
        for rel in candidate_files():
            if rel == SELF:
                continue
            path = os.path.join(REPO, rel)
            if not os.path.isfile(path) or os.path.islink(path):
                continue
            try:
                with open(path, encoding="utf-8") as fh:
                    text = fh.read()
            except (UnicodeDecodeError, OSError):
                continue
            for n, line in enumerate(text.splitlines(), 1):
                for what in violations(line):
                    offenders.append("%s:%d: %s: %s" % (rel, n, what, line.strip()[:80]))
        self.assertEqual(offenders, [], "credential-looking values committed:\n" + "\n".join(offenders))

    def test_the_scan_sees_the_release_files(self):
        files = set(candidate_files())
        for rel in ("scripts/release/mac-release.sh", "scripts/release/render_cask.py",
                    "dist/homebrew/nostromo.rb.template", "docs/release-mac.md"):
            self.assertIn(rel, files)


if __name__ == "__main__":
    unittest.main()
