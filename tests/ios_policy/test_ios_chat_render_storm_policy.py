"""Hosted chat render storm (iPhone and iPad): source rules.

While a turn streams, the hosted chat used to rebuild its whole 20-turn transcript about twenty times a
second. The Kit half (the store publishes at most once per window, turns are reused, the chat's inputs
are one plain value) is held by `HostedChatRenderStormTests`. These scans pin the view's shape, which no
Kit test can see:

  CR-1  the chat's body does not observe `DaemonStore` (it is handed `inputs`), and every level of the
        transcript is compared before it is drawn: `HostedChatContent`, `TranscriptTurns` and each
        `HostedTurnRow` are drawn with `.equatable()`; the two inner views hold plain values only (no
        property wrapper), so nothing can redraw them behind the comparison; the `transcript_rows`
        probe sits once, inside `TranscriptTurns`;
  CR-4  new turns content scrolls once: `.onChange(of: transcriptTail)` is the only such scroll
        (`chat.lastUpdated` no longer scrolls), it calls `scrollToLatest(proxy)` once, and the tail
        carries `contentVersion: chat.turnsVersion`;
  CR-2/CR-5  the `turn_card` probe is the first line of `TurnCard.body` and nowhere else, and
        `chat_turns_changed` is recorded in `HostedChatStore.swift` alone;
  RS-4  (stage 2) a reply that did not change is not drawn again when its turn grows: `ReplyMarkdownView`
        and `BlockView` are `Equatable` (the latter in its declaration or an extension), hold no
        property wrapper, and are drawn with `.equatable()` (`ReplyMarkdownView` inside `BlockView`,
        `BlockView` in `TurnCard.hostedBlocks`);
  RS-5  (stage 2) `chat_deltas` is recorded in `HostedChatStore.swift` alone, once.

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

CHAT_VIEW = os.path.join(VIEWS, "HostedChatView.swift")
BLOCKS = os.path.join(VIEWS, "TranscriptBlocks.swift")
REPLY_VIEW = os.path.join(VIEWS, "ReplyMarkdownView.swift")
STORE = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit", "Store", "HostedChatStore.swift")

PROPERTY_WRAPPERS = re.compile(
    r"@(?:State|StateObject|ObservedObject|EnvironmentObject|Environment|Binding|FocusState|AppStorage|"
    r"SceneStorage|Bindable)\b")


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


def body_after(code, pattern):
    """The text between the braces of the block that `pattern` (which must end at an opening brace)
    opens; None when there is no match or no balanced close."""
    m = re.search(pattern, code)
    if not m:
        return None
    end = balanced(code, m.end() - 1)
    return code[m.end():end - 1] if end > 0 else None


def struct_body(code, name):
    return body_after(code, r"\b(?:struct|final class|class)\s+%s\b[^{]*\{" % re.escape(name))


def struct_declaration(code, name):
    m = re.search(r"\b(?:struct|final class|class)\s+%s\b[^{]*\{" % re.escape(name), code)
    return m.group(0) if m else None


def constructions(code, name):
    """(index of the opening paren, index just past the matching close) of each `Name(` call."""
    found = []
    for m in re.finditer(r"(?<![\w.])%s\s*\(" % re.escape(name), code):
        open_paren = m.end() - 1
        end = balanced(code, open_paren)
        found.append((open_paren, end))
    return found


def followed_by_equatable(code, end):
    return end > 0 and code[end:].lstrip().startswith(".equatable()")


def normalise(text):
    return re.sub(r"\s+", " ", text).strip()


# --------------------------------------------------------------------------
# Rules
# --------------------------------------------------------------------------

def content_observes_nothing_of_the_store_violations(source):
    """CR-1. `HostedChatContent` does not observe `DaemonStore` (the store reaches it as a plain `let`,
    for the two things it is asked to do) and is `Equatable`."""
    code = code_of(source)
    body = struct_body(code, "HostedChatContent")
    if body is None:
        return ["no `struct HostedChatContent`"]
    out = []
    if re.search(r"@EnvironmentObject\b", body):
        out.append("HostedChatContent declares an @EnvironmentObject")
    if re.search(r"@(?:ObservedObject|StateObject|EnvironmentObject)\s+(?:(?:private|fileprivate|public|internal)\s+)*"
                 r"(?:var|let)\s+\w+\s*:\s*DaemonStore\b", body):
        out.append("HostedChatContent observes the DaemonStore")
    if not re.search(r"\bEquatable\b", struct_declaration(code, "HostedChatContent")):
        out.append("HostedChatContent does not conform to Equatable")
    return out


def equatable_use_violations(source, name):
    """CR-1. Every `Name(...)` is followed by `.equatable()`; at least one exists."""
    code = code_of(source)
    calls = constructions(code, name)
    if not calls:
        return [f"no `{name}(` use"]
    return [f"`{name}(` at line {code.count(chr(10), 0, start) + 1} is not followed by .equatable()"
            for start, end in calls if not followed_by_equatable(code, end)]


def row_drawn_equatable_violations(source):
    """CR-1. A `HostedTurnRow` is drawn through `.equatable()`: either each construction is followed by it,
    or the rows are built as plain values and `TranscriptTurns` draws each one with `.equatable()` in
    its `ForEach`."""
    code = code_of(source)
    calls = constructions(code, "HostedTurnRow")
    if not calls:
        return ["no `HostedTurnRow(` use"]
    if all(followed_by_equatable(code, end) for _, end in calls):
        return []
    turns = struct_body(code, "TranscriptTurns")
    loop = body_after(turns, r"\bForEach\([^{]*\{") if turns is not None else None
    if loop is None:
        return ["a HostedTurnRow is built without .equatable() and TranscriptTurns has no ForEach to draw it"]
    if ".equatable()" not in loop:
        return ["a HostedTurnRow is built without .equatable() and TranscriptTurns' ForEach does not apply it"]
    return []


def plain_value_view_violations(source, name):
    """CR-1. `Name` is `Equatable` and declares no property wrapper: it observes nothing and keeps no
    state of its own, so only a changed input can redraw it."""
    code = code_of(source)
    body = struct_body(code, name)
    if body is None:
        return [f"no `struct {name}`"]
    out = []
    declaration = struct_declaration(code, name)
    if not re.search(r"\bEquatable\b", declaration):
        out.append(f"{name} does not conform to Equatable")
    for m in PROPERTY_WRAPPERS.finditer(body):
        out.append(f"{name} declares {m.group(0)}")
    return out


def transcript_rows_probe_violations(source):
    """CR-1. The `transcript_rows` probe appears once, inside `TranscriptTurns`' ForEach."""
    code = code_of(source)
    probe = "DiagProbe.render(.transcriptRows)"
    out = []
    if code.count(probe) != 1:
        out.append(f"{probe} appears {code.count(probe)} times, want 1")
    turns = struct_body(code, "TranscriptTurns")
    if turns is None:
        return out + ["no `struct TranscriptTurns`"]
    loop = body_after(turns, r"\bForEach\([^{]*\{")
    if loop is None or probe not in loop:
        out.append(f"{probe} is not inside TranscriptTurns' ForEach")
    return out


