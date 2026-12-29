"""TestFlight / App Store readiness of the iOS bundles, as checks over the source tree.

  * Required-reason APIs: every use in the app, the notification extension or NostromoKit of an API
    Apple lists (UserDefaults, file timestamps, system boot time, disk space, active keyboards) has
    its category declared, with reason codes, in BOTH PrivacyInfo.xcprivacy files (the Kit is linked
    into both bundles). The same goes for the watch app's and its widget's manifests.
  * The manifests declare no tracking, no tracking domains and no collected data.
  * ITSAppUsesNonExemptEncryption is NO in both Info.plists, and no bundled crypto library exists.
  * One version for the app, the extension and the tests (iOS/Version.xcconfig); no target sets
    its own MARKETING_VERSION or CURRENT_PROJECT_VERSION.
  * scripts/ExportOptions.plist matches the project (method, signing style, team).

Every check is a function over a repo root returning violations (empty == pass), with a "bites" test
that runs it on a mutated copy. Run with:
    python3 -I -m unittest discover -s tests/ios_policy -p 'test_ios_privacy_manifest_policy.py' -v
"""

import os
import plistlib
import re
import shutil
import tempfile
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))

APP_MANIFEST = "iOS/Nostromo/PrivacyInfo.xcprivacy"
EXT_MANIFEST = "iOS/NostromoNotificationService/PrivacyInfo.xcprivacy"
WATCH_MANIFEST = "iOS/NostromoWatch/PrivacyInfo.xcprivacy"
WIDGET_MANIFEST = "iOS/NostromoWatchWidgets/PrivacyInfo.xcprivacy"
MANIFESTS = (("app", APP_MANIFEST), ("extension", EXT_MANIFEST), ("watch app", WATCH_MANIFEST),
             ("watch widget", WIDGET_MANIFEST))
APP_INFO = "iOS/Nostromo/Info.plist"
EXT_INFO = "iOS/NostromoNotificationService/Info.plist"
PBXPROJ = "iOS/Nostromo.xcodeproj/project.pbxproj"
XCCONFIG = "iOS/Version.xcconfig"
EXPORT_OPTIONS = "scripts/ExportOptions.plist"
SCAN_DIRS = ["iOS/Nostromo", "iOS/NostromoNotificationService", "iOS/NostromoWatch", "iOS/NostromoWatchWidgets",
             "Shared/NostromoKit/Sources"]

# Apple's required-reason API categories -> a pattern for the symbols that put code in the category.
CATEGORIES = {
    "NSPrivacyAccessedAPICategoryUserDefaults": r"\bUserDefaults\b|@AppStorage|\bNSUserDefaults\b",
    "NSPrivacyAccessedAPICategoryFileTimestamp": (
        r"\bcreationDate\b|\bmodificationDate\b|\bfileModificationDate\b|\bfileCreationDate\b|NSFileCreationDate|"
        r"NSFileModificationDate|contentModificationDateKey|creationDateKey|contentAccessDateKey|"
        r"\b(?:f|l)?stat\(|\bfstatat\(|\bgetattrlist\(|\bfgetattrlist\(|\bgetattrlistbulk\("
    ),
    "NSPrivacyAccessedAPICategorySystemBootTime": r"\bsystemUptime\b|\bmach_absolute_time\(|kern\.boottime|\bclock_gettime\(",
    "NSPrivacyAccessedAPICategoryDiskSpace": (
        r"volumeAvailableCapacity|volumeTotalCapacity|\bsystemFreeSize\b|\bsystemSize\b|"
        r"\bstatfs\(|\bstatvfs\(|\bfstatfs\(|NSURLVolume(?:Available|Total)Capacity"
    ),
    "NSPrivacyAccessedAPICategoryActiveKeyboards": r"\bactiveInputModes\b",
}
# Apple's accepted reason codes per category (https://developer.apple.com/documentation/bundleresources/describing-use-of-required-reason-api).
REASONS = {
    "NSPrivacyAccessedAPICategoryUserDefaults": {"CA92.1", "1C8F.1", "C56D.1", "AC6B.1"},
    "NSPrivacyAccessedAPICategoryFileTimestamp": {"DDA9.1", "C617.1", "3B52.1", "0A2A.1"},
    "NSPrivacyAccessedAPICategorySystemBootTime": {"35F9.1", "8FFB.1", "3D61.1"},
    "NSPrivacyAccessedAPICategoryDiskSpace": {"85F4.1", "E174.1", "7D9E.1", "B728.1"},
    "NSPrivacyAccessedAPICategoryActiveKeyboards": {"3EC4.1", "54BD.1"},
}
# Anything that would be bundled crypto rather than the operating system's.
CRYPTO_LIBS = r"\bimport (?:CryptoSwift|OpenSSL|libsodium|Sodium|BigInt|SwiftCrypto|Crypto)\b|CCCrypt|CommonCrypto"
CODE_SUFFIXES = (".swift", ".m", ".mm", ".h", ".c", ".cpp")


