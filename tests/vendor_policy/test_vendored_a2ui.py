"""Policy: `Shared/A2UI` is vendored upstream code, byte for byte, and brings no build-time machinery.

`Shared/A2UI/a2ui/` and `Shared/A2UI/swift-json-schema/` are the output of `scripts/vendor-a2ui.sh` and nothing
else (verbatim upstream plus two generated files). This offline suite fails when:

  1. a file under those two directories differs from `MANIFEST.sha256` (`modified`), is not listed (`unlisted`),
     or is listed but gone (`missing`);
  2. the top level of `Shared/A2UI` holds anything but `Package.swift`, `README.md`, `MANIFEST.sha256`, `a2ui/`
     and `swift-json-schema/` (the gitignored `.build` and `Package.resolved` are ignored);
  3. the README's `Manifest SHA-256:` line is not the hash of `MANIFEST.sha256`, the README's six pin lines differ
     from the ones at the top of `scripts/vendor-a2ui.sh`, or `Package.swift` stops pinning swift-collections to
     `exact: "1.2.1"`;
  4. `A2UIPin.tag` / `A2UIPin.revision` differ from `A2UI_TAG` / `A2UI_REV` in the script;
  5. either Swift manifest gains a plugin, macro or `unsafeFlags`, or the Makefile or a workflow starts passing
     `skipPackagePluginValidation` (docs may mention the flag in prose and are not scanned).

Each check takes a root path (or text), so the "bites" tests prove each one fires on a corrupted copy and passes on a
clean one. Offline, stdlib only, never skips.

Run with:  python3 -m unittest discover -s tests/vendor_policy -v
"""
import glob
import hashlib
import os
import re
import shutil
import tempfile
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
A2UI_ROOT = os.path.join(REPO, "Shared", "A2UI")
SCRIPT = os.path.join(REPO, "scripts", "vendor-a2ui.sh")
PIN_SWIFT = os.path.join(
    REPO, "Shared", "NostromoKit", "Sources", "NostromoKit", "DescribedInterface", "A2UIPin.swift"
)
KIT_PACKAGE = os.path.join(REPO, "Shared", "NostromoKit", "Package.swift")

