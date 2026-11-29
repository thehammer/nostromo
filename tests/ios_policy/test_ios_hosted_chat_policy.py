"""Read-only hosted chat policy for the iOS client (read-only hosted chat, slice 2): source scans.

The phone shows a conversation hosted on a personal satellite and sends nothing into it. The only
two messages the chat code may put on the wire are `session_attach` and `session_detach` (reads),
each naming the host. Scanned: `HostedChatStore.swift` and `HostedChatCache.swift` under
`Shared/NostromoKit/Sources/NostromoKit/Store/`, and the WebSocket transport's allow-list.

Checks, each a plain function over source text returning violations (empty == pass), each with a
companion "bites" test on a synthetic file proving it fails when the rule is broken:

1. send_violations: in `HostedChatStore.swift` every `.send(` argument starts with
   `ClientSessionAttach(` or `ClientSessionDetach(` and passes `host:`.
2. forbidden_name_violations: `HostedChatStore.swift` names none of the verbs that send, control,
   interrupt, answer or approve, in code OR in comments (a comment naming one is a violation too).
3. other_file_violations: `HostedChatCache.swift` and `HostedChatStore.swift` hold no `.send(`
   other than the attach and detach above (the cache holds none), and no reference to
   `ContentCache.record` (the transcript cache is kept apart from the allow-listed content cache).
4. allow_list_violations: the transport's `allowedTypes` names none of the verbs that change state.

Slice 3 (the iOS view) adds, over `iOS/Nostromo/Views/`:

5. chat_view_violations: `HostedChatView.swift` has no composer, send, Stop or primary-client name,
   and passes `canAnswer: false` to every `TurnCard`.
6. transcript_view_violations: `TranscriptView.swift` never passes `expandableTools`.
7. focus_list_chat_violations: `FocusListView.swift` chooses the chat only behind one
   `egress == .personal` check inside the satellite branch, and still presents `HostedFocusSheet`.

This suite must never report a skip (CI greps for skips); SuiteNeverSkipsTests guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
STORE_DIR = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit", "Store")
CHAT_STORE = os.path.join(STORE_DIR, "HostedChatStore.swift")
CHAT_CACHE = os.path.join(STORE_DIR, "HostedChatCache.swift")
WS_CLIENT = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit", "Transport",
                         "WebSocketClient.swift")

ALLOWED_SENDS = ("ClientSessionAttach(", "ClientSessionDetach(")

FORBIDDEN_NAMES = re.compile(
    r"\b(?:ClientSessionSend|ClientSessionControl|ClientSessionInterrupt|ClientSessionAnswerPermission"
    r"|ClientDecisionAnswer|ClientPerriAction|ClientMotherAction|ClientMotherResume|ClientApproval)\w*"
    r"|\b(?:session_send|session_interrupt|session_control|decision_answer)\b")

FORBIDDEN_WIRE_TYPES = (
    "session_send", "session_interrupt", "session_control", "session_answer_permission",
    "decision_answer", "perri_action", "mother_action", "mother_resume", "approval_answer",
)

SWIFT_ALLOWED_RE = re.compile(r"static let allowedTypes: Set<String> = \[(.*?)\]", re.S)


def _read(path):
    with open(path, "r", encoding="utf-8") as f:
        return f.read()


def _strip_line_comments(source):
    return "\n".join(re.sub(r"//.*$", "", line) for line in source.splitlines())


def _send_arguments(code):
    """The text between the parentheses of every `.send(` call (balanced); `None` when unbalanced."""
    args = []
    for m in re.finditer(r"\.send\(", code):
        depth, i = 1, m.end()
        while i < len(code) and depth:
            depth += {"(": 1, ")": -1}.get(code[i], 0)
            i += 1
        args.append(code[m.end():i - 1] if depth == 0 else None)
    return args


def send_violations(source):
    """Every `.send(` in the chat store is an attach or a detach that names the host."""
    out = []
    for arg in _send_arguments(_strip_line_comments(source)):
        if arg is None:
            out.append("a `.send(` call is not balanced")
            continue
        text = arg.strip()
        if not text.startswith(ALLOWED_SENDS):
            out.append(".send(%s...) is not ClientSessionAttach or ClientSessionDetach" % text[:40])
        elif not re.search(r"\bhost:", text):
            out.append(".send(%s...) does not pass host:" % text[:40])
    return out


def forbidden_name_violations(source):
    """A verb that sends into, controls, interrupts, answers or approves, named anywhere (comments too)."""
    return ["names %r" % m.group(0) for m in FORBIDDEN_NAMES.finditer(source)]


def other_file_violations(source):
    """No `.send(` other than an attach or detach, and no use of the content cache's `record`."""
    out = []
    code = _strip_line_comments(source)
    for arg in _send_arguments(code):
        if arg is None or not arg.strip().startswith(ALLOWED_SENDS):
            out.append("a `.send(` that is not an attach or detach")
    if re.search(r"ContentCache\s*\.\s*record|ContentCache\([^)]*\)\s*\.\s*record", code):
        out.append("refers to ContentCache.record")
    return out