def single_scroll_violations(source):
    """CR-4. New turns content scrolls from `.onChange(of: transcriptTail)` alone, once, and the tail
    follows every publish of the turns."""
    code = code_of(source)
    out = []
    if re.search(r"\.onChange\(of:\s*chat\.lastUpdated\b", code):
        out.append("`.onChange(of: chat.lastUpdated` still scrolls")
    for m in re.finditer(r"\.onChange\(of:\s*chat\.(?:turns|layout|turnsVersion|lastUpdated)\b", code):
        out.append(f"another change handler on the turns: {m.group(0)}")
    handlers = re.findall(r"\.onChange\(of:\s*transcriptTail\s*\)", code)
    if len(handlers) != 1:
        out.append(f"{len(handlers)} `.onChange(of: transcriptTail)` handlers, want 1")
    else:
        body = body_after(code, r"\.onChange\(of:\s*transcriptTail\s*\)\s*\{")
        if body is None:
            out.append("the `.onChange(of: transcriptTail)` handler has no body")
        elif body.count("scrollToLatest(proxy)") != 1:
            out.append(f"the handler calls scrollToLatest(proxy) {body.count('scrollToLatest(proxy)')} times, want 1")
    tail = body_after(code, r"\bvar\s+transcriptTail\s*:[^{]*\{")
    if tail is None:
        out.append("no `transcriptTail`")
    elif "contentVersion: chat.turnsVersion" not in normalise(tail):
        out.append("`transcriptTail` does not pass `contentVersion: chat.turnsVersion`")
    return out


