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

Act tier slice 4 adds two scans over every Swift file in `Shared/NostromoKit/Sources` and the iOS app
targets (`iOS/Nostromo`, `iOS/NostromoNotificationService`; not Tests, not macOS):

8. act_wire_violations: `ClientDeviceAct*` and `device_act_*` (raw text, comments included) appear
   only in `Act/DeviceActClient.swift`, plus the narrowly allow-listed files that define or list the
   wire names rather than send them (`ACT_WIRE_ALLOWLIST`). A new home fails.
9. mutating_name_violations: no file names an approval answer, a session permission answer, a
   decision answer, a Perri action, a Mother action or resume, an authored-PR merge, a session send
   or a session interrupt, except the files that name one today (`MUTATING_NAME_ALLOWLIST`: the
   legacy TCP client and its shared wire types). Only a NEW file naming one fails; a stale allowlist
   entry fails too, so the list can only shrink.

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

COMPOSER_VIEW = os.path.join(VIEWS_DIR, "HostedChatComposer.swift")
OUTGOING_ROW = os.path.join(VIEWS_DIR, "OutgoingMessageRow.swift")
IMAGE_TRAY = os.path.join(VIEWS_DIR, "ComposerImageTray.swift")
ATTACH_BUTTON = os.path.join(VIEWS_DIR, "ComposerAttachButton.swift")
STALL_CARD = os.path.join(VIEWS_DIR, "ApprovalStallCard.swift")
APPROVAL_CARD = os.path.join(VIEWS_DIR, "ApprovalCardView.swift")
APPROVAL_READER = os.path.join(VIEWS_DIR, "ApprovalReaderView.swift")
UNLOCKED_BAR = os.path.join(VIEWS_DIR, "SendingUnlockedBar.swift")
GRANT_SHEET = os.path.join(VIEWS_DIR, "ActGrantSheet.swift")
OFFER_BANNER = os.path.join(VIEWS_DIR, "ScreenshotOfferBanner.swift")
OFFER_SHEET = os.path.join(VIEWS_DIR, "SendScreenSheet.swift")
ASK_QUESTION = os.path.join(VIEWS_DIR, "AskQuestionPrompt.swift")

# Phase 2 (Act tier, slice 6) deliberately revises the phase-1 view rules. What stays forbidden in the
# chat view and the new Act views: the wire (`ClientSession*`, `ClientDeviceAct*`, `device_act_*`),
# the primary's own machinery, any approval / decision / permission verb, and a send that does not go
# through `HostedChatActions`. What is now allowed: a text input, but ONLY in HostedChatComposer.swift
# (INPUT_NAMES); a Stop button in the chat view, only mid-turn; a Send in the composer.
CHAT_VIEW_FORBIDDEN = re.compile(
    r"\bClientSession\w*|\bClientDeviceAct\w*|\bdevice_act_\w+|\bstore\.client\b|\bcanMutate\b"
    r"|\bsession_(?:send|interrupt|control|answer_permission)\b"
    r'|Button\(\s*"Send"|\.send\('
    # approval, decision and permission verbs: the phone never answers a tool-permission prompt
    r"|\b(?:approve(?!dOnHost)|deny|decide|resolveStall|answerPermission)\w*\s*\("
    # the primary's own transcript or pane machinery: a tag collides across Macs (see FocusListView)
    r"|\bTranscriptView\b|\bDynamicFocusView\b|transcriptStore\(|selectPane\(")
# What the composer alone may name beyond that: the send and the field.
COMPOSER_ALLOWED = re.compile(r'Button\(\s*"Send"|\.send\(')
INPUT_NAMES = re.compile(r"\bTextField\b|\bTextEditor\b|\.onSubmit\b|\bSecureField\b")
# A tool-permission card has no control of any kind.
CONTROL_NAMES = re.compile(r"\bButton\b|\bonTapGesture\b|\bToggle\b|\bMenu\b|\bLink\b|\bNavigationLink\b"
                           r"|\.onLongPressGesture\b|\.gesture\(|\bStepper\b|\bPicker\b|\bSlider\b"
                           r"|\bShareLink\b|\bEditButton\b|\bDisclosureGroup\b|\.contextMenu\b"
                           r"|\.accessibilityAction\b|\.accessibilityAdjustableAction\b|\.swipeActions\b"
                           r"|\.keyboardShortcut\b|\.onKeyPress\b|\.simultaneousGesture\b|\.highPriorityGesture\b"
                           r"|\.onTapGesture\b|\.onCommand\b|\.onExitCommand\b|\.confirmationDialog\b|\.alert\b"
                           r"|\.sheet\b|\.popover\b|\.onSubmit\b|\.draggable\b|\.onDrop\b|\.dropDestination\b")