def swift_allowed_types(source):
    m = SWIFT_ALLOWED_RE.search(_strip_line_comments(source))
    if not m:
        return None
    return set(re.findall(r'"([a-z0-9_]+)"', m.group(1)))


def allow_list_violations(source):
    allowed = swift_allowed_types(source)
    if allowed is None:
        return ["OutboundPolicy.allowedTypes was not found in WebSocketClient.swift"]
    return ["allowedTypes lists %r" % t for t in FORBIDDEN_WIRE_TYPES if t in allowed]


# --------------------------------------------------------------------------
# Real-tree tests
# --------------------------------------------------------------------------

class RealTreeTests(unittest.TestCase):
    def test_the_chat_store_sends_only_attach_and_detach_naming_the_host(self):
        source = _read(CHAT_STORE)
        self.assertEqual(len(_send_arguments(_strip_line_comments(source))), 2,
                         "the scan must find the attach and the detach, not pass over nothing")
        self.assertEqual(send_violations(source), [])

    def test_the_chat_store_names_no_sending_controlling_or_answering_verb(self):
        source = _read(CHAT_STORE)
        self.assertGreater(len(source), 1000, "the scan must not pass over an empty file")
        self.assertEqual(forbidden_name_violations(source), [])

    def test_the_chat_store_and_cache_send_nothing_else_and_never_use_the_content_cache(self):
        for path in (CHAT_STORE, CHAT_CACHE):
            source = _read(path)
            self.assertGreater(len(source), 1000, "%s: the scan must not pass over an empty file" % path)
            self.assertEqual(other_file_violations(source), [], path)

    def test_the_transport_allow_list_names_no_state_changing_verb(self):
        source = _read(WS_CLIENT)
        allowed = swift_allowed_types(source)
        self.assertIsNotNone(allowed)
        self.assertGreater(len(allowed), 5, "the allow-list must have been found")
        self.assertEqual(allow_list_violations(source), [])
        for verb in ("session_attach", "session_detach"):
            self.assertIn(verb, allowed, "the chat needs %s" % verb)


# --------------------------------------------------------------------------
# Bites tests
# --------------------------------------------------------------------------

GOOD_STORE = """
final class S {
    func a() { client.send(ClientSessionAttach(tag: tag, host: host)) }
    func d() { client.send(ClientSessionDetach(tag: tag, host: host)) }
}
"""