def turn_card_probe_violations(sources):
    """CR-2. `DiagProbe.render(.turnCard)` appears once in the iOS sources: the first line of `TurnCard.body`.
    `sources`: path -> text of every iOS source file."""
    probe = "DiagProbe.render(.turnCard)"
    out = []
    holders = [p for p, text in sources.items() if probe in code_of(text)]
    total = sum(code_of(text).count(probe) for text in sources.values())
    if total != 1:
        out.append(f"{probe} appears {total} times in the iOS sources, want 1")
    blocks = [text for p, text in sources.items() if os.path.basename(p) == "TranscriptBlocks.swift"]
    if len(blocks) != 1:
        return out + ["TranscriptBlocks.swift is not among the sources"]
    if [p for p in holders if os.path.basename(p) != "TranscriptBlocks.swift"]:
        out.append(f"{probe} is outside TranscriptBlocks.swift")
    card = struct_body(code_of(blocks[0]), "TurnCard")
    if card is None:
        return out + ["no `struct TurnCard`"]
    body = body_after(card, r"\bvar body: some View\s*\{")
    if body is None:
        return out + ["TurnCard has no `var body: some View`"]
    if not body.lstrip().startswith("let _ = " + probe):
        out.append(f"TurnCard.body does not start with `let _ = {probe}`")
    return out


def turns_changed_recorded_only_in_the_store_violations(sources):
    """CR-5. `.chatTurnsChanged` is named in `HostedChatStore.swift` only, once, as `recordRender`'s argument.
    `sources`: path -> text of every non-test Swift source of the apps and Kit."""
    out = []
    store_seen = 0
    for path, text in sources.items():
        count = len(re.findall(r"\.chatTurnsChanged\b", code_of(text)))
        if not count:
            continue
        if os.path.basename(path) != "HostedChatStore.swift":
            out.append(f".chatTurnsChanged is used in {os.path.relpath(path, REPO_ROOT)}")
        else:
            store_seen += count
            if len(re.findall(r"recordRender\(\s*\.chatTurnsChanged\s*\)", code_of(text))) != count:
                out.append("HostedChatStore.swift names .chatTurnsChanged other than as recordRender's argument")
    if store_seen != 1:
        out.append(f"HostedChatStore.swift names .chatTurnsChanged {store_seen} times, want 1")
    return out


def conforms_to_equatable(code, name):
    """`name` is declared `Equatable`, in its declaration or in an `extension Name: Equatable`."""
    declaration = struct_declaration(code, name)
    if declaration and re.search(r"\bEquatable\b", declaration):
        return True
    return bool(re.search(r"\bextension\s+%s\s*:[^{]*\bEquatable\b[^{]*\{" % re.escape(name), code))


def reply_markdown_view_violations(source):
    """RS-4. `ReplyMarkdownView` is `Equatable` and holds no property wrapper."""
    return plain_value_view_violations(source, "ReplyMarkdownView")


def block_view_violations(source):
    """RS-4. `BlockView` is `Equatable` (declaration or extension), declares no property wrapper, and draws
    its `ReplyMarkdownView` through `.equatable()`."""
    code = code_of(source)
    body = struct_body(code, "BlockView")
    if body is None:
        return ["no `struct BlockView`"]
    out = []
    if not conforms_to_equatable(code, "BlockView"):
        out.append("BlockView does not conform to Equatable")
    for m in PROPERTY_WRAPPERS.finditer(body):
        out.append(f"BlockView declares {m.group(0)}")
    calls = constructions(body, "ReplyMarkdownView")
    if not calls:
        out.append("BlockView draws no `ReplyMarkdownView(`")
    for start, end in calls:
        if not followed_by_equatable(body, end):
            out.append("BlockView draws a ReplyMarkdownView without .equatable()")
    return out


