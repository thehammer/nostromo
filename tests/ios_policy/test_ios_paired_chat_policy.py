"""The paired machine's conversation follows the chat's rules (one-focus-screen S1a).

Source scans over the iOS views that draw the focus screen's conversation on the paired machine
(`TranscriptView.swift`, `TranscriptBlocks.swift`, `ReplyMarkdownView.swift`, `AskQuestionPrompt.swift`,
`DynamicFocusView.swift`, `Panes/`). Eight rules, each a function over text returning violations (empty
== pass), each with a "bites" test on a mutated copy of the real file:

  1. decision 24 is wired: `TurnCard(` gets `readsSafe:` from `PairedMachineReads.` and
     `daemon.pairedMachineReadsAreSafe`, and nothing else in the file reads the flag;
  2. nothing else keys on the flag: it appears in iOS sources only in `TranscriptView.swift`, never in
     `Panes/` (PRD 11c);
  3. expansion follows `readsSafe`: the tool row and the subagent row get `expandable: readsSafe`, and
     `HostedToolRow` draws its `Button` and its expanded part only under `if expandable`;
  4. selection follows `selectable`, and there is no other site: every `.textSelection(` in
     `TranscriptBlocks.swift` and `ReplyMarkdownView.swift` is under `if selectable` or inside
     `HostedToolRow.codeBlock` (reachable only when expanded); `BlockView` hands `selectable` to
     `ReplyMarkdownView(`; and none of `contextMenu`, `UIPasteboard`, `ShareLink`, `draggable`, `onDrag`,
     `.onCopyCommand` appears in code in `TranscriptBlocks.swift`, `ReplyMarkdownView.swift` or
     `TranscriptView.swift`;
  5. no legacy control on the focus screen: none of the send box, Stop / Restart / New Session,
     dialogs, swipe actions or the PR queue's Approve / Load in `TranscriptView.swift`,
     `DynamicFocusView.swift` or `Panes/`;
  6. the paired conversation scrolls like the chat: every `scrollTo(` goes to the bottom marker inside
     `scrollToLatest` or `latestButton`, except one `anchor: .top` inside the one-shot restore; no
     `LazyVStack`; `ConversationScroll.place(` is called; the `onAppear` goes through
     `scrollToLatestOnAppear`, which asks `AppearScroll.scrollsToEnd(`; no `onChange(of:` in
     `TranscriptView.swift` is keyed on activity;
  7. it never draws a card or a box: no approval card, stall card, composer or question card, and the
     bottom says why there is no box;
  8. a question without answer rights has no button: every `Button` in `AskQuestionPrompt` is under
     `if canAnswer`.

This suite must never report a skip; SuiteNeverSkipsTests guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import re
import unittest

from test_ios_conversation_rules import code_of, balanced, calls, call_args, struct_body, _read, _mutate

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
IOS_DIR = os.path.join(REPO_ROOT, "iOS", "Nostromo")
VIEWS = os.path.join(IOS_DIR, "Views")
PANES = os.path.join(VIEWS, "Panes")

PAIRED = os.path.join(VIEWS, "TranscriptView.swift")
BLOCKS = os.path.join(VIEWS, "TranscriptBlocks.swift")
REPLY_VIEW = os.path.join(VIEWS, "ReplyMarkdownView.swift")
ASK = os.path.join(VIEWS, "AskQuestionPrompt.swift")
FOCUS = os.path.join(VIEWS, "DynamicFocusView.swift")
PANE_SURFACE = os.path.join(PANES, "PaneSurfaceView.swift")

FLAG = "pairedMachineReadsAreSafe"
# Other ways to copy, share or drag text out of the conversation. Matched in code, never in comments.
COPY_LEAK_PATTERNS = {w: re.compile(r"(?<![\w])" + re.escape(w) + r"(?![\w])")
                      for w in ("contextMenu", "UIPasteboard", "ShareLink", "draggable", "onDrag", "onCopyCommand")}
LEGACY_WORDS = ["canMutate", "InputBar", "TextField(", "confirmationDialog(", "swipeActions", ".send(",
                ".stop()", ".restart()", ".newSession()", "perriApprove", "perriLoad"]
# `.stop()` is Stop on the session; `seen.stop()` is the session-seen reporter's own teardown.
LEGACY_PATTERNS = {w: re.compile(r"(?<!seen)\.stop\(\)" if w == ".stop()" else re.escape(w)) for w in LEGACY_WORDS}


# --------------------------------------------------------------------------
# Helpers
# --------------------------------------------------------------------------

def _block_spans(code, pattern):
    """(start, end) of the body of every `{` that `pattern` (ending at the `{`) opens."""
    spans = []
    for m in re.finditer(pattern, code):
        end = balanced(code, m.end() - 1)
        if end > 0:
            spans.append((m.end(), end - 1))
    return spans


def _inside(spans, index):
    return any(a <= index < b for a, b in spans)


def _swift_files(root):
    for base, _, files in os.walk(root):
        for f in sorted(files):
            if f.endswith(".swift"):
                yield os.path.join(base, f)


# --------------------------------------------------------------------------
# Rules
# --------------------------------------------------------------------------

def decision_24_violations(source):
    """Rule 1. `TurnCard(` passes `readsSafe:` built from the rule and the flag; no other flag read."""
    code = code_of(source)
    opens = calls(code, "TurnCard", "(")
    if not opens:
        return ["no TurnCard( call: the scan is stale"]
    out = []
    for at in opens:
        args = call_args(code, code.index("(", at))
        m = re.search(r"readsSafe:\s*PairedMachineReads\.[^)]*\([^)]*\)", args, re.S)
        if not m or FLAG not in m.group(0) or "daemon." + FLAG not in m.group(0):
            out.append("TurnCard( does not pass `readsSafe:` built from PairedMachineReads. and daemon." + FLAG)
    if code.count(FLAG) != len(opens):
        out.append("the file reads %s %d times, not once per TurnCard call" % (FLAG, code.count(FLAG)))
    return out


def flag_reader_violations(files):
    """Rule 2. `files`: {path: source} for every iOS Swift file. Only TranscriptView.swift reads the flag,
    never anything under Panes/."""
    out = []
    for path, source in files.items():
        if FLAG not in code_of(source):
            continue
        if os.path.basename(path) != "TranscriptView.swift":
            out.append("%s reads %s" % (path, FLAG))
        if os.sep + "Panes" + os.sep in path:
            out.append("%s (a pane) reads %s" % (path, FLAG))
    return out


def expansion_violations(source):
    """Rule 3. `TranscriptBlocks.swift`: both rows get `expandable: readsSafe`; `HostedToolRow`'s Button and
    expanded part are under `if expandable`."""
    code = code_of(source)
    out = []
    hosted = _block_spans(code, r"func\s+hostedBlocks\([^)]*\)[^{]*\{")
    if not hosted:
        return ["hostedBlocks is not defined: the scan is stale"]
    body = code[hosted[0][0]:hosted[0][1]]
    for row in ("HostedToolRow(", "HostedSubagentRowView("):
        at = body.find(row)
        if at < 0:
            out.append("hostedBlocks does not draw " + row)
        elif not re.search(r"expandable:\s*readsSafe\b", call_args(body, at + len(row) - 1)):
            out.append("hostedBlocks does not pass `expandable: readsSafe` to " + row)
    tool = struct_body(code, "HostedToolRow")
    if tool is None:
        return out + ["HostedToolRow is not defined: the scan is stale"]
    guarded = _block_spans(tool, r"\bif\s+expandable\s*\{")
    if not guarded:
        return out + ["HostedToolRow has no `if expandable {` block"]
    for m in re.finditer(r"\bButton\b", tool):
        if not _inside(guarded, m.start()):
            out.append("HostedToolRow draws a Button outside `if expandable`")
    for m in re.finditer(r"\bcodeBlock\(", tool):
        if tool[max(0, m.start() - 5):m.start()].endswith("func ") or "func codeBlock" in tool[m.start() - 12:m.start() + 12]:
            continue
        if not _inside(guarded, m.start()):
            out.append("HostedToolRow builds its expanded part outside `if expandable`")
    return out


def selection_violations(blocks_source, reply_source, paired_source=""):
    """Rule 4. Every `.textSelection(` is under `if selectable` or in `HostedToolRow.codeBlock`; `BlockView`
    passes `selectable` to `ReplyMarkdownView(`."""
    out = []
    blocks, reply = code_of(blocks_source), code_of(reply_source)
    for name, source in (("TranscriptBlocks.swift", blocks), ("ReplyMarkdownView.swift", reply),
                         ("TranscriptView.swift", code_of(paired_source))):
        for word, pattern in COPY_LEAK_PATTERNS.items():
            if pattern.search(source):
                out.append("%s uses %s: another way to copy, share or drag the text" % (name, word))
    code_block = []
    tool = re.search(r"struct\s+HostedToolRow\b[^{]*\{", blocks)
    if tool:
        end = balanced(blocks, tool.end() - 1)
        code_block = [(tool.end() + a, tool.end() + b) for a, b in
                      _block_spans(blocks[tool.end():end - 1], r"func\s+codeBlock\([^)]*\)[^{]*\{")]
    for name, code, extra in (("TranscriptBlocks.swift", blocks, code_block), ("ReplyMarkdownView.swift", reply, [])):
        allowed = _block_spans(code, r"\bif\s+selectable\s*\{") + extra
        for m in re.finditer(r"\.textSelection\(", code):
            if not _inside(allowed, m.start()):
                out.append("%s: a .textSelection( outside `if selectable` and HostedToolRow.codeBlock" % name)
    block = struct_body(blocks, "BlockView")
    if block is None:
        return out + ["BlockView is not defined: the scan is stale"]
    opens = calls(block, "ReplyMarkdownView", "(")
    if not opens:
        out.append("BlockView does not draw ReplyMarkdownView")
    for at in opens:
        if not re.search(r"selectable:\s*selectable\b", call_args(block, block.index("(", at))):
            out.append("BlockView draws ReplyMarkdownView( without `selectable: selectable`")
    return out


def legacy_control_violations(files):
    """Rule 5. `files`: {path: source} of the focus screen's files. None of the legacy words."""
    out = []
    for path, source in files.items():
        code = code_of(source)
        for word, pattern in LEGACY_PATTERNS.items():
            if pattern.search(code):
                out.append("%s contains %s" % (os.path.basename(path), word))
    return out