class SendBitesTests(unittest.TestCase):
    def test_accepts_an_attach_and_a_detach_that_name_the_host(self):
        self.assertEqual(send_violations(GOOD_STORE), [])
        multi = "client.send(\n    ClientSessionAttach(\n        tag: tag,\n        host: host))"
        self.assertEqual(send_violations(multi), [])

    def test_bites_on_an_attach_without_a_host(self):
        self.assertEqual(len(send_violations("client.send(ClientSessionAttach(tag: tag))")), 1)
        self.assertEqual(len(send_violations("client.send(ClientSessionDetach(tag: tag))")), 1)

    def test_bites_on_any_other_message(self):
        for bad in ("client.send(ClientSessionSend(tag: tag, text: t, host: host))",
                    "client.send(msg)",
                    "self.client.send(ClientPing())"):
            self.assertEqual(len(send_violations(GOOD_STORE + "\n" + bad)), 1, bad)

    def test_a_commented_out_send_is_not_a_call(self):
        self.assertEqual(send_violations(GOOD_STORE + "\n// client.send(ClientSessionSend())"), [])

    def test_an_unbalanced_send_is_reported(self):
        self.assertEqual(len(send_violations("client.send(ClientSessionAttach(tag: tag, host: host)")), 1)


class ForbiddenNameBitesTests(unittest.TestCase):
    NAMES = ("ClientSessionSend", "ClientSessionControl", "ClientSessionInterrupt",
             "ClientSessionAnswerPermission", "ClientDecisionAnswer", "ClientPerriAction",
             "ClientMotherAction", "ClientMotherResume", "ClientApproval", "ClientApprovalAnswer",
             "session_send", "session_interrupt", "session_control", "decision_answer")

    def test_accepts_a_store_that_names_only_attach_and_detach(self):
        self.assertEqual(forbidden_name_violations(GOOD_STORE), [])

    def test_bites_on_each_forbidden_name_in_code(self):
        for name in self.NAMES:
            self.assertEqual(len(forbidden_name_violations(GOOD_STORE + "\nlet x = %s()\n" % name)), 1, name)

    def test_bites_on_a_forbidden_name_in_a_comment_too(self):
        for name in self.NAMES:
            self.assertEqual(len(forbidden_name_violations(GOOD_STORE + "\n// never %s\n" % name)), 1, name)

    def test_bites_on_a_wire_string(self):
        self.assertEqual(len(forbidden_name_violations(GOOD_STORE + '\nlet t = "session_send"\n')), 1)


class OtherFileBitesTests(unittest.TestCase):
    def test_accepts_a_cache_that_sends_nothing(self):
        self.assertEqual(other_file_violations("final class C { func f() { entries = [:] } }"), [])
        self.assertEqual(other_file_violations(GOOD_STORE), [])

    def test_bites_on_a_send_in_the_cache(self):
        self.assertEqual(len(other_file_violations("client.send(ClientPing())")), 1)
        self.assertEqual(len(other_file_violations(GOOD_STORE + "\nclient.send(msg)")), 1)

    def test_bites_on_a_reference_to_the_content_cache_record(self):
        self.assertEqual(len(other_file_violations("ContentCache.record(host: nil, raw: d)")), 1)
        self.assertEqual(len(other_file_violations("ContentCache(url: u).record(host: nil, raw: d)")), 1)

    def test_a_comment_naming_the_content_cache_is_not_a_reference(self):
        self.assertEqual(other_file_violations("// kept apart from ContentCache.record\nlet a = 1"), [])


class AllowListBitesTests(unittest.TestCase):
    def swift(self, *types):
        body = ",\n".join('"%s"' % t for t in ("hello", "session_attach", "session_detach") + types)
        return "static let allowedTypes: Set<String> = [\n%s\n]" % body

    def test_accepts_a_list_with_only_reads(self):
        self.assertEqual(allow_list_violations(self.swift()), [])

    def test_bites_on_each_forbidden_verb(self):
        for verb in FORBIDDEN_WIRE_TYPES:
            self.assertEqual(len(allow_list_violations(self.swift(verb))), 1, verb)

    def test_a_commented_out_verb_does_not_count(self):
        src = 'static let allowedTypes: Set<String> = [\n"hello",\n// "session_send",\n]'
        self.assertEqual(allow_list_violations(src), [])

    def test_a_missing_list_is_an_error_not_a_pass(self):
        self.assertTrue(allow_list_violations("// gone"))


