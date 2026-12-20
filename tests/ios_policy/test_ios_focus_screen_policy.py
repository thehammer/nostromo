"""One focus screen for every personal focus (iPhone and iPad, slice S1b): source rules.

The Kit decides (`FocusEntry`, `FocusChatShown`, `FocusCardArea`, `FocusPRLine`, the tab words); the views
only wire it. These scans pin what the view files must say and must not say, which no Kit test can see:

  1. the approval card's area fails closed while Chat is hidden (`FocusCardArea.area(` around the chat's
     own, unchanged `ApprovalEndVisibility.cardArea(...)`);
  2. `chatShown` comes from the Kit's rule, once, in the frame, and hides the Chat container from
     VoiceOver and touch;
  3. the approval card is drawn in one place (the Chat tab's stall loop; the Deny sheet draws it read-only);
  4. the card's arrival haptic needs Chat shown;
  5. one destination: Sessions and Queue open `FocusScreen(`, the `work` sheet survives;
  6. the title is the focus's label, never a tab's;
  7. the tab words;
  8. the app-switcher cover;
  9. no shortcut answers anything;
 10. a routed focus never reads the paired machine's layouts.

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

from test_ios_chat_view_mode_policy import READ_GATE_WRAPPED, balanced, code_of, normalise

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
APP = os.path.join(REPO_ROOT, "iOS", "Nostromo")
VIEWS = os.path.join(APP, "Views")
KIT = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit")

CHAT_VIEW = os.path.join(VIEWS, "HostedChatView.swift")
FOCUS_VIEW = os.path.join(VIEWS, "DynamicFocusView.swift")
FOCUS_LIST = os.path.join(VIEWS, "FocusListView.swift")
QUEUE_LIST = os.path.join(VIEWS, "MergedQueueList.swift")
TAB_PLAN = os.path.join(KIT, "Layout", "TabPlan.swift")
RULES = os.path.join(KIT, "UI", "FocusScreenRules.swift")


def _read(path):
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def _mutate(text, old, new, count=1):
    assert old in text, old
    out = text.replace(old, new, count)
    assert out != text
    return out


# --------------------------------------------------------------------------
# Rules
# --------------------------------------------------------------------------

def card_area_violations(source):
    """1. HostedChatView sets `approvalVisibleArea` exactly once, to the wrapped, unchanged rule."""
    code = code_of(source)
    sets = list(re.finditer(r"\.environment\(\s*\\\.approvalVisibleArea\s*,", code))
    if len(sets) != 1:
        return ["expected exactly one `.environment(\\.approvalVisibleArea,`, found %d" % len(sets)]
    end = balanced(code, code.index("(", sets[0].start()))
    args = normalise(code[sets[0].end():end - 1])
    if args != READ_GATE_WRAPPED:
        return ["the card area is not FocusCardArea.area(<the chat's own rule>, chatShown: chatShown): " + args]
    if len(re.findall(r"\bapprovalVisibleArea\b", code)) != 1:
        return ["approvalVisibleArea is named outside the one .environment(...) that sets it"]
    return []


def chat_shown_violations(source):
    """2. In the frame: one `FocusChatShown.isShown(` call; every `chat(` call is handed `chatShown`; both
    hidden-Chat containers carry the accessibility and hit-testing modifiers keyed on it."""
    code = code_of(source)
    out = []
    if len(re.findall(r"\bFocusChatShown\.isShown\(", code)) != 1:
        out.append("expected exactly one FocusChatShown.isShown( call")
    # The frame hands Chat one `FocusChatContext` whose `shown` IS `chatShown`, and calls `chat(` in one
    # place (`chatSurface`), which every Chat container goes through.
    if not re.search(r"FocusChatContext\(\s*shown:\s*chatShown,", code):
        out.append("the context handed to Chat does not carry shown: chatShown")
    calls = re.findall(r"(?<![\w.])chat\(([^)]*)\)", code)
    if len(calls) != 1:
        out.append("the frame no longer calls chat( in exactly one place (chatSurface): the scan is stale")
    out += ["chat(%s) is not handed the context" % a for a in calls if a.strip() != "context"]
    surfaces = re.findall(r"(?<![\w.])chatSurface\(([^)]*)\)", code)
    if len(surfaces) < 4:  # the definition plus the three places
        out.append("the frame no longer draws Chat in its three places: the scan is stale")
    out += ["chatSurface(%s) is not handed the context" % a for a in surfaces
            if a.strip() not in ("context", "_ context: FocusChatContext")]
    if code.count(".accessibilityHidden(!chatShown)") != 2:
        out.append("the hidden Chat is not hidden from accessibility in both containers")
    if code.count(".allowsHitTesting(chatShown)") != 2:
        out.append("the hidden Chat still takes touches in one of the containers")
    if code.count(".opacity(chatShown ? 1 : 0)") != 1:
        out.append("the strip's Chat container is not hidden by opacity while a pane is in front")
    return out


def card_drawn_in_one_place_violations(files):
    """3. `files`: {path: source} of every app Swift file. `ApprovalCardView(` is drawn only in
    HostedChatView.swift, only inside `ForEach(chat.stalls)`."""
    out = []
    for path, source in sorted(files.items()):
        name = os.path.basename(path)
        code = code_of(source)
        uses = [m.start() for m in re.finditer(r"(?<![\w.])ApprovalCardView\(", code)]
        if name == "ApprovalCardView.swift" or not uses:
            continue
        if name == "DenyConfirmView.swift":
            # The notification's Deny sheet (N1): a separate presentation, every card READ-ONLY (no buttons).
            out += ["DenyConfirmView.swift draws an interactive ApprovalCardView("
                    for u in uses if "readOnly: true" not in code[u:balanced(code, u + len("ApprovalCardView"))]]
            continue
        if name != "HostedChatView.swift":
            out.append("%s draws ApprovalCardView(" % name)
            continue
        loop = re.search(r"ForEach\(chat\.stalls\)\s*\{", code)
        if not loop:
            out.append("HostedChatView has no ForEach(chat.stalls) loop")
            continue
        end = balanced(code, loop.end() - 1)
        out += ["HostedChatView draws ApprovalCardView( outside the stall loop" for u in uses
                if not loop.end() <= u < end]
    return out


def haptic_violations(source):
    """4. The approval card's arrival haptic needs Chat shown."""
    code = code_of(source)
    m = re.search(r"approvalFeedbackSnapshot\(", code)
    if not m:
        return ["no approvalFeedbackSnapshot( call: the scan is stale"]
    args = normalise(code[m.end():balanced(code, m.end() - 1) - 1])
    if not re.search(r"appActive:\s*scenePhase == \.active && chatShown$", args):
        return ["the card's haptic is not keyed on `scenePhase == .active && chatShown`: " + args]
    return []