def scroll_violations(source):
    """Rule 6. The paired conversation scrolls like the chat."""
    code = code_of(source)
    out = []
    if "LazyVStack" in code:
        out.append("LazyVStack: the place rule needs real geometry")
    if "ConversationScroll.place(" not in code:
        out.append("ConversationScroll.place( is not called")
    bottom = _block_spans(code, r"func\s+(?:scrollToLatest|scrollToLatestOnAppear|latestButton)\([^)]*\)[^{]*\{")
    restore = _block_spans(code, r"func\s+restoreOnce\([^)]*\)[^{]*\{")
    tops = 0
    # `case .scrollTo(let target)` is the Kit's enum case (the restore decision), not a scroll.
    for m in re.finditer(r"(?<![\w])scrollTo\s*\((?!\s*let\b)", code):
        args = call_args(code, m.end() - 1)
        if _inside(bottom, m.start()):
            if "Self.bottomID" not in args:
                out.append("a scrollTo in scrollToLatest / latestButton does not target Self.bottomID")
        elif _inside(restore, m.start()) and "anchor: .top" in args:
            tops += 1
        else:
            out.append("a scrollTo outside scrollToLatest, latestButton and the one-shot restore")
    if tops != 1:
        out.append("%d `anchor: .top` scrollTo calls in the restore, not exactly one" % tops)
    return out


