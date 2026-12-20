"""Sessions tab new-content marker (iPhone and iPad): source rules no Kit test can see.

Each rule is a plain function over source text returning violations (empty == pass), with a "bites"
test on a mutated copy of the real file (each mutation is asserted to change the text).

  1. gate_violations         -- the Sessions row reads the feature gate, and the gate is `focus_activity_v1`;
  2. key_violations          -- the marker key is the host's identity, never a display label;
  3. wire_violations         -- read state never reaches the wire;
  4. off_limits_violations   -- the approval and Act files know nothing of the marker;
  5. hook_violations         -- the chat view reports "seen" from `refreshPlace` only, and stops on disappear;
  6. report_screen_violations -- the `reportsScreen` texts are exactly what they were;
  7. coalescing_violations   -- a seen toggle asks for the lists through the debounced path.

This suite must never report a skip; SuiteNeverSkipsTests guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import glob
import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
VIEWS = os.path.join(REPO_ROOT, "iOS", "Nostromo", "Views")
KIT = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit")

FOCUS_LIST = os.path.join(VIEWS, "FocusListView.swift")
CHAT_VIEW = os.path.join(VIEWS, "HostedChatView.swift")
DAEMON_STORE = os.path.join(KIT, "Store", "DaemonStore.swift")
TRACKER = os.path.join(KIT, "Activity", "SessionActivityTracker.swift")
SEEN_STORE = os.path.join(KIT, "Activity", "SessionSeenStore.swift")
CLIENT_MSG = os.path.join(KIT, "Wire", "ClientMsg.swift")
WEB_SOCKET = os.path.join(KIT, "Transport", "WebSocketClient.swift")

OFF_LIMITS = [
    os.path.join(VIEWS, "ApprovalCardView.swift"),
    os.path.join(VIEWS, "ApprovalReaderView.swift"),
    os.path.join(VIEWS, "ApprovalStallCard.swift"),
    os.path.join(KIT, "Store", "HostedChatStore.swift"),
]
OFF_LIMITS_DIRS = [os.path.join(VIEWS, "Act"), os.path.join(KIT, "Act")]

# `.reportsScreen(` as it stands on main, whitespace-normalised.
FOCUS_LIST_REPORTS = ('.reportsScreen(.list(hosts: Set(sections.filter { !$0.host.isPrimary }.map(\\.host.name)), '
                      'includesPrimary: sections.contains { $0.host.isPrimary }))')
CHAT_REPORTS = '.reportsScreen(.chat(host: host))'

ALLOWED_TYPES = {
    "activity_snapshot_request", "focus_list", "hello", "model_catalog_request", "model_defaults_request",
    "ping", "pty_detach", "pty_list", "session_attach", "session_detach", "session_list",
    "session_model_get", "subscribe",
}


def _read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def code_of(source):
    """The source without `//` comments (a `//` inside a string literal is kept)."""
    out = []
    for line in source.splitlines():
        in_string, i = False, 0
        while i < len(line):
            c = line[i]
            if c == "\\" and in_string:
                i += 2
                continue
            if c == '"':
                in_string = not in_string
            elif c == "/" and not in_string and line.startswith("//", i):
                line = line[:i]
                break
            i += 1
        out.append(line)
    return "\n".join(out)


def squash(text):
    return re.sub(r"\s+", " ", text).strip()


def balanced(code, open_index):
    """The text from `code[open_index]` (an opening bracket) through its match."""
    pairs = {"(": ")", "{": "}", "[": "]"}
    opener = code[open_index]
    depth = 0
    for i in range(open_index, len(code)):
        if code[i] == opener:
            depth += 1
        elif code[i] == pairs[opener]:
            depth -= 1
            if depth == 0:
                return code[open_index:i + 1]
    return code[open_index:]


def call_arguments(code, name):
    """The argument text of every `name(` call in `code`."""
    found = []
    for m in re.finditer(re.escape(name) + r"\(", code):
        found.append(balanced(code, m.end() - 1))
    return found


def function_body(code, name):
    m = re.search(r"func\s+" + re.escape(name) + r"\b[^{]*\{", code)
    return balanced(code, m.end() - 1) if m else ""


def property_body(code, name):
    m = re.search(r"var\s+" + re.escape(name) + r"\b[^{=]*\{", code)
    return balanced(code, m.end() - 1) if m else ""


def ios_files():
    return sorted(glob.glob(os.path.join(REPO_ROOT, "iOS", "**", "*.swift"), recursive=True))


# --------------------------------------------------------------------------
# Rules
# --------------------------------------------------------------------------

def gate_violations(focus_list_src, store_src):
    found = []
    focus = code_of(focus_list_src)
    for needed in ("store.sessionMarkersAvailable", "SessionRowMarker.make("):
        if needed not in focus:
            found.append(f"FocusListView.swift does not contain {needed}")
    store = code_of(store_src)
    if "focusActivityFeature" not in property_body(store, "sessionMarkersAvailable"):
        found.append("sessionMarkersAvailable does not read focusActivityFeature")
    if not re.search(r'static\s+let\s+focusActivityFeature\s*=\s*"focus_activity_v1"', store):
        found.append('focusActivityFeature is not "focus_activity_v1"')
    return found


def key_violations(focus_list_src, ios_sources):
    found = []
    calls = call_arguments(code_of(focus_list_src), "sessionActivityState")
    if not calls:
        found.append("FocusListView.swift never calls sessionActivityState(")
    for args in calls:
        if "section.host.id" not in args:
            found.append(f"sessionActivityState{squash(args)} does not use section.host.id")
    for path, src in ios_sources:
        code = code_of(src)
        for name in ("SessionKey", "sessionActivityState"):
            for args in call_arguments(code, name):
                if "HostNames.primary" in args or "This Mac" in args:
                    found.append(f"{os.path.basename(path)}: {name}{squash(args)} uses a display label")
    return found


def wire_violations(tracker_src, seen_src, client_msg_src, store_src, ws_src):
    found = []
    for label, src in (("SessionActivityTracker.swift", tracker_src), ("SessionSeenStore.swift", seen_src)):
        code = code_of(src)
        # `changes.send()` is the Combine subject that tells the store to redraw; any other send is a wire send.
        if re.search(r"(?<!changes\.)\bsend\(", code):
            found.append(f"{label} contains send(")
        for banned in ("DaemonTransport", "URLSession", "ClientMsg", "import SwiftUI", "import UIKit"):
            if banned in code:
                found.append(f"{label} contains {banned}")
    msg = code_of(client_msg_src)
    for banned in ("SeenMarks", "SessionSeen", "sessionActivity"):
        if banned in msg:
            found.append(f"ClientMsg.swift mentions {banned}")
    store = code_of(store_src)
    for args in call_arguments(store, "client.send"):
        if re.search(r"seen|marks|sessionActivity", args, re.IGNORECASE):
            found.append(f"client.send{squash(args)} mentions read state")
    m = re.search(r"allowedTypes\s*:\s*Set<String>\s*=\s*\[", code_of(ws_src))
    if not m:
        found.append("OutboundPolicy.allowedTypes not found")
    else:
        entries = set(re.findall(r'"([a-z_]+)"', balanced(code_of(ws_src), m.end() - 1)))
        if entries != ALLOWED_TYPES:
            found.append(f"OutboundPolicy.allowedTypes changed: {sorted(entries ^ ALLOWED_TYPES)}")
    return found


def coalescing_violations(store_src):
    """A seen toggle asks through the debounced path: one reply streaming flips a chat's place often."""
    found = []
    code = code_of(store_src)
    for hook in ("onBecameSeen", "onStoppedBeingSeen"):
        m = re.search(hook + r"\s*=\s*\{", code)
        if not m:
            found.append(f"{hook} hook not found")
        elif "requestNow(" in balanced(code, m.end() - 1):
            found.append(f"{hook} calls requestNow(); use requestSoon()")
    return found


