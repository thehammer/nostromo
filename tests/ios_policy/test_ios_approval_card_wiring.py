"""The approval card's two view-side rules, pinned as source scans.

PR #681 put two rules in the view where no test noticed a regression:

1. A full `ApprovalCardView` that can answer is built ONLY for the stall `ApprovalSequence` marks
   `.current`; a "Next" row (and any other stall) builds no card view at all, so its request text is
   never drawn and its read gate cannot start early.
2. The one-second appearance guard cannot be turned off: no call site (and no initializer) has an
   `appearanceGuard` parameter, the guard is the Kit's (`ApprovalCardControls`).

The Kit refuses a card that is not current (`HostedChatActions.answerApproval`); these scans pin the
view-side wiring. Each rule is a function over source text returning violations (empty == pass), with
a "bites" test on a mutation of the REAL file.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import os
import re
import unittest

import test_ios_act_view_rules as av

REPO_ROOT = av.REPO_ROOT
KIT_SOURCES = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources")
CARD_VIEW = os.path.join(av.VIEWS, "ApprovalCardView.swift")


def swift_files(*roots):
    out = []
    for root in roots:
        for dirpath, _dirs, names in os.walk(root):
            out.extend((os.path.join(dirpath, n), n) for n in names if n.endswith(".swift"))
    return sorted(out)


def answerable_card_violations(chat_view, stall_card):
    """A card that can answer (an `ApprovalCardView` not marked `readOnly: true`) is built in one
    place of the chat view, under `if let answerable = answerableCard(...)`, and `answerableCard`
    returns a card only for `case .current` and the current card's own stall. A `ApprovalStallCard`
    (the "Next" row) builds no card model or card view."""
    code = av.code_of(chat_view)
    out = []
    answerable = [i for i in av.calls(code, "ApprovalCardView")
                  if not re.search(r"\breadOnly:\s*true\b", av.expression_at(code, i))]
    if len(answerable) != 1:
        out.append("expected one answerable ApprovalCardView in the chat view, found %d" % len(answerable))
    else:
        headers = av.enclosing_headers(code, answerable[0])
        if not any(re.fullmatch(r"if let answerable = answerableCard\(for: stall, place: place\)", h)
                   for h in headers):
            out.append("the answerable card is not built under `if let answerable = answerableCard(for: stall, place: place)`")
    if len(re.findall(r"\banswerableCard\(", code)) != 2:
        out.append("answerableCard is not defined once and used once")
    fn = re.search(r"func answerableCard\(", code)
    if not fn:
        out.append("no answerableCard function")
    else:
        body = code[fn.start():av.balanced(code, code.index("{", code.index(") ->", fn.start())))]
        if not re.search(r"guard case \.current\([^)]*\) = place,", body):
            out.append("answerableCard does not require `case .current` for the stall's place")
        if not re.search(r"card\.stallId == stall\.stallId", body):
            out.append("answerableCard does not require the current card to be this stall's")
        if re.search(r"\.next\b|\.elsewhere\b", body):
            out.append("answerableCard names a place other than .current")
    stall_code = av.code_of(stall_card)
    if re.search(r"\bApprovalCardView\b|\bApprovalCardModel\b", stall_code):
        out.append("the stall (\"Next\") card builds a card view or model")
    return out


def card_view_home_violations(files):
    """Only the chat view builds an `ApprovalCardView`; the Deny-only confirm may too, read-only (no buttons)."""
    out = []
    for path, name in files:
        if name in ("HostedChatView.swift", "ApprovalCardView.swift"):
            continue
        with open(path, encoding="utf-8") as f:
            code = av.code_of(f.read())
        sites = av.calls(code, "ApprovalCardView")
        if name == "DenyConfirmView.swift":
            # EACH call site is read-only, not "some call site in the file is".
            sites = [i for i in sites if not re.search(r"\breadOnly:\s*true\b", av.expression_at(code, i))]
        if sites:
            out.append("%s builds an ApprovalCardView" % name)
    return out


def guard_violations(files):
    """No file, in the app or the Kit, has an `appearanceGuard` parameter or argument."""
    out = []
    for path, name in files:
        with open(path, encoding="utf-8") as f:
            if re.search(r"\bappearanceGuard\b", av.code_of(f.read())):
                out.append("%s names appearanceGuard: the one-second guard must not be switchable" % name)
    return out


def screen_flag_violations(chat_code, card_code, actions_code):
    """Allow signs nothing after the screen was left, and the card restarts its tap guard on return."""
    out = []
    code = av.code_of(chat_code)
    if not re.search(r"\.onChange\(of: shown, initial: true\)\s*\{[^}]*actions\.setScreenShown\(isShown, token: screenToken\)", code):
        out.append("the chat view does not feed actions.setScreenShown from the screen's shown state with its own token")
    if not re.search(r"\.onAppear\s*\{\s*actions\.setScreenShown\(shown, token: screenToken\)", code):
        out.append("the chat view does not register its token on appear")
    if not re.search(r"\.onDisappear\s*\{\s*actions\.removeScreen\(token: screenToken\)", code):
        out.append("the chat view does not remove only its own token on disappear")
    if re.search(r"setScreenShown\(false", code):
        out.append("the chat view must never set the shared flag false; it removes its own token")
    if "FocusCardArea.transition" not in av.code_of(card_code) or "cardReappeared" not in av.code_of(card_code):
        out.append("the card does not call FocusCardArea.transition to restart the tap guard when the chat area comes back")
    if not re.search(r"private var screenTokens: \[UUID: Bool\] = \[:\]", av.code_of(actions_code)):
        out.append("HostedChatActions must start with no screen registered (fail closed)")
    if not re.search(r"var screenShown: Bool \{ screenTokens\.values\.contains\(true\) \}", av.code_of(actions_code)):
        out.append("screenShown must be 'some registered token is shown'")
    if not re.search(r"guard screenShown, screenLeftCount == screenLeftAtTap else", av.code_of(actions_code)):
        out.append("recheckAfterFaceID does not refuse when the screen is not shown or was left since the tap")
    if not re.search(r"answer == \.allowOnce, !screenShown", av.code_of(actions_code)):
        out.append("answerApproval does not refuse Allow before Face ID when no screen is shown")
    return out


ACTIONS = os.path.join(KIT_SOURCES, "NostromoKit", "Act", "HostedChatActions.swift")


class RealTreeTests(unittest.TestCase):
    def test_the_screen_flag_is_wired_and_fails_closed(self):
        self.assertEqual(screen_flag_violations(av._read(av.CHAT_VIEW), av._read(CARD_VIEW), av._read(ACTIONS)), [])

    def test_screen_flag_scan_bites(self):
        chat, card, acts = av._read(av.CHAT_VIEW), av._read(CARD_VIEW), av._read(ACTIONS)
        self.assertTrue(screen_flag_violations(chat.replace("actions.setScreenShown(isShown, token: screenToken)", ""), card, acts))
        self.assertTrue(screen_flag_violations(chat.replace("actions.removeScreen(token: screenToken)", "actions.setScreenShown(false, token: screenToken)"), card, acts))
        self.assertTrue(screen_flag_violations(chat.replace("actions.setScreenShown(shown, token: screenToken)", ""), card, acts))
        self.assertTrue(screen_flag_violations(chat, card.replace("FocusCardArea.transition", "x"), acts))
        self.assertTrue(screen_flag_violations(chat, card, acts.replace("screenLeftCount == screenLeftAtTap", "true")))
        self.assertTrue(screen_flag_violations(chat, card, acts.replace("answer == .allowOnce, !screenShown", "false")))
        self.assertTrue(screen_flag_violations(chat, card.replace("cardReappeared", "x"), acts))
        self.assertTrue(screen_flag_violations(chat, card, acts.replace("guard screenShown, screenLeftCount", "guard true, screenLeftCount")))
        self.assertTrue(screen_flag_violations(chat, card, acts.replace("[UUID: Bool] = [:]", "[UUID: Bool] = [UUID(): true]")))

    def test_a_full_card_is_built_only_for_the_current_stall(self):
        self.assertEqual(answerable_card_violations(av._read(av.CHAT_VIEW), av._read(av.STALL)), [])
        self.assertEqual(card_view_home_violations(swift_files(av.APP_DIR)), [])

    def test_no_call_site_disables_the_guard(self):
        self.assertEqual(guard_violations(swift_files(av.APP_DIR, KIT_SOURCES)), [])

    def test_the_scan_is_not_stale(self):
        self.assertTrue(av.calls(av.code_of(av._read(CARD_VIEW)), "ApprovalCardControls"))


class BitesTests(unittest.TestCase):
    def test_bites_when_the_view_builds_a_full_card_for_any_answerable_stall(self):
        # Perri's surviving mutation 1: a "Next" stall (or any place) builds the card too.
        mutated = av.mutate(av.CHAT_VIEW, "guard case .current(let position, let count) = place,",
                            "guard let (position, count) = Optional((1, 1)),")
        self.assertTrue(answerable_card_violations(mutated, av._read(av.STALL)))

    def test_bites_when_the_card_is_not_the_current_ones(self):
        mutated = av.mutate(av.CHAT_VIEW, "card.stallId == stall.stallId", "true")
        self.assertTrue(answerable_card_violations(mutated, av._read(av.STALL)))

    def test_bites_when_next_rows_build_a_card(self):
        mutated = av.mutate(av.STALL, "struct ApprovalStallCard: View {",
                            "struct ApprovalStallCard: View {\n    var card: ApprovalCardView? = nil")
        self.assertTrue(answerable_card_violations(av._read(av.CHAT_VIEW), mutated))

    def test_bites_on_a_second_answerable_card(self):
        mutated = av.mutate(av.CHAT_VIEW, "ApprovalStallCard(stall: stall, host: host, gate: chat.approvalsGate, place: place)",
                            "ApprovalCardView(model: card0, actions: actions)")
        self.assertTrue(answerable_card_violations(mutated, av._read(av.STALL)))

    def test_bites_when_another_view_builds_a_card_view(self):
        import tempfile
        with tempfile.NamedTemporaryFile("w", suffix=".swift", delete=False) as f:
            f.write("ApprovalCardView(model: m, actions: a)")
        try:
            self.assertTrue(card_view_home_violations([(f.name, "Other.swift")]))
        finally:
            os.unlink(f.name)

    def test_bites_when_the_deny_confirm_builds_one_card_that_is_not_read_only_beside_a_read_only_one(self):
        # One `readOnly: true` anywhere in the file used to exempt the whole file.
        import tempfile
        source = ("ApprovalCardView(model: a, actions: x, readOnly: true)\n"
                  "ApprovalCardView(model: b, actions: x)\n")
        with tempfile.NamedTemporaryFile("w", suffix=".swift", delete=False) as f:
            f.write(source)
        try:
            self.assertTrue(card_view_home_violations([(f.name, "DenyConfirmView.swift")]))
        finally:
            os.unlink(f.name)
        with tempfile.NamedTemporaryFile("w", suffix=".swift", delete=False) as f:
            f.write("ApprovalCardView(model: a, actions: x, readOnly: true)\n")
        try:
            self.assertEqual(card_view_home_violations([(f.name, "DenyConfirmView.swift")]), [])
        finally:
            os.unlink(f.name)

    def test_bites_when_a_call_site_disables_the_guard(self):
        # Perri's surviving mutation 2: the view passes `appearanceGuard: false`.
        mutated = av.mutate(CARD_VIEW, "readOnly: readOnly)", "readOnly: readOnly, appearanceGuard: false)")
        import tempfile
        with tempfile.NamedTemporaryFile("w", suffix=".swift", delete=False) as f:
            f.write(mutated)
        try:
            self.assertTrue(guard_violations([(f.name, "ApprovalCardView.swift")]))
        finally:
            os.unlink(f.name)

    def test_bites_when_the_kit_gets_the_switch_back(self):
        path = os.path.join(KIT_SOURCES, "NostromoKit", "Act", "ApprovalCardModel.swift")
        mutated = av.mutate(path, "readOnly: Bool = false) {", "readOnly: Bool = false, appearanceGuard: Bool = true) {")
        import tempfile
        with tempfile.NamedTemporaryFile("w", suffix=".swift", delete=False) as f:
            f.write(mutated)
        try:
            self.assertTrue(guard_violations([(f.name, "ApprovalCardModel.swift")]))
        finally:
            os.unlink(f.name)


if __name__ == "__main__":
    unittest.main()
