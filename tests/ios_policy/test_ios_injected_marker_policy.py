"""Injected-turn marker (iPhone and iPad): source rules for how a turn's user slot is drawn.

A turn the daemon says the user did not type (a Mother or PR notice, a subscription, a skill, another
session's message, a background-task wake, terminal output) draws as a muted marker row, never as the
operator's bubble. The Kit decides (`TurnUserSlot.of`); these rules pin what the view files say:

  * user_slot_violations       -- `TurnCard` asks `TurnUserSlot.of(turn)` once and does not read the
    origin itself;
  * bubble_path_violations     -- the user-bubble path (`turn.userInput`, `turn.userParts`, the "from
    <device>" line) is only reachable from `case .message:`; the marker case draws `InjectedMarkerRow(`;
  * text_sniffing_violations   -- neither file looks at text to decide marker vs message;
  * marker_row_violations      -- `InjectedMarkerRow` draws literal text and is inert (expand/collapse
    is its only tap target);
  * mother_card_violations     -- `MotherEventCard` (a Mother notice's event card) draws literal text,
    selects only under `if selectable`, and has no other tap target than its header button; the marker
    case reaches it only through the Kit (`WakeMarkerText.motherCard(for:`), never by reading the origin
    or the turn's text;
  * off_limits_violations      -- the approval cards, the chat view, the outgoing row and the Act files
    do not mention the new names;
  * kit_purity_violations      -- the Kit rule imports no UI, network or defaults.

Every rule is a plain function over source text returning violations (empty == pass), bitten by a
mutated copy of the real file (each mutation is asserted to change the text).

This suite must never report a skip (CI greps for skips); SuiteNeverSkipsTests guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
VIEWS = os.path.join(REPO_ROOT, "iOS", "Nostromo", "Views")
KIT = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit")

BLOCKS = os.path.join(VIEWS, "TranscriptBlocks.swift")
SLOT = os.path.join(KIT, "Transcript", "TurnUserSlot.swift")
OFF_LIMITS = [
    os.path.join(VIEWS, "ApprovalCardView.swift"),
    os.path.join(VIEWS, "ApprovalReaderView.swift"),
    os.path.join(VIEWS, "ApprovalStallCard.swift"),
    os.path.join(VIEWS, "HostedChatView.swift"),
    os.path.join(VIEWS, "OutgoingMessageRow.swift"),
]
ACT_DIRS = [os.path.join(KIT, "Act"), os.path.join(VIEWS, "Act")]


def _read(path):
    with open(path, "r", encoding="utf-8") as f:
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


def _skip_string(code, i):
    i += 1
    while i < len(code):
        if code[i] == "\\":
            i += 2
            continue
        if code[i] == '"':
            return i + 1
        i += 1
    return len(code)


def balanced(code, start):
    """`code[start]` opens `(` or `{`: the index just past its match, -1 when unbalanced."""
    pairs = {"(": ")", "{": "}"}
    stack = []
    i = start
    while i < len(code):
        c = code[i]
        if c == '"':
            i = _skip_string(code, i)
            continue
        if c in pairs:
            stack.append(pairs[c])
        elif c in ")}":
            if not stack or stack.pop() != c:
                return -1
            if not stack:
                return i + 1
        i += 1
    return -1


def struct_body(code, name):
    """The text inside `struct <name> ... { ... }`, None when there is no such struct."""
    m = re.search(r"\bstruct\s+%s\b[^{]*\{" % re.escape(name), code)
    if not m:
        return None
    end = balanced(code, m.end() - 1)
    return code[m.end():end - 1] if end > 0 else None


def _switch_cases(turn_card):
    """(marker_body, message_body) of `switch TurnUserSlot.of(turn) { ... }`, or None."""
    m = re.search(r"switch\s+TurnUserSlot\.of\(turn\)\s*\{", turn_card)
    if not m:
        return None
    end = balanced(turn_card, m.end() - 1)
    if end < 0:
        return None
    inner = turn_card[m.end():end - 1]
    marker = re.search(r"\bcase\s+\.marker\b[^\n]*:", inner)
    message = re.search(r"\bcase\s+\.message\s*:", inner)
    if not marker or not message or marker.start() > message.start():
        return None
    return inner[marker.end():message.start()], inner[message.end():]


# --------------------------------------------------------------------------
# Rules
# --------------------------------------------------------------------------

def user_slot_violations(source):
    code = code_of(source)
    out = []
    card = struct_body(code, "TurnCard")
    if card is None:
        return ["no struct TurnCard"]
    if card.count("TurnUserSlot.of(turn)") != 1:
        out.append("TurnCard must call TurnUserSlot.of(turn) exactly once")
    for needle in ("turn.origin", "injectedTurnMarker"):
        if needle in code:
            out.append("TranscriptBlocks.swift must not mention %s" % needle)
    return out


def bubble_path_violations(source):
    code = code_of(source)
    card = struct_body(code, "TurnCard")
    if card is None:
        return ["no struct TurnCard"]
    bm = re.search(r"\bvar\s+body\s*:\s*some\s+View\s*\{", card)
    if not bm or balanced(card, bm.end() - 1) < 0:
        return ["TurnCard has no `var body: some View`"]
    card = card[bm.end():balanced(card, bm.end() - 1) - 1]
    cases = _switch_cases(card)
    if cases is None:
        return ["TurnCard has no `switch TurnUserSlot.of(turn)` with `case .marker` then `case .message:`"]
    marker, message = cases
    out = []
    if "InjectedMarkerRow(" not in marker:
        out.append("the marker case must draw InjectedMarkerRow(")
    for needle in ("turn.userInput", "turn.userParts"):
        if needle in marker:
            out.append("the marker case must not use %s" % needle)
    whole = card  # TurnCard's body (its `sentFromName` helper is defined outside it)
    for needle in ("Text(turn.userInput)", "ForEach(Array(turn.userParts", "sentFromName"):
        if whole.count(needle) != message.count(needle):
            out.append("%s is used outside `case .message:`" % needle)
        if message.count(needle) == 0:
            out.append("%s is missing from `case .message:`" % needle)
    return out


SNIFFS = ("<nostromo", "nostromo-mother-job", "hasPrefix(", "range(of:", "userInput.contains",
          "NSRegularExpression", "Regex")


def text_sniffing_violations(name, source):
    code = code_of(source)
    return ["%s: text sniffing %r" % (name, n) for n in SNIFFS if n in code]


MARKER_ROW_BANNED = ("AttributedString", "Link(", "openURL", "ReplyMarkdown", "onTapGesture",
                     "contextMenu", "textSelection", ".sheet", ".popover", "UIPasteboard")


def marker_row_violations(source):
    code = code_of(source)
    body = struct_body(code, "InjectedMarkerRow")
    if body is None:
        return ["no struct InjectedMarkerRow"]
    out = []
    for m in re.finditer(r"\bText\(", body):
        if not body.startswith("Text(verbatim:", m.start()):
            out.append("a Text( in InjectedMarkerRow is not Text(verbatim:")
    for needle in MARKER_ROW_BANNED:
        if needle in body:
            out.append("InjectedMarkerRow must not contain %s" % needle)
    return out


MOTHER_CARD_BANNED = ("AttributedString", "Link(", "openURL", "ReplyMarkdown", "onTapGesture",
                      "contextMenu", ".sheet", ".popover", "UIPasteboard")


def mother_card_violations(source):
    code = code_of(source)
    body = struct_body(code, "MotherEventCard")
    if body is None:
        return ["no struct MotherEventCard"]
    out = []
    for m in re.finditer(r"\bText\(", body):
        if not body.startswith("Text(verbatim:", m.start()):
            out.append("a Text( in MotherEventCard is not Text(verbatim:")
    for needle in MOTHER_CARD_BANNED:
        if needle in body:
            out.append("MotherEventCard must not contain %s" % needle)
    if body.count("Button {") != 1:
        out.append("MotherEventCard must have exactly one Button (its header)")
    for m in re.finditer(r"\.textSelection\(", body):
        before = body[:m.start()]
        guard = before.rfind("if selectable {")
        if guard < 0 or balanced(body, before.index("{", guard)) < m.start():
            out.append("MotherEventCard selects text outside `if selectable`")
    card = struct_body(code, "TurnCard") or ""
    if "WakeMarkerText.motherCard(for: turn" not in card:
        out.append("TurnCard must ask the Kit for the Mother card (WakeMarkerText.motherCard(for: turn)")
    if "MotherEventCard(card: card, selectable: readsSafe" not in card:
        out.append("TurnCard must pass readsSafe as the card's `selectable`")
    return out


def off_limits_violations(name, source):
    return ["%s mentions %s" % (name, n) for n in ("TurnUserSlot", "InjectedMarkerRow") if n in source]


def kit_purity_violations(source):
    code = code_of(source)
    return ["TurnUserSlot.swift contains %s" % n
            for n in ("import SwiftUI", "import UIKit", "URLSession", "UserDefaults") if n in code]


def _act_files():
    out = []
    for d in ACT_DIRS:
        if os.path.isdir(d):
            for root, _, files in os.walk(d):
                out += [os.path.join(root, f) for f in files if f.endswith(".swift")]
    return sorted(out)


def _mutate(real, old, new):
    mutated = real.replace(old, new)
    assert mutated != real, "mutation did not change the text: %r" % old
    return mutated


# --------------------------------------------------------------------------
# Real tree
# --------------------------------------------------------------------------

class RealTreeTests(unittest.TestCase):

    def test_user_slot_goes_through_the_kit_rule(self):
        self.assertEqual(user_slot_violations(_read(BLOCKS)), [])

    def test_no_injected_turn_reaches_the_bubble_path(self):
        self.assertEqual(bubble_path_violations(_read(BLOCKS)), [])

    def test_no_text_sniffing(self):
        self.assertEqual(text_sniffing_violations("TranscriptBlocks.swift", _read(BLOCKS)), [])
        self.assertEqual(text_sniffing_violations("TurnUserSlot.swift", _read(SLOT)), [])

    def test_marker_row_is_literal_and_inert(self):
        self.assertEqual(marker_row_violations(_read(BLOCKS)), [])

    def test_mother_card_is_literal_and_selects_only_when_reads_are_safe(self):
        self.assertEqual(mother_card_violations(_read(BLOCKS)), [])

    def test_off_limits_files_stay_out(self):
        files = OFF_LIMITS + _act_files()
        self.assertTrue(all(os.path.exists(f) for f in OFF_LIMITS))
        for f in files:
            self.assertEqual(off_limits_violations(os.path.basename(f), _read(f)), [], f)

    def test_kit_rule_is_pure(self):
        self.assertEqual(kit_purity_violations(_read(SLOT)), [])


# --------------------------------------------------------------------------
# Bites
# --------------------------------------------------------------------------

class UserSlotBitesTests(unittest.TestCase):

    def test_old_chain_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "switch TurnUserSlot.of(turn) {",
                      "if let injected = WakeMarkerText.injectedTurnMarker(for: turn.origin) { _ = injected }\n"
                      "            switch TurnUserSlot.of(turn) {")
        self.assertNotEqual(user_slot_violations(bad), [])

    def test_slot_replaced_by_message_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "switch TurnUserSlot.of(turn) {", "switch TurnUserSlot.message {")
        self.assertNotEqual(user_slot_violations(bad), [])

    def test_second_call_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "switch TurnUserSlot.of(turn) {",
                      "_ = TurnUserSlot.of(turn)\n            switch TurnUserSlot.of(turn) {")
        self.assertNotEqual(user_slot_violations(bad), [])


class BubblePathBitesTests(unittest.TestCase):

    def test_bubble_in_marker_case_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "InjectedMarkerRow(marker: marker, isExpanded: expandedBinding(\"marker\"))",
                      "InjectedMarkerRow(marker: marker, isExpanded: expandedBinding(\"marker\"))\n"
                      "                Text(turn.userInput)")
        self.assertNotEqual(bubble_path_violations(bad), [])

    def test_bubble_before_the_switch_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "switch TurnUserSlot.of(turn) {",
                      "Text(turn.userInput)\n            switch TurnUserSlot.of(turn) {")
        self.assertNotEqual(bubble_path_violations(bad), [])

    def test_sent_from_line_outside_message_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "switch TurnUserSlot.of(turn) {",
                      "if let other = sentFromName { Text(\"from \\(other)\") }\n"
                      "            switch TurnUserSlot.of(turn) {")
        self.assertNotEqual(bubble_path_violations(bad), [])

    def test_marker_case_without_row_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "InjectedMarkerRow(marker: marker,", "EmptyView(); _ = (marker,")
        self.assertNotEqual(bubble_path_violations(bad), [])


class TextSniffingBitesTests(unittest.TestCase):

    def test_prefix_check_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "switch TurnUserSlot.of(turn) {",
                      "_ = turn.userInput.hasPrefix(\"<nostromo-mother-job\")\n            switch TurnUserSlot.of(turn) {")
        v = text_sniffing_violations("TranscriptBlocks.swift", bad)
        self.assertTrue(any("hasPrefix(" in x for x in v))
        self.assertTrue(any("nostromo-mother-job" in x for x in v))

    def test_each_needle_is_caught(self):
        real = _read(BLOCKS)
        for needle in ("<nostromo", "range(of:", "userInput.contains", "NSRegularExpression", "Regex"):
            bad = real + "\nlet x = %s\n" % needle
            self.assertNotEqual(text_sniffing_violations("TranscriptBlocks.swift", bad), [], needle)

    def test_kit_file_is_caught(self):
        bad = _read(SLOT) + "\nlet x = s.hasPrefix(\"a\")\n"
        self.assertNotEqual(text_sniffing_violations("TurnUserSlot.swift", bad), [])

    def test_comments_do_not_count(self):
        self.assertEqual(text_sniffing_violations("x", "// hasPrefix( <nostromo\nlet a = 1\n"), [])


class MarkerRowBitesTests(unittest.TestCase):

    def test_plain_text_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "Text(verbatim: marker.content.line)", "Text(marker.content.line)")
        self.assertNotEqual(marker_row_violations(bad), [])

    def test_each_banned_needle_is_caught(self):
        real = _read(BLOCKS)
        for needle in MARKER_ROW_BANNED:
            bad = _mutate(real, "        .contentShape(Rectangle())\n    }\n}\n\n// MARK: - BlockView",
                          "        .contentShape(Rectangle())\n        // x\n        let y = %s\n    }\n}\n\n// MARK: - BlockView" % needle)
            self.assertNotEqual(marker_row_violations(bad), [], needle)


class MotherCardBitesTests(unittest.TestCase):

    def test_plain_text_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "Text(verbatim: card.headline)", "Text(card.headline)")
        self.assertNotEqual(mother_card_violations(bad), [])

    def test_unguarded_selection_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "        if selectable {\n            Text(verbatim: card.rawText)",
                      "        if true {\n            Text(verbatim: card.rawText)")
        self.assertNotEqual(mother_card_violations(bad), [])

    def test_a_second_tap_target_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "            if isExpanded {\n                ForEach(Array(card.detailLines",
                      "            Button { isExpanded = false } label: { EmptyView() }\n"
                      "            if isExpanded {\n                ForEach(Array(card.detailLines")
        self.assertNotEqual(mother_card_violations(bad), [])

    def test_each_banned_needle_is_caught(self):
        real = _read(BLOCKS)
        for needle in MOTHER_CARD_BANNED:
            bad = _mutate(real, "    private var symbol: String {", "    private var x: Int { _ = %s; return 0 }\n    private var symbol: String {" % needle)
            self.assertNotEqual(mother_card_violations(bad), [], needle)

    def test_the_card_built_without_the_kit_is_caught(self):
        real = _read(BLOCKS)
        bad = _mutate(real, "WakeMarkerText.motherCard(for: turn, role: noticeRole)", "nil as MotherNoticeCard?")
        self.assertNotEqual(mother_card_violations(bad), [])


class OffLimitsBitesTests(unittest.TestCase):

    def test_mention_is_caught(self):
        for name in ("TurnUserSlot", "InjectedMarkerRow"):
            self.assertNotEqual(off_limits_violations("x", "let a = %s.of(t)" % name), [])

    def test_clean_file_passes(self):
        self.assertEqual(off_limits_violations("x", "struct A {}"), [])


class KitPurityBitesTests(unittest.TestCase):

    def test_each_needle_is_caught(self):
        real = _read(SLOT)
        for needle in ("import SwiftUI", "import UIKit", "URLSession", "UserDefaults"):
            bad = _mutate(real, "import Foundation", "import Foundation\n%s" % needle)
            self.assertNotEqual(kit_purity_violations(bad), [], needle)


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
