"""Source policy for the Siri spike: the "Does anything need me?" App Intent.

  1. `Intents/NeedsMeIntent.swift` (`NeedsMeIntent: AppIntent`) and `Intents/NostromoShortcuts.swift`
     (`NostromoShortcuts: AppShortcutsProvider`) are compiled by the Nostromo app target and no other.
  2. The intent answers without opening the app (`openAppWhenRun` false) and on a locked phone
     (`authenticationPolicy` `.alwaysAllowed`; the sentence holds counts only).
  3. Every spoken phrase names the app with `\\(.applicationName)`, and there are at least three.
  4. Nothing under `Intents/` reaches the app's session, stores, sockets, caches or notifications, or
     writes or clears the credential: asking a question changes nothing.
  5. App Intents need no entitlement: the app does not take the SiriKit one.

Swift scans run on comment-stripped source. Each check is a function returning violations (empty ==
pass), with a companion "bites" test on synthetic input. This suite must never report a skip.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
APP_DIR = os.path.join(REPO_ROOT, "iOS", "Nostromo")
INTENTS_DIR = os.path.join(APP_DIR, "Intents")
INTENT = os.path.join(INTENTS_DIR, "NeedsMeIntent.swift")
SHORTCUTS = os.path.join(INTENTS_DIR, "NostromoShortcuts.swift")
ENTITLEMENTS = os.path.join(APP_DIR, "Nostromo.entitlements")
PROJECT = os.path.join(REPO_ROOT, "iOS", "Nostromo.xcodeproj", "project.pbxproj")
APP_TARGET = "Nostromo"
INTENT_FILES = ("Nostromo/Intents/NeedsMeIntent.swift", "Nostromo/Intents/NostromoShortcuts.swift")
MIN_PHRASES = 3
APP_NAME = "\\(.applicationName)"

FORBIDDEN = ("AppSession", "DaemonStore", "WebSocketClient", "ContentCache", "HostedChatCache",
             "UNUserNotificationCenter")
_STRING_OR_COMMENT_RE = re.compile(r'("(?:\\.|[^"\\\n])*")|//[^\n]*|/\*.*?\*/', re.S)
_STRING_RE = re.compile(r'"((?:\\.|[^"\\\n])*)"')


def _read(path):
    with open(path, "r", encoding="utf-8") as f:
        return f.read()


def strip_comments(source):
    return _STRING_OR_COMMENT_RE.sub(lambda m: m.group(1) or " ", source)


# ── Target membership ─────────────────────────────────────────────────────────

def _objects(project, isa):
    """{id: body} for every pbxproj object of `isa`, in the multi-line or the one-line form."""
    pattern = re.compile(
        r"^\t\t(\w+)(?: /\*[^\n]*?\*/)? = \{(?:\n\t\t\tisa = %s;(.*?)\n\t\t\};| ?isa = %s;([^\n]*)\};)" % (isa, isa),
        re.M | re.S)
    return {m.group(1): m.group(2) if m.group(2) is not None else m.group(3) for m in pattern.finditer(project)}


def _field(body, name):
    m = re.search(r'\b%s = (?:"([^"]*)"|([^;\s]+))' % name, body)
    return (m.group(1) if m.group(1) is not None else m.group(2)) if m else None


def _ids(body, name):
    m = re.search(r"\b%s = \((.*?)\);" % name, body, re.S)
    return re.findall(r"^\s*(\w+)", m.group(1), re.M) if m else []


def sources_by_target(project):
    """{target name: {file path, relative to iOS/, that its Sources phase compiles}}."""
    refs = _objects(project, "PBXFileReference")
    groups = _objects(project, "PBXGroup")
    parents = {child: gid for gid, body in groups.items() for child in _ids(body, "children")}

    def full_path(ref):
        parts, node = [], ref
        while node is not None:
            body = refs.get(node, groups.get(node, ""))
            path = _field(body, "path")
            if path:
                parts.append(path)
            if _field(body, "sourceTree") == "SOURCE_ROOT":
                break
            node = parents.get(node)
        return "/".join(reversed(parts))

    builds = {bid: _field(body, "fileRef") for bid, body in _objects(project, "PBXBuildFile").items()}
    phases = _objects(project, "PBXSourcesBuildPhase")
    out = {}
    for body in _objects(project, "PBXNativeTarget").values():
        files = set()
        for phase in _ids(body, "buildPhases"):
            for build in _ids(phases.get(phase, ""), "files"):
                if builds.get(build) in refs:
                    files.add(full_path(builds[build]))
        out[_field(body, "name")] = files
    return out


def membership_violations(project, files=INTENT_FILES):
    targets = sources_by_target(project)
    problems = []
    for path in files:
        owners = sorted(name for name, sources in targets.items() if path in sources)
        if owners != [APP_TARGET]:
            problems.append(f"{path} is compiled by {owners or 'no target'}, not by {APP_TARGET} alone")
    return problems


# ── The intent ────────────────────────────────────────────────────────────────

def _declared(source, name, value):
    """True when `static var|let name` is declared as `value`, by `=` or by a computed body."""
    return re.search(
        r"\bstatic\s+(?:var|let)\s+%s\s*(?::\s*[\w.]+\s*)?(?:=\s*|\{\s*(?:return\s+)?)(?:%s)(?![\w.])"
        % (name, value), source) is not None


def intent_violations(source):
    code = strip_comments(source)
    problems = []
    if not re.search(r"\bstruct\s+NeedsMeIntent\s*:[^{]*\bAppIntent\b", code):
        problems.append("no `struct NeedsMeIntent: AppIntent`")
    if not _declared(code, "openAppWhenRun", "false") or _declared(code, "openAppWhenRun", "true"):
        problems.append("openAppWhenRun is not declared false")
    if not _declared(code, "authenticationPolicy", r"(?:IntentAuthenticationPolicy)?\.alwaysAllowed"):
        problems.append("authenticationPolicy is not .alwaysAllowed")
    return problems


# ── The phrases ───────────────────────────────────────────────────────────────

def phrase_literals(source):
    """The string literals inside every `phrases: [ … ]` array."""
    code = strip_comments(source)
    out = []
    for m in re.finditer(r"\bphrases\s*:\s*\[", code):
        depth, i = 1, m.end()
        while i < len(code) and depth:
            literal = _STRING_RE.match(code, i)
            if literal:
                out.append(literal.group(1))
                i = literal.end()
                continue
            depth += {"[": 1, "]": -1}.get(code[i], 0)
            i += 1
    return out


def shortcuts_violations(source):
    problems = []
    if not re.search(r"\bstruct\s+NostromoShortcuts\s*:[^{]*\bAppShortcutsProvider\b", strip_comments(source)):
        problems.append("no `struct NostromoShortcuts: AppShortcutsProvider`")
    phrases = phrase_literals(source)
    if len(phrases) < MIN_PHRASES:
        problems.append(f"{len(phrases)} phrase literals, at least {MIN_PHRASES} needed")
    problems.extend(f"phrase without {APP_NAME}: {p!r}" for p in phrases if APP_NAME not in p)
    return problems


# ── Reach and entitlements ────────────────────────────────────────────────────

def reach_violations(source):
    code = strip_comments(source)
    problems = [f"names {name}" for name in FORBIDDEN if re.search(r"\b%s\b" % name, code)]
    problems.extend(f"calls .{verb}(" for verb in ("save", "clear") if re.search(r"\.%s\s*\(" % verb, code))
    return problems


def entitlement_violations(entitlements):
    return ["takes the SiriKit entitlement"] if "com.apple.developer.siri" in entitlements else []


# ── The real tree ─────────────────────────────────────────────────────────────

class SiriIntentPolicyTests(unittest.TestCase):
    maxDiff = None

    def _source(self, path):
        self.assertTrue(os.path.isfile(path), f"missing {os.path.relpath(path, REPO_ROOT)}")
        return _read(path)

    def test_the_intent_files_are_compiled_by_the_app_target_alone(self):
        self._source(INTENT)
        self._source(SHORTCUTS)
        self.assertEqual(membership_violations(_read(PROJECT)), [])

    def test_the_intent_answers_in_place_even_when_the_phone_is_locked(self):
        self.assertEqual(intent_violations(self._source(INTENT)), [])

    def test_every_phrase_names_the_app_and_there_are_at_least_three(self):
        self.assertEqual(shortcuts_violations(self._source(SHORTCUTS)), [])

    def test_asking_touches_no_app_state(self):
        self._source(INTENT)
        for dirpath, _dirs, names in os.walk(INTENTS_DIR):
            for name in sorted(names):
                if name.endswith(".swift"):
                    with self.subTest(file=name):
                        self.assertEqual(reach_violations(_read(os.path.join(dirpath, name))), [])

    def test_the_app_takes_no_siri_entitlement(self):
        self.assertEqual(entitlement_violations(_read(ENTITLEMENTS)), [])

    def test_the_membership_reader_understands_the_real_project(self):
        self.assertIn("Nostromo/AppSession.swift", sources_by_target(_read(PROJECT))[APP_TARGET])


# ── Each check can fail ───────────────────────────────────────────────────────

def _project(app_files, other_files):
    def build(ids):
        return "".join(f"\t\t\t\t{i} /* x */,\n" for i in ids)

    def target(tid, name, phase):
        return (f"\t\t{tid} /* {name} */ = {{\n\t\t\tisa = PBXNativeTarget;\n\t\t\tbuildPhases = (\n"
                f"\t\t\t\t{phase} /* Sources */,\n\t\t\t);\n\t\t\tname = {name};\n\t\t}};\n")

    def phase(pid, ids):
        return (f"\t\t{pid} /* Sources */ = {{\n\t\t\tisa = PBXSourcesBuildPhase;\n\t\t\tfiles = (\n"
                f"{build(ids)}\t\t\t);\n\t\t}};\n")

    return (
        "\t\tB1 /* a */ = {isa = PBXBuildFile; fileRef = F1 /* a */; };\n"
        "\t\tF1 /* a */ = {isa = PBXFileReference; path = A.swift; sourceTree = \"<group>\"; };\n"
        "\t\tG1 /* Nostromo */ = {\n\t\t\tisa = PBXGroup;\n\t\t\tchildren = (\n\t\t\t\tG2 /* Intents */,\n"
        "\t\t\t);\n\t\t\tpath = Nostromo;\n\t\t\tsourceTree = \"<group>\";\n\t\t};\n"
        "\t\tG2 /* Intents */ = {\n\t\t\tisa = PBXGroup;\n\t\t\tchildren = (\n\t\t\t\tF1 /* a */,\n"
        "\t\t\t);\n\t\t\tpath = Intents;\n\t\t\tsourceTree = \"<group>\";\n\t\t};\n"
        + target("T1", "Nostromo", "P1") + target("T2", "Other", "P2")
        + phase("P1", app_files) + phase("P2", other_files)
    )


GOOD_INTENT = """
struct NeedsMeIntent: AppIntent {
    static var openAppWhenRun: Bool = false
    static let authenticationPolicy: IntentAuthenticationPolicy = .alwaysAllowed
}
"""

GOOD_SHORTCUTS = r"""
struct NostromoShortcuts: AppShortcutsProvider {
    static var appShortcuts: [AppShortcut] {
        AppShortcut(intent: NeedsMeIntent(),
                    phrases: ["One \(.applicationName)", "Two \(.applicationName)", "\(.applicationName) three"],
                    shortTitle: "Needs me", systemImageName: "bell")
    }
}
"""


class ChecksBiteTests(unittest.TestCase):
    A = ("Nostromo/Intents/A.swift",)

    def test_membership_passes_only_for_the_app_target_alone(self):
        self.assertEqual(membership_violations(_project(["B1"], []), self.A), [])
        self.assertTrue(membership_violations(_project([], []), self.A))
        self.assertTrue(membership_violations(_project([], ["B1"]), self.A))
        self.assertTrue(membership_violations(_project(["B1"], ["B1"]), self.A))

    def test_intent_check_bites(self):
        self.assertEqual(intent_violations(GOOD_INTENT), [])
        self.assertTrue(intent_violations(GOOD_INTENT.replace("= false", "= true")))
        self.assertTrue(intent_violations(GOOD_INTENT.replace(".alwaysAllowed", ".requiresAuthentication")))
        self.assertTrue(intent_violations(GOOD_INTENT.replace("    static var openAppWhenRun",
                                                              "    // static var openAppWhenRun")))
        self.assertTrue(intent_violations(GOOD_INTENT.replace(": AppIntent", "")))

    def test_intent_check_accepts_computed_properties(self):
        computed = GOOD_INTENT.replace("Bool = false", "Bool { false }").replace(
            "= .alwaysAllowed", "{ .alwaysAllowed }")
        self.assertEqual(intent_violations(computed), [])

    def test_phrase_check_bites(self):
        self.assertEqual(shortcuts_violations(GOOD_SHORTCUTS), [])
        self.assertTrue(shortcuts_violations(GOOD_SHORTCUTS.replace(r"Two \(.applicationName)", "Two")))
        self.assertTrue(shortcuts_violations(GOOD_SHORTCUTS.replace(r', "\(.applicationName) three"', "")))
        self.assertTrue(shortcuts_violations(GOOD_SHORTCUTS.replace("phrases:", "others:")))
        self.assertTrue(shortcuts_violations(GOOD_SHORTCUTS.replace(": AppShortcutsProvider", "")))

    def test_reach_check_bites(self):
        for name in FORBIDDEN:
            self.assertTrue(reach_violations(f"let x = {name}()"), name)
        self.assertTrue(reach_violations("try store.save(credential)"))
        self.assertTrue(reach_violations("try store.clear()"))
        self.assertEqual(reach_violations("// never AppSession, never .save(\nlet c = store.load()"), [])

    def test_entitlement_check_bites(self):
        self.assertTrue(entitlement_violations("<key>com.apple.developer.siri</key>"))
        self.assertEqual(entitlement_violations("<dict/>"), [])


class SuiteNeverSkipsTests(unittest.TestCase):
    """Source-level guard (via ast) that this module defines no skip decorator and makes no skipTest call."""

    def test_this_module_defines_no_skip_decorator_or_skipTest_call(self):
        tree = ast.parse(_read(__file__))
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                for dec in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(dec).lower(), f"{node.name} has a skip decorator")
            if isinstance(node, ast.Call):
                name = getattr(node.func, "attr", None) or getattr(node.func, "id", None)
                self.assertNotEqual(name, "skipTest", "a skipTest(...) call was found")


if __name__ == "__main__":
    unittest.main()