def one_destination_violations(focus_list, queue_list):
    """5. Sessions opens `FocusScreen(`; the Queue list (Mother jobs only) names no chat or focus screen;
    neither names the two screens; the work sheet survives."""
    out = []
    code = code_of(focus_list)
    if not re.search(r"\bFocusScreen\(", code):
        out.append("FocusListView.swift never opens FocusScreen(")
    for banned in ("DynamicFocusView(", "HostedChatView("):
        if banned in code:
            out.append("FocusListView.swift names %s: one destination is FocusScreen(" % banned)
    queue_code = code_of(queue_list)
    for banned in ("FocusScreen(", "DynamicFocusView(", "HostedChatView("):
        if banned in queue_code:
            out.append("MergedQueueList.swift names %s: the Queue is Mother jobs, sessions open from Sessions" % banned)
    code = code_of(focus_list)
    if not re.search(r"\.sheet\(item:[^)]*\)\s*\{[^}]*HostedFocusSheet\(", code):
        out.append("FocusListView no longer presents HostedFocusSheet")
    if "FocusEntry.destination(" not in code:
        out.append("FocusListView does not decide by FocusEntry.destination(")
    return out


def title_violations(name, source):
    """6. Every `.navigationTitle(` takes the focus's label (or its placeholder name), never a tab's."""
    code = code_of(source)
    out = []
    for m in re.finditer(r"\.navigationTitle\(", code):
        arg = normalise(code[m.end():balanced(code, m.end() - 1) - 1])
        if arg not in ("label", "displayName"):
            out.append("%s: .navigationTitle(%s) is not the focus's label" % (name, arg))
    return out