def off_limits_violations(sources):
    found = []
    for path, src in sources:
        code = code_of(src)
        for banned in ("SessionSeen", "sessionActivity", "SessionRowMarker"):
            if banned in code:
                found.append(f"{os.path.basename(path)} mentions {banned}")
    return found


def hook_violations(chat_src):
    found = []
    code = code_of(chat_src)
    if code.count("SessionSeenRule.endOnScreen(") != 1:
        found.append("SessionSeenRule.endOnScreen( must appear exactly once")
    if "SessionSeenRule.endOnScreen(" not in function_body(code, "refreshPlace"):
        found.append("SessionSeenRule.endOnScreen( is not inside refreshPlace")
    blocks = [balanced(code, m.end() - 1) for m in re.finditer(r"\.onDisappear\s*\{", code)]
    if not any("seen.stop()" in block for block in blocks):
        found.append("seen.stop() is not inside an .onDisappear")
    return found


def report_screen_violations(focus_list_src, chat_src):
    found = []
    for label, src, want in (("FocusListView.swift", focus_list_src, FOCUS_LIST_REPORTS),
                             ("HostedChatView.swift", chat_src, CHAT_REPORTS)):
        code = code_of(src)
        calls = [squash(".reportsScreen" + args) for args in call_arguments(code, ".reportsScreen")]
        if calls != [want]:
            found.append(f"{label}: .reportsScreen calls are {calls}, expected [{want!r}]")
    return found