def appear_and_activity_violations(source):
    """Rule 6b. The end-scroll on appear is decided by `AppearScroll` (never over a saved place, never under
    a finger), and no `onChange(of:` is keyed on activity."""
    code = code_of(source)
    out = []
    # The conversation's own handler is the one inside `ScrollViewReader` (it has the proxy).
    appears = [m for m in re.finditer(r"\.onAppear\s*\{", code)
               if "proxy" in code[m.end():balanced(code, m.end() - 1) - 1]]
    if len(appears) != 1:
        return ["%d .onAppear handlers take the scroll proxy, not exactly one" % len(appears)]
    appear = appears[0]
    body = code[appear.end():balanced(code, appear.end() - 1) - 1]
    if "scrollToLatestOnAppear(" not in body:
        out.append(".onAppear does not go through scrollToLatestOnAppear")
    if re.search(r"scrollTo\s*\(|scrollToLatest\(", body):
        out.append(".onAppear scrolls directly")
    func = _block_spans(code, r"func\s+scrollToLatestOnAppear\([^)]*\)[^{]*\{")
    if not func or not any("AppearScroll.scrollsToEnd(" in code[a:b] for a, b in func):
        out.append("scrollToLatestOnAppear does not ask AppearScroll.scrollsToEnd(")
    for m in re.finditer(r"\.onChange\s*\(\s*of:", code):
        subject = call_args(code, code.index("(", m.start() + 1))
        if re.search(r"activity", subject.split("{")[0], re.I):
            out.append("an onChange(of:) is keyed on activity")
    return out