def tab_words_violations(source):
    """7. The tab words: none of the old ones, all of the new."""
    code = code_of(source)
    out = ["TabPlan.swift has the literal %s" % w for w in ('"Repl"', '"View"', '"Conversation"') if w in code]
    out += ["TabPlan.swift lacks the word %s" % w
            for w in ('"Chat"', '"PR comments"', '"Interface"', '"Terminal"', '"Pane"') if w not in code]
    return out


def snapshot_cover_violations(source):
    """8. The frame covers itself while the app is anything but active, with a view that draws no focus text."""
    code = code_of(source)
    out = []
    if not re.search(r"\.overlay\s*\{\s*if\s+scenePhase\s*!=\s*\.active\s*\{\s*FocusSnapshotCover\(\)\s*\}\s*\}", code):
        out.append("the frame has no `.overlay { if scenePhase != .active { FocusSnapshotCover() } }`")
    m = re.search(r"struct\s+FocusSnapshotCover\b[^{]*\{", code)
    if not m:
        return out + ["no FocusSnapshotCover view"]
    body = code[m.end() - 1:balanced(code, m.end() - 1)]
    for t in re.finditer(r"\bText\(", body):
        arg = body[t.end():balanced(body, t.end() - 1) - 1].strip()
        if not re.fullmatch(r'"[^"\\]*"', arg):
            out.append("the snapshot cover draws Text(%s): it may show nothing from a focus" % arg)
    for word in ("store", "label", "tag", "transcript", "layout"):
        if re.search(r"\b%s\b" % word, body):
            out.append("the snapshot cover reads %r" % word)
    return out


def shortcut_violations(source):
    """9. No shortcut: nothing on the focus screen can answer from a keyboard."""
    code = code_of(source)
    return ["DynamicFocusView.swift has %s" % w for w in (".keyboardShortcut(", "onKeyPress") if w in code]


def routed_layout_violations(source):
    """10. A routed focus never reads the paired machine's layouts or regions, and has no panes."""
    code = code_of(source)
    out = ["HostedChatView.swift names %s" % w for w in ("focusLayouts", "focusRegionStates") if w in code]
    frames = list(re.finditer(r"FocusScreenFrame\(", code))
    if len(frames) != 1:
        return out + ["expected exactly one FocusScreenFrame( in HostedChatView.swift"]
    args = normalise(code[frames[0].end():balanced(code, frames[0].end() - 1) - 1])
    if not re.search(r"\blayout: nil,", args):
        out.append("the routed focus's frame is not handed `layout: nil`")
    return out


# --------------------------------------------------------------------------
# Real tree
# --------------------------------------------------------------------------

def _app_files():
    out = {}
    for dirpath, _dirs, names in os.walk(APP):
        for n in names:
            if n.endswith(".swift"):
                out[os.path.join(dirpath, n)] = _read(os.path.join(dirpath, n))
    return out