def hosted_blocks_equatable_violations(source):
    """RS-4. Every `BlockView(` that `TurnCard.hostedBlocks` draws is followed by `.equatable()`."""
    code = code_of(source)
    card = struct_body(code, "TurnCard")
    if card is None:
        return ["no `struct TurnCard`"]
    hosted = body_after(card, r"\bfunc hostedBlocks\([^{]*\{")
    if hosted is None:
        return ["TurnCard has no `func hostedBlocks`"]
    calls = constructions(hosted, "BlockView")
    if not calls:
        return ["TurnCard.hostedBlocks draws no `BlockView(`"]
    return ["a BlockView in TurnCard.hostedBlocks is not followed by .equatable()"
            for start, end in calls if not followed_by_equatable(hosted, end)]


def chat_deltas_recorded_only_in_the_store_violations(sources):
    """RS-5. `.chatDeltas` is named in `HostedChatStore.swift` only, once, as `recordRender`'s argument.
    `sources`: path -> text of every non-test Swift source of the apps and Kit."""
    out = []
    store_seen = 0
    for path, text in sources.items():
        count = len(re.findall(r"\.chatDeltas\b", code_of(text)))
        if not count:
            continue
        if os.path.basename(path) != "HostedChatStore.swift":
            out.append(f".chatDeltas is used in {os.path.relpath(path, REPO_ROOT)}")
        else:
            store_seen += count
            if len(re.findall(r"recordRender\(\s*\.chatDeltas\s*\)", code_of(text))) != count:
                out.append("HostedChatStore.swift names .chatDeltas other than as recordRender's argument")
    if store_seen != 1:
        out.append(f"HostedChatStore.swift names .chatDeltas {store_seen} times, want 1")
    return out


# --------------------------------------------------------------------------
# The real tree
# --------------------------------------------------------------------------

def _swift_files(root):
    found = {}
    for base, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs
                   if not d.endswith("Tests") and d not in ("Tests", ".build", "build", "DerivedData", ".git")]
        for name in files:
            if name.endswith(".swift"):
                path = os.path.join(base, name)
                found[path] = _read(path)
    return found


IOS_SOURCES = _swift_files(os.path.join(REPO_ROOT, "iOS"))
ALL_SOURCES = dict(IOS_SOURCES)
for _root in ("macOS", "Shared"):
    ALL_SOURCES.update(_swift_files(os.path.join(REPO_ROOT, _root)))

CHAT = _read(CHAT_VIEW)
BLK = _read(BLOCKS)
REPLY = _read(REPLY_VIEW)


def _mutate(text, old, new, count=1):
    assert old in text, old
    out = text.replace(old, new, count)
    assert out != text
    return out


def _without_equatable_after(text, name):
    """`text` with the `.equatable()` that follows the first `name(...)` call removed."""
    m = re.search(r"(?<![\w.])%s\s*\(" % re.escape(name), text)
    assert m, name
    end = balanced(text, m.end() - 1)
    assert end > 0
    at = text.index(".equatable()", end)
    assert at - end < 800, "the .equatable() found is not this call's"
    out = text[:at] + text[at + len(".equatable()"):]
    assert out != text
    return out


def _with(sources, path, text):
    out = dict(sources)
    assert out[path] != text
    out[path] = text
    return out


# --------------------------------------------------------------------------
# Tests: the real files conform
# --------------------------------------------------------------------------