def card_and_box_violations(source):
    """Rule 7. No card, no box, no choice cards; the bottom says why."""
    code = code_of(source)
    out = ["draws " + w for w in ("ApprovalCardView(", "ApprovalStallCard(", "HostedChatComposer(", "hostedQuestions:")
           if w in code]
    if "HostedChatCopy.pairedMachineTakesNoMessages" not in code:
        out.append("does not say why there is no box")
    return out


def ask_prompt_violations(source):
    """Rule 8. In `AskQuestionPrompt`, every `Button` is under `if canAnswer`."""
    code = code_of(source)
    body = struct_body(code, "AskQuestionPrompt")
    if body is None:
        return ["AskQuestionPrompt is not defined: the scan is stale"]
    guarded = _block_spans(body, r"\bif\s+canAnswer\s*\{")
    return ["AskQuestionPrompt draws a Button outside `if canAnswer`" for m in re.finditer(r"\bButton\b", body)
            if not _inside(guarded, m.start())]


# --------------------------------------------------------------------------
# Real tree
# --------------------------------------------------------------------------

def _ios_files():
    return {p: _read(p) for p in _swift_files(IOS_DIR)}


def _focus_screen_files():
    paths = [PAIRED, FOCUS] + list(_swift_files(PANES))
    return {p: _read(p) for p in paths}


class RealTreeTests(unittest.TestCase):
    def test_decision_24_is_wired(self):
        self.assertEqual(decision_24_violations(_read(PAIRED)), [])

    def test_nothing_else_keys_on_the_flag(self):
        files = _ios_files()
        self.assertGreater(len(files), 50, "the scan must not pass over an empty tree")
        self.assertEqual(flag_reader_violations(files), [])

    def test_expansion_follows_reads_safe(self):
        self.assertEqual(expansion_violations(_read(BLOCKS)), [])

    def test_selection_follows_selectable(self):
        self.assertEqual(selection_violations(_read(BLOCKS), _read(REPLY_VIEW), _read(PAIRED)), [])

    def test_no_legacy_control_on_the_focus_screen(self):
        files = _focus_screen_files()
        self.assertGreater(len(files), 3, "the scan must not pass over an empty tree")
        self.assertEqual(legacy_control_violations(files), [])

    def test_the_paired_chat_scrolls_like_the_chat(self):
        self.assertEqual(scroll_violations(_read(PAIRED)), [])

    def test_the_appear_scroll_is_decided_by_the_rule_and_nothing_keys_on_activity(self):
        self.assertEqual(appear_and_activity_violations(_read(PAIRED)), [])

    def test_the_paired_chat_draws_no_card_or_box(self):
        self.assertEqual(card_and_box_violations(_read(PAIRED)), [])

    def test_a_question_without_answer_rights_has_no_button(self):
        self.assertEqual(ask_prompt_violations(_read(ASK)), [])


# --------------------------------------------------------------------------
# Bites
# --------------------------------------------------------------------------

class Decision24BiteTests(unittest.TestCase):
    def setUp(self):
        self.real = _read(PAIRED)

    def test_a_literal_true_bites(self):
        bad = re.sub(r"readsSafe:\s*PairedMachineReads\.mayCopyReplies\([^)]*\)", "readsSafe: true", self.real, count=1)
        self.assertNotEqual(bad, self.real)
        self.assertTrue(decision_24_violations(bad))

    def test_dropping_the_argument_bites(self):
        bad = re.sub(r"readsSafe:\s*PairedMachineReads\.mayCopyReplies\([^)]*\),\s*", "", self.real, count=1)
        self.assertNotEqual(bad, self.real)
        self.assertTrue(decision_24_violations(bad))

    def test_a_second_read_of_the_flag_bites(self):
        self.assertTrue(decision_24_violations(self.real + "\nlet x = daemon.pairedMachineReadsAreSafe"))

    def test_a_comment_naming_the_flag_does_not_count(self):
        self.assertEqual(decision_24_violations(self.real + "\n// daemon.pairedMachineReadsAreSafe\n"), [])


class FlagReadersBiteTests(unittest.TestCase):
    def test_a_pane_reading_the_flag_bites(self):
        files = _ios_files()
        files[PANE_SURFACE] += "\nlet x = store.pairedMachineReadsAreSafe"
        self.assertTrue(flag_reader_violations(files))

    def test_another_view_reading_the_flag_bites(self):
        files = _ios_files()
        files[FOCUS] += "\nlet x = store.pairedMachineReadsAreSafe"
        self.assertTrue(flag_reader_violations(files))