def _read(root, rel):
    with open(os.path.join(root, *rel.split("/")), encoding="utf-8", errors="replace") as fh:
        return fh.read()


def _plist(root, rel):
    with open(os.path.join(root, *rel.split("/")), "rb") as fh:
        return plistlib.load(fh)


def _code_lines(text):
    """Source lines with whole-line comments dropped (a doc comment naming UserDefaults is not a use)."""
    for n, line in enumerate(text.splitlines(), 1):
        if not line.lstrip().startswith("//"):
            yield n, line


def uses_by_category(root, dirs=SCAN_DIRS):
    """{category: [file:line, ...]} for every required-reason API use under `dirs`."""
    found = {}
    for d in dirs:
        top = os.path.join(root, *d.split("/"))
        for dirpath, _, files in os.walk(top):
            if "/.build" in dirpath or "/Tests" in dirpath:
                continue
            for name in files:
                if not name.endswith(CODE_SUFFIXES):
                    continue
                rel = os.path.relpath(os.path.join(dirpath, name), root)
                for n, line in _code_lines(_read(root, rel)):
                    for cat, pattern in CATEGORIES.items():
                        if re.search(pattern, line):
                            found.setdefault(cat, []).append(f"{rel}:{n}")
    return found


def declared(manifest):
    return {e["NSPrivacyAccessedAPIType"]: list(e.get("NSPrivacyAccessedAPITypeReasons", [])) for e in manifest.get("NSPrivacyAccessedAPITypes", [])}


def undeclared_api_uses(root):
    uses = uses_by_category(root)
    problems = []
    for label, rel in MANIFESTS:
        if not os.path.isfile(os.path.join(root, *rel.split("/"))):
            problems.append(f"the {label} has no {rel}")
            continue
        have = declared(_plist(root, rel))
        for cat, where in sorted(uses.items()):
            if cat not in have:
                problems.append(f"{cat} is used ({where[0]}) but not declared in the {label} manifest")
        for cat, reasons in have.items():
            if cat not in REASONS:
                problems.append(f"the {label} manifest declares an unknown category {cat}")
            elif not reasons or not set(reasons) <= REASONS[cat]:
                problems.append(f"the {label} manifest gives {cat} reasons {reasons}, not codes Apple lists for it")
    return problems


def manifest_privacy_violations(root):
    problems = []
    for _, rel in MANIFESTS:
        m = _plist(root, rel)
        if m.get("NSPrivacyTracking") is not False:
            problems.append(f"{rel}: NSPrivacyTracking must be false")
        if m.get("NSPrivacyTrackingDomains") != []:
            problems.append(f"{rel}: NSPrivacyTrackingDomains must be empty")
        if m.get("NSPrivacyCollectedDataTypes") != []:
            problems.append(f"{rel}: NSPrivacyCollectedDataTypes must be empty")
    return problems


def encryption_violations(root):
    problems = []
    for rel in (APP_INFO, EXT_INFO):
        if _plist(root, rel).get("ITSAppUsesNonExemptEncryption") is not False:
            problems.append(f"{rel}: ITSAppUsesNonExemptEncryption must be false")
    for d in SCAN_DIRS:
        for dirpath, _, files in os.walk(os.path.join(root, *d.split("/"))):
            if "/.build" in dirpath:
                continue
            for name in files:
                if name.endswith(CODE_SUFFIXES):
                    rel = os.path.relpath(os.path.join(dirpath, name), root)
                    for n, line in _code_lines(_read(root, rel)):
                        if re.search(CRYPTO_LIBS, line):
                            problems.append(f"{rel}:{n}: bundled crypto, so the exemption answer needs a human")
    return problems


