"""Hosted chat Focus / All activity choice (iPhone and iPad): source rules.

The Kit decides what Focus folds (`ChatReading`, from the Mac's own `FocusPlanner`); the views only
draw it. These scans pin what the view files must NOT do with that choice, which no Kit test can see:

  1. approval cards and the stall card are outside every mode;
  2. the read-gate input (`approvalVisibleArea`) is the text it was before the mode existed;
  3. the mode is read only in five places in `HostedChatView.swift` (the toolbar, the `onChange` for a
     switch, `ScrollTracker`, the `TurnCard(` call and the `HostedTurnRow(` call that hands it on);
  4. a switch scrolls only through `scrollToLatest`;
  5. no new presentation: the control is a toolbar button with ONE popover, registered as a cover
     (`.chatCover(showingModeMenu)`), and no system `Menu` (it cannot report being open);
  6. `TurnCard` keeps the user slot and the primary's path out of the mode;
  7. off-limits files never mention the mode;
  8. `HostedFoldRow` is inert;
  9. `ChatReading.swift` stays pure Kit.

Every rule is a plain function over source text returning violations (empty == pass), bitten by a
mutated copy of the real file (each mutation is asserted to change the text).

This suite must never report a skip; SuiteNeverSkipsTests guards it.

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

CHAT_VIEW = os.path.join(VIEWS, "HostedChatView.swift")
BLOCKS = os.path.join(VIEWS, "TranscriptBlocks.swift")
READING = os.path.join(KIT, "Transcript", "ChatReading.swift")

MODE_WORDS = re.compile(r"chatViewMode|readingRows|followedBeforeSwitch")
STALL_WORDS = re.compile(r"chatViewMode|readingRows|ChatReading|TranscriptViewMode")

# The argument of `.environment(\.approvalVisibleArea, ...)` on the merged base (bfa99edd), whitespace-normalised.
READ_GATE_BASE = ("ApprovalEndVisibility.cardArea(chat: visibleArea, latestButtonShown: !atBottom, "
                  "coverUp: ChatCovers.coverUp(chat: covers.anyUp, app: appCoverUp))")
# One focus screen (S1b) wraps that unchanged text: while Chat is not the tab he sees the card is handed an
# empty area. The inner call stays exactly READ_GATE_BASE.
READ_GATE_WRAPPED = "FocusCardArea.area(" + READ_GATE_BASE + ", chatShown: chatShown)"

# Presentations in HostedChatView.swift: only the mode popover.
BASE_PRESENTATIONS = {".sheet(": 0, ".popover(": 1, ".fullScreenCover(": 0,
                      ".confirmationDialog(": 0, ".alert(": 0, ".appCover(": 0}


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


def span_after(code, pattern):
    """(start, end) of the text from the match of `pattern` (which must end at an opening
    brace/paren) to its balanced close; None when there is no match."""
    m = re.search(pattern, code)
    if not m:
        return None
    end = balanced(code, m.end() - 1)
    return (m.start(), end) if end > 0 else None


def body_after(code, pattern):
    s = span_after(code, pattern)
    if s is None:
        return None
    m = re.search(pattern, code)
    return code[m.end():s[1] - 1]


def struct_body(code, name):
    return body_after(code, r"\b(?:struct|final class|class)\s+%s\b[^{]*\{" % re.escape(name))


def normalise(text):
    return re.sub(r"\s+", " ", text).strip()


# --------------------------------------------------------------------------
# Rules
# --------------------------------------------------------------------------

def approval_outside_mode_violations(source):
    """1. The stall loop mentions no mode word; every approval view is inside it."""
    code = code_of(source)
    out = []
    m = re.search(r"ForEach\(chat\.stalls\)\s*\{", code)
    if not m:
        return ["no `ForEach(chat.stalls)` loop"]
    end = balanced(code, m.end() - 1)
    loop = code[m.start():end]
    if STALL_WORDS.search(loop):
        out.append("the stall loop mentions the view mode")
    for name, want in (("ApprovalCardView(", 2), ("ApprovalStallCard(", 1)):
        if code.count(name) != want:
            out.append(f"{name} appears {code.count(name)} times, want {want}")
        if loop.count(name) != want:
            out.append(f"{name} is not entirely inside the stall loop")
    # No line between the previous statement and the loop (an `if`, a modifier) names the mode.
    window = code[max(0, m.start() - 120):m.start()]
    if re.search(r"\bif\b[^\n]*(chatViewMode|TranscriptViewMode)", window):
        out.append("the stall loop is wrapped in a mode condition")
    return out


def read_gate_violations(source):
    code = code_of(source)
    m = re.search(r"\.environment\(\s*\\\.approvalVisibleArea\s*,", code)
    if not m:
        return ["no approvalVisibleArea environment"]
    open_paren = code.index("(", m.start())
    end = balanced(code, open_paren)
    args = code[m.end():end - 1]
    if normalise(args) != READ_GATE_WRAPPED:
        return ["the read-gate input changed: " + normalise(args)]
    return []


def mode_reads_violations(source):
    """3. The mode words appear only in the toolbar body, the TurnCard( arguments, the HostedTurnRow(
    arguments (the one row per turn that hands the reading to TurnCard), the
    `.onChange(of: inputs.chatViewMode)` body and the ScrollTracker class."""
    code = code_of(source)
    allowed = []
    for pattern in (r"\.toolbar\s*\{", r"\bTurnCard\(", r"\bHostedTurnRow\(",
                    r"\.onChange\(of:\s*inputs\.chatViewMode\)\s*\{",
                    r"\bclass\s+ScrollTracker\b[^{]*\{"):
        s = span_after(code, pattern)
        if s is None:
            return ["missing region: " + pattern]
        allowed.append(s)
    out = []
    for m in MODE_WORDS.finditer(code):
        if not any(a <= m.start() < b for a, b in allowed):
            line = code.count("\n", 0, m.start()) + 1
            out.append(f"{m.group(0)} outside the allowed places (line {line})")
    return out


def switch_scroll_violations(source):
    code = code_of(source)
    body = body_after(code, r"\.onChange\(of:\s*inputs\.chatViewMode\)\s*\{")
    if body is None:
        return ["no `.onChange(of: inputs.chatViewMode)`"]
    out = []
    if "scrollToLatest(proxy)" not in body:
        out.append("a switch does not scroll through scrollToLatest")
    if re.search(r"(?<![\w])scrollTo\s*\(|(?<![\w])scrollPosition\s*\(", body):
        out.append("a switch scrolls directly")
    if "followedBeforeSwitch == true" not in body:
        out.append("a switch scrolls without this chat's own following flag")
    if not re.search(r"followedBeforeSwitch\s*=\s*nil", body):
        out.append("the own-switch flag is not cleared in the onChange")
    if not re.search(r"if\s+ownSwitchFollowed\s*\{", body):
        out.append("the scroll is not guarded by the own-switch flag")
    # Only this chat's own menu may set the flag to a value.
    for m in re.finditer(r"followedBeforeSwitch\s*=(?!=)(?!\s*nil\b)", code_of(source)):
        line = code_of(source).count("\n", 0, m.start()) + 1
        if "ConversationScroll.follows(tracker.place)" not in code_of(source)[m.start():m.start() + 120]:
            out.append(f"the flag is set from somewhere other than the menu (line {line})")
    return out


def presentation_violations(source):
    code = code_of(source)
    out = []
    for token, want in BASE_PRESENTATIONS.items():
        if code.count(token) != want:
            out.append(f"{token} appears {code.count(token)} times, want {want}")
    toolbar = body_after(code, r"\.toolbar\s*\{")
    if toolbar is None:
        return out + ["no toolbar"]
    if re.search(r"\bMenu\s*[({]", code):
        out.append("a system Menu is in the chat view: it cannot report being open, so it cannot be a cover")
    if "isPresented: $showingModeMenu" not in toolbar:
        out.append("the toolbar's popover is not driven by $showingModeMenu")
    if not re.search(r"\.chatCover\(\s*showingModeMenu\s*\)", toolbar):
        out.append("the mode popover is not registered with .chatCover(showingModeMenu)")
    for word in ("ChatReadingCopy.focus", "ChatReadingCopy.allActivity", "store.selectChatViewMode(", ".isSelected"):
        if word not in toolbar:
            out.append("the mode popover lacks " + word)
    return out


def turn_card_violations(source):
    code = code_of(source)
    card = struct_body(code, "TurnCard")
    if card is None:
        return ["no TurnCard"]
    out = []
    slot = body_after(card, r"switch\s+TurnUserSlot\.of\(turn\)\s*\{")
    if slot is None:
        out.append("no user-slot switch")
    elif "readingRows" in slot:
        out.append("readingRows inside the user slot")
    # The path with no hosted items (a turn drawn flat from `turn.blocks`) never reads the mode.
    # (S1a: the paired machine's `foldedItems` path is gone; its conversation reads the mode by design.)
    fallback = body_after(card, r"\}\s*else\s*\{(?=\s*ForEach\(Array\(turn\.blocks)")
    if fallback is None:
        out.append("no flat fallback path")
    elif "readingRows" in fallback:
        out.append("readingRows inside the flat fallback path")
    hosted = body_after(card, r"func hostedBlocks\([^)]*\)[^{]*\{")
    if card.count("richReply: true") != 1:
        out.append(f"richReply: true appears {card.count('richReply: true')} times in TurnCard")
    elif hosted is None or "richReply: true" not in hosted:
        out.append("richReply: true is not inside hostedBlocks")
    if "ForEach(hostedItems" not in card:
        out.append("ForEach(hostedItems is gone")
    return out


OFF_LIMITS = [
    os.path.join(VIEWS, "ApprovalCardView.swift"),
    os.path.join(VIEWS, "ApprovalReaderView.swift"),
    os.path.join(VIEWS, "ApprovalStallCard.swift"),
    os.path.join(VIEWS, "OutgoingMessageRow.swift"),
    os.path.join(VIEWS, "DynamicFocusView.swift"),
    os.path.join(KIT, "Store", "HostedChatStore.swift"),
]


def _tree(root):
    for base, _, files in os.walk(root):
        for f in files:
            if f.endswith(".swift"):
                yield os.path.join(base, f)


def off_limits_files():
    files = list(OFF_LIMITS)
    files += _tree(os.path.join(KIT, "Act"))
    files += _tree(os.path.join(VIEWS, "Act"))
    return files


OFF_WORDS = re.compile(r"chatViewMode|ChatReading|readingRows|HostedFoldRow")


def off_limits_violations(sources):
    return [name for name, text in sources.items() if OFF_WORDS.search(code_of(text))]


def fold_row_violations(source):
    code = code_of(source)
    body = struct_body(code, "HostedFoldRow")
    if body is None:
        return ["no HostedFoldRow"]
    out = []
    for m in re.finditer(r"\bText\(", body):
        if not body.startswith("Text(verbatim:", m.start()):
            out.append("a Text( that is not verbatim")
    for word in ("onTapGesture", "contextMenu", "textSelection", "Link(", "openURL"):
        if word in body:
            out.append(f"HostedFoldRow uses {word}")
    return out


def kit_purity_violations(source):
    code = code_of(source)
    return [w for w in ("import SwiftUI", "import UIKit", "UserDefaults", "URLSession") if w in code]


# --------------------------------------------------------------------------
# Tests
# --------------------------------------------------------------------------

def _mutate(text, old, new, count=1):
    assert old in text, old
    out = text.replace(old, new, count)
    assert out != text
    return out


CHAT = _read(CHAT_VIEW)
BLK = _read(BLOCKS)


class RealTreeTests(unittest.TestCase):
    def test_the_real_files_conform(self):
        self.assertEqual(approval_outside_mode_violations(CHAT), [])
        self.assertEqual(read_gate_violations(CHAT), [])
        self.assertEqual(mode_reads_violations(CHAT), [])
        self.assertEqual(switch_scroll_violations(CHAT), [])
        self.assertEqual(presentation_violations(CHAT), [])
        self.assertEqual(turn_card_violations(BLK), [])
        self.assertEqual(fold_row_violations(BLK), [])
        self.assertEqual(kit_purity_violations(_read(READING)), [])
        sources = {os.path.relpath(p, REPO_ROOT): _read(p) for p in off_limits_files()}
        self.assertTrue(sources)
        self.assertEqual(off_limits_violations(sources), [])


class ApprovalCardsTests(unittest.TestCase):
    def test_bites_when_a_card_is_hidden_by_the_mode(self):
        bad = _mutate(CHAT, "ApprovalCardView(model: answerable.model, actions: actions, position: answerable.position)",
                      "ApprovalCardView(model: answerable.model, actions: actions, position: answerable.position)"
                      ".opacity(store.chatViewMode == .focus ? 0 : 1)")
        self.assertTrue(approval_outside_mode_violations(bad))

    def test_bites_when_the_stall_loop_is_wrapped_in_a_mode_condition(self):
        bad = _mutate(CHAT, "ForEach(chat.stalls) { stall in",
                      "if store.chatViewMode == .allActivity {\nForEach(chat.stalls) { stall in")
        self.assertTrue(approval_outside_mode_violations(bad))


class ReadGateTests(unittest.TestCase):
    def test_bites_when_the_latest_button_input_changes(self):
        bad = _mutate(CHAT, "latestButtonShown: !atBottom", "latestButtonShown: false")
        self.assertTrue(read_gate_violations(bad))


class ModeReadsTests(unittest.TestCase):
    def test_bites_when_the_mode_is_read_in_refreshPlace(self):
        bad = _mutate(CHAT, "let previous = tracker.place",
                      "let previous = tracker.place\n        _ = store.chatViewMode")
        self.assertTrue(mode_reads_violations(bad))


class SwitchScrollTests(unittest.TestCase):
    def test_bites_when_a_switch_scrolls_to_a_turn(self):
        bad = _mutate(CHAT, "if ownSwitchFollowed { atBottom = true; scrollToLatest(proxy) }",
                      "if ownSwitchFollowed { atBottom = true; scrollToLatest(proxy) }\n"
                      "                proxy.scrollTo(chat.layout.turns[0].turn.id)")
        self.assertTrue(switch_scroll_violations(bad))

    def test_bites_when_a_switch_does_not_scroll_to_latest(self):
        bad = _mutate(CHAT, "if ownSwitchFollowed { atBottom = true; scrollToLatest(proxy) }",
                      "if tracker.followedBeforeSwitch { atBottom = true }")
        self.assertTrue(switch_scroll_violations(bad))


class OwnSwitchOnlyTests(unittest.TestCase):
    def test_bites_when_a_foreign_mode_change_can_scroll(self):
        bad = _mutate(CHAT, "let ownSwitchFollowed = tracker.followedBeforeSwitch == true",
                      "let ownSwitchFollowed = true")
        self.assertTrue(switch_scroll_violations(bad))

    def test_bites_when_the_flag_is_not_cleared(self):
        bad = _mutate(CHAT, "tracker.followedBeforeSwitch = nil", "")
        self.assertTrue(switch_scroll_violations(bad))

    def test_bites_when_the_flag_defaults_to_following_again(self):
        bad = _mutate(CHAT, "tracker.followedBeforeSwitch = nil", "tracker.followedBeforeSwitch = true")
        self.assertTrue(switch_scroll_violations(bad))


class PresentationTests(unittest.TestCase):
    def test_bites_when_a_sheet_is_added(self):
        bad = _mutate(CHAT, ".reportsPrompt(covers.anyUp)",
                      ".reportsPrompt(covers.anyUp)\n        .sheet(isPresented: $x) { }")
        self.assertTrue(presentation_violations(bad))

    def test_bites_when_a_system_menu_returns(self):
        bad = _mutate(CHAT, "Button {\n                    showingModeMenu = true",
                      "Menu {\n                    showingModeMenu = true")
        self.assertTrue(presentation_violations(bad))

    def test_bites_when_the_mode_popover_is_not_registered(self):
        bad = _mutate(CHAT, ".chatCover(showingModeMenu)", "")
        self.assertTrue(presentation_violations(bad))

    def test_bites_when_a_second_popover_is_added(self):
        bad = _mutate(CHAT, ".reportsPrompt(covers.anyUp)",
                      ".reportsPrompt(covers.anyUp)\n        .popover(isPresented: $x) { }")
        self.assertTrue(presentation_violations(bad))

    def test_bites_when_the_selected_mode_is_not_marked(self):
        bad = _mutate(CHAT, ".accessibilityAddTraits(mode == inputs.chatViewMode ? .isSelected : [])", "")
        self.assertTrue(presentation_violations(bad))

    def test_bites_when_a_choice_stops_persisting_through_the_store(self):
        bad = _mutate(CHAT, "store.selectChatViewMode(mode)", "")
        self.assertTrue(presentation_violations(bad))


class TurnCardTests(unittest.TestCase):
    def test_bites_when_the_user_slot_reads_the_mode(self):
        bad = _mutate(BLK, "switch TurnUserSlot.of(turn) {", "switch TurnUserSlot.of(turn) {\n            let _ = readingRows")
        self.assertTrue(turn_card_violations(bad))

    def test_bites_when_the_flat_fallback_path_reads_the_mode(self):
        # Retargeted from the removed `foldedItems` branch to the final `else` (a turn drawn flat).
        bad = _mutate(BLK, "} else {\n                ForEach(Array(turn.blocks.enumerated())",
                      "} else {\n                let _ = readingRows\n                ForEach(Array(turn.blocks.enumerated())")
        self.assertTrue(turn_card_violations(bad))

    def test_bites_when_richReply_moves_or_repeats(self):
        bad = _mutate(BLK, "ownDeviceName: ownDeviceName, richReply: true, selectable: readsSafe)",
                      "ownDeviceName: ownDeviceName, richReply: true, selectable: readsSafe)\n        BlockView(block: .text(\"\", parentToolUseId: nil), canAnswer: false, onAnswer: { _ in }, richReply: true)")
        self.assertTrue(turn_card_violations(bad))

    def test_bites_when_the_hosted_loop_is_gone(self):
        bad = _mutate(BLK, "ForEach(hostedItems", "ForEach(otherItems")
        self.assertTrue(turn_card_violations(bad))


class OffLimitsTests(unittest.TestCase):
    def test_bites_on_each_off_limits_file(self):
        for path in off_limits_files():
            text = _read(path)
            for word in ("chatViewMode", "ChatReading", "readingRows", "HostedFoldRow"):
                self.assertTrue(off_limits_violations({path: text + "\nlet x = " + word + "\n"}), path)


class FoldRowTests(unittest.TestCase):
    def test_bites_on_each_forbidden_thing(self):
        for needle in (".onTapGesture { }", ".contextMenu { }", ".textSelection(.enabled)", "Link(\"x\", destination: u)", "openURL"):
            bad = _mutate(BLK, ".buttonStyle(.plain)\n        .accessibilityLabel(fold.accessibilityLabel)",
                          ".buttonStyle(.plain)\n        " + needle + "\n        .accessibilityLabel(fold.accessibilityLabel)")
            self.assertTrue(fold_row_violations(bad), needle)

    def test_bites_on_a_text_that_is_not_verbatim(self):
        bad = _mutate(BLK, "Text(verbatim: fold.title)", "Text(fold.title)")
        self.assertTrue(fold_row_violations(bad))


class KitPurityTests(unittest.TestCase):
    def test_bites_on_each_forbidden_import(self):
        for word in ("import SwiftUI", "import UIKit", "UserDefaults", "URLSession"):
            self.assertTrue(kit_purity_violations(_read(READING) + "\n" + word + "\n"), word)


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


BODY_COVER = re.compile(
    r"\.chatCover\(showingModeMenu\)\s*(?://[^\n]*\n\s*)*\.environment\(\\\.chatCovers,\s*covers\)")


def body_cover_violations(source):
    """The mode popover is also registered on the chat's own view, directly inside the modifier that
    provides `chatCovers`: toolbar content may not see that environment value, and a reporter without
    it does nothing."""
    out = []
    if not BODY_COVER.search(source):
        out.append("the mode popover is not registered on the chat body right before "
                   ".environment(\\.chatCovers, covers)")
    if source.count(".chatCover(showingModeMenu)") != 2:
        out.append("expected exactly two .chatCover(showingModeMenu): the toolbar button and the chat body")
    return out


class ModePopoverBodyCoverTests(unittest.TestCase):
    def test_the_mode_popover_is_registered_on_the_chat_body_too(self):
        self.assertEqual(body_cover_violations(CHAT), [])

    def test_bites_when_the_body_registration_is_removed(self):
        mutated = BODY_COVER.sub(".environment(\\.chatCovers, covers)", CHAT, count=1)
        self.assertNotEqual(mutated, CHAT)
        self.assertTrue(body_cover_violations(mutated))

    def test_bites_when_it_is_moved_outside_the_environment(self):
        m = BODY_COVER.search(CHAT)
        self.assertIsNotNone(m)
        mutated = (CHAT[:m.start()] + ".environment(\\.chatCovers, covers)\n        .chatCover(showingModeMenu)"
                   + CHAT[m.end():])
        self.assertTrue(body_cover_violations(mutated))


if __name__ == "__main__":
    unittest.main()