# Every use of a `HostedChatActions` member (a call, a read or a `$actions.` binding): the structure
# of what a view does with it (what disables a button, what gates a control) is test_ios_act_view_rules.
ACTIONS_MEMBER = re.compile(r"\bactions\.(\w+)")
# The `HostedChatActions` members each view may use, by file name. A question card (in
# TranscriptBlocks / AskQuestionPrompt) is handed closures and uses none; the chat view wires them
# to `answer` / `answerInFlight` and Stop to `stop`.
ACTIONS_ALLOWED = {
    "HostedChatView.swift": {"stop", "answer", "answerInFlight", "canSend", "stopProgress", "answerProgress",
                             "messages", "isUnlocking", "primaryServesAct", "keepsCard", "approvalFeedbackSnapshot"},
    "HostedChatComposer.swift": {"send", "draft", "sendInFlight", "isUnlocking", "imageTray", "trayProblem",
                                "sourceHostLine", "outgoingText"},
    # The picture tray (Remove is the only control) and the attach button (picture in, never a send).
    "ComposerImageTray.swift": {"imageTray", "removeImage", "trayProblem", "sourceHostLine"},
    "ComposerAttachButton.swift": {"attachAvailability", "sendInFlight", "imageLimits", "imageTray", "attach"},
    "OutgoingMessageRow.swift": {"retry", "discard", "statusText", "canRetry", "host"},
    "TranscriptBlocks.swift": set(),
    "AskQuestionPrompt.swift": set(),
    "ApprovalStallCard.swift": set(),
    # The card answers through the one `answerApproval` (Allow once or Deny, nothing else) and reads
    # where the answer stands; the paged reader has no answer at all.
    "ApprovalCardView.swift": {"answerApproval", "approvalProgress", "approvalStatusText", "primaryNowMs",
                               "canSend"},
    "ApprovalReaderView.swift": set(),
    "SendingUnlockedBar.swift": set(),
    "ActGrantSheet.swift": set(),
    # The screenshot offer's banner and sheet are handed closures and use no `HostedChatActions` at all:
    # the picture reaches a chat's tray only through the app root's hand-off (NostromoApp.swift, which
    # test_ios_act_view_rules.py pins), never from these views.
    "ScreenshotOfferBanner.swift": set(),
    "SendScreenSheet.swift": set(),
}
QUESTION_FILE_FORBIDDEN = re.compile(r"\bHostedChatActions\b|\bactions\b|\.(?:send|stop|retry|discard|confirm|withdraw)\(")
ACT_VIEW_FILES = {
    "HostedChatView.swift": CHAT_VIEW, "TranscriptBlocks.swift": TRANSCRIPT_BLOCKS,
    "AskQuestionPrompt.swift": ASK_QUESTION, "HostedChatComposer.swift": COMPOSER_VIEW,
    "OutgoingMessageRow.swift": OUTGOING_ROW, "ApprovalStallCard.swift": STALL_CARD,
    "ComposerImageTray.swift": IMAGE_TRAY, "ComposerAttachButton.swift": ATTACH_BUTTON,
    "ApprovalCardView.swift": APPROVAL_CARD, "ApprovalReaderView.swift": APPROVAL_READER,
    "SendingUnlockedBar.swift": UNLOCKED_BAR, "ActGrantSheet.swift": GRANT_SHEET,
    "ScreenshotOfferBanner.swift": OFFER_BANNER, "SendScreenSheet.swift": OFFER_SHEET,
}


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


def act_view_violations(name, source):
    """The Act-tier rules for one view file, by its file name (see ACTIONS_ALLOWED)."""
    code = _strip_line_comments(source)
    out = []
    forbidden = CHAT_VIEW_FORBIDDEN.finditer(code)
    out += ["%s names %r" % (name, m.group(0)) for m in forbidden
            if not (name == "HostedChatComposer.swift" and COMPOSER_ALLOWED.search(m.group(0)))]
    if name != "HostedChatComposer.swift":
        out += ["%s names the text input %r" % (name, m.group(0)) for m in INPUT_NAMES.finditer(code)]
    if name == "ApprovalStallCard.swift":
        out += ["the stall card has a control: %r" % m.group(0) for m in CONTROL_NAMES.finditer(code)]
    if name in ("TranscriptBlocks.swift", "AskQuestionPrompt.swift"):
        out += ["%s: a question card names %r (it may only call the `answer` closure it is handed)"
                % (name, m.group(0)) for m in QUESTION_FILE_FORBIDDEN.finditer(code)]
    allowed = ACTIONS_ALLOWED[name]
    out += ["%s uses actions.%s" % (name, m.group(1)) for m in ACTIONS_MEMBER.finditer(code)
            if m.group(1) not in allowed]
    # (Stop's gating, Send's disabled state and the like are test_ios_act_view_rules.py.)
    return out