def version_violations(root):
    problems = []
    xc = _read(root, XCCONFIG)
    if not re.search(r"^MARKETING_VERSION\s*=\s*\d+(\.\d+)*\s*$", xc, re.M):
        problems.append(f"{XCCONFIG} does not set MARKETING_VERSION")
    if not re.search(r"^CURRENT_PROJECT_VERSION\s*=\s*\d+\s*$", xc, re.M):
        problems.append(f"{XCCONFIG} does not set CURRENT_PROJECT_VERSION")
    pbx = _read(root, PBXPROJ)
    if not re.search(r"baseConfigurationReference = \w+ /\* Version\.xcconfig \*/;", pbx):
        problems.append("the project does not read Version.xcconfig")
    for key in ("MARKETING_VERSION", "CURRENT_PROJECT_VERSION"):
        if re.search(rf"^\s*{key} = ", pbx, re.M):
            problems.append(f"a target sets {key}; it belongs in {XCCONFIG} only")
    return problems


def export_options_violations(root):
    problems = []
    opts = _plist(root, EXPORT_OPTIONS)
    team = re.search(r"DEVELOPMENT_TEAM = (\w+);", _read(root, PBXPROJ))
    expected = {"method": "app-store-connect", "signingStyle": "manual", "destination": "export", "uploadSymbols": True,
                "teamID": team.group(1) if team else None}
    for key, want in expected.items():
        if opts.get(key) != want:
            problems.append(f"{EXPORT_OPTIONS}: {key} is {opts.get(key)!r}, expected {want!r}")
    return problems


def manifests_are_in_the_build(root):
    pbx = _read(root, PBXPROJ)
    built = re.findall(r"(\w+) /\* PrivacyInfo\.xcprivacy in Resources \*/ = \{isa = PBXBuildFile", pbx)
    phases = re.findall(r"isa = PBXResourcesBuildPhase;(.*?)runOnlyForDeploymentPostprocessing", pbx, re.S)
    holding = [p for p in phases if any(b in p for b in built)]
    return [] if len(built) == len(MANIFESTS) and len(holding) == len(MANIFESTS) else [
        "every PrivacyInfo.xcprivacy must be in its own target's Resources build phase"]


class PrivacyManifestPolicyTests(unittest.TestCase):
    def test_every_required_reason_api_in_use_is_declared_in_both_manifests(self):
        self.assertEqual(undeclared_api_uses(REPO_ROOT), [])

    def test_the_scan_finds_the_user_defaults_use_the_manifests_declare(self):
        # If the scan found nothing it would vacuously pass the check above.
        uses = uses_by_category(REPO_ROOT)
        self.assertIn("NSPrivacyAccessedAPICategoryUserDefaults", uses)
        self.assertTrue(any("NotificationService.swift" in w for w in uses["NSPrivacyAccessedAPICategoryUserDefaults"]))
        self.assertTrue(any("SharedPushState.swift" in w for w in uses["NSPrivacyAccessedAPICategoryUserDefaults"]))

    def test_no_tracking_no_domains_no_collected_data(self):
        self.assertEqual(manifest_privacy_violations(REPO_ROOT), [])

    def test_the_manifests_are_built_into_the_app_and_the_extension(self):
        # The watch app and its widget too.
        self.assertEqual(manifests_are_in_the_build(REPO_ROOT), [])

    def test_encryption_is_declared_exempt_and_nothing_bundled_contradicts_it(self):
        self.assertEqual(encryption_violations(REPO_ROOT), [])

    def test_one_version_source_for_every_target(self):
        self.assertEqual(version_violations(REPO_ROOT), [])

    def test_export_options_match_the_project(self):
        self.assertEqual(export_options_violations(REPO_ROOT), [])