class ExpansionBiteTests(unittest.TestCase):
    def setUp(self):
        self.real = _read(BLOCKS)

    def test_a_literal_true_on_the_tool_row_bites(self):
        self.assertTrue(expansion_violations(_mutate(self.real, "expandable: readsSafe)\n            case .agent",
                                                     "expandable: true)\n            case .agent")))

    def test_a_literal_true_on_the_subagent_row_bites(self):
        self.assertTrue(expansion_violations(_mutate(
            self.real, 'expandable: readsSafe)\n            case .block', 'expandable: true)\n            case .block')))

    def test_the_button_outside_the_guard_bites(self):
        self.assertTrue(expansion_violations(_mutate(self.real, "if expandable {", "if true {")))

    def test_a_button_in_the_collapsed_branch_bites(self):
        bad = _mutate(self.real, "            } else {\n                HStack(spacing: 6) {\n                    Image(systemName: \"wrench\")",
                      "            } else {\n                Button(\"x\") { isExpanded.toggle() } label: { Text(\"x\") }\n                HStack(spacing: 6) {\n                    Image(systemName: \"wrench\")")
        self.assertTrue(expansion_violations(bad))

    def test_the_expanded_part_in_the_collapsed_branch_bites(self):
        bad = _mutate(self.real, "            } else {\n                HStack(spacing: 6) {\n                    Image(systemName: \"wrench\")",
                      "            } else {\n                codeBlock(row.inputText)\n                HStack(spacing: 6) {\n                    Image(systemName: \"wrench\")")
        self.assertTrue(expansion_violations(bad))


class SelectionBiteTests(unittest.TestCase):
    def setUp(self):
        self.blocks = _read(BLOCKS)
        self.reply = _read(REPLY_VIEW)

    def test_an_unconditional_selection_on_a_new_text_bites(self):
        bad = _mutate(self.blocks, "        case .toolCall(let toolName, let inputSummary, _, _):",
                      "        case .errorMessage(let m):\n            Text(m).textSelection(.enabled)\n\n        case .toolCall(let toolName, let inputSummary, _, _):")
        self.assertTrue(selection_violations(bad, self.reply))

    def test_a_reply_view_without_the_flag_bites(self):
        bad = _mutate(self.blocks, "ReplyMarkdownView(text: s, selectable: selectable)", "ReplyMarkdownView(text: s)")
        self.assertTrue(selection_violations(bad, self.reply))

    def test_the_reply_view_selecting_without_the_guard_bites(self):
        self.assertTrue(selection_violations(self.blocks, _mutate(self.reply, "if selectable {", "if true {")))

    def test_the_guard_dropped_in_the_blocks_bites(self):
        self.assertTrue(selection_violations(_mutate(self.blocks, "} else if selectable {", "} else if true {"), self.reply))


class CopyLeakBiteTests(unittest.TestCase):
    def setUp(self):
        self.blocks, self.reply, self.paired = _read(BLOCKS), _read(REPLY_VIEW), _read(PAIRED)

    def test_each_word_bites_in_each_file(self):
        for word in COPY_LEAK_PATTERNS:
            extra = "\nlet x = Text(\"a\")." + word + "(nil)\n"
            self.assertTrue(selection_violations(self.blocks + extra, self.reply, self.paired), word + " in blocks")
            self.assertTrue(selection_violations(self.blocks, self.reply + extra, self.paired), word + " in reply")
            self.assertTrue(selection_violations(self.blocks, self.reply, self.paired + extra), word + " in paired")

    def test_a_comment_naming_one_does_not_count(self):
        extra = "\n// no contextMenu, UIPasteboard, ShareLink, draggable, onDrag or .onCopyCommand here\n"
        self.assertEqual(selection_violations(self.blocks + extra, self.reply + extra, self.paired + extra), [])