def chat_view_violations(source):
    code = _strip_line_comments(source)
    out = act_view_violations("HostedChatView.swift", source)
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
    """The primary's transcript draws tool calls as `BlockView` always has: a summary and a Result chip,
    never an expandable row (the daemon applies no `chat_safe` on that path, so full input and output
    must never be drawn). It may pass `foldedItems` only as the layout's PLAIN items (blocks and a
    title-and-state agent row), never `items` (expandable rows), and never build a `HostedToolRow`."""
    code = _strip_line_comments(source)
    out = []
    if "expandableTools" in code:
        out.append("passes expandableTools")
    if "HostedToolRow" in code or "hostedItems" in code:
        out.append("draws an expandable hosted row")
    for m in re.finditer(r"foldedItems:\s*([^\s,)]+)", code):
        if m.group(1) != "laidOut.plainItems":
            out.append("passes foldedItems that are not the layout's plain items: " + m.group(1))
    return out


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
        for name, path in ACT_VIEW_FILES.items():
            self.assertEqual(act_view_violations(name, _read(path)), [], name)
        self.assertEqual(transcript_view_violations(_read(TRANSCRIPT_VIEW)), [])
        self.assertEqual(question_prompt_violations(_read(TRANSCRIPT_BLOCKS)), [])
        self.assertEqual(focus_list_chat_violations(_read(FOCUS_LIST)), [])

    def test_chat_view_bites_on_each_forbidden_name(self):
        real = _read(CHAT_VIEW)
        for bad in ('TextField("m", text: $t)', "TextEditor(text: $t)", "x.onSubmit { }", "ClientSessionSend(tag: t)",
                    "_ = store.client", "if chat.canMutate { }", 'Button("Send") { }',
                    "client.send(m)", "x = ClientDeviceActSend(host: h)", 'let t = "device_act_stop"',
                    "store.approve(stall)", "store.denyStall(s)", "actions.send(text: t)", "actions.retry(id: i)"):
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
        mutated = real.replace("canAnswer: canAnswer\n                )", "canAnswer: true\n                )")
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
        edited = real.replace("onAnswer: { store.send($0) }", 'onAnswer: { store.send($0) }, expandableTools: "h"')
        self.assertNotEqual(edited, real)
        self.assertTrue(transcript_view_violations(edited))

    def test_transcript_view_bites_on_expandable_rows_under_the_fold_name(self):
        # The first version of the fold fixup passed the expandable items as `foldedItems`.
        real = _read(TRANSCRIPT_VIEW)
        self.assertEqual(transcript_view_violations(real), [])
        edited = real.replace("foldedItems: laidOut.plainItems", "foldedItems: laidOut.items")
        self.assertNotEqual(edited, real)
        self.assertTrue(transcript_view_violations(edited))
        self.assertTrue(transcript_view_violations(real + "\nHostedToolRow(row: r, host: h)"))
        self.assertTrue(transcript_view_violations(real + "\nTurnCard(turn: t, hostedItems: x)"))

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


