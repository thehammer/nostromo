"""Source policy for the Siri App Intents: "What needs me", jobs, and reviews waiting.

  1. `Intents/NeedsMeIntent.swift` (`NeedsMeIntent`, `JobsIntent`, `ReviewsIntent`: `AppIntent`) and `Intents/NostromoShortcuts.swift`
     (`NostromoShortcuts: AppShortcutsProvider`) are compiled by the Nostromo app target and no other.
  2. Each intent answers without opening the app (`openAppWhenRun` false) and on a locked phone
     (`authenticationPolicy` `.alwaysAllowed`; the sentence holds counts only).
  3. Every spoken phrase names the app with `\\(.applicationName)`, and each intent's AppShortcut has
     at least three. Jobs and reviews are asked of their own client calls, and reviews reads the
     stored "review notifications off" switch.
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
INTENT_NAMES = ("NeedsMeIntent", "JobsIntent", "ReviewsIntent")
NEW_PHRASES = tuple(p.replace("X", "\\(.applicationName)") for p in (
    "How are my jobs in X", "What jobs are running in X", "X jobs",
    "Any PRs waiting on me in X", "Any reviews waiting on me in X", "X reviews"))
# What each intent's body must name to ask its own question.
WIRING = {"JobsIntent": (r"\.askJobs\s*\(",),
          "ReviewsIntent": (r"\.askReviews\s*\(", r"\breviewNotificationsOff\b")}
OPENS_APP = ("ForegroundContinuableIntent", "requestToContinueInForeground", "needsToContinueInForegroundError",
             "OpensIntent", "OpenURLIntent")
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


def _enclosed(code, i, opener, closer):
    """The text from `i` (just past an `opener`) to its matching `closer`, string literals skipped over."""
    depth, start = 1, i
    while i < len(code):
        literal = _STRING_RE.match(code, i)
        if literal:
            i = literal.end()
            continue
        depth += {opener: 1, closer: -1}.get(code[i], 0)
        if depth == 0:
            break
        i += 1
    return code[start:i]


def struct_body(code, name):
    """The body of `struct name: ... AppIntent`, or None."""
    m = re.search(r"\bstruct\s+%s\s*:[^{]*\bAppIntent\b[^{]*\{" % name, code)
    return _enclosed(code, m.end(), "{", "}") if m else None


def intent_violations(source, names=INTENT_NAMES):
    code = strip_comments(source)
    problems = [f"opens the app: names {word}" for word in OPENS_APP if re.search(r"\b%s\b" % word, code)]
    for name in names:
        body = struct_body(code, name)
        if body is None:
            problems.append(f"no `struct {name}: AppIntent`")
            continue
        if not _declared(body, "openAppWhenRun", "false") or _declared(body, "openAppWhenRun", "true"):
            problems.append(f"{name}: openAppWhenRun is not declared false")
        if not _declared(body, "authenticationPolicy", r"(?:IntentAuthenticationPolicy)?\.alwaysAllowed"):
            problems.append(f"{name}: authenticationPolicy is not .alwaysAllowed")
    return problems


def wiring_violations(source):
    code = strip_comments(source)
    return [f"{name} does not use {pattern}" for name, patterns in WIRING.items() for pattern in patterns
            if not re.search(pattern, struct_body(code, name) or "")]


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


def phrases_by_intent(source):
    """{intent name: the phrase literals of every `AppShortcut(...)` made for it}."""
    code = strip_comments(source)
    out = {}
    for m in re.finditer(r"\bAppShortcut\s*\(", code):
        call = _enclosed(code, m.end(), "(", ")")
        intent = re.search(r"\bintent\s*:\s*(\w+)\s*\(", call)
        if intent:
            out.setdefault(intent.group(1), []).extend(phrase_literals(call))
    return out


def shortcuts_violations(source, names=INTENT_NAMES):
    problems = []
    if not re.search(r"\bstruct\s+NostromoShortcuts\s*:[^{]*\bAppShortcutsProvider\b", strip_comments(source)):
        problems.append("no `struct NostromoShortcuts: AppShortcutsProvider`")
    by_intent = phrases_by_intent(source)
    for name in names:
        count = len(by_intent.get(name, []))
        if count < MIN_PHRASES:
            problems.append(f"{name}: {count} phrase literals, at least {MIN_PHRASES} needed")
    problems.extend(f"phrase without {APP_NAME}: {p!r}" for p in phrase_literals(source) if APP_NAME not in p)
    return problems


# ── Reach and entitlements ────────────────────────────────────────────────────

def reach_violations(source):
    code = strip_comments(source)
    problems = [f"names {name}" for name in FORBIDDEN if re.search(r"\b%s\b" % name, code)]
    problems.extend(f"calls .{verb}(" for verb in ("save", "clear") if re.search(r"\.%s\s*\(" % verb, code))
    if re.search(r"\.reviewNotificationsOff\s*=(?!=)", code):
        problems.append("writes the review notifications switch")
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

    def test_every_intent_answers_in_place_even_when_the_phone_is_locked(self):
        self.assertEqual(intent_violations(self._source(INTENT)), [])

    def test_every_phrase_names_the_app_and_each_intent_has_at_least_three(self):
        self.assertEqual(shortcuts_violations(self._source(SHORTCUTS)), [])

    def test_the_jobs_and_reviews_phrases_are_offered(self):
        offered = phrase_literals(self._source(SHORTCUTS))
        self.assertEqual([p for p in NEW_PHRASES if p not in offered], [])

    def test_jobs_and_reviews_ask_their_own_question(self):
        self.assertEqual(wiring_violations(self._source(INTENT)), [])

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


def _intent(name, extra=""):
    return f"""