# --------------------------------------------------------------------------
# Slice 3: the iOS view
# --------------------------------------------------------------------------

VIEWS_DIR = os.path.join(REPO_ROOT, "iOS", "Nostromo", "Views")
CHAT_VIEW = os.path.join(VIEWS_DIR, "HostedChatView.swift")
TRANSCRIPT_BLOCKS = os.path.join(VIEWS_DIR, "TranscriptBlocks.swift")
TRANSCRIPT_VIEW = os.path.join(VIEWS_DIR, "TranscriptView.swift")
FOCUS_LIST = os.path.join(VIEWS_DIR, "FocusListView.swift")

CHAT_VIEW_FORBIDDEN = re.compile(
    r"\bTextField\b|\bTextEditor\b|\.onSubmit\b|\bClientSession\w*|\bstore\.client\b|\bcanMutate\b"
    r'|Button\(\s*"Stop"|Button\(\s*"Send"|\.send\('
    # the primary's own transcript or pane machinery: a tag collides across Macs (see FocusListView)
    r"|\bTranscriptView\b|\bDynamicFocusView\b|transcriptStore\(|selectPane\(")


def _call_text(code, start):
    """The balanced `( ... )` text of the call whose `(` is at `start` ('' when unbalanced)."""
    depth = 0
    for i in range(start, len(code)):
        if code[i] == "(":
            depth += 1
        elif code[i] == ")":
            depth -= 1
            if depth == 0:
                return code[start:i + 1]
    return ""


def _brace_end(code, open_index):
    depth = 0
    for i in range(open_index, len(code)):
        if code[i] == "{":
            depth += 1
        elif code[i] == "}":
            depth -= 1
            if depth == 0:
                return i + 1
    return -1


def chat_view_violations(source):
    code = _strip_line_comments(source)
    out = ["names %r" % m.group(0) for m in CHAT_VIEW_FORBIDDEN.finditer(code)]
    cards = list(re.finditer(r"\bTurnCard\(", code))
    if not cards:
        out.append("renders no TurnCard: the scan is stale")
    for m in cards:
        if not re.search(r"canAnswer:\s*false\b", _call_text(code, m.end() - 1)):
            out.append("a TurnCard without canAnswer: false")
    return out


def question_prompt_violations(source):
    """Every shared `AskQuestionPrompt(` call passes `canAnswer: canAnswer`, so the hosted view's
    `false` (and `TurnCard`'s own plumbing) cannot be bypassed by a literal `true`."""
    code = _strip_line_comments(source)
    calls = list(re.finditer(r"\bAskQuestionPrompt\(", code))
    if not calls:
        return ["no AskQuestionPrompt call: the scan is stale"]
    return ["an AskQuestionPrompt call without `canAnswer: canAnswer`" for m in calls
            if not re.search(r"canAnswer:\s*canAnswer\b", _call_text(code, m.end() - 1))]


def transcript_view_violations(source):
    return ["passes expandableTools"] if "expandableTools" in _strip_line_comments(source) else []


def focus_list_chat_violations(source):
    code = _strip_line_comments(source)
    out = []
    checks = list(re.finditer(r"egress\s*==\s*\.personal", code))
    if len(checks) != 1:
        out.append("expected exactly one `egress == .personal` check, found %d" % len(checks))
    else:
        guard = re.search(r"\bif\s+section\.host\.isPrimary\s*\{", code)
        end = _brace_end(code, guard.end() - 1) if guard else -1
        if end < 0 or checks[0].start() < end:
            out.append("the personal-egress check is not in the satellite branch")
    if not re.search(r"\.sheet\(item:[^)]*\)\s*\{[^}]*HostedFocusSheet\(", code):
        out.append("HostedFocusSheet is no longer presented")
    if "HostedChatView(" not in code:
        out.append("the chat is never presented")
    return out