class RealTreeTests(unittest.TestCase):
    def test_the_chat_body_observes_nothing_of_the_store(self):
        self.assertEqual(content_observes_nothing_of_the_store_violations(CHAT), [])

    def test_the_chat_content_and_the_turns_are_drawn_equatable(self):
        self.assertEqual(equatable_use_violations(CHAT, "HostedChatContent"), [])
        self.assertEqual(equatable_use_violations(CHAT, "TranscriptTurns"), [])
        self.assertEqual(row_drawn_equatable_violations(CHAT), [])

    def test_the_inner_views_hold_plain_values_only(self):
        self.assertEqual(plain_value_view_violations(CHAT, "TranscriptTurns"), [])
        self.assertEqual(plain_value_view_violations(CHAT, "HostedTurnRow"), [])

    def test_the_transcript_rows_probe_is_once_inside_the_turns(self):
        self.assertEqual(transcript_rows_probe_violations(CHAT), [])

    def test_new_turns_content_scrolls_once(self):
        self.assertEqual(single_scroll_violations(CHAT), [])

    def test_the_turn_card_probe_is_the_first_line_of_the_cards_body_and_nowhere_else(self):
        self.assertEqual(turn_card_probe_violations(IOS_SOURCES), [])

    def test_turns_changed_is_recorded_only_by_the_store(self):
        self.assertIn(STORE, ALL_SOURCES, "the store was not scanned")
        self.assertEqual(turns_changed_recorded_only_in_the_store_violations(ALL_SOURCES), [])

    def test_the_reply_view_is_equatable_and_holds_plain_values_only(self):
        self.assertEqual(reply_markdown_view_violations(REPLY), [])

    def test_the_block_view_is_equatable_holds_plain_values_only_and_draws_the_reply_equatable(self):
        self.assertEqual(block_view_violations(BLK), [])

    def test_the_turn_card_draws_its_hosted_blocks_equatable(self):
        self.assertEqual(hosted_blocks_equatable_violations(BLK), [])

    def test_chat_deltas_is_recorded_only_by_the_store(self):
        self.assertIn(STORE, ALL_SOURCES, "the store was not scanned")
        self.assertEqual(chat_deltas_recorded_only_in_the_store_violations(ALL_SOURCES), [])

    def test_the_scan_reads_the_real_tree(self):
        self.assertIn(CHAT_VIEW, IOS_SOURCES)
        self.assertIn(BLOCKS, IOS_SOURCES)
        self.assertIn(REPLY_VIEW, IOS_SOURCES)
        self.assertGreater(len(IOS_SOURCES), 20)
        self.assertGreater(len(ALL_SOURCES), len(IOS_SOURCES))


# --------------------------------------------------------------------------
# Tests: each rule bites
# --------------------------------------------------------------------------

class ChatContentBiteTests(unittest.TestCase):
    def test_bites_when_the_chat_observes_the_environment_store_again(self):
        bad = _mutate(CHAT, "private struct HostedChatContent: View, Equatable {",
                      "private struct HostedChatContent: View, Equatable {\n    @EnvironmentObject private var store: DaemonStore")
        self.assertTrue(content_observes_nothing_of_the_store_violations(bad))

    def test_bites_when_the_chat_observes_the_store_it_was_handed(self):
        bad = _mutate(CHAT, "let store: DaemonStore", "@ObservedObject var store: DaemonStore")
        self.assertTrue(content_observes_nothing_of_the_store_violations(bad))

    def test_bites_when_the_chat_content_stops_being_equatable(self):
        bad = _mutate(CHAT, "private struct HostedChatContent: View, Equatable {",
                      "private struct HostedChatContent: View {")
        self.assertTrue(content_observes_nothing_of_the_store_violations(bad))

    def test_bites_when_the_chat_content_is_drawn_without_equatable(self):
        bad = _without_equatable_after(CHAT, "HostedChatContent")
        self.assertTrue(equatable_use_violations(bad, "HostedChatContent"))


