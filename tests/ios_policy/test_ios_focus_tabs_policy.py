"""How the one focus screen's tabs and keyboard behave (slice S1c): source rules.

The Kit decides (`FocusOpenTab`, `FocusHold`, `ChatTabDot`, `FocusHeaderLink`, `QuietReconnect`); the views
only wire it. These scans pin what the view files must say and must not say, which no Kit test can see:

  1. a tab is selected in only three ways: his tap (the screen's `onSelect`), the status line's way back
     to Chat (`goToChat`), and the open-tab rule (`applyOpenTab`, whose pane comes from `FocusOpenTab`);
  2. an agent's show is held: the store's `.focusLayout` case hands every region `holding:` from
     `focusHolds`, and both screens report the hold through the Kit's `FocusHold.holding(`;
  3. the read gate is untouched: the card's area expression, the stall loop and the haptics call are what
     the one focus screen's first slice merged;
  4. a quiet reconnect never sends: Send and attach are disabled by `suspended`, and the footer picks the
     box only through `QuietReconnect.footer(`;
  5. the keyboard: leaving Chat drops the box's focus, and the hardware keyboard is read in one place;
  6. an arrival never changes tab: no `onChange` selects a tab or goes to Chat.

Every rule is a plain function over source text returning violations (empty == pass), bitten by a mutated
copy of the real file (each mutation is asserted to change the text).

This suite must never report a skip; SuiteNeverSkipsTests guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import re
import unittest

from test_ios_chat_view_mode_policy import balanced, code_of, normalise
from test_ios_focus_screen_policy import card_area_violations

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
APP = os.path.join(REPO_ROOT, "iOS", "Nostromo")
VIEWS = os.path.join(APP, "Views")
KIT = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit")

FOCUS = os.path.join(VIEWS, "DynamicFocusView.swift")
CHAT = os.path.join(VIEWS, "HostedChatView.swift")
COMPOSER = os.path.join(VIEWS, "HostedChatComposer.swift")
TRANSCRIPT = os.path.join(VIEWS, "TranscriptView.swift")
STORE = os.path.join(KIT, "Store", "DaemonStore.swift")

# What the one focus screen's first slice merged, as `normalise` reads it: this job must not touch them.
STALL_LOOP = (
    "ForEach(chat.stalls) { stall in let place = places[stall.stallId] ?? .elsewhere "
    "if let answerable = answerableCard(for: stall, place: place) { "
    "ApprovalCardView(model: answerable.model, actions: actions, position: answerable.position) "
    ".id(answerable.model.card.cardId) } else if let card = keptCard(for: stall) { "
    "ApprovalCardView(model: card, actions: actions, readOnly: true) .id(card.card.cardId) } else { "
    "ApprovalStallCard(stall: stall, host: host, gate: chat.approvalsGate, place: place) } }"
)
HAPTICS_CALL = (
    "actions.approvalFeedbackSnapshot( currentCardId: currentCardId, seenCardIds: seenCardIds, "
    "appActive: scenePhase == .active && chatShown)"
)


def _read(path):
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def _mutate(text, old, new, count=1):
    assert old in text, old
    out = text.replace(old, new, count)
    assert out != text
    return out


def _block(code, pattern):
    """The text of every `{...}` block that follows each match of `pattern` (the pattern ends at the `{`)."""
    blocks = []
    for m in re.finditer(pattern, code):
        end = balanced(code, m.end() - 1)
        blocks.append((m.start(), end))
    return blocks


def _inside(spans, index):
    return any(start <= index < end for start, end in spans)


# --------------------------------------------------------------------------
# Rules
# --------------------------------------------------------------------------

def tab_selection_violations(source):
    """1. Every `selectPane(` in the frame's file is in the screen's `onSelect` closure, in `goToChat`, or
    in `applyOpenTab`; the open-tab call's pane is the one `FocusOpenTab.initial(` returned; `goToChat`
    selects only what `FocusChatShown.selections(` names."""
    code = code_of(source)
    out = []
    allowed = {
        "onSelect": _block(code, r"\bonSelect:\s*\{"),
        "goToChat": _block(code, r"func\s+goToChat\([^)]*\)[^{]*\{"),
        "applyOpenTab": _block(code, r"func\s+applyOpenTab\([^)]*\)[^{]*\{"),
    }
    for name in ("goToChat", "applyOpenTab"):
        if len(allowed[name]) != 1:
            out.append("expected one %s function: the scan is stale" % name)
    calls = [m.start() for m in re.finditer(r"\.selectPane\(", code)]
    if not calls:
        out.append("the file selects no tab at all: the scan is stale")
    for index in calls:
        if not any(_inside(spans, index) for spans in allowed.values()):
            out.append("selectPane( outside the strip's onSelect, goToChat and applyOpenTab")
    if len(re.findall(r"\bFocusOpenTab\.initial\(", code)) != 1:
        out.append("expected exactly one FocusOpenTab.initial( call")
    for start, end in allowed["applyOpenTab"]:
        body = code[start:end]
        if not re.search(r"let\s+front\s*=\s*FocusOpenTab\.initial\(", body):
            out.append("applyOpenTab's pane does not come from FocusOpenTab.initial(")
        for m in re.finditer(r"\.selectPane\(", body):
            args = body[m.end():balanced(body, m.end() - 1) - 1]
            if not re.search(r"paneId:\s*front\b", args):
                out.append("applyOpenTab selects a pane that is not `front`")
    for start, end in allowed["goToChat"]:
        body = code[start:end]
        if not re.search(r"for\s+selection\s+in\s+FocusChatShown\.selections\(plan:\s*plan\)", body):
            out.append("goToChat does not walk FocusChatShown.selections(")
        for m in re.finditer(r"\.selectPane\(", body):
            args = body[m.end():balanced(body, m.end() - 1) - 1]
            if not re.search(r"paneId:\s*selection\.paneId\b", args):
                out.append("goToChat selects something other than the Chat selection")
    return out


def hold_violations(store_source, focus_source, chat_source):
    """2. The store passes the hold to every region apply; both screens report it."""
    store = code_of(store_source)
    out = []
    start = store.find("case .focusLayout(")
    end = store.find("case .paneContent(", start)
    if start < 0 or end < 0:
        return ["the store's .focusLayout case is not found: the scan is stale"]
    case = store[start:end]
    applies = [m for m in re.finditer(r"\bregion\.apply\(", case)]
    if not applies:
        out.append("the .focusLayout case applies no region change: the scan is stale")
    for m in applies:
        args = normalise(case[m.end():balanced(case, m.end() - 1) - 1])
        if not re.search(r"holding:\s*focusHolds\.contains\(tag\)\s*$", args):
            out.append("a region apply in .focusLayout is not handed holding: focusHolds.contains(tag)")
    focus = code_of(focus_source)
    if not re.search(r"store\.setFocusHold\(tag:\s*tag,\s*holding:\s*holding\)", focus):
        out.append("the frame does not write the hold to the store")
    chat = code_of(chat_source)
    if len(re.findall(r"\bFocusHold\.holding\(", chat)) != 1:
        out.append("the routed chat does not compute its hold with FocusHold.holding( exactly once")
    if not re.search(r"FocusHold\.holding\(\s*composerFocused:\s*composerFocused,\s*cardCurrent:\s*currentCardId\s*!=\s*nil\s*\)", chat):
        out.append("the hold is not (box has focus, a card is current)")
    if not re.search(r"context\.setHold\(holding\)", chat):
        out.append("the routed chat does not hand its hold to the frame")
    return out


def read_gate_violations(chat_source):
    """3. The area expression (the existing scan), the stall loop and the haptics call are unchanged."""
    out = list(card_area_violations(chat_source))
    code = code_of(chat_source)
    loops = _block(code, r"ForEach\(chat\.stalls\)\s*\{")
    if len(loops) != 1 or normalise(code[loops[0][0]:loops[0][1]]) != STALL_LOOP:
        out.append("the stall loop is not what the first slice merged")
    calls = [m for m in re.finditer(r"actions\.approvalFeedbackSnapshot\(", code)]
    if len(calls) != 1 or normalise(code[calls[0].start():balanced(code, calls[0].end() - 1)]) != HAPTICS_CALL:
        out.append("the approvalFeedbackSnapshot( call is not what the first slice merged")
    return out


def quiet_reconnect_violations(composer_source, chat_source):
    """4. With `suspended`, Send and attach are disabled by an expression naming it, and the footer picks
    the box only through `QuietReconnect.footer(`; `suspended: true` only in the suspended-box branch."""
    out = []
    composer = code_of(composer_source)
    if not re.search(r"ComposerAttachButton\([^)]*\)\s*\.disabled\([^)]*\bsuspended\b[^)]*\)", composer):
        out.append("the attach button is not disabled by suspended")
    sends = [m.start() for m in re.finditer(r"\bactions\.send\(", composer)]
    if len(sends) != 1:
        return out + ["expected one actions.send( call"]
    tail = composer[sends[0]:]
    disabled = re.search(r"\.disabled\(([^)]*)\)", tail)
    if not disabled or not re.search(r"\bsuspended\b", disabled.group(1)):
        out.append("the Send button is not disabled by suspended")
    chat = code_of(chat_source)
    if len(re.findall(r"\bQuietReconnect\.footer\(", chat)) != 1:
        out.append("the footer does not pick the box through QuietReconnect.footer( exactly once")
    for m in re.finditer(r"\bHostedChatComposer\(", chat):
        args = chat[m.end():balanced(chat, m.end() - 1) - 1]
        before = chat[:m.start()]
        branch = re.findall(r"(?:if|else if)\s+([^{]*?)\s*\{", before)[-1:]
        if "suspended: true" in args and branch != ["kind == .suspendedBox"]:
            out.append("a suspended box is drawn outside the .suspendedBox branch")
        if "suspended: true" not in args and branch != ["kind == .box"]:
            out.append("a live box is drawn outside the .box branch")
    return out


def keyboard_violations(composer_source, app_sources):
    """5. The box drops focus when Chat is hidden; the hardware keyboard is read in one place."""
    out = []
    composer = code_of(composer_source)
    handler = re.search(r"\.onChange\(of:\s*chatShown\)\s*\{", composer)
    if not handler:
        return ["the composer does not watch chatShown: the scan is stale"]
    body = composer[handler.start():balanced(composer, handler.end() - 1)]
    if not re.search(r"if\s+!shown\s*\{\s*focused\s*=\s*false\s*\}", body):
        out.append("the box keeps its focus when Chat is hidden")
    if not re.search(r"else\s+if\s+HardwareKeyboard\.isAttached\s*\{\s*focused\s*=\s*true\s*\}", body):
        out.append("showing Chat does not focus the box for a hardware keyboard only")
    readers = [name for name, source in sorted(app_sources.items())
               for _ in re.finditer(r"\bGCKeyboard\b", code_of(source))]
    if readers != ["HostedChatComposer.swift"]:
        out.append("GCKeyboard is read in %r, not exactly one place in HostedChatComposer.swift" % readers)
    return out


def no_automatic_tab_change_violations(sources):
    """6. `sources`: {name: source} of the frame, the routed chat and the paired chat. No `onChange` or
    `task` body selects a tab or goes to Chat, and `goToChat` is only ever a button's action."""
    out = []
    for name, source in sorted(sources.items()):
        code = code_of(source)
        spans = _block(code, r"\.(?:onChange|task|onAppear|onDisappear)\([^{]*\{")
        for m in re.finditer(r"\b(?:selectPane|goToChat)\b", code):
            if _inside(spans, m.start()):
                out.append("%s: %s is reached from an onChange/task body" % (name, m.group(0)))
        if re.search(r"noteArrival:\s*\{[^}]*\b(?:selectPane|goToChat)\b", code):
            out.append("%s: noteArrival selects a tab" % name)
    return out