struct {name}: AppIntent {{
    static var openAppWhenRun: Bool = false
    static let authenticationPolicy: IntentAuthenticationPolicy = .alwaysAllowed
    func perform() async throws {{ {extra} }}
}}
"""


GOOD_INTENTS = {
    "NeedsMeIntent": _intent("NeedsMeIntent"),
    "JobsIntent": _intent("JobsIntent", "_ = await client.askJobs()"),
    "ReviewsIntent": _intent("ReviewsIntent",
                             "_ = await client.askReviews(reviewsOff: state.reviewNotificationsOff)"),
}
GOOD_INTENT = "".join(GOOD_INTENTS.values())


def _shortcut(name):
    return (f'        AppShortcut(intent: {name}(),\n'
            f'                    phrases: ["{name} one \\(.applicationName)", "{name} two \\(.applicationName)",\n'
            f'                              "\\(.applicationName) {name}"],\n'
            f'                    shortTitle: "t", systemImageName: "bell")\n')


GOOD_SHORTCUTS = ("struct NostromoShortcuts: AppShortcutsProvider {\n"
                  "    static var appShortcuts: [AppShortcut] {\n"
                  + "".join(_shortcut(n) for n in INTENT_NAMES) + "    }\n}\n")


class ChecksBiteTests(unittest.TestCase):
    A = ("Nostromo/Intents/A.swift",)

    def test_membership_passes_only_for_the_app_target_alone(self):
        self.assertEqual(membership_violations(_project(["B1"], []), self.A), [])
        self.assertTrue(membership_violations(_project([], []), self.A))
        self.assertTrue(membership_violations(_project([], ["B1"]), self.A))
        self.assertTrue(membership_violations(_project(["B1"], ["B1"]), self.A))

    def test_intent_check_bites_for_each_intent_alone(self):
        self.assertEqual(intent_violations(GOOD_INTENT), [])
        breakages = (("= false", "= true"), (".alwaysAllowed", ".requiresAuthentication"),
                     ("    static var openAppWhenRun", "    // static var openAppWhenRun"),
                     (": AppIntent", ""))
        for name, block in GOOD_INTENTS.items():
            for old, new in breakages:
                with self.subTest(intent=name, change=new):
                    self.assertIn(old, block)
                    problems = intent_violations(GOOD_INTENT.replace(block, block.replace(old, new)))
                    self.assertTrue(problems)
                    self.assertTrue(all(name in p for p in problems), problems)
            with self.subTest(intent=name, change="removed"):
                self.assertTrue(intent_violations(GOOD_INTENT.replace(block, "")))

    def test_intent_check_bites_on_an_intent_that_brings_the_app_forward(self):
        for word in OPENS_APP:
            self.assertTrue(intent_violations(GOOD_INTENT + f"extension JobsIntent: {word} {{}}"), word)

    def test_intent_check_accepts_computed_properties(self):
        computed = GOOD_INTENT.replace("Bool = false", "Bool { false }").replace(
            "= .alwaysAllowed", "{ .alwaysAllowed }")
        self.assertEqual(intent_violations(computed), [])

    def test_wiring_check_bites(self):
        self.assertEqual(wiring_violations(GOOD_INTENT), [])
        self.assertTrue(wiring_violations(GOOD_INTENT.replace(".askJobs(", ".ask(")))
        self.assertTrue(wiring_violations(GOOD_INTENT.replace(".askReviews(", ".ask(")))
        self.assertTrue(wiring_violations(GOOD_INTENT.replace("state.reviewNotificationsOff", "false")))

    def test_phrase_check_bites_for_each_intent_alone(self):
        self.assertEqual(shortcuts_violations(GOOD_SHORTCUTS), [])
        for name in INTENT_NAMES:
            with self.subTest(intent=name):
                unnamed = GOOD_SHORTCUTS.replace(rf"{name} two \(.applicationName)", "two")
                self.assertTrue(shortcuts_violations(unnamed))
                two = GOOD_SHORTCUTS.replace(rf'"\(.applicationName) {name}"', "")
                self.assertNotEqual(two, GOOD_SHORTCUTS)
                self.assertEqual(len(shortcuts_violations(two)), 1)
                self.assertTrue(shortcuts_violations(GOOD_SHORTCUTS.replace(_shortcut(name), "")))
        self.assertTrue(shortcuts_violations(GOOD_SHORTCUTS.replace("phrases:", "others:")))
        self.assertTrue(shortcuts_violations(GOOD_SHORTCUTS.replace(": AppShortcutsProvider", "")))

    def test_reach_check_bites(self):
        for name in FORBIDDEN:
            self.assertTrue(reach_violations(f"let x = {name}()"), name)
        self.assertTrue(reach_violations("try store.save(credential)"))
        self.assertTrue(reach_violations("try store.clear()"))
        self.assertTrue(reach_violations("state.reviewNotificationsOff = true"))
        self.assertEqual(reach_violations("let off = state.reviewNotificationsOff == true"), [])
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