class TranscriptBiteTests(unittest.TestCase):
    def test_bites_when_the_turns_are_drawn_without_equatable(self):
        bad = _without_equatable_after(CHAT, "TranscriptTurns")
        self.assertTrue(equatable_use_violations(bad, "TranscriptTurns"))

    def test_bites_when_a_row_is_drawn_without_equatable(self):
        bad = _mutate(CHAT, "row.equatable()", "row")
        self.assertTrue(row_drawn_equatable_violations(bad))

    def test_each_inner_view_bites_on_each_property_wrapper(self):
        wrappers = ("@State private var tick = 0", "@StateObject private var model = Model()",
                    "@ObservedObject var model: Model", "@EnvironmentObject var store: DaemonStore",
                    "@Environment(\\.dynamicTypeSize) private var size", "@Binding var flag: Bool")
        for name, anchor in (("TranscriptTurns", "let rows: [HostedTurnRow]"),
                             ("HostedTurnRow", "let focusReading: Bool")):
            for wrapper in wrappers:
                bad = _mutate(CHAT, anchor, wrapper + "\n    " + anchor)
                self.assertTrue(plain_value_view_violations(bad, name), f"{name}: {wrapper}")

    def test_each_inner_view_bites_when_it_stops_being_equatable(self):
        for name in ("TranscriptTurns", "HostedTurnRow"):
            bad = _mutate(CHAT, f"private struct {name}: View, Equatable {{", f"private struct {name}: View {{")
            self.assertTrue(plain_value_view_violations(bad, name), name)

    def test_bites_when_the_transcript_rows_probe_is_repeated(self):
        bad = _mutate(CHAT, "let _ = DiagProbe.render(.chatContent)",
                      "let _ = DiagProbe.render(.chatContent)\n        let _ = DiagProbe.render(.transcriptRows)")
        self.assertTrue(transcript_rows_probe_violations(bad))

    def test_bites_when_the_transcript_rows_probe_moves_out_of_the_turns(self):
        moved = _mutate(CHAT, "let _ = DiagProbe.render(.transcriptRows)", "")
        moved = _mutate(moved, "let _ = DiagProbe.render(.chatContent)",
                        "let _ = DiagProbe.render(.chatContent)\n        let _ = DiagProbe.render(.transcriptRows)")
        self.assertTrue(transcript_rows_probe_violations(moved))

    def test_bites_when_the_transcript_rows_probe_is_gone(self):
        bad = _mutate(CHAT, "let _ = DiagProbe.render(.transcriptRows)", "")
        self.assertTrue(transcript_rows_probe_violations(bad))


class ScrollBiteTests(unittest.TestCase):
    def test_bites_when_last_updated_scrolls_again(self):
        bad = _mutate(CHAT, ".onChange(of: transcriptTail) { old, new in",
                      ".onChange(of: chat.lastUpdated) { _, _ in\n                if atBottom { scrollToLatest(proxy) }\n            }\n"
                      "            .onChange(of: transcriptTail) { old, new in")
        self.assertTrue(single_scroll_violations(bad))

    def test_bites_when_another_handler_watches_the_turns(self):
        bad = _mutate(CHAT, ".onChange(of: transcriptTail) { old, new in",
                      ".onChange(of: chat.turns) { _, _ in }\n            .onChange(of: transcriptTail) { old, new in")
        self.assertTrue(single_scroll_violations(bad))

    def test_bites_when_the_tail_handler_is_repeated(self):
        bad = _mutate(CHAT, ".onChange(of: transcriptTail) { old, new in",
                      ".onChange(of: transcriptTail) { _, _ in }\n            .onChange(of: transcriptTail) { old, new in")
        self.assertTrue(single_scroll_violations(bad))

    def test_bites_when_the_tail_handler_scrolls_twice(self):
        bad = _mutate(CHAT, "if ConversationScroll.appended(from: old, to: new) { context.noteArrival() }",
                      "if ConversationScroll.appended(from: old, to: new) { context.noteArrival() }\n"
                      "                scrollToLatest(proxy)")
        self.assertTrue(single_scroll_violations(bad))

    def test_bites_when_the_tail_handler_does_not_scroll(self):
        bad = _mutate(CHAT, "if atBottom { scrollToLatest(proxy) }\n            }\n        }\n    }\n}",
                      "}\n        }\n    }\n}")
        self.assertTrue(single_scroll_violations(bad))

    def test_bites_when_the_tail_stops_following_the_publishes(self):
        bad = _mutate(CHAT, "contentVersion: chat.turnsVersion", "contentVersion: 0")
        self.assertTrue(single_scroll_violations(bad))