def app_swift_sources():
    out = {}
    for root, _dirs, files in os.walk(APP):
        for name in files:
            if name.endswith(".swift"):
                out[name] = _read(os.path.join(root, name))
    return out


# --------------------------------------------------------------------------
# Tests
# --------------------------------------------------------------------------

class RealTreeTests(unittest.TestCase):
    def test_a_tab_is_selected_in_only_three_ways(self):
        self.assertEqual(tab_selection_violations(_read(FOCUS)), [])

    def test_shows_are_held(self):
        self.assertEqual(hold_violations(_read(STORE), _read(FOCUS), _read(CHAT)), [])

    def test_the_read_gate_is_untouched(self):
        self.assertEqual(read_gate_violations(_read(CHAT)), [])

    def test_a_quiet_reconnect_never_sends(self):
        self.assertEqual(quiet_reconnect_violations(_read(COMPOSER), _read(CHAT)), [])

    def test_the_keyboard_follows_the_tab(self):
        self.assertEqual(keyboard_violations(_read(COMPOSER), app_swift_sources()), [])

    def test_an_arrival_never_changes_tab(self):
        self.assertEqual(no_automatic_tab_change_violations(
            {"DynamicFocusView.swift": _read(FOCUS), "HostedChatView.swift": _read(CHAT),
             "TranscriptView.swift": _read(TRANSCRIPT)}), [])