def routing_violations(list_source):
    """11. A tapped row names its Mac: host is nil ONLY for the primary (the paired machine), so another
    Mac's row never opens the paired machine's screen."""
    code = code_of(list_source)
    found = re.findall(r"FocusScreenSelection\(\s*host:\s*([^,]*?),", code)
    expected = "section.host.isPrimary ? nil : section.host.name"
    if len(found) != 1:
        return ["expected exactly one FocusScreenSelection( built in the list, found %d" % len(found)]
    if normalise(found[0]) != expected:
        return ["the selection's host is not `%s`: %s" % (expected, found[0])]
    return []


def chat_shown_tree_violations(rules_source):
    """12. `FocusChatShown.isShown` walks the region TREE (every tab entry, nested groups included); it is
    never computed from the flat `plan.regions` list, which counts only single-pane tabs."""
    code = code_of(rules_source)
    start = code.find("enum FocusChatShown")
    if start < 0:
        return ["FocusChatShown is missing"]
    end = balanced(code, code.index("{", start))
    body = code[start:end]
    out = []
    if re.search(r"\.regions\b(?!\()", body.replace("case .regions", "")):
        out.append("FocusChatShown reads the flat region list")
    if "RegionNode" not in body or ".tabbed" not in body:
        out.append("FocusChatShown does not walk the region tree")
    return out


CHAT = _read(CHAT_VIEW)
FOCUS = _read(FOCUS_VIEW)
LIST = _read(FOCUS_LIST)
QUEUE = _read(QUEUE_LIST)
PLAN = _read(TAB_PLAN)
RULES_SRC = _read(RULES)


class RealTreeTests(unittest.TestCase):
    def test_the_card_area_fails_closed_while_chat_is_hidden(self):
        self.assertEqual(card_area_violations(CHAT), [])

    def test_chat_shown_comes_from_the_frames_rule_and_hides_the_chat(self):
        self.assertEqual(chat_shown_violations(FOCUS), [])

    def test_the_card_is_drawn_in_one_place(self):
        files = _app_files()
        self.assertIn(CHAT_VIEW, files)
        self.assertEqual(card_drawn_in_one_place_violations(files), [])

    def test_the_cards_haptic_needs_chat_shown(self):
        self.assertEqual(haptic_violations(CHAT), [])

    def test_the_sessions_list_observes_the_push_model_it_reads(self):
        code = code_of(LIST)
        self.assertTrue(re.search(r"@ObservedObject\s+var\s+push\s*:\s*PushModel", code),
                        "FocusListView must observe PushModel")
        self.assertNotIn("session.push?.waiting", code, "reads the push model without observing it")

    def test_there_is_one_destination_and_the_work_sheet_survives(self):
        self.assertEqual(one_destination_violations(LIST, QUEUE), [])

    def test_the_title_is_the_focus_label(self):
        self.assertEqual(title_violations("DynamicFocusView.swift", FOCUS), [])
        self.assertEqual(title_violations("HostedChatView.swift", CHAT), [])
        self.assertIn(".navigationTitle(", code_of(FOCUS), "the title scan is stale")

    def test_the_tab_words(self):
        self.assertEqual(tab_words_violations(PLAN), [])

    def test_the_app_switcher_snapshot_is_covered(self):
        self.assertEqual(snapshot_cover_violations(FOCUS), [])

    def test_no_shortcut_answers_anything(self):
        self.assertEqual(shortcut_violations(FOCUS), [])

    def test_a_routed_focus_never_reads_the_primarys_layouts(self):
        self.assertEqual(routed_layout_violations(CHAT), [])

    def test_another_macs_row_never_opens_the_paired_machines_screen(self):
        self.assertEqual(routing_violations(LIST), [])

    def test_chat_shown_walks_the_region_tree(self):
        self.assertEqual(chat_shown_tree_violations(RULES_SRC), [])


# --------------------------------------------------------------------------
# Bites
# --------------------------------------------------------------------------