class ProbePlacementBiteTests(unittest.TestCase):
    def test_bites_when_the_turn_card_probe_is_gone(self):
        bad = _mutate(BLK, "let _ = DiagProbe.render(.turnCard)", "")
        self.assertTrue(turn_card_probe_violations(_with(IOS_SOURCES, BLOCKS, bad)))

    def test_bites_when_the_turn_card_probe_is_repeated(self):
        bad = _mutate(BLK, "let _ = DiagProbe.render(.turnCard)",
                      "let _ = DiagProbe.render(.turnCard)\n        let _ = DiagProbe.render(.turnCard)")
        self.assertTrue(turn_card_probe_violations(_with(IOS_SOURCES, BLOCKS, bad)))

    def test_bites_when_the_turn_card_probe_is_also_in_another_file(self):
        bad = _mutate(CHAT, "let _ = DiagProbe.render(.chatContent)",
                      "let _ = DiagProbe.render(.chatContent)\n        let _ = DiagProbe.render(.turnCard)")
        self.assertTrue(turn_card_probe_violations(_with(IOS_SOURCES, CHAT_VIEW, bad)))

    def test_bites_when_the_turn_card_probe_moves_to_another_file(self):
        gone = _mutate(BLK, "let _ = DiagProbe.render(.turnCard)", "")
        moved = _with(IOS_SOURCES, BLOCKS, gone)
        elsewhere = _mutate(CHAT, "let _ = DiagProbe.render(.chatContent)",
                            "let _ = DiagProbe.render(.chatContent)\n        let _ = DiagProbe.render(.turnCard)")
        moved = _with(moved, CHAT_VIEW, elsewhere)
        self.assertTrue(turn_card_probe_violations(moved))

    def test_bites_when_the_turn_card_probe_is_not_the_first_line_of_the_body(self):
        bad = _mutate(BLK, "let _ = DiagProbe.render(.turnCard)\n        VStack(alignment: .leading, spacing: 8) {",
                      "VStack(alignment: .leading, spacing: 8) {\n            let _ = DiagProbe.render(.turnCard)")
        self.assertTrue(turn_card_probe_violations(_with(IOS_SOURCES, BLOCKS, bad)))

    def test_bites_when_turns_changed_is_recorded_somewhere_else_too(self):
        elsewhere = _mutate(CHAT, "let _ = DiagProbe.render(.chatContent)",
                            "let _ = DiagProbe.render(.chatContent)\n        DiagRecorder.shared.recordRender(.chatTurnsChanged)")
        self.assertTrue(turns_changed_recorded_only_in_the_store_violations(_with(ALL_SOURCES, CHAT_VIEW, elsewhere)))

    def test_bites_when_the_store_stops_recording_it(self):
        bad = _mutate(_read(STORE), "diag.recordRender(.chatTurnsChanged)", "")
        self.assertTrue(turns_changed_recorded_only_in_the_store_violations(_with(ALL_SOURCES, STORE, bad)))

    def test_bites_when_the_store_records_it_twice(self):
        bad = _mutate(_read(STORE), "diag.recordRender(.chatTurnsChanged)",
                      "diag.recordRender(.chatTurnsChanged)\n            diag.recordRender(.chatTurnsChanged)")
        self.assertTrue(turns_changed_recorded_only_in_the_store_violations(_with(ALL_SOURCES, STORE, bad)))