class BiteTests(unittest.TestCase):
    # 1
    def test_selection_bites_on_a_select_in_an_on_change(self):
        bad = _read(FOCUS) + "\n.onChange(of: x) { _, _ in store.selectPane(tag: tag, regionPath: r, paneId: p) }\n"
        self.assertTrue(tab_selection_violations(bad))

    def test_selection_bites_when_the_open_tab_pane_does_not_come_from_the_rule(self):
        self.assertTrue(tab_selection_violations(_mutate(_read(FOCUS), "paneId: front)", 'paneId: "diff")')))

    def test_selection_bites_when_go_to_chat_selects_another_pane(self):
        self.assertTrue(tab_selection_violations(_mutate(_read(FOCUS), "paneId: selection.paneId", 'paneId: "diff"')))

    # 2
    def test_hold_bites_on_a_show_that_is_never_held(self):
        self.assertTrue(hold_violations(_mutate(_read(STORE), "holding: focusHolds.contains(tag)", "holding: false"),
                                        _read(FOCUS), _read(CHAT)))

    def test_hold_bites_when_the_frame_drops_its_call(self):
        self.assertTrue(hold_violations(_read(STORE), _mutate(_read(FOCUS), "store.setFocusHold(tag: tag, holding: holding)", ""),
                                        _read(CHAT)))

    def test_hold_bites_when_the_chat_stops_computing_it_with_the_rule(self):
        self.assertTrue(hold_violations(_read(STORE), _read(FOCUS),
                                        _mutate(_read(CHAT), "FocusHold.holding(composerFocused: composerFocused,", "(composerFocused:")))

    # 3
    def test_read_gate_bites_when_the_area_is_always_the_chats(self):
        self.assertTrue(read_gate_violations(_mutate(_read(CHAT), "chatShown: chatShown))", "chatShown: true))")))

    def test_read_gate_bites_when_the_stall_loop_changes(self):
        self.assertTrue(read_gate_violations(_mutate(_read(CHAT), "readOnly: true", "readOnly: false")))

    def test_read_gate_bites_when_the_haptics_call_changes(self):
        self.assertTrue(read_gate_violations(_mutate(_read(CHAT), "appActive: scenePhase == .active && chatShown",
                                                     "appActive: scenePhase == .active")))

    # 4
    def test_quiet_reconnect_bites_when_send_is_not_disabled_by_suspended(self):
        self.assertTrue(quiet_reconnect_violations(
            _mutate(_read(COMPOSER), ".disabled(!sendEnabled || suspended)", ".disabled(!sendEnabled)"), _read(CHAT)))

    def test_quiet_reconnect_bites_when_attach_is_not_disabled_by_suspended(self):
        self.assertTrue(quiet_reconnect_violations(
            _mutate(_read(COMPOSER), ".disabled(suspended)", ".disabled(false)"), _read(CHAT)))

    def test_quiet_reconnect_bites_when_the_footer_stops_using_the_kit_rule(self):
        self.assertTrue(quiet_reconnect_violations(
            _read(COMPOSER), _mutate(_read(CHAT), "QuietReconnect.footer(availability: availability,",
                                     "Footer.pick(availability: availability,")))

    def test_quiet_reconnect_bites_when_a_suspended_box_is_drawn_for_another_state(self):
        self.assertTrue(quiet_reconnect_violations(
            _read(COMPOSER), _mutate(_read(CHAT), "} else if kind == .suspendedBox {", "} else if availability == .watch {")))

    # 5
    def test_keyboard_bites_when_the_box_keeps_focus_while_chat_is_hidden(self):
        self.assertTrue(keyboard_violations(
            _mutate(_read(COMPOSER), "focused = false\n            } else", "\n            } else"), app_swift_sources()))

    def test_keyboard_bites_on_a_second_hardware_keyboard_read(self):
        sources = app_swift_sources()
        sources["Other.swift"] = "import GameController\nlet k = GCKeyboard.coalesced\n"
        self.assertTrue(keyboard_violations(_read(COMPOSER), sources))

    def test_keyboard_bites_when_it_is_not_read_at_all(self):
        self.assertTrue(keyboard_violations(_mutate(_read(COMPOSER), "GCKeyboard.coalesced", "nil as Int?"),
                                            {"HostedChatComposer.swift": _mutate(_read(COMPOSER), "GCKeyboard.coalesced", "nil as Int?")}))

    # 6
    def test_arrival_bites_when_the_tail_change_goes_to_chat(self):
        sources = {"HostedChatView.swift": _mutate(_read(CHAT), "{ context.noteArrival() }\n                if atBottom",
                                                   "{ context.goToChat() }\n                if atBottom")}
        self.assertTrue(no_automatic_tab_change_violations(sources))

    def test_arrival_bites_when_the_paired_chat_selects_a_tab_on_arrival(self):
        sources = {"TranscriptView.swift": _mutate(_read(TRANSCRIPT), "{ onArrival() }",
                                                   "{ onArrival(); store.selectPane(tag: tag) }")}
        self.assertTrue(no_automatic_tab_change_violations(sources))

    def test_arrival_bites_when_the_frame_selects_in_a_task(self):
        bad = _read(FOCUS) + "\n.task(id: tag) { store.selectPane(tag: tag, regionPath: r, paneId: p) }\n"
        self.assertTrue(no_automatic_tab_change_violations({"DynamicFocusView.swift": bad}))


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