class AppearAndActivityBiteTests(unittest.TestCase):
    def setUp(self):
        self.real = _read(PAIRED)

    def test_the_appear_scrolling_directly_bites(self):
        bad = _mutate(self.real, ".onAppear { scrollToLatestOnAppear(proxy) }", ".onAppear { scrollToLatest(proxy) }")
        self.assertTrue(appear_and_activity_violations(bad))

    def test_the_appear_with_an_extra_direct_scroll_bites(self):
        bad = _mutate(self.real, ".onAppear { scrollToLatestOnAppear(proxy) }",
                      ".onAppear { scrollToLatestOnAppear(proxy); proxy.scrollTo(Self.bottomID) }")
        self.assertTrue(appear_and_activity_violations(bad))

    def test_the_rule_dropped_from_the_helper_bites(self):
        self.assertTrue(appear_and_activity_violations(
            _mutate(self.real, "AppearScroll.scrollsToEnd(", "AppearScroll.other(")))

    def test_an_on_change_keyed_on_activity_bites(self):
        bad = _mutate(self.real, "            .onChange(of: transcriptTail) { old, new in",
                      "            .onChange(of: daemon.activityModels[tag]) { _, _ in }\n            .onChange(of: transcriptTail) { old, new in")
        self.assertTrue(appear_and_activity_violations(bad))

    def test_an_activity_word_in_a_comment_does_not_count(self):
        self.assertEqual(appear_and_activity_violations(self.real + "\n// .onChange(of: activity) is not used\n"), [])


class LegacyControlBiteTests(unittest.TestCase):
    def test_each_legacy_word_bites(self):
        files = _focus_screen_files()
        for word in LEGACY_WORDS:
            for path in (PAIRED, FOCUS, PANE_SURFACE):
                mutated = dict(files)
                mutated[path] = files[path] + "\nlet x = store" + (word if word.startswith(".") else "." + word)
                self.assertTrue(legacy_control_violations(mutated), "%s in %s" % (word, os.path.basename(path)))

    def test_a_comment_naming_one_does_not_count(self):
        files = _focus_screen_files()
        files[PAIRED] += "\n// the old InputBar and canMutate are gone\n"
        self.assertEqual(legacy_control_violations(files), [])


class ScrollBiteTests(unittest.TestCase):
    def setUp(self):
        self.real = _read(PAIRED)

    def test_a_scroll_to_the_last_turn_in_an_on_change_bites(self):
        bad = _mutate(self.real, "            .onChange(of: transcriptTail) { old, new in",
                      "            .onChange(of: transcriptTail) { old, new in\n                proxy.scrollTo(store.turns.last!.id)")
        self.assertTrue(scroll_violations(bad))

    def test_a_lazy_stack_bites(self):
        self.assertTrue(scroll_violations(_mutate(self.real, "VStack(alignment: .leading, spacing: 12) {",
                                                  "LazyVStack(alignment: .leading, spacing: 12) {")))

    def test_a_second_top_anchored_scroll_bites(self):
        bad = _mutate(self.real, "            .onChange(of: transcriptTail) { old, new in",
                      "            .onChange(of: transcriptTail) { old, new in\n                proxy.scrollTo(\"x\", anchor: .top)")
        self.assertTrue(scroll_violations(bad))

    def test_no_place_rule_bites(self):
        self.assertTrue(scroll_violations(_mutate(self.real, "ConversationScroll.place(", "ConversationScroll.other(")))

    def test_the_restore_gone_bites(self):
        self.assertTrue(scroll_violations(_mutate(self.real, "anchor: .top", "anchor: .bottom")))


class CardAndBoxBiteTests(unittest.TestCase):
    def test_each_forbidden_name_bites(self):
        real = _read(PAIRED)
        for bad in ("ApprovalCardView(model: m)", "ApprovalStallCard(stall: s)", "HostedChatComposer(actions: a)",
                    "TurnCard(hostedQuestions: q)"):
            self.assertTrue(card_and_box_violations(real + "\nlet x = " + bad), bad)

    def test_the_footer_sentence_gone_bites(self):
        self.assertTrue(card_and_box_violations(
            _mutate(_read(PAIRED), "HostedChatCopy.pairedMachineTakesNoMessages", "\"\"")))


class AskPromptBiteTests(unittest.TestCase):
    def setUp(self):
        self.real = _read(ASK)

    def test_the_guard_gone_bites(self):
        self.assertTrue(ask_prompt_violations(_mutate(self.real, "if canAnswer {", "if true {")))

    def test_a_button_in_the_text_branch_bites(self):
        bad = _mutate(self.real, "            } else {\n                // No device",
                      "            } else {\n                Button(\"x\") { }\n                // No device")
        self.assertTrue(ask_prompt_violations(bad))


class SuiteNeverSkipsTests(unittest.TestCase):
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