# --------------------------------------------------------------------------
# Tests on the real tree
# --------------------------------------------------------------------------

def _off_limit_sources():
    paths = list(OFF_LIMITS)
    for directory in OFF_LIMITS_DIRS:
        paths += sorted(glob.glob(os.path.join(directory, "**", "*.swift"), recursive=True))
    return [(p, _read(p)) for p in paths if os.path.exists(p)]


def _ios_sources():
    return [(p, _read(p)) for p in ios_files()]


class RealTreeTests(unittest.TestCase):
    def test_gate(self):
        self.assertEqual(gate_violations(_read(FOCUS_LIST), _read(DAEMON_STORE)), [])

    def test_key(self):
        self.assertEqual(key_violations(_read(FOCUS_LIST), _ios_sources()), [])

    def test_wire(self):
        self.assertEqual(wire_violations(_read(TRACKER), _read(SEEN_STORE), _read(CLIENT_MSG),
                                         _read(DAEMON_STORE), _read(WEB_SOCKET)), [])

    def test_off_limits(self):
        self.assertEqual(off_limits_violations(_off_limit_sources()), [])

    def test_coalescing(self):
        self.assertEqual(coalescing_violations(_read(DAEMON_STORE)), [])

    def test_hooks(self):
        self.assertEqual(hook_violations(_read(CHAT_VIEW)), [])

    def test_report_screen_text(self):
        self.assertEqual(report_screen_violations(_read(FOCUS_LIST), _read(CHAT_VIEW)), [])


# --------------------------------------------------------------------------
# Bites: each rule fails on a mutated copy of the real file
# --------------------------------------------------------------------------

def mutated(source, old, new):
    out = source.replace(old, new, 1)
    assert out != source, f"mutation did not change the text: {old!r}"
    return out