class ActViewPolicyTests(unittest.TestCase):
    """Act tier slice 6: what the iPhone and iPad views may now do, each rule with a bites-on case."""

    def real(self, name):
        return _read(ACT_VIEW_FILES[name])

    def test_every_act_view_exists_and_has_a_rule(self):
        self.assertEqual(set(ACT_VIEW_FILES), set(ACTIONS_ALLOWED))
        for name, path in ACT_VIEW_FILES.items():
            self.assertTrue(os.path.exists(path), name)
        self.assertIn("TextField", self.real("HostedChatComposer.swift"), "the composer scan is stale")

    def test_text_input_is_allowed_only_in_the_composer(self):
        self.assertEqual(act_view_violations("HostedChatComposer.swift", self.real("HostedChatComposer.swift")), [])
        for name in ACT_VIEW_FILES:
            if name == "HostedChatComposer.swift":
                continue
            for bad in ('TextField("m", text: $t)', "TextEditor(text: $t)", "x.onSubmit { }", 'SecureField("p", text: $t)'):
                self.assertTrue(act_view_violations(name, self.real(name) + "\n" + bad), (name, bad))

    def test_send_is_the_composers_alone_and_it_calls_nothing_else(self):
        composer = self.real("HostedChatComposer.swift")
        self.assertIn("actions.send(", composer)
        for bad in ("actions.retry(id: i)", "actions.stop(turnId: nil)", "actions.answer(question: q, option: o)",
                    "actions.discard(id: i)", "store.approve(s)", "ClientDeviceActSend(host: h)",
                    "let x = ClientSessionSend(tag: t)", 'let t = "session_send"'):
            self.assertTrue(act_view_violations("HostedChatComposer.swift", composer + "\n" + bad), bad)
        # the other views may not send
        for name in ACT_VIEW_FILES:
            if name != "HostedChatComposer.swift":
                self.assertTrue(act_view_violations(name, self.real(name) + "\nactions.send(text: t)"), name)

    def test_the_stall_card_has_no_control_of_any_kind(self):
        card = self.real("ApprovalStallCard.swift")
        self.assertEqual(act_view_violations("ApprovalStallCard.swift", card), [])
        for bad in ('Button("Approve") { }', "x.onTapGesture { }", "Toggle(isOn: $b) { }", "Menu { } label: { }",
                    'Link("a", destination: u)', "NavigationLink(value: v) { }", "x.onLongPressGesture { }",
                    "x.gesture(g)", "Picker(selection: $s) { }"):
            self.assertTrue(act_view_violations("ApprovalStallCard.swift", card + "\n" + bad), bad)
        # a comment that names a control is not one
        self.assertEqual(act_view_violations("ApprovalStallCard.swift", card + "\n// no Button here\n"), [])

    def test_the_stall_card_reads_its_words_from_the_kit_and_names_tool_target_and_host(self):
        card = self.real("ApprovalStallCard.swift")
        for name in ("stallBody(tool:", "approvedOnHost", "deniedOnHost"):
            self.assertIn(name, card)

    def test_a_question_card_may_only_call_the_answer_closure_it_is_given(self):
        for name in ("TranscriptBlocks.swift", "AskQuestionPrompt.swift"):
            real = self.real(name)
            self.assertEqual(act_view_violations(name, real), [], name)
            for bad in ("actions.answer(question: q, option: o)", "actions.send(text: t)", "actions.stop(turnId: nil)",
                        "let a: HostedChatActions", "chat.send(text)", "x.retry(id: i)", "x.withdraw()",
                        "store.deviceActStore.confirm(offer: o)", "store.approve(s)"):
                self.assertTrue(act_view_violations(name, real + "\n" + bad), (name, bad))

    def test_the_chat_view_calls_only_stop_and_answer(self):
        real = self.real("HostedChatView.swift")
        self.assertIn("actions.stop(", real)
        self.assertIn("actions.answer(", real)
        for bad in ("actions.retry(id: i)", "actions.discard(id: i)", "actions.send(text: t)", "actions.wipe()"):
            self.assertTrue(chat_view_violations(real + "\n" + bad), bad)

    def test_stop_is_named_only_by_the_chat_view(self):
        # (its gating is pinned in test_ios_act_view_rules.py, StopBitesTests)
        for name in ("HostedChatComposer.swift", "OutgoingMessageRow.swift", "ApprovalStallCard.swift",
                     "SendingUnlockedBar.swift", "ActGrantSheet.swift"):
            self.assertTrue(act_view_violations(name, self.real(name) + "\nactions.stop(turnId: nil)"), name)

    def test_the_outgoing_row_calls_only_retry_discard_and_the_kits_status_text(self):
        row = self.real("OutgoingMessageRow.swift")
        for ok in ("actions.retry(id: i)", "actions.discard(id: i)", "actions.statusText(for: m)", "actions.canRetry(m)"):
            self.assertEqual(act_view_violations("OutgoingMessageRow.swift", row + "\n" + ok), [], ok)
        for bad in ("actions.send(text: t)", "actions.answer(question: q, option: o)", "actions.stop(turnId: nil)"):
            self.assertTrue(act_view_violations("OutgoingMessageRow.swift", row + "\n" + bad), bad)

    def test_no_act_view_names_the_wire_or_a_verb_the_phone_does_not_have(self):
        for name in ACT_VIEW_FILES:
            real = self.real(name)
            for bad in ("ClientDeviceActAnswer(host: h)", 'let t = "device_act_answer"', "store.approve(stall)",
                        "x.denyStall(s)", "x.decide(d)", "x.answerPermission(p)", "ClientSessionInterrupt(tag: t)",
                        "ClientSessionAnswerPermission(tag: t)"):
                self.assertTrue(act_view_violations(name, real + "\n" + bad), (name, bad))

    def test_the_chat_view_may_reference_the_new_views_and_none_may_embed_the_primarys_transcript(self):
        real = self.real("HostedChatView.swift")
        for view in ("HostedChatComposer(", "OutgoingMessageRow(", "ApprovalStallCard("):
            self.assertIn(view, real)
        for name in ACT_VIEW_FILES:
            self.assertTrue(act_view_violations(name, self.real(name) + "\nTranscriptView(tag: t)"), name)

    def test_the_marker_and_the_grant_sheet_are_wired_to_the_kit(self):
        bar = self.real("SendingUnlockedBar.swift")
        self.assertIn("isUnlocked", bar)
        self.assertIn("HostedChatCopy.sendingUnlocked", bar)
        self.assertIn("session.lock()", bar)
        sheet = self.real("ActGrantSheet.swift")
        self.assertIn("actStore.confirm(offer:", sheet)
        # the fingerprint is the Kit's (DeviceActStore.keyFingerprint), never loaded by a view
        self.assertIn("ActGrantSheetModel(", sheet)
        self.assertIn("actStore.keyFingerprint", sheet)

    def test_face_id_usage_description_is_in_the_info_plist(self):
        plist = _read(os.path.join(REPO_ROOT, "iOS", "Nostromo", "Info.plist"))
        self.assertRegex(plist, r"<key>NSFaceIDUsageDescription</key>\s*<string>[^<]+</string>")
        self.assertIn("Face ID unlocks sending to your Claude sessions until you leave the app.", plist)

    def test_only_background_and_protected_data_end_the_session_never_inactive(self):
        app = _read(os.path.join(REPO_ROOT, "iOS", "Nostromo", "AppSession.swift"))
        self.assertIn("store?.scenePhaseChanged(to: phase)", app)
        self.assertIn("protectedDataWillBecomeUnavailableNotification", app)
        self.assertIn("protectedDataWillBecomeUnavailable()", app)
        # nothing in the app target ends the session by hand on `.inactive`
        for path in _swift_files(os.path.join(REPO_ROOT, "iOS", "Nostromo")):
            code = _strip_line_comments(_read(path))
            self.assertFalse(re.search(r"\.inactive[^\n]*\block\(", code), path)

    def test_unpair_and_revoke_wipe_the_drafts_and_the_key_through_the_store(self):
        app = _read(os.path.join(REPO_ROOT, "iOS", "Nostromo", "AppSession.swift"))
        self.assertGreaterEqual(len(re.findall(r"store\?\.wipeAll\(\)", app)), 2)
        self.assertEqual(len(re.findall(r"actDrafts\.wipe\(\)", app)), 3)  # revoke, un-pair, cold launch