class BiteTests(unittest.TestCase):
    # 1
    def test_card_area_bites_when_the_wrapper_is_dropped(self):
        bad = _mutate(CHAT, "FocusCardArea.area(ApprovalEndVisibility.cardArea(",
                      "ApprovalEndVisibility.cardArea(")
        bad = _mutate(bad, "appCoverUp)),\n                                            chatShown: chatShown))",
                      "appCoverUp))")
        self.assertTrue(card_area_violations(bad))

    def test_card_area_bites_when_chat_is_always_shown(self):
        self.assertTrue(card_area_violations(_mutate(CHAT, "chatShown: chatShown))", "chatShown: true))")))

    def test_card_area_bites_when_the_inner_rule_changes(self):
        self.assertTrue(card_area_violations(_mutate(CHAT, "latestButtonShown: !atBottom", "latestButtonShown: false")))

    def test_card_area_bites_on_a_second_setter(self):
        self.assertTrue(card_area_violations(CHAT + "\n.environment(\\.approvalVisibleArea, .zero)\n"))

    # 2
    def test_chat_shown_bites_when_the_strip_hands_chat_true(self):
        self.assertTrue(chat_shown_violations(_mutate(FOCUS, "shown: chatShown,", "shown: true,")))

    def test_chat_shown_bites_when_voiceover_can_still_reach_the_hidden_chat(self):
        self.assertTrue(chat_shown_violations(_mutate(FOCUS, ".accessibilityHidden(!chatShown)", "")))

    def test_chat_shown_bites_when_the_hidden_chat_takes_touches(self):
        self.assertTrue(chat_shown_violations(_mutate(FOCUS, ".allowsHitTesting(chatShown)", "")))

    def test_chat_shown_bites_when_the_rule_is_computed_a_second_time(self):
        self.assertTrue(chat_shown_violations(FOCUS + "\nlet again = FocusChatShown.isShown(plan: p, region: r)\n"))

    # 3
    def test_card_bites_when_drawn_in_the_frames_header_slot(self):
        files = _app_files()
        files[FOCUS_VIEW] = _mutate(FOCUS, "header(context)\n",
                                    "header(context)\n            ApprovalCardView(model: m, actions: a, position: nil)\n")
        self.assertTrue(card_drawn_in_one_place_violations(files))

    def test_card_bites_when_drawn_outside_the_stall_loop(self):
        files = _app_files()
        files[CHAT_VIEW] = CHAT + "\nlet x = ApprovalCardView(model: m, actions: a)\n"
        self.assertTrue(card_drawn_in_one_place_violations(files))

    def test_card_bites_when_the_deny_sheet_draws_an_interactive_one(self):
        files = _app_files()
        path = os.path.join(VIEWS, "DenyConfirmView.swift")
        files[path] = _mutate(files[path], "readOnly: true,", "readOnly: false,")
        self.assertTrue(card_drawn_in_one_place_violations(files))

    def test_card_bites_when_a_pane_or_the_transcript_draws_one(self):
        files = _app_files()
        for name in ("TranscriptView.swift", "MergedQueueList.swift", "FocusListView.swift"):
            path = os.path.join(VIEWS, name)
            mutated = dict(files)
            mutated[path] = files[path] + "\nlet x = ApprovalCardView(model: m, actions: a)\n"
            self.assertTrue(card_drawn_in_one_place_violations(mutated), name)

    # 4
    def test_haptic_bites_when_chat_shown_is_dropped(self):
        self.assertTrue(haptic_violations(_mutate(CHAT, "appActive: scenePhase == .active && chatShown",
                                                  "appActive: scenePhase == .active")))

    # 5
    def test_destination_bites_when_the_primary_link_returns(self):
        bad = LIST + "\nlet x = NavigationLink { DynamicFocusView(tag: t, label: l) } label: { c }\n"
        self.assertTrue(one_destination_violations(bad, QUEUE))

    def test_destination_bites_when_the_queue_opens_the_chat_directly(self):
        bad = QUEUE + "\nlet x = HostedChatView(host: h, tag: t, label: l)\n"
        self.assertTrue(one_destination_violations(LIST, bad))

    def test_destination_bites_when_the_sheet_is_dropped(self):
        self.assertTrue(one_destination_violations(
            _mutate(LIST, "HostedFocusSheet(selection: selection)", "EmptyView()"), QUEUE))

    def test_destination_bites_when_the_kit_no_longer_decides(self):
        self.assertTrue(one_destination_violations(_mutate(LIST, "FocusEntry.destination(", "decide("), QUEUE))

    # 6
    def test_title_bites_when_it_follows_a_tab(self):
        bad = _mutate(FOCUS, ".navigationTitle(label)", ".navigationTitle(plan.first?.label ?? label)")
        self.assertTrue(title_violations("DynamicFocusView.swift", bad))
        bad = _mutate(CHAT, ".navigationTitle(label)", ".navigationTitle(tabLabel)")
        self.assertTrue(title_violations("HostedChatView.swift", bad))

    # 7
    def test_tab_words_bite_when_an_old_word_returns(self):
        for old, new in (('"Chat"', '"Repl"'), ('"Pane"', '"View"'), ('"PR comments"', '"Conversation"')):
            self.assertTrue(tab_words_violations(PLAN.replace(old, new)), old)
        self.assertTrue(tab_words_violations(PLAN + '\nlet x = "View"\n'))

    # 8
    def test_the_cover_bites_when_it_only_covers_the_background(self):
        self.assertTrue(snapshot_cover_violations(_mutate(FOCUS, "scenePhase != .active", "scenePhase == .background")))

    def test_the_cover_bites_when_it_draws_focus_text(self):
        bad = _mutate(FOCUS, 'Text("Nostromo")', "Text(label)")
        self.assertTrue(snapshot_cover_violations(bad))

    def test_the_cover_bites_when_it_is_dropped(self):
        self.assertTrue(snapshot_cover_violations(_mutate(FOCUS, "FocusSnapshotCover() }", "EmptyView() }")))

    # 9
    def test_shortcuts_bite(self):
        self.assertTrue(shortcut_violations(FOCUS + "\nx.keyboardShortcut(.return)\n"))
        self.assertTrue(shortcut_violations(FOCUS + "\nx.onKeyPress(.return) { .handled }\n"))

    # 10
    def test_routed_focus_bites_when_it_reads_the_primarys_layouts(self):
        self.assertTrue(routed_layout_violations(_mutate(CHAT, "            layout: nil,", "            layout: store.focusLayouts[tag],")))
        self.assertTrue(routed_layout_violations(CHAT + "\nlet r = store.focusRegionStates[tag]\n"))

    # 11
    def test_routing_bites_when_the_host_is_always_nil(self):
        self.assertTrue(routing_violations(_mutate(LIST, "FocusScreenSelection(host: section.host.isPrimary ? nil : section.host.name,", "FocusScreenSelection(host: nil,")))
        self.assertTrue(routing_violations(_mutate(LIST, "FocusScreenSelection(host: section.host.isPrimary ? nil : section.host.name", "FocusScreenSelection(host: section.host.isPrimary ? section.host.name : nil")))

    # 12
    def test_chat_shown_bites_when_computed_from_the_flat_list(self):
        flat = _mutate(RULES_SRC, "guard replCount(in: root) == 1 else { return false }",
                       "return plan.regions.contains { $0.paneIds.contains(chatPaneId) }\n            guard replCount(in: root) == 1 else { return false }")
        self.assertTrue(chat_shown_tree_violations(flat))
        self.assertTrue(chat_shown_tree_violations(_mutate(RULES_SRC, ".tabbed", ".other", count=99)))

    def test_comments_naming_the_forbidden_things_are_not_violations(self):
        self.assertEqual(routed_layout_violations(CHAT + "\n// never focusLayouts\n"), [])
        self.assertEqual(shortcut_violations(FOCUS + "\n// no .keyboardShortcut( here\n"), [])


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