class UnchangedReplyBiteTests(unittest.TestCase):
    def test_bites_when_the_reply_view_stops_being_equatable(self):
        bad = _mutate(REPLY, "struct ReplyMarkdownView: View, Equatable {", "struct ReplyMarkdownView: View {")
        self.assertTrue(reply_markdown_view_violations(bad))

    def test_the_reply_view_bites_on_each_property_wrapper(self):
        for wrapper in ("@State private var tick = 0", "@StateObject private var model = Model()",
                        "@ObservedObject var model: Model", "@EnvironmentObject var store: DaemonStore",
                        "@Environment(\\.dynamicTypeSize) private var size", "@Binding var flag: Bool"):
            bad = _mutate(REPLY, "let text: String", wrapper + "\n    let text: String")
            self.assertTrue(reply_markdown_view_violations(bad), wrapper)

    def test_bites_when_the_block_view_stops_being_equatable(self):
        bad = _mutate(BLK, "extension BlockView: Equatable {", "extension BlockView {")
        self.assertTrue(block_view_violations(bad))

    def test_the_block_view_may_be_equatable_in_its_declaration_instead(self):
        moved = _mutate(BLK, "struct BlockView: View {", "struct BlockView: View, Equatable {")
        moved = _mutate(moved, "extension BlockView: Equatable {", "extension BlockView {")
        self.assertEqual(block_view_violations(moved), [])

    def test_the_block_view_bites_on_each_property_wrapper(self):
        for wrapper in ("@State private var tick = 0", "@StateObject private var model = Model()",
                        "@ObservedObject var model: Model", "@EnvironmentObject var store: DaemonStore",
                        "@Environment(\\.dynamicTypeSize) private var size", "@Binding var flag: Bool"):
            bad = _mutate(BLK, "struct BlockView: View {\n", "struct BlockView: View {\n    " + wrapper + "\n")
            self.assertTrue(block_view_violations(bad), wrapper)

    def test_bites_when_the_block_view_draws_the_reply_without_equatable(self):
        bad = _mutate(BLK, "ReplyMarkdownView(text: s, selectable: selectable)\n                    .equatable()",
                      "ReplyMarkdownView(text: s, selectable: selectable)")
        self.assertTrue(block_view_violations(bad))

    def test_bites_when_the_hosted_blocks_draw_a_block_view_without_equatable(self):
        bad = _mutate(BLK, "richReply: true, selectable: readsSafe)\n                    .equatable()",
                      "richReply: true, selectable: readsSafe)")
        self.assertTrue(hosted_blocks_equatable_violations(bad))

    def test_bites_when_the_hosted_blocks_stop_drawing_block_views(self):
        bad = _mutate(BLK, "BlockView(block: block, canAnswer: canAnswer, onAnswer: onAnswer,\n                          hostedQuestions",
                      "Text(verbatim: \"x\"); Color(block: block, canAnswer: canAnswer, onAnswer: onAnswer,\n                          hostedQuestions")
        self.assertTrue(hosted_blocks_equatable_violations(bad))


class ChatDeltasBiteTests(unittest.TestCase):
    def test_bites_when_chat_deltas_is_recorded_somewhere_else_too(self):
        elsewhere = _mutate(CHAT, "let _ = DiagProbe.render(.chatContent)",
                            "let _ = DiagProbe.render(.chatContent)\n        DiagRecorder.shared.recordRender(.chatDeltas)")
        self.assertTrue(chat_deltas_recorded_only_in_the_store_violations(_with(ALL_SOURCES, CHAT_VIEW, elsewhere)))

    def test_bites_when_the_store_stops_recording_it(self):
        bad = _mutate(_read(STORE), "diag.recordRender(.chatDeltas)", "")
        self.assertTrue(chat_deltas_recorded_only_in_the_store_violations(_with(ALL_SOURCES, STORE, bad)))

    def test_bites_when_the_store_records_it_twice(self):
        bad = _mutate(_read(STORE), "diag.recordRender(.chatDeltas)",
                      "diag.recordRender(.chatDeltas)\n            diag.recordRender(.chatDeltas)")
        self.assertTrue(chat_deltas_recorded_only_in_the_store_violations(_with(ALL_SOURCES, STORE, bad)))

    def test_bites_when_the_store_names_it_other_than_as_the_argument(self):
        bad = _mutate(_read(STORE), "diag.recordRender(.chatDeltas)", "diag.recordRender(.chatDeltas)\n            _ = DiagView.chatDeltas")
        self.assertTrue(chat_deltas_recorded_only_in_the_store_violations(_with(ALL_SOURCES, STORE, bad)))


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


if __name__ == "__main__":
    unittest.main()