class BitesTests(unittest.TestCase):
    def test_gate_bites_without_the_availability_read(self):
        src = mutated(_read(FOCUS_LIST), "store.sessionMarkersAvailable", "true")
        self.assertTrue(gate_violations(src, _read(DAEMON_STORE)))

    def test_gate_bites_on_a_changed_feature_name(self):
        store = mutated(_read(DAEMON_STORE), '"focus_activity_v1"', '"focus_activity_v2"')
        self.assertTrue(gate_violations(_read(FOCUS_LIST), store))

    def test_gate_bites_when_the_availability_ignores_the_feature(self):
        store = mutated(_read(DAEMON_STORE),
                        "connected && client.connected && client.features.contains(Self.focusActivityFeature)",
                        "connected && client.connected")
        self.assertTrue(gate_violations(_read(FOCUS_LIST), store))

    def test_key_bites_on_a_display_label(self):
        src = mutated(_read(FOCUS_LIST), "sessionActivityState(host: section.host.id, tag: meta.tag)", "sessionActivityState(host: HostNames.primary, tag: meta.tag)")
        self.assertTrue(key_violations(src, [(FOCUS_LIST, src)]))

    def test_key_bites_on_a_host_name_for_the_primary(self):
        src = mutated(_read(FOCUS_LIST), "sessionActivityState(host: section.host.id, tag: meta.tag)", "sessionActivityState(host: section.host.name, tag: meta.tag)")
        self.assertTrue(key_violations(src, [(FOCUS_LIST, src)]))

    def test_key_bites_on_a_label_in_another_ios_file(self):
        extra = [("Other.swift", 'let k = SessionKey(host: "This Mac", tag: t)')]
        self.assertTrue(key_violations(_read(FOCUS_LIST), extra))

    def test_wire_bites_on_a_send_in_the_tracker(self):
        src = mutated(_read(TRACKER), "public func wipe() {", "public func wipe() { client.send(1)")
        self.assertTrue(wire_violations(src, _read(SEEN_STORE), _read(CLIENT_MSG), _read(DAEMON_STORE), _read(WEB_SOCKET)))

    def test_wire_bites_on_swiftui_in_the_store(self):
        src = mutated(_read(SEEN_STORE), "import Foundation", "import Foundation\nimport SwiftUI")
        self.assertTrue(wire_violations(_read(TRACKER), src, _read(CLIENT_MSG), _read(DAEMON_STORE), _read(WEB_SOCKET)))

    def test_wire_bites_on_a_seen_message(self):
        src = _read(CLIENT_MSG) + "\nstruct ClientSessionSeen: Encodable { let marks: SeenMarks }\n"
        self.assertTrue(wire_violations(_read(TRACKER), _read(SEEN_STORE), src, _read(DAEMON_STORE), _read(WEB_SOCKET)))

    def test_wire_bites_on_a_send_naming_read_state(self):
        src = mutated(_read(DAEMON_STORE), "client.send(host.isEmpty ? ClientSessionList() : ClientSessionList(host: host))",
                      "client.send(ClientSessionList(seen: sessionActivity.states))")
        self.assertTrue(wire_violations(_read(TRACKER), _read(SEEN_STORE), _read(CLIENT_MSG), src, _read(WEB_SOCKET)))

    def test_wire_bites_on_a_new_allowed_type(self):
        src = mutated(_read(WEB_SOCKET), '"session_list",', '"session_list",\n        "session_seen",')
        self.assertTrue(wire_violations(_read(TRACKER), _read(SEEN_STORE), _read(CLIENT_MSG), _read(DAEMON_STORE), src))

    def test_coalescing_bites_on_an_immediate_request_from_a_seen_toggle(self):
        src = mutated(_read(DAEMON_STORE), "onStoppedBeingSeen = { [weak self] _ in self?.sessionListRefresher.requestSoon() }",
                      "onStoppedBeingSeen = { [weak self] _ in self?.sessionListRefresher.requestNow() }")
        self.assertTrue(coalescing_violations(src))
        src = mutated(_read(DAEMON_STORE), "onBecameSeen = { [weak self] _ in self?.sessionListRefresher.requestSoon() }",
                      "onBecameSeen = { [weak self] _ in self?.sessionListRefresher.requestNow() }")
        self.assertTrue(coalescing_violations(src))

    def test_off_limits_bites(self):
        path = OFF_LIMITS[0]
        src = _read(path) + "\n// not a comment-only mention:\nlet x = SessionRowMarker.none\n"
        self.assertTrue(off_limits_violations([(path, src)]))

    def test_hooks_bite_when_the_call_moves_out_of_refreshPlace(self):
        src = mutated(_read(CHAT_VIEW),
                      "seen.endOnScreen = SessionSeenRule.endOnScreen(place: place, content: tracker.content, visible: visibleArea)",
                      "_ = 0")
        src += "\nfunc other() { _ = SessionSeenRule.endOnScreen(place: .atEnd, content: .null, visible: .null) }\n"
        self.assertTrue(hook_violations(src))

    def test_hooks_bite_on_a_second_call(self):
        src = _read(CHAT_VIEW).replace(
            "tracker.place = place\n",
            "tracker.place = place\n        _ = SessionSeenRule.endOnScreen(place: place, content: .null, visible: .null)\n", 1)
        self.assertTrue(hook_violations(src))

    def test_hooks_bite_without_the_stop(self):
        src = mutated(_read(CHAT_VIEW), ".onDisappear { seen.stop() }", ".onDisappear { }")
        self.assertTrue(hook_violations(src))

    def test_report_screen_bites_on_a_changed_chat_report(self):
        src = mutated(_read(CHAT_VIEW), ".reportsScreen(.chat(host: host))", ".reportsScreen(.chat(host: HostNames.primary))")
        self.assertTrue(report_screen_violations(_read(FOCUS_LIST), src))

    def test_report_screen_bites_on_a_changed_list_report(self):
        src = mutated(_read(FOCUS_LIST), "includesPrimary: sections.contains { $0.host.isPrimary }", "includesPrimary: true")
        self.assertTrue(report_screen_violations(src, _read(CHAT_VIEW)))


class SuiteNeverSkipsTests(unittest.TestCase):
    """Source-level guard (via ast, so this docstring may name what it forbids) that this module
    defines no skip decorator and makes no skipTest call."""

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
