"""Hosted chat conversation (iPhone and iPad): source rules for selection, the Latest button and haptics.

`test_ios_act_view_rules.py` pins what the Act views do with their buttons. This module pins four
things about the conversation itself that no Kit test can see, because they are about what the view
files say:

  * reply_selection_violations   -- an assistant reply's text can be selected (long-press, copy);
  * card_text_selection_violations -- the approval card, its reader and the stall card never can
    (a command the operator is about to allow is read, not copied around);
  * latest_button_violations     -- the "Latest" button only ever scrolls to the chat's bottom
    marker, never to an approval card; the approval cards are handed the visible area from
    `ConversationScroll.cardVisibleArea(` (so the button never hides the end of a card from the
    read gate while counting it as seen); the chat view neither names nor drives the read gate, and
    does not read approval progress; the keyboard dismisses interactively; `ConversationScroll`
    stays a pure helper that does not name the gate, the card model or the chat's actions;
  * haptic_violations            -- the haptics in the conversation are
    `.sensoryFeedback(trigger: ChatFeedback.Snapshot(` in `HostedChatView.swift` (the Kit decides
    which event, if any, buzzes: only the operator's own sent messages, Stop and answers) and, apart
    from it, `.sensoryFeedback(trigger: actions.approvalFeedbackSnapshot(` (the approval card's own:
    a card becoming current, and this phone's own answer's outcome).

Not scanned for haptics: `ApprovalCardView.swift` and `ApprovalReaderView.swift`. The approval card
has its own, older feedback story (it is pinned with the approval work and by the Kit's tests), and
this module does not take that over. The files that ARE scanned for haptics are the chat view, the
transcript blocks, the stall card, the outgoing message row, the composer and the focus list.

Every rule is a plain function over source text returning violations (empty == pass), with "bites"
tests proving it fails on a mutated copy. A rule that depends on an edit to a view file is
bitten on a small hand-built conforming snippet (so the proof does not move with the file), and the
same rule is also run on the real tree. A rule that the real files already satisfy is bitten on a
mutation of the real file, with each mutation asserted to change the text.

The shape the views must take, spelled out so the rules are not a guessing game:
  * `.textSelection(.enabled)` is a modifier on the `Text` of `BlockView`'s `case .text(` branch;
  * `scrollTo(` is always `proxy.scrollTo(Self.bottomID, ...)`;
  * `.environment(\\.approvalVisibleArea, ApprovalEndVisibility.cardArea(...))` (which is `ConversationScroll.cardVisibleArea` unless a cover is up);
  * `.scrollDismissesKeyboard(.interactively)`;
  * `.sensoryFeedback(trigger: ChatFeedback.Snapshot(...)) { ... }`, written exactly once, and
    `.sensoryFeedback(trigger: actions.approvalFeedbackSnapshot(...)) { ... }`, written exactly once.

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
KIT_UI = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit", "UI")

CHAT_VIEW = os.path.join(VIEWS, "HostedChatView.swift")
BLOCKS = os.path.join(VIEWS, "TranscriptBlocks.swift")
CARD = os.path.join(VIEWS, "ApprovalCardView.swift")
READER = os.path.join(VIEWS, "ApprovalReaderView.swift")
STALL = os.path.join(VIEWS, "ApprovalStallCard.swift")
ROW = os.path.join(VIEWS, "OutgoingMessageRow.swift")
COMPOSER = os.path.join(VIEWS, "HostedChatComposer.swift")
REPLY_VIEW = os.path.join(VIEWS, "ReplyMarkdownView.swift")
FOCUS_LIST = os.path.join(VIEWS, "FocusListView.swift")
CONVERSATION_SCROLL = os.path.join(KIT_UI, "ConversationScroll.swift")

CARD_FILES = [CARD, READER, STALL]
HAPTIC_FILES = [CHAT_VIEW, BLOCKS, STALL, ROW, COMPOSER, FOCUS_LIST]

HAPTIC_API = re.compile(r"\bsensoryFeedback\b|\bUIImpactFeedbackGenerator\b|\bUINotificationFeedbackGenerator\b"
                        r"|\bUISelectionFeedbackGenerator\b|\bUIFeedbackGenerator\b")
ALLOWED_HAPTIC = re.compile(r"\.sensoryFeedback\(\s*trigger:\s*ChatFeedback\.Snapshot\(")
# The approval card's own haptic (a separate Kit type: ChatFeedback has no card state). The Kit method
# builds its snapshot, so the chat view never reads approval progress itself.
ALLOWED_APPROVAL_HAPTIC = re.compile(r"\.sensoryFeedback\(\s*trigger:\s*actions\.approvalFeedbackSnapshot\(")
SCROLL_WRITE = re.compile(r"(?<![\w])scrollTo\s*\(|(?<![\w])scrollPosition\s*\(")
# What names an approval card as a scroll target: its id, its model, or the view itself.
CARD_TARGET = re.compile(r"cardId|ApprovalCard|\.card\b|\bcard\b|\bstall\b|\bStall\b")


# --------------------------------------------------------------------------
# A small Swift-aware scanner (the same one test_ios_act_view_rules.py uses, trimmed to what is needed)
# --------------------------------------------------------------------------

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
    """`code[i]` is a quote: the index just past the literal."""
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


_IDENT = re.compile(r"[A-Za-z_][\w.]*")
_LABEL_CLOSURE = re.compile(r"[ \t]*[A-Za-z_]\w*[ \t]*:[ \t]*\{")


def expression_end(code, start):
    """The end of the SwiftUI expression that begins at `start`: an identifier, its argument list,
    its trailing closures and its `.modifier(...)` chain across lines."""
    m = _IDENT.match(code, start)
    if not m:
        return start
    i = m.end()
    while True:
        j = i
        while j < len(code) and code[j] in " \t":
            j += 1
        if j < len(code) and code[j] in "({":
            end = balanced(code, j)
            if end < 0:
                return len(code)
            i = end
            continue
        lm = _LABEL_CLOSURE.match(code, i)
        if lm:
            end = balanced(code, lm.end() - 1)
            if end < 0:
                return len(code)
            i = end
            continue
        k = j
        while k < len(code) and code[k] in " \t\r\n":
            k += 1
        if k < len(code) and code[k] == "." and _IDENT.match(code, k + 1):
            i = _IDENT.match(code, k + 1).end()
            continue
        return i


def calls(code, name, openers="({"):
    """Indices of every `name(` / `name {` use of an identifier (not a longer identifier)."""
    return [m.start() for m in re.finditer(r"(?<![\w.])%s(?=[ \t]*[%s])" % (re.escape(name), re.escape(openers)), code)]


def expression_at(code, start):
    return code[start:expression_end(code, start)]


def call_args(code, open_paren):
    """The text between the parentheses that open at `open_paren`, '' when unbalanced."""
    end = balanced(code, open_paren)
    return code[open_paren + 1:end - 1] if end > 0 else ""


def struct_body(code, name):
    """The text inside `struct <name> ... { ... }`, None when there is no such struct."""
    m = re.search(r"\bstruct\s+%s\b[^{]*\{" % re.escape(name), code)
    if not m:
        return None
    end = balanced(code, m.end() - 1)
    return code[m.end():end - 1] if end > 0 else None


# --------------------------------------------------------------------------
# Rules
# --------------------------------------------------------------------------

def _selection_outside_selectable(code):
    """How many `.textSelection(.enabled)` in `code` sit outside every `if selectable { ... }` block."""
    inside = 0
    for m in re.finditer(r"\bif\s+selectable\s*\{", code):
        end = balanced(code, m.end() - 1)
        inside += len(re.findall(r"\.textSelection\(\s*\.enabled\s*\)", code[m.end():end]))
    return len(re.findall(r"\.textSelection\(\s*\.enabled\s*\)", code)) - inside


def reply_selection_violations(source, reply_view_source=None):
    """`BlockView`'s `case .text(` branch carries `.textSelection(.enabled)` on its `Text`: selectable on a
    routed focus, and on a paired-machine focus only with the flag (decision 24), so every selection in the
    branch sits under `if selectable`. When the branch draws a `ReplyMarkdownView`, that view's file
    (`reply_view_source`) must carry `.textSelection(.enabled)` under `if selectable` too and never
    `.textSelection(.disabled)`."""
    code = code_of(source)
    body = struct_body(code, "BlockView")
    if body is None:
        return ["BlockView is not defined: the scan is stale"]
    m = re.search(r"\bcase\s+\.text\(", body)
    if not m:
        return ["BlockView has no `case .text(` branch: the scan is stale"]
    rest = body[m.end():]
    nxt = re.search(r"\n\s*(?:case|default)\b", rest)
    branch = rest[:nxt.start()] if nxt else rest
    texts = calls(branch, "Text", "(")
    if not texts:
        return ["BlockView's `.text` branch draws no Text"]
    chain = expression_at(branch, texts[0])
    if not re.search(r"\.textSelection\(\s*\.enabled\s*\)", chain):
        return ["an assistant reply's Text is not selectable: no .textSelection(.enabled) on it"]
    if _selection_outside_selectable(branch):
        return ["an assistant reply's selection is not under `if selectable`"]
    if "ReplyMarkdownView" in branch:
        if reply_view_source is None:
            return ["the reply branch draws ReplyMarkdownView but its source was not given"]
        view = code_of(reply_view_source)
        if not re.search(r"\.textSelection\(\s*\.enabled\s*\)", view):
            return ["ReplyMarkdownView does not carry .textSelection(.enabled)"]
        if re.search(r"\.textSelection\(\s*\.disabled\s*\)", view):
            return ["ReplyMarkdownView carries .textSelection(.disabled)"]
        if _selection_outside_selectable(view):
            return ["ReplyMarkdownView's selection is not under `if selectable`"]
    return []


def card_text_selection_violations(name, source):
    """An approval card file (card, reader, stall card) has no `textSelection` outside comments."""
    return ["%s: %r" % (name, m.group(0)) for m in re.finditer(r"textSelection\b[^\n]*", code_of(source))]


def scroll_target_violations(name, source):
    """No `scrollTo(` / `scrollPosition(` names an approval card (its id, its model or the view), and
    none appears anywhere inside an `ApprovalCardView(...)` expression."""
    code = code_of(source)
    out = []
    for m in SCROLL_WRITE.finditer(code):
        args = call_args(code, m.end() - 1)
        hit = CARD_TARGET.search(args)
        if hit:
            out.append("%s: %s targets an approval card (%r)" % (name, m.group(0).strip("( "), hit.group(0)))
    for use in calls(code, "ApprovalCardView", "("):
        if SCROLL_WRITE.search(expression_at(code, use)):
            out.append("%s: a scroll write inside an ApprovalCardView expression" % name)
    return out


def _body_span(code, pattern):
    """(start, end) of the `{ ... }` body that follows the first match of `pattern`, None when absent."""
    m = re.search(pattern, code)
    if not m:
        return None
    end = balanced(code, m.end() - 1)
    return (m.end(), end) if end > 0 else None


def scroll_path_violations(code, scrolls):
    """The chat's scroll path: no lazy stack (a lazy stack settles on estimated heights, the blank-screen
    bug); the bottom marker never assigns `atBottom` from its own lifecycle; every `scrollTo(` sits in
    `scrollToLatest` or the Latest button's function; both automatic `onChange` handlers go through
    `scrollToLatest`."""
    out = []
    conv = (_body_span(code, r"\bvar\s+conversation\s*:\s*some\s+View\s*\{")
            or _body_span(code, r"\bfunc\s+conversation\s*\([^)]*\)\s*->\s*some\s+View\s*\{"))
    if conv is None:
        return ["the chat view has no `conversation`: the scan is stale"]
    body = code[conv[0]:conv[1]]
    if re.search(r"\bLazyVStack\b|\bLazyVGrid\b|\bLazyHStack\b", body):
        out.append("conversation uses a lazy stack: its height and scrollTo target are estimated")
    bottom = body.find(".id(Self.bottomID)")
    starts = [m.start() for m in re.finditer(r"Color\.clear", body[:bottom])] if bottom >= 0 else []
    if not starts:
        out.append("conversation has no Color.clear bottom marker with .id(Self.bottomID): the scan is stale")
    else:
        marker = expression_at(body, starts[-1])
        if re.search(r"\.onAppear\b|\.onDisappear\b", marker):
            out.append("the bottom marker has onAppear/onDisappear: at-bottom must come from geometry, not a row's lifecycle")
    spans = [_body_span(code, r"func\s+scrollToLatest\s*\([^{]*\{"),
             _body_span(code, r"func\s+latestButton\s*\([^{]*\{")]
    if spans[0] is None:
        out.append("the chat view has no scrollToLatest helper")
    if spans[1] is None:
        out.append("the chat view has no latestButton function")
    for m in scrolls:
        if not any(sp and sp[0] <= m.start() < sp[1] for sp in spans):
            out.append("scrollTo( outside scrollToLatest and the Latest button")
    for trigger in (r"chat\.lastUpdated", r"transcriptTail"):
        span = _body_span(code, r"\.onChange\(\s*of:\s*%s\s*\)[^{]*\{" % trigger)
        if span is None:
            out.append("no onChange(of: %s) handler: the scan is stale" % trigger)
        elif "scrollToLatest(" not in code[span[0]:span[1]]:
            out.append("the onChange(of: %s) handler does not go through scrollToLatest" % trigger)
    return out


def chat_view_latest_violations(source):
    """What the chat view must say and must not say for the Latest button to be safe."""
    code = code_of(source)
    out = []
    scrolls = [m for m in re.finditer(r"(?<![\w])scrollTo\s*\(", code)]
    if not scrolls:
        out.append("the chat view never scrolls: the scan is stale")
    for m in scrolls:
        first = call_args(code, m.end() - 1).split(",")[0].strip()
        if first != "Self.bottomID":
            out.append("scrollTo( targets %r, not Self.bottomID" % first)
    out += scroll_path_violations(code, scrolls)
    for m in re.finditer(r"(?<![\w])scrollPosition\s*\(", code):
        out.append("the chat view writes a scroll position (scrollPosition()")
    for name in ("ReadToEndGate", "readGate"):
        if re.search(r"\b%s\b" % name, code):
            out.append("the chat view names %s: the Latest button must not touch the read gate" % name)
    if re.search(r"\bapprovalProgress\b", code):
        out.append("the chat view reads approvalProgress")
    if not re.search(r"\.scrollDismissesKeyboard\(\s*\.interactively\s*\)", code):
        out.append("the chat does not dismiss the keyboard interactively (.scrollDismissesKeyboard(.interactively))")
    sets = [m for m in re.finditer(r"\.environment\(\s*\\\.approvalVisibleArea\s*,", code)]
    if not sets:
        out.append("the chat view never sets approvalVisibleArea")
    for m in sets:
        args = call_args(code, m.start() + len(".environment"))
        value = args.split(",", 1)[1] if "," in args else ""
        if not re.match(r"\s*FocusCardArea\.area\(\s*ApprovalEndVisibility\.cardArea\(", value):
            out.append("approvalVisibleArea is set from %r, not FocusCardArea.area(ApprovalEndVisibility.cardArea("
                       % value.strip()[:50])
    if len(re.findall(r"\bapprovalVisibleArea\b", code)) != len(sets):
        out.append("approvalVisibleArea is named outside the one .environment(...) that sets it")
    return out


def conversation_scroll_violations(source):
    """`ConversationScroll` is a pure helper: it names neither the gate, the card model nor the actions."""
    code = code_of(source)
    return ["ConversationScroll names %s" % name for name in ("ReadToEndGate", "ApprovalCardModel", "HostedChatActions")
            if re.search(r"\b%s\b" % name, code)]


def latest_button_violations(files):
    """`files`: {"HostedChatView.swift": src, "ConversationScroll.swift": src, "TranscriptBlocks.swift": src}."""
    out = chat_view_latest_violations(files["HostedChatView.swift"])
    for name in ("HostedChatView.swift", "ConversationScroll.swift", "TranscriptBlocks.swift"):
        out += scroll_target_violations(name, files[name])
    out += conversation_scroll_violations(files["ConversationScroll.swift"])
    return out


def haptic_violations(files):
    """`files`: {file name: source}. Haptic APIs appear only in HostedChatView.swift, only as
    `.sensoryFeedback(trigger: ChatFeedback.Snapshot(`, exactly once."""
    out = []
    for name, source in sorted(files.items()):
        code = code_of(source)
        chat = [m.start() + 1 for m in ALLOWED_HAPTIC.finditer(code)] if name == "HostedChatView.swift" else []
        card = [m.start() + 1 for m in ALLOWED_APPROVAL_HAPTIC.finditer(code)] if name == "HostedChatView.swift" else []
        allowed = chat + card
        for m in HAPTIC_API.finditer(code):
            if m.start() not in allowed:
                out.append("%s: haptic API %r outside `.sensoryFeedback(trigger: ChatFeedback.Snapshot(` or the "
                           "approval card's `.sensoryFeedback(trigger: actions.approvalFeedbackSnapshot(`"
                           % (name, m.group(0)))
        if name == "HostedChatView.swift" and len(chat) != 1:
            out.append("HostedChatView.swift: expected one ChatFeedback haptic, found %d" % len(chat))
        if name == "HostedChatView.swift" and len(card) != 1:
            out.append("HostedChatView.swift: expected one approval card haptic, found %d" % len(card))
    return out


# --------------------------------------------------------------------------
# Real tree
# --------------------------------------------------------------------------

def _latest_files():
    return {"HostedChatView.swift": _read(CHAT_VIEW), "ConversationScroll.swift": _read(CONVERSATION_SCROLL),
            "TranscriptBlocks.swift": _read(BLOCKS)}


def _haptic_files():
    return {os.path.basename(p): _read(p) for p in HAPTIC_FILES}


class RealTreeTests(unittest.TestCase):
    def test_an_assistant_reply_can_be_selected(self):
        self.assertEqual(reply_selection_violations(_read(BLOCKS), _read(REPLY_VIEW)), [])

    def test_no_approval_card_text_can_be_selected(self):
        for path in CARD_FILES:
            self.assertEqual(card_text_selection_violations(os.path.basename(path), _read(path)), [], path)

    def test_the_latest_button_scrolls_only_to_the_bottom_and_cards_get_the_trimmed_area(self):
        self.assertEqual(latest_button_violations(_latest_files()), [])

    def test_the_only_haptic_is_the_chat_feedback_snapshot_one(self):
        self.assertEqual(haptic_violations(_haptic_files()), [])


# --------------------------------------------------------------------------
# Bites
# --------------------------------------------------------------------------

BLOCKS_OK = r'''
struct InjectedMarkerRow: View {
    var body: some View { Text("x").textSelection(.enabled) }
}

struct BlockView: View {
    let block: Block
    var body: some View {
        switch block {
        case .text(let s, _):
            if selectable {
            Text(s)
                .font(.body)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
            } else { Text(s) }

        case .toolCall(let toolName, let inputSummary, _, _):
            Text("\(toolName) — \(inputSummary)")
                .font(.caption)
        }
    }
}
'''

CHAT_VIEW_OK = r'''
struct HostedChatView: View {
    private static let bottomID = "hosted-chat-bottom"
    var body: some View { conversation(chatShown: true) }

    private func scrollToLatest(_ proxy: ScrollViewProxy) {
        proxy.scrollTo(Self.bottomID, anchor: .bottom)
        DispatchQueue.main.async { proxy.scrollTo(Self.bottomID, anchor: .bottom) }
    }

    private func latestButton(_ proxy: ScrollViewProxy) -> some View {
        Button("Latest") { withAnimation { proxy.scrollTo(Self.bottomID, anchor: .bottom) } }
    }

    private func conversation(chatShown: Bool) -> some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    ForEach(chat.stalls) { stall in
                        ApprovalCardView(model: card, actions: actions)
                            .id(card.card.cardId)
                    }
                    Color.clear.frame(height: 1)
                        .id(Self.bottomID)
                }
            }
            .defaultScrollAnchor(.bottom)
            .scrollDismissesKeyboard(.interactively)
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { visibleArea = $0 }
            .environment(\.approvalVisibleArea,
                         FocusCardArea.area(ApprovalEndVisibility.cardArea(chat: visibleArea, latestButtonShown: !atBottom,
                                                                           coverUp: covers.anyUp), chatShown: chatShown))
            .sensoryFeedback(trigger: ChatFeedback.Snapshot(messages: actions.messages, stop: actions.stopProgress,
                                                            answers: actions.answerProgress)) { old, new in
                switch ChatFeedback.event(from: old, to: new) {
                case .success: .success
                case .error: .error
                case nil: nil
                }
            }
            .sensoryFeedback(trigger: actions.approvalFeedbackSnapshot(
                currentCardId: currentCardId, seenCardIds: seenCardIds, appActive: true)) { old, new in
                switch ApprovalFeedback.event(from: old, to: new) {
                case .arrival: .selection
                case nil: nil
                }
            }
            .overlay(alignment: .bottomTrailing) { latestButton(proxy) }
            .onChange(of: chat.lastUpdated) { _, _ in
                if atBottom { scrollToLatest(proxy) }
            }
            .onChange(of: transcriptTail) { old, new in
                if atBottom { scrollToLatest(proxy) }
            }
        }
    }
}
'''

SCROLL_OK = r'''
import CoreGraphics

public enum ConversationScroll {
    public static let latestButtonReserve: CGFloat = 68
}
'''

PLAIN_OK = r'''
struct OutgoingMessageRow: View {
    var body: some View { Text("hello") }
}
'''


def _latest_ok():
    return {"HostedChatView.swift": CHAT_VIEW_OK, "ConversationScroll.swift": SCROLL_OK,
            "TranscriptBlocks.swift": BLOCKS_OK}


def _haptic_ok():
    return {"HostedChatView.swift": CHAT_VIEW_OK, "TranscriptBlocks.swift": BLOCKS_OK, "ApprovalStallCard.swift": PLAIN_OK,
            "OutgoingMessageRow.swift": PLAIN_OK, "HostedChatComposer.swift": PLAIN_OK, "FocusListView.swift": PLAIN_OK}


def _mutate(real, old, new):
    mutated = real.replace(old, new)
    assert mutated != real, "mutation did not change the text: %r" % old
    return mutated


class ReplySelectionBitesTests(unittest.TestCase):
    def test_the_conforming_snippet_passes(self):
        self.assertEqual(reply_selection_violations(BLOCKS_OK), [])

    def test_bites_when_the_reply_text_is_not_selectable(self):
        mutated = _mutate(BLOCKS_OK, "                .textSelection(.enabled)\n                .fixedSize", "                .fixedSize")
        self.assertTrue(reply_selection_violations(mutated))

    def test_a_selectable_text_elsewhere_in_the_file_does_not_count(self):
        # InjectedMarkerRow's Text is selectable; the reply's is not.
        mutated = _mutate(BLOCKS_OK, "                .textSelection(.enabled)\n                .fixedSize", "                .fixedSize")
        self.assertIn("textSelection", mutated)
        self.assertTrue(reply_selection_violations(mutated))

    def test_a_selection_modifier_in_a_comment_does_not_count(self):
        mutated = _mutate(BLOCKS_OK, "                .textSelection(.enabled)\n                .fixedSize",
                          "                // .textSelection(.enabled)\n                .fixedSize")
        self.assertTrue(reply_selection_violations(mutated))

    def test_a_selection_modifier_on_another_branch_does_not_count(self):
        moved = _mutate(BLOCKS_OK, "                .textSelection(.enabled)\n                .fixedSize", "                .fixedSize")
        moved = _mutate(moved, "                .font(.caption)", "                .font(.caption)\n                .textSelection(.enabled)")
        self.assertTrue(reply_selection_violations(moved))

    def test_bites_when_the_text_branch_is_gone(self):
        self.assertTrue(reply_selection_violations(_mutate(BLOCKS_OK, "case .text(let s, _):", "case .prose(let s, _):")))

    def test_bites_when_the_selection_is_not_under_the_flag(self):
        # Selectable on every focus, whatever the paired machine announces: decision 24 broken.
        self.assertTrue(reply_selection_violations(_mutate(BLOCKS_OK, "if selectable {", "if true {")))


REPLY_VIEW_OK = r'''
struct ReplyMarkdownView: View {
    let text: String
    var body: some View { if selectable { Text(verbatim: text).textSelection(.enabled) } else { Text(verbatim: text) } }
}
'''

BLOCKS_RICH_OK = BLOCKS_OK.replace(
    "            Text(s)\n                .font(.body)\n                .textSelection(.enabled)\n                .fixedSize(horizontal: false, vertical: true)\n",
    "            if richReply {\n                ReplyMarkdownView(text: s)\n            } else {\n                Text(s)\n                    .font(.body)\n                    .textSelection(.enabled)\n            }\n")


class ReplyViewSelectionBitesTests(unittest.TestCase):
    def test_the_conforming_snippets_pass(self):
        self.assertIn("ReplyMarkdownView", BLOCKS_RICH_OK)
        self.assertEqual(reply_selection_violations(BLOCKS_RICH_OK, REPLY_VIEW_OK), [])

    def test_bites_when_the_reply_view_is_not_selectable(self):
        view = _mutate(REPLY_VIEW_OK, ".textSelection(.enabled)", "")
        self.assertTrue(reply_selection_violations(BLOCKS_RICH_OK, view))

    def test_bites_when_the_reply_view_selects_without_the_flag(self):
        view = _mutate(REPLY_VIEW_OK, "if selectable {", "if true {")
        self.assertTrue(reply_selection_violations(BLOCKS_RICH_OK, view))

    def test_bites_when_the_reply_view_disables_selection(self):
        view = _mutate(REPLY_VIEW_OK, ".textSelection(.enabled)", ".textSelection(.disabled)")
        self.assertTrue(reply_selection_violations(BLOCKS_RICH_OK, view))

    def test_bites_when_the_reply_view_source_is_missing(self):
        self.assertTrue(reply_selection_violations(BLOCKS_RICH_OK))


class CardTextSelectionBitesTests(unittest.TestCase):
    def test_bites_when_a_card_file_makes_text_selectable(self):
        for path in CARD_FILES:
            real = _read(path)
            mutated = real + "\nstruct Extra: View { var body: some View { Text(\"a\").textSelection(.enabled) } }\n"
            self.assertNotEqual(mutated, real)
            self.assertTrue(card_text_selection_violations(os.path.basename(path), mutated), path)

    def test_selection_named_in_a_comment_is_not_a_violation(self):
        real = _read(CARD)
        mutated = real + "\n// no .textSelection(.enabled) here, on purpose\n"
        self.assertNotEqual(mutated, real)
        self.assertEqual(card_text_selection_violations("ApprovalCardView.swift", mutated), [])


class LatestButtonBitesTests(unittest.TestCase):
    def test_the_conforming_snippets_pass(self):
        self.assertEqual(latest_button_violations(_latest_ok()), [])

    def _bite(self, file, old, new):
        files = _latest_ok()
        files[file] = _mutate(files[file], old, new)
        self.assertTrue(latest_button_violations(files), "%s: %r -> %r" % (file, old, new))

    def test_bites_when_scrollTo_targets_something_other_than_the_bottom(self):
        self._bite("HostedChatView.swift", "if atBottom { scrollToLatest(proxy) }\n            }\n            .onChange(of: transcriptTail)",
                   "if atBottom { proxy.scrollTo(lastID, anchor: .bottom) }\n            }\n            .onChange(of: transcriptTail)")
        self._bite("HostedChatView.swift", "DispatchQueue.main.async { proxy.scrollTo(Self.bottomID, anchor: .bottom) }",
                   "DispatchQueue.main.async { proxy.scrollTo(lastID, anchor: .bottom) }")

    def test_bites_when_the_conversation_uses_a_lazy_stack(self):
        self._bite("HostedChatView.swift", "VStack(alignment: .leading, spacing: 12) {", "LazyVStack(alignment: .leading, spacing: 12) {")

    def test_bites_when_the_bottom_marker_follows_its_own_lifecycle(self):
        self._bite("HostedChatView.swift", ".id(Self.bottomID)\n                }",
                   ".id(Self.bottomID)\n                        .onAppear { atBottom = true }\n                }")
        self._bite("HostedChatView.swift", ".id(Self.bottomID)\n                }",
                   ".id(Self.bottomID)\n                        .onDisappear { atBottom = false }\n                }")

    def test_an_onAppear_elsewhere_in_the_conversation_is_not_the_marker(self):
        files = _latest_ok()
        files["HostedChatView.swift"] = _mutate(CHAT_VIEW_OK, ".defaultScrollAnchor(.bottom)",
                                                ".defaultScrollAnchor(.bottom)\n            .onAppear { if atBottom { scrollToLatest(proxy) } }")
        self.assertEqual(latest_button_violations(files), [])

    def test_bites_when_an_automatic_handler_scrolls_directly(self):
        self._bite("HostedChatView.swift", "if atBottom { scrollToLatest(proxy) }\n            }\n            .onChange(of: transcriptTail)",
                   "if atBottom { proxy.scrollTo(Self.bottomID, anchor: .bottom) }\n            }\n            .onChange(of: transcriptTail)")
        self._bite("HostedChatView.swift", "if atBottom { scrollToLatest(proxy) }\n            }\n        }\n    }\n}",
                   "if atBottom { proxy.scrollTo(Self.bottomID, anchor: .bottom) }\n            }\n        }\n    }\n}")

    def test_bites_when_a_scroll_sits_outside_the_helper_and_the_button(self):
        self._bite("HostedChatView.swift", "Color.clear.frame(height: 1)",
                   "Color.clear.frame(height: 1).onTapGesture { proxy.scrollTo(Self.bottomID, anchor: .bottom) }")

    def test_bites_when_the_latest_button_scrolls_to_an_approval_card(self):
        self._bite("HostedChatView.swift", "withAnimation { proxy.scrollTo(Self.bottomID, anchor: .bottom) }",
                   "withAnimation { proxy.scrollTo(card.card.cardId, anchor: .top) }")

    def test_bites_when_the_chat_view_names_the_read_gate(self):
        self._bite("HostedChatView.swift", "private static let bottomID", "@State private var readGate = ReadToEndGate()\n    private static let bottomID")
        self._bite("HostedChatView.swift", "private static let bottomID", "var gate: ReadToEndGate? = nil\n    private static let bottomID")

    def test_bites_when_the_visible_area_is_not_the_trimmed_one(self):
        self._bite("HostedChatView.swift",
                   "ApprovalEndVisibility.cardArea(", "ConversationScroll.cardVisibleArea(")
        self._bite("HostedChatView.swift", "ApprovalEndVisibility.cardArea(", "identityArea(")

    def test_bites_when_the_visible_area_is_set_a_second_way(self):
        self._bite("HostedChatView.swift", "private static let bottomID",
                   "private var raw: CGRect { approvalVisibleArea }\n    private static let bottomID")

    def test_bites_when_the_chat_view_reads_approval_progress(self):
        self._bite("HostedChatView.swift", "Color.clear.frame(height: 1)",
                   "Text(\"\\(actions.approvalProgress.count)\")\n                Color.clear.frame(height: 1)")

    def test_bites_when_the_keyboard_no_longer_dismisses_interactively(self):
        self._bite("HostedChatView.swift", ".scrollDismissesKeyboard(.interactively)", ".scrollDismissesKeyboard(.immediately)")
        self._bite("HostedChatView.swift", ".scrollDismissesKeyboard(.interactively)", "")

    def test_bites_when_the_chat_view_writes_a_scroll_position_to_a_card(self):
        self._bite("HostedChatView.swift", ".defaultScrollAnchor(.bottom)",
                   ".defaultScrollAnchor(.bottom)\n            .scrollPosition(id: $cardPosition)")

    def test_bites_when_a_scroll_names_the_card_in_blocks_or_the_helper(self):
        files = _latest_ok()
        files["TranscriptBlocks.swift"] = BLOCKS_OK + "\nfunc jump(_ proxy: ScrollViewProxy) { proxy.scrollTo(card.card.cardId) }\n"
        self.assertTrue(latest_button_violations(files))
        files = _latest_ok()
        files["ConversationScroll.swift"] = SCROLL_OK + "\nfunc f(_ p: ScrollViewProxy) { p.scrollTo(model.card.cardId) }\n"
        self.assertTrue(latest_button_violations(files))

    def test_bites_when_a_scroll_sits_inside_an_approval_card_expression(self):
        files = _latest_ok()
        files["HostedChatView.swift"] = _mutate(
            CHAT_VIEW_OK, "ApprovalCardView(model: card, actions: actions)",
            "ApprovalCardView(model: card, actions: actions).onAppear { proxy.scrollTo(Self.bottomID) }")
        self.assertTrue(latest_button_violations(files))

    def test_bites_when_the_helper_names_the_gate_the_card_model_or_the_actions(self):
        for name in ("ReadToEndGate", "ApprovalCardModel", "HostedChatActions"):
            files = _latest_ok()
            files["ConversationScroll.swift"] = SCROLL_OK + "\nfunc f(_ x: %s) {}\n" % name
            self.assertTrue(latest_button_violations(files), name)

    def test_a_gate_named_only_in_a_comment_is_not_a_violation(self):
        files = _latest_ok()
        files["ConversationScroll.swift"] = SCROLL_OK + "\n// nothing here calls ReadToEndGate or HostedChatActions\n"
        files["HostedChatView.swift"] = "// not the readGate\n" + CHAT_VIEW_OK
        self.assertEqual(latest_button_violations(files), [])


class HapticBitesTests(unittest.TestCase):
    def test_the_conforming_snippets_pass(self):
        self.assertEqual(haptic_violations(_haptic_ok()), [])

    def test_bites_when_another_file_uses_a_haptic_api(self):
        apis = ["UIImpactFeedbackGenerator(style: .light).impactOccurred()", "UINotificationFeedbackGenerator()",
                "UISelectionFeedbackGenerator()", "let g: UIFeedbackGenerator? = nil",
                "Text(\"x\").sensoryFeedback(.success, trigger: flag)"]
        for name in ("TranscriptBlocks.swift", "ApprovalStallCard.swift", "OutgoingMessageRow.swift",
                     "HostedChatComposer.swift", "FocusListView.swift"):
            for api in apis:
                files = _haptic_ok()
                files[name] = files[name] + "\nfunc f() { %s }\n" % api
                self.assertNotEqual(files[name], _haptic_ok()[name])
                self.assertTrue(haptic_violations(files), "%s: %s" % (name, api))

    def test_bites_when_the_chat_view_has_a_second_haptic_or_a_different_one(self):
        files = _haptic_ok()
        files["HostedChatView.swift"] = CHAT_VIEW_OK.replace(
            ".overlay(alignment: .bottomTrailing) {",
            ".sensoryFeedback(.impact, trigger: atBottom)\n            .overlay(alignment: .bottomTrailing) {")
        self.assertNotEqual(files["HostedChatView.swift"], CHAT_VIEW_OK)
        self.assertTrue(haptic_violations(files))
        files["HostedChatView.swift"] = CHAT_VIEW_OK + "\nfunc f() { UIImpactFeedbackGenerator().impactOccurred() }\n"
        self.assertTrue(haptic_violations(files))
        files["HostedChatView.swift"] = CHAT_VIEW_OK.replace(".sensoryFeedback(trigger: ChatFeedback.Snapshot(",
                                                            ".sensoryFeedback(trigger: actions.messages.count) { _, _ in .success }\n            .onChange(of: ChatFeedback.Snapshot(")
        self.assertNotEqual(files["HostedChatView.swift"], CHAT_VIEW_OK)
        self.assertTrue(haptic_violations(files))

    def test_bites_when_the_chat_view_has_no_chat_feedback_haptic(self):
        files = _haptic_ok()
        files["HostedChatView.swift"] = _mutate(CHAT_VIEW_OK, ".sensoryFeedback(trigger: ChatFeedback.Snapshot(", ".onChange(of: ChatFeedback.Snapshot(")
        self.assertTrue(haptic_violations(files))

    def test_a_haptic_named_only_in_a_comment_is_not_a_violation(self):
        files = _haptic_ok()
        files["OutgoingMessageRow.swift"] = "// never UIImpactFeedbackGenerator or .sensoryFeedback here\n" + PLAIN_OK
        self.assertEqual(haptic_violations(files), [])

    def test_bites_on_the_real_files_with_a_haptic_added(self):
        for path in HAPTIC_FILES:
            name = os.path.basename(path)
            if name == "HostedChatView.swift":
                continue
            files = _haptic_files()
            files[name] = files[name] + "\nfunc f() { UINotificationFeedbackGenerator().notificationOccurred(.error) }\n"
            self.assertNotEqual(files[name], _haptic_files()[name])
            self.assertTrue(haptic_violations(files), name)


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