# --------------------------------------------------------------------------
# Act tier slice 4: where the Act wire names and the mutating verbs may be named
# --------------------------------------------------------------------------

KIT_SOURCES = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources")
IOS_APP_DIRS = (os.path.join(REPO_ROOT, "iOS", "Nostromo"),
                os.path.join(REPO_ROOT, "iOS", "NostromoNotificationService"))
KIT = "Shared/NostromoKit/Sources/NostromoKit/"

ACT_CLIENT_NAME = re.compile(r"ClientDeviceAct\w*")
ACT_WIRE_NAME = re.compile(r"device_act_\w+")
ACT_CLIENT_HOME = KIT + "Act/DeviceActClient.swift"

# The ONLY homes of `ClientDeviceAct*` and `device_act_*` (comments included). Each entry is the set
# of name kinds that file may carry: "client" = ClientDeviceAct\w*, "wire" = device_act_\w+.
#   - Act/DeviceActClient.swift: the one place that builds and sends the signed Act frames.
#   - Wire/ClientMsg.swift: DEFINES the ClientDeviceAct* types (and ActProofWire); it sends nothing.
#   - Transport/WebSocketClient.swift: `OutboundPolicy.actDeviceTypes` LISTS the type strings the
#     transport lets through. The ClientDeviceAct* types are not named there.
#   - Wire/ActWire.swift: DECODES the server's inbound frames (device_act_offer / _state / _result).
# Everything else (the stores, HostedChatStore, HostedChatActions, the views) reaches Act only
# through DeviceActClient and so names neither.
ACT_WIRE_ALLOWLIST = {
    ACT_CLIENT_HOME: frozenset({"client", "wire"}),
    KIT + "Wire/ClientMsg.swift": frozenset({"client", "wire"}),
    KIT + "Transport/WebSocketClient.swift": frozenset({"wire"}),
    KIT + "Wire/ActWire.swift": frozenset({"wire"}),
}


def _swift_files(root):
    out = []
    for dirpath, _dirs, names in os.walk(root):
        out.extend(os.path.join(dirpath, n) for n in names if n.endswith(".swift"))
    return sorted(out)


def kit_and_ios_sources():
    """(repo-relative path, source) for every Kit source file and iOS app source file."""
    roots = (KIT_SOURCES,) + IOS_APP_DIRS
    return [(os.path.relpath(p, REPO_ROOT).replace(os.sep, "/"), _read(p))
            for root in roots for p in _swift_files(root)]


def act_wire_violations(files):
    """An Act wire name (`ClientDeviceAct*` or `device_act_*`, comments included) in a file whose
    allowlist entry does not carry that kind. Files with no entry carry neither."""
    out = []
    for path, source in files:
        kinds = ACT_WIRE_ALLOWLIST.get(path, frozenset())
        if "client" not in kinds:
            out += ["%s names %r" % (path, m.group(0)) for m in ACT_CLIENT_NAME.finditer(source)]
        if "wire" not in kinds:
            out += ["%s names %r" % (path, m.group(0)) for m in ACT_WIRE_NAME.finditer(source)]
    return out


def stale_act_wire_entries(files, allowlist=None):
    """Allowlisted files that no longer exist or no longer name any kind they are allowed."""
    allowlist = ACT_WIRE_ALLOWLIST if allowlist is None else allowlist
    sources = dict(files)
    pattern = {"client": ACT_CLIENT_NAME, "wire": ACT_WIRE_NAME}
    out = []
    for path, kinds in sorted(allowlist.items()):
        if path not in sources:
            out.append("%s is allow-listed but not in the scanned tree" % path)
        elif not any(pattern[k].search(sources[path]) for k in kinds):
            out.append("%s is allow-listed for %s but names none" % (path, sorted(kinds)))
    return out


