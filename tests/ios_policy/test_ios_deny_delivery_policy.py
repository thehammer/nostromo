"""How the Deny-only confirm (N1) gets on screen, pinned as source scans.

A notification's Deny action only ASKS for the confirm; nothing is signed until its button. These rules keep the
delivery honest:

1. A second Deny while one is held or on screen is ignored (`DenyDelivery.accepts`), never swapped in.
2. The one place the sheet's state is set is `deliverDeny`, which goes through `DenyDelivery.decide` (hold for a
   prompt, close other sheets first, drop a stale request); the notification sink only sets the PENDING request.
3. The Deny confirm resolves its session with `resolveDenyTarget` (the session the primary named for THIS item), never
   with the tap's `resolveApprovalRoute` guess.
"""

import os
import re
import unittest

import test_ios_act_view_rules as av

SESSION_FILE = os.path.join(av.APP_DIR, "AppSession.swift")
CONFIRM_FILE = os.path.join(av.VIEWS, "DenyConfirmView.swift")


def sink_violations(session_source):
    code = av.code_of(session_source)
    out = []
    sink = re.search(r"denyWatch\s*=\s*push\.\$denyRequested[^\n]*\{[^\n]*\n(?P<body>.*?)\n        \}", code, re.S)
    if not sink:
        return ["no denyWatch sink: the scan is stale"]
    body = sink.group("body")
    if not re.search(r"guard\s+let\s+self\s*,\s*DenyDelivery\.accepts\(\s*held:\s*self\.denyPending\s*!=\s*nil\s*,\s*onScreen:\s*self\.denyRequest\s*!=\s*nil\s*\)", body):
        out.append("the Deny sink does not ignore a second Deny with DenyDelivery.accepts(held:onScreen:)")
    if re.search(r"\.denyRequest\s*=", body):
        out.append("the Deny sink presents the sheet itself, past the delivery rules")
    if not re.search(r"\.denyPending\s*=", body):
        out.append("the Deny sink does not set the pending request")
    return out


def delivery_violations(app_source):
    code = av.code_of(app_source)
    out = []
    fn = re.search(r"func\s+deliverDeny\(\)\s*\{", code)
    if not fn:
        return ["no deliverDeny(): the scan is stale"]
    body = code[fn.end() - 1:av.balanced(code, fn.end() - 1)]
    if not re.search(r"DenyDelivery\.decide\(", body):
        out.append("deliverDeny does not use DenyDelivery.decide")
    for needed in (r"appActive:\s*scenePhase\s*==\s*\.active", r"criticalPromptActive:\s*criticalPromptActive",
                   r"otherSheetUp:\s*decisionSheetUp"):
        if not re.search(needed, body):
            out.append("deliverDeny does not pass %s" % needed)
    for case in ("expired", "hold", "dismissSheetsFirst", "present"):
        if not re.search(r"case\s+\.%s\b" % case, body):
            out.append("deliverDeny does not handle .%s" % case)
    sets = [m.start() for m in re.finditer(r"session\.denyRequest\s*=(?!=)", code)]
    inside = [i for i in sets if fn.start() <= i < fn.start() + len(body) + (fn.end() - fn.start())]
    if len(sets) != 1 or len(inside) != 1:
        out.append("the Deny sheet's state is set outside deliverDeny (%d places)" % len(sets))
    for trigger in (r"\.onChange\(of:\s*session\.denyPending\)", r"\.onChange\(of:\s*scenePhase\)(?:(?!\.onChange).)*deliverDeny\(\)",
                    r"\.onChange\(of:\s*decisionSheetUp\)"):
        if not re.search(trigger, code, re.S):
            out.append("nothing re-checks a held Deny on %s" % trigger)
    return out


def target_violations(confirm_source):
    code = av.code_of(confirm_source)
    out = []
    if not re.search(r"\.resolveDenyTarget\(", code):
        out.append("the Deny confirm does not resolve its session with resolveDenyTarget")
    if re.search(r"resolveApprovalRoute|ApprovalRoute\.resolve|withoutTag", code):
        out.append("the Deny confirm uses the tap's route (a guess) to find its session")
    return out


class RealTreeTests(unittest.TestCase):
    def test_a_second_deny_is_ignored_and_the_sink_only_sets_the_pending_request(self):
        self.assertEqual(sink_violations(av._read(SESSION_FILE)), [])

    def test_the_sheet_is_presented_only_by_deliverDeny_under_the_delivery_rules(self):
        self.assertEqual(delivery_violations(av._read(av.APP_FILE)), [])

    def test_the_confirm_finds_its_session_only_through_the_target_the_primary_named(self):
        self.assertEqual(target_violations(av._read(CONFIRM_FILE)), [])


class BitesTests(unittest.TestCase):
    def test_MUTATION_a_second_deny_replaces_the_one_in_progress(self):
        mutated = av.mutate(SESSION_FILE, "guard let self, DenyDelivery.accepts(", "guard let self, true || DenyDelivery.accepts(")
        self.assertTrue(sink_violations(mutated))

    def test_bites_when_the_sink_presents_the_sheet_directly(self):
        mutated = av.mutate(SESSION_FILE, "self.denyPending = DenyRequest(payload: payload, since: Date())",
                            "self.denyRequest = DenyRequest(payload: payload, since: Date())")
        self.assertTrue(sink_violations(mutated))

    def test_bites_when_deliverDeny_skips_the_rules(self):
        for old, new in (("DenyDelivery.decide(", "DenyDelivery.other("), ("criticalPromptActive: criticalPromptActive", "criticalPromptActive: false"),
                         ("appActive: scenePhase == .active", "appActive: true")):
            mutated = av.mutate(av.APP_FILE, old, new)
            self.assertTrue(delivery_violations(mutated), old)

    def test_bites_when_the_sheet_is_presented_from_another_place(self):
        mutated = av.mutate(av.APP_FILE, "case .expired:\n            session.denyPending = nil",
                            "case .expired:\n            session.denyRequest = pending")
        self.assertTrue(delivery_violations(mutated))

    def test_bites_when_the_confirm_falls_back_to_the_taps_route(self):
        mutated = av.mutate(CONFIRM_FILE, "session.resolveDenyTarget(payload)", "session.resolveApprovalRoute(payload)")
        self.assertTrue(target_violations(mutated))


if __name__ == "__main__":
    unittest.main()