VENDORED_DIRS = ("a2ui", "swift-json-schema")
TOP_LEVEL = {"Package.swift", "README.md", "MANIFEST.sha256", "a2ui", "swift-json-schema"}
IGNORED_TOP_LEVEL = {".build", ".swiftpm", "Package.resolved"}
PIN_NAMES = ("A2UI_URL", "A2UI_TAG", "A2UI_REV", "JSON_SCHEMA_URL", "JSON_SCHEMA_TAG", "JSON_SCHEMA_REV")
MANIFEST_FORBIDDEN = (".plugin(", "plugins:", ".macro(", "unsafeFlags", "skipPackagePluginValidation")
BUILD_FORBIDDEN = ("skipPackagePluginValidation",)


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def sha256_file(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def script_pins():
    """NAME -> value for the six pin lines at the top of scripts/vendor-a2ui.sh."""
    found = dict(re.findall(r"^([A-Z0-9_]+)=(\S+)$", read(SCRIPT), re.M))
    return {name: found[name] for name in PIN_NAMES}


def check_manifest(root):
    listed = {}
    for line in read(os.path.join(root, "MANIFEST.sha256")).splitlines():
        digest, path = line.split("  ", 1)
        listed[path] = digest
    actual = set()
    for d in VENDORED_DIRS:
        for dirpath, _, names in os.walk(os.path.join(root, d)):
            for n in names:
                actual.add(os.path.relpath(os.path.join(dirpath, n), root).replace(os.sep, "/"))
    out = [f"unlisted: {p}" for p in sorted(actual - listed.keys())]
    out += [f"missing: {p}" for p in sorted(listed.keys() - actual)]
    out += [f"modified: {p}" for p in sorted(actual & listed.keys())
            if sha256_file(os.path.join(root, p)) != listed[p]]
    return out


def check_top_level(root):
    extras = set(os.listdir(root)) - TOP_LEVEL - IGNORED_TOP_LEVEL
    return [f"unexpected top-level entry: {n}" for n in sorted(extras)]


def check_readme_manifest_hash(root):
    m = re.search(r"^Manifest SHA-256: ([0-9a-f]{64})$", read(os.path.join(root, "README.md")), re.M)
    actual = sha256_file(os.path.join(root, "MANIFEST.sha256"))
    if not m:
        return ["README has no `Manifest SHA-256: <hash>` line"]
    return [] if m.group(1) == actual else [f"README manifest hash {m.group(1)} != MANIFEST.sha256 {actual}"]


def check_readme_pins(root, pins):
    readme = read(os.path.join(root, "README.md")).splitlines()
    return [f"README lacks pin line {n}={v}" for n, v in pins.items() if f"{n}={v}" not in readme]


def check_swift_collections_pin(root):
    return [] if 'exact: "1.2.1"' in read(os.path.join(root, "Package.swift")) \
        else ['Package.swift does not pin swift-collections with exact: "1.2.1"']


def check_a2ui_pin_swift(pin_swift_path, pins):
    src = read(pin_swift_path)
    out = []
    for field, key in (("revision", "A2UI_REV"), ("tag", "A2UI_TAG")):
        m = re.search(rf'static let {field}\s*=\s*"([^"]*)"', src)
        if not m or m.group(1) != pins[key]:
            out.append(f"A2UIPin.{field} ({m.group(1) if m else None}) != {key} ({pins[key]})")
    return out


def forbidden_tokens(text, tokens):
    return [t for t in tokens if t in text]


class ManifestTests(unittest.TestCase):
    def test_vendored_trees_match_the_manifest_exactly(self):
        self.assertEqual(check_manifest(A2UI_ROOT), [])

    def test_top_level_is_exactly_the_five_expected_entries(self):
        self.assertEqual(check_top_level(A2UI_ROOT), [])


class PinTests(unittest.TestCase):
    def test_readme_manifest_hash_is_the_hash_of_the_manifest(self):
        self.assertEqual(check_readme_manifest_hash(A2UI_ROOT), [])

    def test_readme_carries_the_scripts_six_pin_lines_verbatim(self):
        self.assertEqual(check_readme_pins(A2UI_ROOT, script_pins()), [])

    def test_package_pins_swift_collections_exactly(self):
        self.assertEqual(check_swift_collections_pin(A2UI_ROOT), [])

    def test_a2ui_pin_swift_matches_the_script(self):
        self.assertEqual(check_a2ui_pin_swift(PIN_SWIFT, script_pins()), [])


class NoBuildMachineryTests(unittest.TestCase):
    def test_swift_manifests_have_no_plugins_macros_or_unsafe_flags(self):
        for path in (os.path.join(A2UI_ROOT, "Package.swift"), KIT_PACKAGE):
            self.assertEqual(forbidden_tokens(read(path), MANIFEST_FORBIDDEN), [], path)

    def test_makefile_and_workflows_never_skip_plugin_validation(self):
        files = [os.path.join(REPO, "Makefile")]
        for pattern in ("*.yml", "*.yaml"):
            files += glob.glob(os.path.join(REPO, ".github", "workflows", pattern))
        self.assertGreater(len(files), 1, "expected workflow files to scan")
        for path in files:
            for n, line in enumerate(read(path).splitlines(), 1):
                self.assertEqual(forbidden_tokens(line, BUILD_FORBIDDEN), [], f"{path}:{n}")


class BitesTests(unittest.TestCase):
    """Each check fires on a corrupted copy of the tree; the clean copy passes (so the bites are not vacuous)."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = os.path.join(tmp.name, "A2UI")
        shutil.copytree(A2UI_ROOT, self.root, ignore=shutil.ignore_patterns(*IGNORED_TOP_LEVEL))

    def all_checks(self):
        return (check_manifest(self.root) + check_top_level(self.root)
                + check_readme_manifest_hash(self.root) + check_readme_pins(self.root, script_pins())
                + check_swift_collections_pin(self.root))

    def regenerate_manifest(self):
        lines = []
        for d in VENDORED_DIRS:
            for dirpath, _, names in os.walk(os.path.join(self.root, d)):
                for n in names:
                    p = os.path.join(dirpath, n)
                    lines.append(f"{sha256_file(p)}  {os.path.relpath(p, self.root).replace(os.sep, '/')}")
        lines.sort(key=lambda l: l.split("  ", 1)[1])
        with open(os.path.join(self.root, "MANIFEST.sha256"), "w", encoding="utf-8") as f:
            f.write("\n".join(lines) + "\n")

    def test_clean_copy_passes_every_check(self):
        self.assertEqual(self.all_checks(), [])

    def test_flipping_one_byte_is_reported_as_modified(self):
        path = os.path.join(self.root, "a2ui", "LICENSE")
        with open(path, "rb") as f:
            data = bytearray(f.read())
        data[0] ^= 0x01
        with open(path, "wb") as f:
            f.write(data)
        self.assertEqual(check_manifest(self.root), ["modified: a2ui/LICENSE"])

    def test_adding_a_file_is_reported_as_unlisted(self):
        with open(os.path.join(self.root, "a2ui", "EXTRA.swift"), "w") as f:
            f.write("// sneaked in\n")
        self.assertEqual(check_manifest(self.root), ["unlisted: a2ui/EXTRA.swift"])

    def test_deleting_a_file_is_reported_as_missing(self):
        os.remove(os.path.join(self.root, "swift-json-schema", "LICENSE"))
        self.assertEqual(check_manifest(self.root), ["missing: swift-json-schema/LICENSE"])

    def test_regenerating_the_manifest_without_the_readme_is_reported(self):
        with open(os.path.join(self.root, "a2ui", "LICENSE"), "ab") as f:
            f.write(b"\ntampered\n")
        self.regenerate_manifest()
        self.assertEqual(check_manifest(self.root), [])
        self.assertEqual(len(check_readme_manifest_hash(self.root)), 1)

    def test_adding_a_top_level_entry_is_reported(self):
        with open(os.path.join(self.root, "NOTES.md"), "w") as f:
            f.write("stray\n")
        self.assertEqual(check_top_level(self.root), ["unexpected top-level entry: NOTES.md"])

    def test_a_changed_readme_pin_line_is_reported(self):
        path = os.path.join(self.root, "README.md")
        text = read(path).replace("A2UI_TAG=", "A2UI_TAG=x")
        with open(path, "w", encoding="utf-8") as f:
            f.write(text)
        self.assertEqual(len(check_readme_pins(self.root, script_pins())), 1)

    def test_a_changed_swift_collections_pin_is_reported(self):
        path = os.path.join(self.root, "Package.swift")
        text = read(path).replace('exact: "1.2.1"', 'from: "1.2.1"')
        with open(path, "w", encoding="utf-8") as f:
            f.write(text)
        self.assertEqual(len(check_swift_collections_pin(self.root)), 1)

    def test_a_mismatched_a2ui_pin_swift_is_reported(self):
        pins = dict(script_pins(), A2UI_REV="0" * 40)
        self.assertEqual(len(check_a2ui_pin_swift(PIN_SWIFT, pins)), 1)

    def test_forbidden_token_scan_flags_each_token_and_passes_clean_text(self):
        self.assertEqual(forbidden_tokens('targets: [], plugins: ["X"]', MANIFEST_FORBIDDEN), ["plugins:"])
        self.assertEqual(forbidden_tokens("-skipPackagePluginValidation", BUILD_FORBIDDEN),
                         ["skipPackagePluginValidation"])
        self.assertEqual(forbidden_tokens(read(os.path.join(self.root, "Package.swift")), MANIFEST_FORBIDDEN), [])


if __name__ == "__main__":
    unittest.main()