class BitesTests(unittest.TestCase):
    """Each check fails on a mutated copy of the tree."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = self._tmp.name
        for rel in (APP_MANIFEST, EXT_MANIFEST, WATCH_MANIFEST, WIDGET_MANIFEST, APP_INFO, EXT_INFO, PBXPROJ, XCCONFIG, EXPORT_OPTIONS):
            dest = os.path.join(self.root, *rel.split("/"))
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            shutil.copy(os.path.join(REPO_ROOT, *rel.split("/")), dest)
        for d in SCAN_DIRS:  # only the sources, not .build
            shutil.copytree(os.path.join(REPO_ROOT, *d.split("/")), os.path.join(self.root, *d.split("/")),
                            dirs_exist_ok=True, ignore=shutil.ignore_patterns(".build"))

    def add_source(self, line, name="Probe.swift"):
        path = os.path.join(self.root, "iOS", "Nostromo", name)
        with open(path, "w") as fh:
            fh.write(f"import Foundation\nfunc probe() {{ {line} }}\n")

    def test_the_untouched_copy_passes(self):
        for check in (undeclared_api_uses, manifest_privacy_violations, encryption_violations, version_violations,
                      export_options_violations, manifests_are_in_the_build):
            self.assertEqual(check(self.root), [], check.__name__)

    def test_an_undeclared_api_use_fails(self):
        for line, cat in (
            ("_ = ProcessInfo.processInfo.systemUptime", "SystemBootTime"),
            ("_ = try? FileManager.default.attributesOfItem(atPath: \"/\")[.modificationDate]", "FileTimestamp"),
            ("_ = try? URL(fileURLWithPath: \"/\").resourceValues(forKeys: [.volumeAvailableCapacityKey])", "DiskSpace"),
            ("_ = UITextInputMode.activeInputModes", "ActiveKeyboards"),
        ):
            self.add_source(line)
            problems = undeclared_api_uses(self.root)
            self.assertTrue(any(cat in p for p in problems), (line, problems))
        os.remove(os.path.join(self.root, "iOS", "Nostromo", "Probe.swift"))

    def test_a_comment_naming_an_api_is_not_a_use(self):
        path = os.path.join(self.root, "iOS", "Nostromo", "Probe.swift")
        with open(path, "w") as fh:
            fh.write("// reads ProcessInfo.systemUptime someday\n")
        self.assertEqual(undeclared_api_uses(self.root), [])

    def test_a_category_dropped_from_the_extension_manifest_fails(self):
        path = os.path.join(self.root, *EXT_MANIFEST.split("/"))
        m = _plist(self.root, EXT_MANIFEST)
        m["NSPrivacyAccessedAPITypes"] = []
        with open(path, "wb") as fh:
            plistlib.dump(m, fh)
        self.assertTrue(any("extension" in p for p in undeclared_api_uses(self.root)))

    def test_a_reason_code_that_is_not_apples_fails(self):
        path = os.path.join(self.root, *APP_MANIFEST.split("/"))
        m = _plist(self.root, APP_MANIFEST)
        m["NSPrivacyAccessedAPITypes"][0]["NSPrivacyAccessedAPITypeReasons"] = ["XXXX.1"]
        with open(path, "wb") as fh:
            plistlib.dump(m, fh)
        self.assertTrue(undeclared_api_uses(self.root))

    def test_tracking_or_collected_data_fails(self):
        path = os.path.join(self.root, *APP_MANIFEST.split("/"))
        m = _plist(self.root, APP_MANIFEST)
        m["NSPrivacyTracking"] = True
        m["NSPrivacyCollectedDataTypes"] = [{"x": 1}]
        with open(path, "wb") as fh:
            plistlib.dump(m, fh)
        self.assertEqual(len(manifest_privacy_violations(self.root)), 2)

    def test_a_missing_encryption_declaration_or_a_bundled_cipher_fails(self):
        path = os.path.join(self.root, *EXT_INFO.split("/"))
        info = _plist(self.root, EXT_INFO)
        del info["ITSAppUsesNonExemptEncryption"]
        with open(path, "wb") as fh:
            plistlib.dump(info, fh)
        self.assertTrue(encryption_violations(self.root))
        self.add_source("", name="Probe.swift")
        with open(os.path.join(self.root, "iOS", "Nostromo", "Probe.swift"), "w") as fh:
            fh.write("import CryptoSwift\n")
        self.assertTrue(any("bundled crypto" in p for p in encryption_violations(self.root)))

    def test_a_target_with_its_own_version_fails(self):
        path = os.path.join(self.root, *PBXPROJ.split("/"))
        text = _read(self.root, PBXPROJ)
        text = text.replace("PRODUCT_NAME = \"$(TARGET_NAME)\";", "PRODUCT_NAME = \"$(TARGET_NAME)\";\n\t\t\t\tMARKETING_VERSION = 0.2;", 1)
        with open(path, "w") as fh:
            fh.write(text)
        self.assertTrue(any("MARKETING_VERSION" in p for p in version_violations(self.root)))

    def test_export_options_with_another_team_fail(self):
        path = os.path.join(self.root, *EXPORT_OPTIONS.split("/"))
        o = _plist(self.root, EXPORT_OPTIONS)
        o["teamID"] = "AAAAAAAAAA"
        with open(path, "wb") as fh:
            plistlib.dump(o, fh)
        self.assertTrue(export_options_violations(self.root))


if __name__ == "__main__":
    unittest.main()
