"""Markdown in the hosted chat's assistant replies: what the view may and may not do.

The Kit parses (`Transcript/ReplyMarkdown.swift`, built on `PlanMarkdown`); `ReplyMarkdownView.swift`
only draws a model. These scans pin, over source text:

  * the view loads, opens and decodes nothing, and has nothing tappable;
  * the rendering is synchronous (no async work, no state, no geometry reads), so a row never changes
    height after its first layout;
  * selection stays on, and is never disabled, in the view;
  * the Kit file has no networking and no UI import;
  * the approval card, its reader, the stall card, the Act files, the outgoing row and the composer
    never mention `ReplyMarkdown`;
  * `TranscriptBlocks.swift` uses the view once (BlockView's `.text` branch) and `richReply: true`
    once (`hostedBlocks`): user bubbles, tool rows, subagent rows, the marker row and the primary
    transcript's calls stay literal.

Every rule is a plain function returning violations (empty == pass) with a "bites" test on a mutated
copy of the real file. Each mutation is asserted to change the text.

This suite must never report a skip; SuiteNeverSkipsTests guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import glob
import os
import re
import unittest

from test_ios_conversation_rules import code_of, struct_body, _read, _mutate

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
VIEWS = os.path.join(REPO_ROOT, "iOS", "Nostromo", "Views")
KIT = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit")

REPLY_VIEW = os.path.join(VIEWS, "ReplyMarkdownView.swift")
REPLY_KIT = os.path.join(KIT, "Transcript", "ReplyMarkdown.swift")
BLOCKS = os.path.join(VIEWS, "TranscriptBlocks.swift")

FETCH_OR_OPEN = ["AsyncImage", "Image(url", "URLSession", "URLRequest", "Data(contentsOf", "WKWebView", "WebView",
                 "NSAttributedString", ".html", "openURL", "Link(", ".link", "UIApplication", "URL(",
                 "AttributedString(markdown", "LocalizedStringKey", "onTapGesture", "contextMenu", "UIPasteboard",
                 'Text("']
ASYNC_OR_STATE = ["Task {", ".task", "DispatchQueue", "onAppear", "GeometryReader", "onGeometryChange", "@State"]
KIT_FORBIDDEN = ["URLSession", "URLRequest", "Data(contentsOf", "import SwiftUI", "import UIKit"]


def _present(code, needles):
    return ["mentions %r" % n for n in needles if n in code]


def view_loads_or_opens_violations(source):
    return _present(code_of(source), FETCH_OR_OPEN)


def view_async_violations(source):
    return _present(code_of(source), ASYNC_OR_STATE)


def view_selection_violations(source):
    """A reply may be selected only under `if selectable` (decision 24: not on a paired-machine focus
    whose reads are not safe), and is never told `.textSelection(.disabled)`."""
    code = code_of(source)
    out = []
    if ".textSelection(.enabled)" not in code:
        out.append("no .textSelection(.enabled)")
    if ".textSelection(.disabled)" in code:
        out.append(".textSelection(.disabled)")
    if not re.search(r"var\s+selectable\s*:\s*Bool\s*=\s*true", code):
        out.append("no `var selectable: Bool = true`")
    inside = 0
    for m in re.finditer(r"\bif\s+selectable\s*\{", code):
        depth, i = 1, m.end()
        while i < len(code) and depth:
            depth += {"{": 1, "}": -1}.get(code[i], 0)
            i += 1
        inside += code[m.end():i].count(".textSelection(.enabled)")
    if inside != code.count(".textSelection(.enabled)"):
        out.append(".textSelection(.enabled) outside `if selectable`")
    return out


def kit_violations(source):
    return _present(code_of(source), KIT_FORBIDDEN)


def mention_violations(files):
    """`files`: {name: source}. None may mention `ReplyMarkdown` outside comments."""
    return ["%s mentions ReplyMarkdown" % name for name, source in files.items() if "ReplyMarkdown" in code_of(source)]


def _branch(body, case):
    m = re.search(r"\bcase\s+\.%s\(" % case, body)
    if not m:
        return None
    rest = body[m.end():]
    nxt = re.search(r"\n\s*(?:case|default)\b", rest)
    return rest[:nxt.start()] if nxt else rest


def _span_of_struct(code, name):
    body = struct_body(code, name)
    return body


def routing_violations(source):
    """`TranscriptBlocks.swift`: one `ReplyMarkdownView(` (in BlockView's `.text` branch), one
    `richReply: true` (in `hostedBlocks`), and no other mention of either."""
    code = code_of(source)
    out = []
    block = struct_body(code, "BlockView")
    if block is None:
        return ["BlockView is not defined: the scan is stale"]
    text_branch = _branch(block, "text")
    if text_branch is None:
        return ["BlockView has no `.text` branch: the scan is stale"]
    if code.count("ReplyMarkdownView(") != 1:
        out.append("ReplyMarkdownView( appears %d times, not once" % code.count("ReplyMarkdownView("))
    if text_branch.count("ReplyMarkdownView(") != 1:
        out.append("ReplyMarkdownView( is not in BlockView's .text branch")
    if code.count("richReply: true") != 1:
        out.append("richReply: true appears %d times, not once" % code.count("richReply: true"))
    m = re.search(r"func\s+hostedBlocks\b[^{]*\{", code)
    if not m:
        return out + ["hostedBlocks is not defined: the scan is stale"]
    depth, i = 1, m.end()
    while i < len(code) and depth:
        depth += {"{": 1, "}": -1}.get(code[i], 0)
        i += 1
    hosted = code[m.end():i]
    if hosted.count("richReply: true") != 1:
        out.append("richReply: true is not inside hostedBlocks")
    # Everything else: the file without BlockView's .text branch and hostedBlocks' one argument.
    rest = code.replace(text_branch, "", 1).replace(hosted, "", 1)
    rest_without_decl = re.sub(r"var\s+richReply\s*:\s*Bool\s*=\s*false", "", rest)
    rest_without_decl = re.sub(r"\bif\s+richReply\b", "", rest_without_decl)
    for needle in ("ReplyMarkdown", "richReply"):
        if needle in rest_without_decl:
            out.append("%r is mentioned outside BlockView's .text branch and hostedBlocks" % needle)
    return out


def _act_files():
    files = glob.glob(os.path.join(VIEWS, "Act", "**", "*.swift"), recursive=True)
    files += glob.glob(os.path.join(KIT, "Act", "**", "*.swift"), recursive=True)
    return files


def _named(paths):
    return {os.path.relpath(p, REPO_ROOT): _read(p) for p in paths}


class RealTreeTests(unittest.TestCase):
    def test_the_view_loads_and_opens_nothing(self):
        self.assertEqual(view_loads_or_opens_violations(_read(REPLY_VIEW)), [])

    def test_the_view_has_no_async_work_or_state(self):
        self.assertEqual(view_async_violations(_read(REPLY_VIEW)), [])

    def test_the_view_selects_and_never_disables_selection(self):
        self.assertEqual(view_selection_violations(_read(REPLY_VIEW)), [])

    def test_the_kit_file_has_no_networking_or_ui(self):
        self.assertEqual(kit_violations(_read(REPLY_KIT)), [])

    def test_approval_and_act_files_do_not_mention_it(self):
        paths = [os.path.join(VIEWS, n) for n in ("ApprovalCardView.swift", "ApprovalReaderView.swift", "ApprovalStallCard.swift")]
        paths += _act_files()
        for p in paths[:3]:
            self.assertTrue(os.path.exists(p), p)
        self.assertEqual(mention_violations(_named(paths)), [])

    def test_the_outgoing_row_and_composer_do_not_mention_it(self):
        paths = [os.path.join(VIEWS, n) for n in ("OutgoingMessageRow.swift", "HostedChatComposer.swift")]
        for p in paths:
            self.assertTrue(os.path.exists(p), p)
        self.assertEqual(mention_violations(_named(paths)), [])

    def test_the_transcript_routes_only_hosted_replies(self):
        self.assertEqual(routing_violations(_read(BLOCKS)), [])


class BitesTests(unittest.TestCase):
    def setUp(self):
        self.view = _read(REPLY_VIEW)
        self.kit = _read(REPLY_KIT)
        self.blocks = _read(BLOCKS)

    def test_a_remote_image_in_the_view_bites(self):
        self.assertTrue(view_loads_or_opens_violations(_mutate(self.view, "struct ReplyMarkdownView", "let x = AsyncImage(url: u)\nstruct ReplyMarkdownView")))

    def test_a_link_in_the_view_bites(self):
        self.assertTrue(view_loads_or_opens_violations(_mutate(self.view, "struct ReplyMarkdownView", "let x = Link(u)\nstruct ReplyMarkdownView")))

    def test_a_tap_handler_in_the_view_bites(self):
        self.assertTrue(view_loads_or_opens_violations(_mutate(self.view, ".textSelection(.enabled)", ".onTapGesture { }.textSelection(.enabled)")))

    def test_a_task_in_the_view_bites(self):
        self.assertTrue(view_async_violations(_mutate(self.view, ".textSelection(.enabled)", ".task { }.textSelection(.enabled)")))

    def test_state_in_the_view_bites(self):
        self.assertTrue(view_async_violations(_mutate(self.view, "let text: String", "let text: String\n    @State var s = 0")))

    def test_disabled_selection_bites(self):
        self.assertTrue(view_selection_violations(_mutate(self.view, ".textSelection(.enabled)", ".textSelection(.disabled)")))

    def test_removed_selection_bites(self):
        self.assertTrue(view_selection_violations(_mutate(self.view, ".textSelection(.enabled)", "")))

    def test_selection_outside_the_selectable_guard_bites(self):
        self.assertEqual(view_selection_violations(self.view), [])
        self.assertTrue(view_selection_violations(_mutate(self.view, "if selectable {", "if true {")))
        self.assertTrue(view_selection_violations(_mutate(self.view, "var selectable: Bool = true", "var other = 0")))
        self.assertTrue(view_selection_violations(_mutate(
            self.view, "struct ReplyMarkdownView", "let y = Text(x).textSelection(.enabled)\nstruct ReplyMarkdownView")))

    def test_ui_import_in_the_kit_bites(self):
        self.assertTrue(kit_violations(_mutate(self.kit, "import Foundation", "import Foundation\nimport SwiftUI")))

    def test_a_card_mentioning_the_view_bites(self):
        card = _read(os.path.join(VIEWS, "ApprovalCardView.swift"))
        mutated = _mutate(card, "struct ApprovalCardView", "let x = ReplyMarkdownView(text: x)\nstruct ApprovalCardView")
        self.assertTrue(mention_violations({"ApprovalCardView.swift": mutated}))

    def test_a_comment_mention_does_not_count(self):
        self.assertEqual(mention_violations({"a.swift": "// ReplyMarkdownView is not used here\nstruct A {}"}), [])

    def test_the_view_in_the_user_bubble_branch_bites(self):
        mutated = _mutate(self.blocks, "struct HostedToolRow", "let x = ReplyMarkdownView(text: x)\nstruct HostedToolRow")
        self.assertTrue(routing_violations(mutated))

    def test_rich_reply_on_the_primary_path_bites(self):
        mutated = _mutate(self.blocks, "BlockView(block: block, canAnswer: canAnswer, onAnswer: onAnswer, selectable: readsSafe)",
                          "BlockView(block: block, canAnswer: canAnswer, onAnswer: onAnswer, selectable: readsSafe, richReply: true)")
        self.assertTrue(routing_violations(mutated))

    def test_a_missing_hosted_flag_bites(self):
        self.assertTrue(routing_violations(_mutate(self.blocks, "ownDeviceName: ownDeviceName, richReply: true, selectable: readsSafe)", "ownDeviceName: ownDeviceName, selectable: readsSafe)")))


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