# The verbs that change state on a Mac. The Act tier reaches state only through the five signed
# `device_act_*` verbs, so none of these may be named by NEW code (comments are not scanned; a
# comment that says "unlike session_send" is not a sender). Each group lists the names and, below,
# the files that name one TODAY. The allowlist is exactly that set and may only shrink.
MUTATING_NAME_GROUPS = {
    "approval answer": re.compile(r"ApprovalAnswer|approval_answer"),
    "session permission answer": re.compile(r"SessionAnswerPermission|session_answer_permission"),
    "decision answer": re.compile(r"DecisionAnswer|decision_answer"),
    "perri action": re.compile(r"PerriAction|perri_action"),
    "mother action or resume": re.compile(r"[Mm]otherAction|[Mm]otherResume|mother_action|mother_resume"),
    "authored pr merge": re.compile(r"AuthoredPrMerge|authored_pr_merge"),
    "session send": re.compile(r"SessionSend|session_send"),
    "session interrupt": re.compile(r"SessionInterrupt|session_interrupt"),
}

MUTATING_NAME_ALLOWLIST = {
    # The Mac approvals wire, shared with the macOS app: `ClientApprovalAnswer`, the
    # `approval_answer_refused` frame and its refusal codes. The phone's transport does not send it.
    "approval answer": frozenset({
        KIT + "Approvals/ApprovalWire.swift",
        KIT + "Approvals/PersistedRulesText.swift",
    }),
    # Named nowhere today.
    "session permission answer": frozenset(),
    # Legacy TCP client: the wire type and the store's answer path.
    "decision answer": frozenset({
        KIT + "Wire/ClientMsg.swift",
        KIT + "Store/DaemonStore.swift",
    }),
    "perri action": frozenset({
        KIT + "Wire/ClientMsg.swift",
        KIT + "Store/DaemonStore.swift",
    }),
    # Legacy TCP client (wire types, `DaemonStore.motherAction`/`motherResume`) and the two iOS
    # Mother views that call them (the legacy transport only; hidden unless the device can mutate).
    "mother action or resume": frozenset({
        KIT + "Wire/ClientMsg.swift",
        KIT + "Store/DaemonStore.swift",
        "iOS/Nostromo/Views/MotherQueueView.swift",
        "iOS/Nostromo/Views/MotherJobDetailView.swift",
    }),
    # The authored-PR merge button, its wire (`ClientAuthoredPrMerge`, the result frame) and the
    # presentation of an attempt: shared with the macOS app, legacy TCP only.
    "authored pr merge": frozenset({
        KIT + "AuthoredPrs/AuthoredPrsMerge.swift",
        KIT + "AuthoredPrs/AuthoredPrsHandoffWire.swift",
        KIT + "AuthoredPrs/AuthoredPrsWire.swift",
        KIT + "AuthoredPrs/AuthoredPrsPresentation.swift",
    }),
    # Legacy TCP client: the wire type and the primary transcript's composer (`ClientSessionSend`).
    "session send": frozenset({
        KIT + "Wire/ClientMsg.swift",
        KIT + "Store/TranscriptStore.swift",
    }),
    # Legacy TCP client: the wire type only.
    "session interrupt": frozenset({
        KIT + "Wire/ClientMsg.swift",
    }),
}


def mutating_name_violations(files, allowlist=None):
    """A file naming one of the mutating verbs in code, where that group's allowlist does not list it."""
    allowlist = MUTATING_NAME_ALLOWLIST if allowlist is None else allowlist
    out = []
    for path, source in files:
        code = _strip_line_comments(source)
        for group, pattern in MUTATING_NAME_GROUPS.items():
            if path in allowlist.get(group, frozenset()):
                continue
            out += ["%s names %r (%s)" % (path, m.group(0), group) for m in pattern.finditer(code)]
    return out


def stale_mutating_name_entries(files, allowlist=None):
    """Allowlisted files that no longer exist or no longer name any name of their group."""
    allowlist = MUTATING_NAME_ALLOWLIST if allowlist is None else allowlist
    sources = {path: _strip_line_comments(source) for path, source in files}
    out = []
    for group, paths in sorted(allowlist.items()):
        for path in sorted(paths):
            if path not in sources:
                out.append("%s (%s) is allow-listed but not in the scanned tree" % (path, group))
            elif not MUTATING_NAME_GROUPS[group].search(sources[path]):
                out.append("%s (%s) is allow-listed but names none of the group" % (path, group))
    return out


