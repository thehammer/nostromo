"""Source policy for the iOS approval glue (device approvals, slice 2c): five scans over the app's sources.

A tapped approval notification only NAVIGATES, and only to a chat the person could open by hand. The
rules live in Kit's `ApprovalRoute`; the app must not route around them. Checkable as text:

1. The app registers push with `approvals: true` (and keeps `nse: true`).
2. `PushAppDelegate.didReceive` hands the payload to `.tap(payload)` and never sets `.tapped` or
   presents the item sheet itself.
3. `AppSession` builds its route context only through `ApprovalRoute.Context.make(` (never from raw
   `hostedFocuses` / `store.focuses`) and has no `onPrimary` (no "this one is on the primary" shortcut).
4. A session's chat is only ever pushed onto the SESSIONS tab's own stack, never the Queue's:
   a. in `struct SessionsTab` the approval chat opens only `HostedChatView(host: target.host` and never
      `DynamicFocusView`;
   b. `struct QueueTab` names no `ApprovalChatTarget`, `HostedChatView(` or `FocusScreen(` at all (the Queue
      is where Mother jobs live).
5. `NostromoApp.swift` builds `ApprovalChatTarget(` only inside `apply(` (the one place a route is carried
   out), and nothing assigns `queuePath = NavigationPath([...])`.

Each check is a plain function over source text returning violations (empty == pass), with a companion
"bites" test on synthetic input. Comments are stripped first. This suite must never report a skip.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
APP_DIR = os.path.join(REPO_ROOT, "iOS", "Nostromo")
APP_SESSION = os.path.join(APP_DIR, "AppSession.swift")
PUSH_DELEGATE = os.path.join(APP_DIR, "PushAppDelegate.swift")
APP_MAIN = os.path.join(APP_DIR, "NostromoApp.swift")


def _read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def _strip_comments(source):
    """Drop `//` and `/* */` comments, leaving string literals alone."""
    out, i, n = [], 0, len(source)
    while i < n:
        two = source[i : i + 2]
        if two == "//":
            while i < n and source[i] != "\n":
                i += 1
        elif two == "/*":
            end = source.find("*/", i + 2)
            i = n if end < 0 else end + 2
        elif source[i] == '"':
            j = i + 1
            while j < n and source[j] != '"':
                j += 2 if source[j] == "\\" else 1
            out.append(source[i : j + 1])
            i = j + 1
        else:
            out.append(source[i])
            i += 1
    return "".join(out)


def _balanced(source, open_index, open_ch="(", close_ch=")"):
    """The text from `open_index` (at an opening bracket) to its match, inclusive; None if unbalanced."""
    depth = 0
    for i in range(open_index, len(source)):
        if source[i] == open_ch:
            depth += 1
        elif source[i] == close_ch:
            depth -= 1
            if depth == 0:
                return source[open_index : i + 1]
    return None


def capability_violations(source):
    src = _strip_comments(source)
    calls = [m.start() for m in re.finditer(r"PushCapabilitiesWire\(", src)]
    if not calls:
        return ["no PushCapabilitiesWire( in AppSession.swift"]
    violations = []
    for start in calls:
        args = _balanced(src, src.index("(", start)) or ""
        if not re.search(r"\bapprovals:\s*true\b", args):
            violations.append("PushCapabilitiesWire( without `approvals: true`: " + args)
        if not re.search(r"\bnse:\s*true\b", args):
            violations.append("PushCapabilitiesWire( without `nse: true`: " + args)
    return violations


def did_receive_violations(source):
    src = _strip_comments(source)
    m = re.search(r"func\s+userNotificationCenter\([^)]*didReceive\s+response[^{]*\{", src)
    if not m:
        return ["no didReceive response handler in PushAppDelegate.swift"]
    body = _balanced(src, m.end() - 1, "{", "}") or ""
    violations = []
    if not re.search(r"\.tap\(\s*payload\s*(,\s*action:\s*\w+\s*)?\)", body):
        violations.append("didReceive does not call .tap(payload)")
    if re.search(r"\.tapped\b", body):
        violations.append("didReceive touches .tapped")
    if re.search(r"\.sheet\(|presentItem|itemSheet|\.item\s*=|selectedItem\s*=", body):
        violations.append("didReceive presents the item sheet itself")
    return violations


def session_context_violations(source):
    src = _strip_comments(source)
    violations = []
    if re.search(r"\bonPrimary\b", src):
        violations.append("AppSession names onPrimary")
    if not re.search(r"ApprovalRoute\.Context\.make\(", src):
        violations.append("AppSession never builds its context with ApprovalRoute.Context.make(")
    for m in re.finditer(r"ApprovalRoute\.Context\(", src):
        # Only the empty "store not ready" context may be built by hand: it names no session at all.
        args = _balanced(src, m.end() - 1) or ""
        if not re.fullmatch(r"\(\s*waiting:\s*\[\s*\]\s*,\s*connected:\s*false\s*\)", args):
            violations.append("AppSession builds ApprovalRoute.Context" + args + " directly")
    for raw in (r"\bhostedFocuses\b", r"\bstore\.focuses\b"):
        for m in re.finditer(raw, src):
            # The raw map may only be handed to Context.make(...) as `hostedFocuses: store.hostedFocuses`.
            line_start = src.rfind("\n", 0, m.start()) + 1
            line = src[line_start : src.find("\n", m.end())]
            if re.fullmatch(r"\s*hostedFocuses:\s*store\.hostedFocuses,?\s*", line) and raw.endswith("hostedFocuses\\b"):
                continue
            violations.append("AppSession reads raw focuses: " + line.strip())
    return violations


def _struct_body(src, name):
    m = re.search(r"struct\s+%s\b[^{]*\{" % re.escape(name), src)
    if not m:
        return None
    return _balanced(src, m.end() - 1, "{", "}") or ""


def sessions_chat_violations(source):
    src = _strip_comments(source)
    body = _struct_body(src, "SessionsTab")
    if body is None:
        return ["no SessionsTab in NostromoApp.swift"]
    violations = []
    if "HostedChatView(host: target.host" not in body:
        violations.append("SessionsTab chat does not open HostedChatView(host: target.host")
    if re.search(r"\bDynamicFocusView\b", body):
        violations.append("SessionsTab opens DynamicFocusView for an approval target")
    return violations


def queue_no_chat_violations(source):
    src = _strip_comments(source)
    body = _struct_body(src, "QueueTab")
    if body is None:
        return ["no QueueTab in NostromoApp.swift"]
    violations = []
    if re.search(r"\bApprovalChatTarget\b", body):
        violations.append("QueueTab names ApprovalChatTarget")
    if re.search(r"\bHostedChatView\s*\(", body):
        violations.append("QueueTab opens HostedChatView(")
    if re.search(r"\bFocusScreen\s*\(", body):
        violations.append("QueueTab opens FocusScreen(")
    return violations


def chat_target_violations(source):
    src = _strip_comments(source)
    violations = []
    apply_bodies = []
    for m in re.finditer(r"func\s+apply\s*(?:<[^>\n]*>)?\(", src):
        params = _balanced(src, m.end() - 1) or ""
        brace = src.find("{", m.end() - 1 + len(params))
        body_start = brace
        if brace >= 0:
            body = _balanced(src, brace, "{", "}")
            if body is not None:
                apply_bodies.append((brace, brace + len(body)))
    if not apply_bodies:
        violations.append("no func apply( in NostromoApp.swift (the one place a route is carried out)")
    builds = [m.start() for m in re.finditer(r"\bApprovalChatTarget\s*\(", src)]
    if apply_bodies and not any(a <= b < z for b in builds for a, z in apply_bodies):
        violations.append("apply( never builds an ApprovalChatTarget(")
    for b in builds:
        if not any(a <= b < z for a, z in apply_bodies):
            line = src[src.rfind("\n", 0, b) + 1 : src.find("\n", b)]
            violations.append("ApprovalChatTarget( built outside apply(: " + line.strip())
    for m in re.finditer(r"\bqueuePath\s*=\s*NavigationPath\(\s*\[", src):
        line = src[src.rfind("\n", 0, m.start()) + 1 : src.find("\n", m.end())]
        violations.append("queuePath is seeded with a chat: " + line.strip())
    return violations


class ApprovalGluePolicyTests(unittest.TestCase):
    def test_app_registers_push_with_approvals_and_nse(self):
        self.assertEqual(capability_violations(_read(APP_SESSION)), [])

    def test_notification_tap_only_hands_the_payload_to_the_model(self):
        self.assertEqual(did_receive_violations(_read(PUSH_DELEGATE)), [])

    def test_app_session_builds_its_route_context_only_through_the_kit(self):
        self.assertEqual(session_context_violations(_read(APP_SESSION)), [])

    def test_sessions_tab_approval_chat_is_always_the_hosted_chat(self):
        self.assertEqual(sessions_chat_violations(_read(APP_MAIN)), [])

    def test_queue_tab_owns_no_session_chat(self):
        self.assertEqual(queue_no_chat_violations(_read(APP_MAIN)), [])

    def test_an_approval_chat_target_is_built_only_where_a_route_is_applied(self):
        self.assertEqual(chat_target_violations(_read(APP_MAIN)), [])


class ApprovalGluePolicyBiteTests(unittest.TestCase):
    """Each check fails on the swap it exists to catch."""

    def test_capabilities_bite(self):
        ok = "let p = PushCapabilitiesWire(nse: true, approvals: true)"
        self.assertEqual(capability_violations(ok), [])
        self.assertTrue(capability_violations(ok.replace("approvals: true", "approvals: false")))
        self.assertTrue(capability_violations("let p = PushCapabilitiesWire(nse: true)"))
        self.assertTrue(capability_violations(ok.replace("nse: true", "nse: false")))
        self.assertTrue(capability_violations("// PushCapabilitiesWire(nse: true, approvals: true)"))

    def test_did_receive_bites(self):
        ok = ("func userNotificationCenter(_ c: UNUserNotificationCenter, didReceive response: UNNotificationResponse)"
              " async { await MainActor.run { PushCoordinator.shared.model?.tap(payload) } }")
        self.assertEqual(did_receive_violations(ok), [])
        self.assertTrue(did_receive_violations(ok.replace(".tap(payload)", ".approvalTapped = payload")))
        self.assertTrue(did_receive_violations(ok.replace(".tap(payload)", ".tap(payload); model?.tapped = item")))
        self.assertTrue(did_receive_violations(ok.replace(".tap(payload)", ".tap(payload); model?.itemSheet = x")))

    def test_session_context_bites(self):
        ok = ("let c = ApprovalRoute.Context.make(hosts: h, approvalRows: r,\n"
              "    hostedFocuses: store.hostedFocuses,\n    connected: true)")
        self.assertEqual(session_context_violations(ok), [])
        self.assertTrue(session_context_violations(ok + "\nlet onPrimary = true"))
        self.assertTrue(session_context_violations(ok + "\nlet c2 = ApprovalRoute.Context(waiting: [], connected: true)"))
        self.assertEqual(session_context_violations(
            ok + "\nguard let s else { return ApprovalRoute.Context(waiting: [], connected: false) }"), [])
        self.assertTrue(session_context_violations(
            ok + "\nlet c3 = ApprovalRoute.Context(waiting: [], focuses: all, connected: false)"))
        self.assertTrue(session_context_violations(ok + "\nlet f = store.focuses.keys"))
        self.assertTrue(session_context_violations(ok + "\nlet f = store.hostedFocuses.flatMap { $0 }"))
        self.assertTrue(session_context_violations("let c = 1"))

    def test_sessions_chat_bites(self):
        ok = "struct SessionsTab: View { func chat(_ target: T) -> some View { HostedChatView(host: target.host, tag: t) } }"
        self.assertEqual(sessions_chat_violations(ok), [])
        self.assertTrue(sessions_chat_violations(ok.replace("HostedChatView(host: target.host", "HostedChatView(host: h")))
        self.assertTrue(sessions_chat_violations(ok.replace("} }", "DynamicFocusView(tag: t) } }")))
        self.assertTrue(sessions_chat_violations("struct QueueTab: View { HostedChatView(host: target.host, tag: t) }"))
        self.assertTrue(sessions_chat_violations("// struct SessionsTab: View { HostedChatView(host: target.host) }"))

    def test_queue_no_chat_bites(self):
        ok = "struct QueueTab: View { var body: some View { MotherQueueView() } }\nstruct SessionsTab: View { HostedChatView(host: target.host, tag: t) }"
        self.assertEqual(queue_no_chat_violations(ok), [])
        for named in ("ApprovalChatTarget", "HostedChatView(host: h, tag: t)", "FocusScreen(tag: t)"):
            bad = ok.replace("MotherQueueView()", "MotherQueueView().navigationDestination(for: " + named + ")")
            self.assertTrue(queue_no_chat_violations(bad), named)
        self.assertTrue(queue_no_chat_violations("struct SessionsTab: View {}"))

    def test_chat_target_bites(self):
        ok = ("struct ApprovalChatTarget: Hashable { let host: String }\n"
              "struct ContentView: View {\n"
              "    private func apply(_ route: TabRoute) {\n"
              "        sessionsPath = NavigationPath([ApprovalChatTarget(host: h)])\n"
              "    }\n"
              "}")
        self.assertEqual(chat_target_violations(ok), [])
        outside = ok.replace("    }\n}", "    }\n    private func open() { x = ApprovalChatTarget(host: h) }\n}")
        self.assertTrue(chat_target_violations(outside))
        self.assertTrue(chat_target_violations(ok + "\nlet t = ApprovalChatTarget(host: h)"))
        self.assertTrue(chat_target_violations(ok.replace("sessionsPath =", "queuePath =")))
        self.assertTrue(chat_target_violations(ok + "\nfunc f() { queuePath = NavigationPath([x]) }"))
        self.assertTrue(chat_target_violations(ok.replace("func apply(", "func carryOut(")))
        self.assertTrue(chat_target_violations(ok.replace("ApprovalChatTarget(host: h)", "x")))
        self.assertTrue(chat_target_violations(ok.replace("    }\n}", "    }\n}") + "\n// apply( builds it"
                                               + "\nfunc g() { queuePath = NavigationPath([ApprovalChatTarget(host: h)]) }"))


if __name__ == "__main__":
    unittest.main()