class ChatViewPolicyTests(unittest.TestCase):
    def test_the_real_files_pass(self):
        self.assertEqual(chat_view_violations(_read(CHAT_VIEW)), [])
        self.assertEqual(transcript_view_violations(_read(TRANSCRIPT_VIEW)), [])
        self.assertEqual(question_prompt_violations(_read(TRANSCRIPT_BLOCKS)), [])
        self.assertEqual(focus_list_chat_violations(_read(FOCUS_LIST)), [])

    def test_chat_view_bites_on_each_forbidden_name(self):
        real = _read(CHAT_VIEW)
        for bad in ('TextField("m", text: $t)', "TextEditor(text: $t)", "x.onSubmit { }", "ClientSessionSend(tag: t)",
                    "_ = store.client", "if chat.canMutate { }", 'Button("Stop") { }', 'Button("Send") { }',
                    "client.send(m)"):
            self.assertTrue(chat_view_violations(real + "\n" + bad), bad)

    def test_chat_view_bites_on_the_primarys_transcript_and_pane_machinery(self):
        # Mutation: HostedChatView renders the primary's TranscriptView / calls store.transcriptStore(for:).
        real = _read(CHAT_VIEW)
        for bad in ("TranscriptView(tag: tag)", "_ = store.transcriptStore(for: tag)",
                    "DynamicFocusView(tag: tag)", "store.selectPane(id)"):
            self.assertTrue(chat_view_violations(real + "\n" + bad), bad)

    def test_question_prompt_bites_on_a_literal_can_answer(self):
        # Mutation: the shared AskQuestionPrompt call changed to `canAnswer: true`.
        real = _read(TRANSCRIPT_BLOCKS)
        mutated = real.replace("canAnswer: canAnswer\n            )", "canAnswer: true\n            )")
        self.assertNotEqual(mutated, real)
        self.assertTrue(question_prompt_violations(mutated))
        self.assertTrue(question_prompt_violations("// AskQuestionPrompt(canAnswer: canAnswer)"))

    def test_chat_view_bites_on_a_turn_card_that_can_answer(self):
        real = _read(CHAT_VIEW)
        self.assertNotEqual(real.replace("canAnswer: false", "canAnswer: true"), real)
        self.assertTrue(chat_view_violations(real.replace("canAnswer: false", "canAnswer: true")))
        self.assertTrue(chat_view_violations(real.replace("canAnswer: false, ", "")))

    def test_chat_view_ignores_a_comment_naming_a_composer(self):
        self.assertEqual(chat_view_violations(_read(CHAT_VIEW) + "\n// no TextField here\n"), [])

    def test_transcript_view_bites_on_expandable_tools(self):
        real = _read(TRANSCRIPT_VIEW)
        edited = real.replace("onAnswer: { store.send($0) })", 'onAnswer: { store.send($0) }, expandableTools: "h")')
        self.assertNotEqual(edited, real)
        self.assertTrue(transcript_view_violations(edited))

    def test_focus_list_bites_when_the_chat_check_is_wrong(self):
        real = _read(FOCUS_LIST)
        # a second egress check, an egress check outside the satellite branch, none at all
        self.assertTrue(focus_list_chat_violations(real + "\nlet z = host.egress == .personal\n"))
        outside = "let z = e.egress == .personal\n" + real.replace("egress == .personal", "x")
        self.assertTrue(focus_list_chat_violations(outside))
        self.assertTrue(focus_list_chat_violations(real.replace("egress == .personal", "true")))

    def test_focus_list_bites_when_the_sheet_is_dropped(self):
        real = _read(FOCUS_LIST)
        dropped = real.replace("HostedFocusSheet(selection: selection)", "EmptyView()", 1)
        self.assertNotEqual(dropped, real)
        self.assertTrue(focus_list_chat_violations(dropped))


class SuiteNeverSkipsTests(unittest.TestCase):
    """Source-level guard (via ast, so this docstring may name what it forbids) that this
    module defines no skip decorator and makes no skipTest call."""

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