class ActWireNamePolicyTests(unittest.TestCase):
    def test_the_scan_covers_the_kit_and_the_ios_app_and_finds_the_act_client(self):
        paths = [p for p, _ in kit_and_ios_sources()]
        self.assertGreater(len(paths), 50, "the scan must not pass over an empty tree")
        self.assertIn(ACT_CLIENT_HOME, paths)
        self.assertTrue(any(p.startswith("iOS/Nostromo/") for p in paths))
        self.assertFalse(any("Tests/" in p or "NostromoTests/" in p or p.startswith("macOS/") for p in paths))

    def test_act_wire_names_live_only_in_the_act_client_and_the_allowlisted_homes(self):
        self.assertEqual(act_wire_violations(kit_and_ios_sources()), [])

    def test_the_act_client_names_the_wire_types_it_sends(self):
        source = dict(kit_and_ios_sources())[ACT_CLIENT_HOME]
        self.assertTrue(ACT_CLIENT_NAME.search(source), "the scan is stale: the client no longer names its frames")

    def test_the_allowlist_has_no_stale_entries(self):
        self.assertEqual(stale_act_wire_entries(kit_and_ios_sources()), [])

    def test_the_allowlist_is_small_and_names_no_store_or_view(self):
        self.assertEqual(set(ACT_WIRE_ALLOWLIST), {
            ACT_CLIENT_HOME, KIT + "Wire/ClientMsg.swift",
            KIT + "Transport/WebSocketClient.swift", KIT + "Wire/ActWire.swift"})
        self.assertEqual(ACT_WIRE_ALLOWLIST[KIT + "Transport/WebSocketClient.swift"], frozenset({"wire"}))
        self.assertEqual(ACT_WIRE_ALLOWLIST[KIT + "Wire/ActWire.swift"], frozenset({"wire"}))

    def test_bites_on_a_new_device_act_string_in_any_other_file(self):
        for path in (KIT + "Store/HostedChatStore.swift", KIT + "Act/DeviceActStore.swift",
                     KIT + "Store/HostedChatActions.swift", "iOS/Nostromo/Views/HostedChatView.swift",
                     KIT + "Store/DaemonStore.swift"):
            bad = [(path, 'let t = "device_act_send"')]
            self.assertEqual(len(act_wire_violations(bad)), 1, path)

    def test_bites_on_a_new_client_device_act_type_in_any_other_file(self):
        for path in (KIT + "Store/HostedChatStore.swift", KIT + "Act/DeviceActStore.swift",
                     "iOS/Nostromo/Views/TranscriptView.swift"):
            bad = [(path, "client.send(ClientDeviceActSend(host: h, tag: t))")]
            self.assertEqual(len(act_wire_violations(bad)), 1, path)

    def test_bites_on_a_comment_too(self):
        bad = [(KIT + "Act/DeviceActStore.swift", "// 1. the Mac raises Act -> `device_act_offer`\nlet a = 1")]
        self.assertEqual(len(act_wire_violations(bad)), 1)
        bad = [(KIT + "Store/HostedChatStore.swift", "/// never ClientDeviceActSend here")]
        self.assertEqual(len(act_wire_violations(bad)), 1)

    def test_the_allowlisted_homes_are_not_reported_for_what_they_may_carry(self):
        both = 'struct ClientDeviceActSend { var type_ = "device_act_send" }'
        self.assertEqual(act_wire_violations([(ACT_CLIENT_HOME, both)]), [])
        self.assertEqual(act_wire_violations([(KIT + "Wire/ClientMsg.swift", both)]), [])
        self.assertEqual(act_wire_violations([(KIT + "Transport/WebSocketClient.swift", '"device_act_status",')]), [])
        self.assertEqual(act_wire_violations([(KIT + "Wire/ActWire.swift", 'case "device_act_offer":')]), [])

    def test_the_narrow_homes_are_reported_for_the_kind_they_may_not_carry(self):
        # The transport lists type strings; it must not build a ClientDeviceAct* value.
        bad = [(KIT + "Transport/WebSocketClient.swift", "send(ClientDeviceActStop(host: h))")]
        self.assertEqual(len(act_wire_violations(bad)), 1)
        bad = [(KIT + "Wire/ActWire.swift", "let m = ClientDeviceActConfirm(grantId: g)")]
        self.assertEqual(len(act_wire_violations(bad)), 1)

    def test_a_similar_name_is_not_an_act_wire_name(self):
        ok = [(KIT + "Store/HostedChatStore.swift", "let a = DeviceActClient(); let b = actDeviceTypes; let c = deviceAct")]
        self.assertEqual(act_wire_violations(ok), [])

    def test_stale_check_bites_on_a_missing_file_and_a_file_that_names_nothing(self):
        files = [(ACT_CLIENT_HOME, "final class DeviceActClient {}"),
                 (KIT + "Wire/ClientMsg.swift", "struct ClientDeviceActSend {}"),
                 (KIT + "Transport/WebSocketClient.swift", '"device_act_send"')]
        stale = stale_act_wire_entries(files)
        self.assertEqual(len(stale), 2, stale)  # DeviceActClient names nothing, ActWire.swift is gone
        self.assertEqual(stale_act_wire_entries(files, {KIT + "Wire/ClientMsg.swift": frozenset({"client"})}), [])


class MutatingNamePolicyTests(unittest.TestCase):
    SAMPLES = {
        "approval answer": ("ClientApprovalAnswer", "approval_answer", "ApprovalAnswerRefusedFrame"),
        "session permission answer": ("ClientSessionAnswerPermission", "session_answer_permission"),
        "decision answer": ("ClientDecisionAnswer", "decision_answer"),
        "perri action": ("ClientPerriAction", "perri_action"),
        "mother action or resume": ("ClientMotherAction", "ClientMotherResume", "store.motherAction(j)",
                                    "store.motherResume(j)", "mother_action", "mother_resume"),
        "authored pr merge": ("ClientAuthoredPrMerge", "authored_pr_merge", "AuthoredPrMergeButton"),
        "session send": ("ClientSessionSend", "session_send"),
        "session interrupt": ("ClientSessionInterrupt", "session_interrupt"),
    }
    NEW_FILE = KIT + "Act/DeviceActFutureThing.swift"

    def test_the_groups_and_the_allowlist_agree_and_the_samples_match_their_group(self):
        self.assertEqual(set(MUTATING_NAME_GROUPS), set(MUTATING_NAME_ALLOWLIST))
        self.assertEqual(set(MUTATING_NAME_GROUPS), set(self.SAMPLES))
        for group, samples in self.SAMPLES.items():
            for sample in samples:
                self.assertTrue(MUTATING_NAME_GROUPS[group].search(sample), (group, sample))

    def test_no_kit_or_ios_file_outside_the_allowlist_names_a_mutating_verb(self):
        files = kit_and_ios_sources()
        self.assertGreater(len(files), 50, "the scan must not pass over an empty tree")
        self.assertEqual(mutating_name_violations(files), [])

    def test_the_act_tier_files_name_none_of_them(self):
        act = [(p, s) for p, s in kit_and_ios_sources() if "/Act/" in p]
        self.assertTrue(act, "the Act tier files must have been found")
        self.assertEqual(mutating_name_violations(act, {g: frozenset() for g in MUTATING_NAME_GROUPS}), [])

    def test_the_allowlist_has_no_stale_entries(self):
        self.assertEqual(stale_mutating_name_entries(kit_and_ios_sources()), [])

    def test_bites_on_each_name_in_a_new_file(self):
        for group, samples in self.SAMPLES.items():
            for sample in samples:
                bad = [(self.NEW_FILE, "let x = %s\n" % sample)]
                self.assertTrue(mutating_name_violations(bad), (group, sample))

    def test_bites_on_a_new_ios_view_naming_one(self):
        bad = [("iOS/Nostromo/Views/NewView.swift", "Button { store.motherAction(jobId: j, action: a) } label: {}")]
        self.assertEqual(len(mutating_name_violations(bad)), 1)
        bad = [("iOS/Nostromo/Views/NewView.swift", 'let t = "session_send"')]
        self.assertEqual(len(mutating_name_violations(bad)), 1)

    def test_bites_on_the_act_stores_and_hosted_chat_code_too(self):
        for path in (KIT + "Act/DeviceActStore.swift", KIT + "Store/HostedChatStore.swift",
                     KIT + "Store/HostedChatActions.swift"):
            self.assertEqual(len(mutating_name_violations([(path, "client.send(ClientSessionSend(tag: t))")])), 1, path)

    def test_a_group_allowlist_does_not_excuse_another_group(self):
        # TranscriptStore may name ClientSessionSend; it may not also name a Perri action.
        path = KIT + "Store/TranscriptStore.swift"
        self.assertEqual(mutating_name_violations([(path, "client.send(ClientSessionSend(tag: t))")]), [])
        self.assertEqual(len(mutating_name_violations([(path, "client.send(ClientPerriAction(a: a))")])), 1)

    def test_the_allowlisted_homes_are_not_reported_for_their_own_group(self):
        for group, paths in MUTATING_NAME_ALLOWLIST.items():
            for path in paths:
                for sample in self.SAMPLES[group]:
                    own = [(path, "let x = %s\n" % sample)]
                    self.assertEqual([v for v in mutating_name_violations(own) if "(%s)" % group in v], [],
                                     (path, sample))

    def test_a_comment_naming_a_verb_is_not_a_violation(self):
        ok = [(self.NEW_FILE, "// unlike session_send, a device_act_send is signed\n/// no ClientPerriAction here\nlet a = 1")]
        self.assertEqual(mutating_name_violations(ok), [])

    def test_a_similar_name_is_not_a_violation(self):
        ok = [(self.NEW_FILE, "let a = DeviceActClient(); let b = sessionSendLimit; let c = ActionRow")]
        self.assertEqual(mutating_name_violations(ok), [])

    def test_stale_check_bites_on_a_file_that_stopped_naming_its_group_and_on_a_missing_file(self):
        allow = {g: frozenset() for g in MUTATING_NAME_GROUPS}
        allow["session send"] = frozenset({KIT + "Store/TranscriptStore.swift", KIT + "Store/Gone.swift"})
        files = [(KIT + "Store/TranscriptStore.swift", "client.send(ClientPing())")]
        self.assertEqual(len(stale_mutating_name_entries(files, allow)), 2)
        files = [(KIT + "Store/TranscriptStore.swift", "client.send(ClientSessionSend(tag: t))")]
        self.assertEqual(len(stale_mutating_name_entries(files, allow)), 1)
        # a name that only appears in a comment does not keep an entry alive
        files = [(KIT + "Store/TranscriptStore.swift", "// session_send")]
        self.assertEqual(len(stale_mutating_name_entries(files, allow)), 2)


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
