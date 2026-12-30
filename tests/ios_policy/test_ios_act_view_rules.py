"""Act tier, iPhone and iPad views: structural rules a plain regex over a file cannot express.

`test_ios_hosted_chat_policy.py` scans the Act views for names (the wire, approval verbs, text
inputs) and for which `HostedChatActions` members each view may use. This module pins what the
views DO with the buttons they have: which condition shows each control, what disables it, what it
sends, and which hidden gesture, shortcut, log line or pasteboard write must never appear. Every
rule is a plain function over source text returning violations (empty == pass), with a "bites" test
that mutates the REAL file (each mutation asserted to change the text) and proves the rule fails.

The scanner is small and Swift-aware where it has to be: it strips `//` comments, skips string
literals when matching braces, reads a SwiftUI expression (a call, its trailing closures and its
modifier chain) as one unit, and answers "which `{ ... }` headers enclose this index".

Where a rule is about a decision rather than wiring (Send's enabled state, which controls a Not sent
row has, what the grant sheet shows) the decision lives in `NostromoKit` (`ActViewModels.swift`) and
is pinned by `swift test`; these rules pin that the view asks the Kit and obeys it.

This suite must never report a skip (CI greps for skips); SuiteNeverSkipsTests guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
APP_DIR = os.path.join(REPO_ROOT, "iOS", "Nostromo")
VIEWS = os.path.join(APP_DIR, "Views")
CHAT_VIEW = os.path.join(VIEWS, "HostedChatView.swift")
COMPOSER = os.path.join(VIEWS, "HostedChatComposer.swift")
ROW = os.path.join(VIEWS, "OutgoingMessageRow.swift")
STALL = os.path.join(VIEWS, "ApprovalStallCard.swift")
ASK = os.path.join(VIEWS, "AskQuestionPrompt.swift")
GRANT = os.path.join(VIEWS, "ActGrantSheet.swift")
BLOCKS = os.path.join(VIEWS, "TranscriptBlocks.swift")
IMAGE_TRAY = os.path.join(VIEWS, "ComposerImageTray.swift")
ATTACH = os.path.join(VIEWS, "ComposerAttachButton.swift")
CAPTURE = os.path.join(APP_DIR, "ScreenCapture.swift")
APP_FILE = os.path.join(APP_DIR, "NostromoApp.swift")
OFFER_CENTER = os.path.join(APP_DIR, "ScreenshotOfferCenter.swift")
OFFER_REGISTRY = os.path.join(APP_DIR, "VisibleScreenRegistry.swift")
OFFER_BANNER = os.path.join(VIEWS, "ScreenshotOfferBanner.swift")
OFFER_SHEET = os.path.join(VIEWS, "SendScreenSheet.swift")
SETTINGS = os.path.join(VIEWS, "DeviceSettingsView.swift")

# Hidden ways to act on a view that are not a visible control.
HIDDEN_ACTIONS = re.compile(
    r"\.contextMenu\b|\.accessibilityAction\b|\.accessibilityAdjustableAction\b|\.swipeActions\b"
    r"|\.keyboardShortcut\b|\.onKeyPress\b|\.onExitCommand\b|\.onCommand\b|\.onTapGesture\b"
    r"|\.onLongPressGesture\b|\.simultaneousGesture\b|\.highPriorityGesture\b|\.gesture\("
    r"|\.onDrop\b|\.dropDestination\b|\.draggable\b|\.copyable\b|\.onSubmit\b")
LOGGING = re.compile(r"\bprint\(|\bdebugPrint\(|\bNSLog\(|\bos_log\(|\bLogger\(|\bdump\(|\bos\.Logger\b")
PASTEBOARD = re.compile(r"\bUIPasteboard\b|\bNSPasteboard\b|\.pasteboard\b|\bUIMenuController\b"
                        r"|\bUIActivityViewController\b|\bShareLink\b|\.copyable\b")
# Where a picture may come from: only the composer's attach views and the capture file name these.
PASTE_BUTTON = re.compile(r"\bPasteButton\b")
PHOTOS_PICKER = re.compile(r"\bPhotosPicker\b|\.photosPicker\b")
DRAW_HIERARCHY = re.compile(r"\bdrawHierarchy\b")
# Nothing is written to the photo library, and no picker or library permission is asked for.
PHOTO_LIBRARY = re.compile(r"\bUIImageWriteToSavedPhotosAlbum\b|\bPHPhotoLibrary\b|\bPHAssetChangeRequest\b"
                           r"|\bUIImagePickerController\b|\bphotoLibrary:")
PICTURE_VIEW_FILES = ("ComposerAttachButton.swift", "ComposerImageTray.swift", "ScreenCapture.swift")
KEY_LOADING = re.compile(r"\bSecureEnclaveActKeyStore\b|\bActKeyStore\b|\bLAContext\b|\bkeyStore\b")


# --------------------------------------------------------------------------
# A small Swift-aware scanner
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
    its trailing closures (`label:` ones too) and its `.modifier(...)` chain across lines."""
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


def statement_start(code, i):
    """Where the statement whose `{` is at `i` begins (the `if ... {`, `Button { `, `ForEach(...) {`)."""
    depth = 0
    j = i - 1
    while j >= 0:
        c = code[j]
        if c == ")":
            depth += 1
        elif c == "(":
            depth -= 1
        elif depth <= 0 and c in "{};":
            return j + 1
        elif depth <= 0 and c == "\n":
            before = code[:j].rstrip()
            after = code[j + 1:].lstrip()
            cont_prev = before.endswith((",", "(", "&&", "||", "=", "?", ":", "+", "-", "else"))
            cont_next = after.startswith((".", "&&", "||", "?", ":", "else"))
            if not (cont_prev or cont_next):
                return j + 1
        j -= 1
    return 0


def enclosing_headers(code, index):
    """The statement heads of the `{ ... }` blocks that enclose `index`, outermost first."""
    stack = []
    i = 0
    while i < index:
        c = code[i]
        if c == '"':
            i = _skip_string(code, i)
            continue
        if c == "{":
            stack.append(" ".join(code[statement_start(code, i):i].split()))
        elif c == "}" and stack:
            stack.pop()
        i += 1
    return stack


def calls(code, name, openers="({"):
    """Indices of every `name(` / `name {` use of an identifier (not a longer identifier)."""
    return [m.start() for m in re.finditer(r"(?<![\w.])%s(?=[ \t]*[%s])" % (re.escape(name), re.escape(openers)), code)]


def expression_at(code, start):
    return code[start:expression_end(code, start)]


def trailing_chain(code, brace_open):
    """The modifier chain written after the `{ ... }` block that opens at `brace_open`."""
    end = balanced(code, brace_open)
    if end < 0:
        return ""
    start = statement_start(code, brace_open)
    while start < brace_open and code[start] in " \t\r\n":
        start += 1
    m = _IDENT.match(code, start)
    full_end = expression_end(code, start) if m else end
    return code[end:max(end, full_end)]


def button_around(code, index):
    """The `Button ...` expression that contains `index`, '' when none."""
    for start in reversed(calls(code[:index], "Button")):
        text = expression_at(code, start)
        if start + len(text) > index:
            return text
    return ""


OK_GATE = re.compile(r"(?<![!=<>])==\s*\.ok\b")
BOX_GATE = re.compile(r"\bkind\s*(?<![!=<>])==\s*\.(?:box|suspendedBox)\b")


# --------------------------------------------------------------------------
# Rules
# --------------------------------------------------------------------------

def hidden_action_violations(name, source):
    return ["%s: hidden action %r" % (name, m.group(0)) for m in HIDDEN_ACTIONS.finditer(code_of(source))]


def stall_card_use_violations(source):
    """Wherever the chat view draws an `ApprovalStallCard`, nothing on the card or on any block
    around it (a `ForEach`, a stack) adds a gesture, menu, shortcut or accessibility action."""
    code = code_of(source)
    uses = calls(code, "ApprovalStallCard")
    if not uses:
        return ["the chat view draws no ApprovalStallCard: the scan is stale"]
    out = []
    for use in uses:
        for m in HIDDEN_ACTIONS.finditer(expression_at(code, use)):
            out.append("the stall card is drawn with %r" % m.group(0))
        i = 0
        while i < use:
            if code[i] == '"':
                i = _skip_string(code, i)
                continue
            if code[i] == "{":
                end = balanced(code, i)
                if end > use:
                    out += ["a block around the stall card has %r" % m.group(0)
                            for m in HIDDEN_ACTIONS.finditer(trailing_chain(code, i))]
            i += 1
    return out


GESTURE_MODIFIER = re.compile(r"\.(?:simultaneousGesture|highPriorityGesture|gesture|onTapGesture|onLongPressGesture"
                              r"|onEnded|onChanged|onHover|onDrag|onContinuousHover)\b")
FINGER_DOWN_GESTURE = re.compile(r"\s*DragGesture\(\)\s*\.updating\(\s*\$dragging\s*\)\s*"
                                 r"\{\s*_\s*,\s*state\s*,\s*_\s*in\s+state\s*=\s*true\s*\}\s*")


def conversation_gesture_violations(source):
    """The chat view's `conversation` is an ancestor of every approval card, so the only gesture the
    chat view may carry anywhere is `DragGesture().updating($dragging) { _, state, _ in state = true }`
    as a `.simultaneousGesture`: it runs no action, it only records that a finger is down. Any other
    gesture kind, any `onEnded`/`onChanged`, and any other statement in the closure is a violation."""
    code = code_of(source)
    out = []
    for m in GESTURE_MODIFIER.finditer(code):
        name = m.group(0)
        if name == ".simultaneousGesture":
            end = balanced(code, m.end()) if code[m.end():m.end() + 1] == "(" else -1
            args = code[m.end() + 1:end - 1] if end > 0 else ""
            if FINGER_DOWN_GESTURE.fullmatch(args):
                continue
            out.append("the chat view's .simultaneousGesture is %r, not the finger-down DragGesture" % args.strip()[:80])
        else:
            out.append("the chat view has %r: the only gesture allowed is the finger-down DragGesture" % name)
    return out


def composer_gating_violations(source):
    """The message box is drawn only inside a branch that tests `... == .ok`."""
    code = code_of(source)
    uses = calls(code, "HostedChatComposer")
    if not uses:
        return ["the chat view draws no HostedChatComposer: the scan is stale"]
    out = ["HostedChatComposer is drawn outside an `== .ok` branch" for use in uses
           if not any(OK_GATE.search(h) or BOX_GATE.search(h) for h in enclosing_headers(code, use))]
    # The box is drawn for `.box` and, with its Send off, for `.suspendedBox` (the quiet reconnect): both
    # come only from the Kit's `QuietReconnect.footer(` of the device's own `canSend`, never from a
    # test of a View-tier or refused state.
    if any(BOX_GATE.search(h) for use in uses for h in enclosing_headers(code, use)):
        if not re.search(r"let\s+availability\s*=\s*actions\.canSend\b", code):
            out.append("the box's availability is not actions.canSend")
        if not re.search(r"let\s+kind\s*=\s*QuietReconnect\.footer\(\s*availability:\s*availability\s*,", code):
            out.append("the box is not picked by QuietReconnect.footer(availability:")
    return out


def notice_violations(source):
    """What stands in the box's place is the Kit's `ComposerNotice`, handed the chat phase."""
    code = code_of(source)
    uses = calls(code, "ComposerNotice.text")
    if len(uses) != 1:
        return ["expected one ComposerNotice.text call, found %d" % len(uses)]
    text = expression_at(code, uses[0])
    return ["ComposerNotice.text is not passed %s" % arg
            for arg in ("phase: chat.phase", "primaryServesAct: actions.primaryServesAct",
                        "actDisabledReason: actStore.actDisabledReason", "mismatch: actStore.alert == .keyMismatch")
            if arg not in text]


def stop_violations(source):
    """Stop is one button, drawn only under `if showsStop`, which is `canSend == .ok` AND mid-turn."""
    code = code_of(source)
    out = []
    stops = [i for i in calls(code, "Button") if re.match(r'Button\(\s*"Stop"', code[i:])]
    if len(stops) != 1:
        return ["expected one Stop button, found %d" % len(stops)]
    heads = enclosing_headers(code, stops[0])
    if not any(re.fullmatch(r"(?:else )?if showsStop", h) for h in heads):
        out.append("the Stop button is not drawn under `if showsStop`")
    body = re.search(r"var showsStop: Bool\s*\{(.*?)\}", code, re.S)
    if not body:
        out.append("showsStop is not defined")
    else:
        if not OK_GATE.search(body.group(1)):
            out.append("showsStop does not require canSend == .ok")
        if not re.search(r"(?<![!=<>])==\s*\.midTurn\b", body.group(1)):
            out.append("showsStop does not require .midTurn")
    stop_button = expression_at(code, stops[0])
    out += ["the Stop button has %r" % m.group(0) for m in HIDDEN_ACTIONS.finditer(stop_button)]
    if len(re.findall(r"\bactions\.stop\(", code)) != 1 or "actions.stop(" not in stop_button:
        out.append("actions.stop( is called outside the Stop button, or not once")
    return out


def question_wiring_violations(source):
    """The chat view hands each question card the Kit's own gates and the one `answer` call."""
    code = code_of(source)
    uses = calls(code, "HostedQuestionContext", "(")
    if len(uses) != 1:
        return ["expected one HostedQuestionContext, found %d" % len(uses)]
    text = expression_at(code, uses[0])
    return ["HostedQuestionContext is not given %s" % arg for arg in (
        "canAnswer: actions.canSend == .ok", "inFlight: { actions.answerInFlight($0) }",
        "unlocking: actions.isUnlocking", "answer: { actions.answer(question: $0, option: $1) }")
        if arg not in text]


def composer_violations(source):
    """Send: one button, disabled by the Kit's `sendEnabled(draft:sendInFlight:unlocking:)`; its
    shortcut is ⌘Return only, only while the box has focus; the draft is bound, never assigned."""
    code = code_of(source)
    out = []
    sends = [m.start() for m in re.finditer(r"\bactions\.send\(", code)]
    if len(sends) != 1:
        return ["expected one actions.send( call, found %d" % len(sends)]
    button = button_around(code, sends[0])
    if not button:
        return ["actions.send( is not inside a Button"]
    if not re.search(r"\.disabled\(\s*!sendEnabled\s*\|\|\s*suspended\s*\)", button):
        out.append("the Send button is not disabled by sendEnabled or suspended")
    definition = re.search(r"let sendEnabled\s*=\s*ComposerRules\.sendEnabled\((.*?)\)\s*\n", code, re.S)
    if not definition:
        out.append("sendEnabled is not ComposerRules.sendEnabled(...)")
    else:
        args = re.sub(r"\s+", " ", definition.group(1))
        for arg in ("draft: draft.text", "hasImages: !actions.imageTray.isEmpty",
                    "sendInFlight: actions.sendInFlight", "unlocking: actions.isUnlocking"):
            if arg not in args:
                out.append("sendEnabled is not given %s" % arg)
    shortcuts = re.findall(r"\.keyboardShortcut\(", code)
    if len(shortcuts) != 1:
        out.append("expected one keyboard shortcut (⌘Return), found %d" % len(shortcuts))
    else:
        shortcut = re.search(r"\.keyboardShortcut\((.*)\)", button)
        if not shortcut:
            out.append("the shortcut is not on the Send button")
        else:
            arg = shortcut.group(1)
            if not (re.match(r"\s*focused\s*\?", arg) and ".return" in arg and ".command" in arg):
                out.append("the shortcut is not ⌘Return gated on focus: %r" % arg)
            if re.search(r"\.escape|\.cancelAction|\.defaultAction|\.delete", arg):
                out.append("the shortcut is a different key: %r" % arg)
    if "@FocusState" not in code or not re.search(r"\.focused\(\$focused\)", code):
        out.append("the field is not tied to the focus the shortcut waits for")
    out += ["the composer writes %r" % m.group(0) for m in
            re.finditer(r"\bactions\.\w+(?:\.\w+)*\s*(?:=(?!=)|\+=|-=)", code)]
    out += ["the composer binds %r" % m.group(0) for m in re.finditer(r"\$actions\.(?!draft\b)\w+", code)]
    out += ["the composer logs %r" % m.group(0) for m in LOGGING.finditer(code)]
    return out


def writes_to_actions_violations(name, source):
    """No view assigns to a `HostedChatActions` property, and only the composer binds one (`draft`)."""
    code = code_of(source)
    out = ["%s writes %r" % (name, m.group(0)) for m in
           re.finditer(r"\bactions\.\w+(?:\.\w+)*\s*(?:=(?!=)|\+=|-=|\*=)", code)]
    if name != "HostedChatComposer.swift":
        out += ["%s binds %r" % (name, m.group(0)) for m in re.finditer(r"\$actions\.\w+", code)]
    return out


def logging_violations(name, source):
    return ["%s logs with %r" % (name, m.group(0)) for m in LOGGING.finditer(code_of(source))]


def question_card_violations(source):
    """A choice sends the card's own index and label, and is disabled by the Kit's `tappable`."""
    code = code_of(source)
    out = []
    answers = [m.start() for m in re.finditer(r"\bcontext\.answer\(", code)]
    if len(answers) != 1:
        return ["expected one context.answer( call, found %d" % len(answers)]
    call = expression_at(code, answers[0])
    if not re.fullmatch(r"context\.answer\(\s*key\s*,\s*QuestionOption\(\s*index:\s*index\s*,\s*label:\s*option\.label\s*\)\s*\)", call):
        out.append("a choice is sent as %r, not the card's own index and label" % call)
    if not re.search(r"ForEach\(Array\(options\.enumerated\(\)\),\s*id:\s*\\\.offset\)\s*\{\s*index,\s*option\s+in", code):
        out.append("`index` and `option` are not the enumerated choice of this card")
    button = button_around(code, answers[0])
    if not re.search(r"\.disabled\(\s*!HostedQuestionDisplay\.tappable\(\s*display\s*,\s*unlocking:\s*context\.unlocking\s*\)\s*\)", button):
        out.append("a choice button is not disabled by HostedQuestionDisplay.tappable(display, unlocking:)")
    resolve = [expression_at(code, i) for i in calls(code, "HostedQuestionDisplay.resolve")]
    if len(resolve) != 1 or not re.search(r"inFlight:\s*context\.inFlight\(key\)", resolve[0]):
        out.append("the card is not resolved with inFlight: context.inFlight(key)")
    out += ["a choice button has %r" % m.group(0) for m in HIDDEN_ACTIONS.finditer(button)]
    return out


def card_use_violations(source):
    """Where the hosted question card is drawn (TranscriptBlocks), no gesture or menu is added."""
    code = code_of(source)
    uses = calls(code, "HostedQuestionCard")
    if not uses:
        return ["no HostedQuestionCard use: the scan is stale"]
    return ["the question card is drawn with %r" % m.group(0) for use in uses
            for m in HIDDEN_ACTIONS.finditer(expression_at(code, use))]


def row_violations(source):
    """The Not sent row: Retry only if the Kit says it works, Copy always, Dismiss asks first for a
    message that may have reached the host; the pasteboard is touched only by the explicit Copy."""
    code = code_of(source)
    out = []
    if not re.search(r"OutgoingRow\.controls\(for: message, canRetry: actions\.canRetry\(message\)\)", code):
        out.append("the row does not ask the Kit which controls it has")
    for title, flag in (("ActCopy.retry", "showsRetry"), ("ActCopy.copy", "showsCopy")):
        buttons = [i for i in calls(code, "Button") if code[i:].startswith("Button(%s)" % title)]
        if len(buttons) != 1:
            out.append("expected one %s button, found %d" % (title, len(buttons)))
        elif not any(re.fullmatch(r"if controls\.%s" % flag, h) for h in enclosing_headers(code, buttons[0])):
            out.append("the %s button is not under `if controls.%s`" % (title, flag))
    if not re.search(r"if controls\.dismissNeedsConfirmation\s*\{\s*confirmingDismiss = true\s*\}\s*else\s*\{\s*actions\.discard\(id: message\.id\)\s*\}", code):
        out.append("Dismiss does not ask first for a message that may have reached the host")
    if len(re.findall(r"actions\.discard\(", code)) != 2:
        out.append("actions.discard( is called somewhere other than the Dismiss branch and its confirmation")
    if len(re.findall(r"actions\.retry\(", code)) != 1:
        out.append("actions.retry( is not called exactly once")
    out += hidden_action_violations("OutgoingMessageRow.swift", source)
    return out


def pasteboard_violations(files):
    """`files`: (name, source). The pasteboard is named only in OutgoingMessageRow.swift, inside
    `copyText()`, which only the Copy button calls, and in PerriLinkCopy.swift, inside `copyLink(_ url: URL)`
    (a pull request's public GitHub address from the Perri tab's menu, never a message), and in
    DiagController.swift, inside `SystemDiagPasteboard.copy(_:expiresAfter:)`, which writes only the
    performance snapshot's text (numbers only, from "Copy snapshot")."""
    out = []
    for name, source in files:
        code = code_of(source)
        hits = list(PASTEBOARD.finditer(code))
        if not hits:
            continue
        if name == "DiagController.swift":
            func = re.search(r"func copy\(_ text: String, expiresAfter: TimeInterval\)\s*\{", code)
            if not func:
                out.append("DiagController.swift names the pasteboard with no copy(_ text: String, expiresAfter:)")
                continue
            body_end = balanced(code, func.end() - 1)
            out += ["the pasteboard is named outside copy(_:expiresAfter:): %r" % m.group(0) for m in hits
                    if not (func.end() <= m.start() < body_end)]
            if not re.search(r"UIPasteboard\.general\.setItems\(\s*\[\[UTType\.utf8PlainText\.identifier: text\]\]", code):
                out.append("copy(_:expiresAfter:) writes something other than its text")
            continue
        if name == "PerriLinkCopy.swift":
            func = re.search(r"func copyLink\(_ url: URL\)\s*\{", code)
            if not func:
                out.append("PerriLinkCopy.swift names the pasteboard with no copyLink(_ url: URL)")
                continue
            body_end = balanced(code, func.end() - 1)
            out += ["the pasteboard is named outside copyLink(): %r" % m.group(0) for m in hits
                    if not (func.end() <= m.start() < body_end)]
            if re.search(r"UIPasteboard\.general\.string\s*=\s*(?!\s)(?!url\.absoluteString\b)", code):
                out.append("copyLink( copies something other than the URL")
            continue
        if name != "OutgoingMessageRow.swift":
            out += ["%s names %r" % (name, m.group(0)) for m in hits]
            continue
        func = re.search(r"func copyText\(\)\s*\{", code)
        if not func:
            out.append("OutgoingMessageRow.swift names the pasteboard with no copyText()")
            continue
        body_end = balanced(code, func.end() - 1)
        for m in hits:
            if not (func.end() <= m.start() < body_end):
                out.append("the pasteboard is named outside copyText(): %r" % m.group(0))
        users = [m.start() for m in re.finditer(r"\bcopyText\(\)", code) if m.start() != func.start() + len("func ")]
        if len(users) != 1 or "Button(ActCopy.copy)" not in button_around(code, users[0]):
            out.append("copyText() is called other than from the Copy button")
    return out


def picture_source_violations(files):
    """`files`: (name, source). `PasteButton` and `PhotosPicker` / `.photosPicker` are named only in
    ComposerAttachButton.swift, `drawHierarchy` only in ScreenCapture.swift; nothing writes to the photo
    library, asks for its permission (`photoLibrary:`), or opens a camera."""
    out = []
    for name, source in files:
        code = code_of(source)
        for rule, home, what in ((PASTE_BUTTON, "ComposerAttachButton.swift", "PasteButton"),
                                 (PHOTOS_PICKER, "ComposerAttachButton.swift", "a photos picker"),
                                 (DRAW_HIERARCHY, "ScreenCapture.swift", "drawHierarchy")):
            if name != home:
                out += ["%s names %s: %r" % (name, what, m.group(0)) for m in rule.finditer(code)]
        out += ["%s touches the photo library or camera: %r" % (name, m.group(0))
                for m in PHOTO_LIBRARY.finditer(code)]
    return out


def attach_violations(source):
    """The attach button: shown only when the Kit's `PictureRules.offersAttach` (a personal host that
    takes pictures, never a work or unknown one) says so, off while a send is in
    flight; the screen is captured in exactly one place, and that is reached only after the popover has
    gone (from `popoverDismissed`, which runs when the popover's content disappears)."""
    code = code_of(source)
    out = []
    if not re.search(r"if\s+PictureRules\.offersAttach\(\s*hostEgress:\s*[\w.]+\s*,\s*attach:\s*actions\.attachAvailability\s*\)\s*\{",
                     code):
        out.append("the attach button is not shown only when PictureRules.offersAttach(hostEgress:attach:) says so")
    if not re.search(r"\.disabled\(\s*actions\.sendInFlight\s*\)", code):
        out.append("the attach button is not disabled while a send is in flight")
    if not re.search(r"\.presentationCompactAdaptation\(\s*\.popover\s*\)", code):
        out.append("the menu is not a popover on iPhone")
    if not re.search(r"\.onDisappear\(\s*perform:\s*popoverDismissed\s*\)", code):
        out.append("nothing runs when the popover has gone")
    if len(re.findall(r"\bScreenCapture\.capture\(", code)) != 1:
        out.append("expected one ScreenCapture.capture( call")
    capture = re.search(r"func captureScreen\(\)\s*\{", code)
    dismissed = re.search(r"func popoverDismissed\(\)\s*\{", code)
    if not capture or not dismissed:
        return out + ["captureScreen() or popoverDismissed() is missing"]
    cap_end = balanced(code, capture.end() - 1)
    dis_end = balanced(code, dismissed.end() - 1)
    call = re.search(r"\bScreenCapture\.capture\(", code)
    if not (capture.end() <= call.start() < cap_end):
        out.append("the capture is taken outside captureScreen()")
    users = [m.start() for m in re.finditer(r"\bcaptureScreen\(\)", code) if m.start() != capture.start() + len("func ")]
    if len(users) != 1 or not (dismissed.end() <= users[0] < dis_end):
        out.append("captureScreen() is called other than from popoverDismissed()")
    if any(m.start() < dis_end and m.start() > dismissed.start() for m in re.finditer(r"showingMenu\s*=\s*true", code)):
        out.append("popoverDismissed() reopens the menu")
    return out


def key_loading_violations(files):
    """No view or app file loads, creates or names the key store: the fingerprint comes from the Kit."""
    return ["%s names %r" % (name, m.group(0)) for name, source in files for m in KEY_LOADING.finditer(code_of(source))]


def grant_violations(source):
    code = code_of(source)
    out = []
    allow = [i for i in calls(code, "Button") if code[i:].startswith("Button(ActGrantCopy.allow)")]
    if len(allow) != 1:
        out.append("expected one Allow button, found %d" % len(allow))
    elif not re.search(r"\.disabled\(\s*!model\.allowEnabled\s*\)", expression_at(code, allow[0])):
        out.append("Allow is not disabled by model.allowEnabled")
    done = [i for i in calls(code, "Button") if code[i:].startswith("Button(ActGrantCopy.done")]
    if len(done) != 1 or not any(re.fullmatch(r"if model\.showsDone", h) for h in enclosing_headers(code, done[0])):
        out.append("Done is not drawn under `if model.showsDone`")
    not_now = [i for i in calls(code, "Button") if code[i:].startswith("Button(ActGrantCopy.notNow")]
    if len(not_now) != 1 or not any(re.fullmatch(r"if model\.showsNotNow", h) for h in enclosing_headers(code, not_now[0])):
        out.append("Not now is not drawn under `if model.showsNotNow`")
    model = [expression_at(code, i) for i in calls(code, "ActGrantSheetModel", "(")]
    if len(model) != 1 or not all(a in re.sub(r"\s+", " ", model[0]) for a in
                                  ("outcome: outcome", "working: working", "hadExistingKey: actStore.keyFingerprint != nil",
                                   "newFingerprint: actStore.keyFingerprint")):
        out.append("the sheet's model is not built from the outcome, working and the Kit's fingerprint")
    # a fingerprint is drawn only from the model (so never before Allow), wrapped, never truncated
    fp = re.search(r"if let fingerprint = model\.fingerprintShown\s*\{(.*?)\}\s*else", code, re.S)
    if not fp or not re.search(r"Text\(fingerprint\)[^}]*\.fixedSize\(horizontal: false, vertical: true\)", fp.group(1), re.S):
        out.append("the fingerprint is not drawn from model.fingerprintShown with fixedSize(horizontal: false, vertical: true)")
    if len(re.findall(r"keyFingerprint", code)) != 3:   # the model's two arguments, and Settings once
        out.append("keyFingerprint is read somewhere other than the model and Settings")
    if "ScrollView" not in code:
        out.append("the sheet's content is not in a ScrollView")
    if not re.search(r"\.presentationDetents\(\[[^\]]*\.large[^\]]*\]\)", code):
        out.append("the sheet cannot grow to the .large detent")
    if not re.search(r"\.safeAreaInset\(edge: \.bottom\)\s*\{\s*buttons\(model\)", code):
        out.append("the buttons are not pinned below the scrolling content")
    return out


def withdraw_violations(files):
    """Withdraw is one tap behind a confirmation, and Settings offers it only where the Kit does."""
    out = []
    sources = {n: code_of(s) for n, s in files}
    grant = sources.get("ActGrantSheet.swift", "")
    calls_of = [(n, m.start()) for n, c in sources.items() for m in re.finditer(r"\.withdraw\(\)", c)]
    if len(calls_of) != 1 or calls_of[0][0] != "ActGrantSheet.swift":
        out.append("withdraw() is called %d times, or outside ActGrantSheet.swift" % len(calls_of))
    else:
        if not re.search(r"\.confirmationDialog\(.*?\)\s*\{[^{}]*actStore\.withdraw\(\)", grant, re.S):
            out.append("withdraw() is not called from a confirmation dialog")
    settings = re.search(r"struct SendingSettingsSection.*", grant, re.S)
    if not settings:
        out.append("no SendingSettingsSection")
    else:
        uses = calls(settings.group(0), "WithdrawButton")
        if len(uses) != 1 or not any(re.fullmatch(r"if actStore\.canWithdraw", h)
                                     for h in enclosing_headers(settings.group(0), uses[0])):
            out.append("Settings does not offer Withdraw only under `if actStore.canWithdraw`")
    return out


# --------------------------------------------------------------------------
# The real tree
# --------------------------------------------------------------------------

# --------------------------------------------------------------------------
# Covers, the box's place and the resend cap
# --------------------------------------------------------------------------

FOCUS_LIST = os.path.join(VIEWS, "FocusListView.swift")
CHAT_COVER_HOME = os.path.join(VIEWS, "ChatCover.swift")
RUST_PRIMARY = os.path.join(REPO_ROOT, "src", "ipc", "act", "primary.rs")
SEND_STATE = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit", "Act", "ActSendState.swift")

# What puts something over the chat. `.alert(` is matched only when it is not a member access
# (`ActGrantCopy.alert(...)` is words, not a presentation).
PRESENTATION = re.compile(r"\.(sheet|popover|photosPicker|fullScreenCover|confirmationDialog|inspector)\(|"
                          r"(?<![\w])\.(alert)\(")
# The bound state, DOTTED when it is (`$session.denyRequest`): registering `session.securingNotice` must not
# satisfy a sheet bound to `session.denyRequest`.
BOUND_NAME = re.compile(r"\b(?:isPresented|item)\s*:\s*\$([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*)")
VIEW_TYPE = re.compile(r"^[ \t]*(?:(?:private|fileprivate|public|internal|final)\s+)*(?:struct|class)\s+(\w+)[^{\n]*:"
                       r"[^{\n]*\b(?:View|UIViewRepresentable)\b", re.M)
# The one presentation in the tree that is not a cover to register: the approval card's own paged
# reader IS the reading surface (its last page feeds the gate directly: `onLastPage`).
COVER_ALLOWLIST = {("ApprovalCardView.swift", "showsReader")}
# The one system presentation over a chat that is NOT registered as a cover: the system text-selection
# edit menu on selected reply text. It is system UI that appears only on the person's own long-press on
# a reply and cannot report being shown. It can never apply to an approval card's own text: the card
# files must not enable selection (`card_text_selection_violations` in test_ios_conversation_rules.py,
# and the guard below).
UNREGISTERED_SYSTEM_MENU = "system text-selection edit menu on selected reply text"
CARD_FILES_WITHOUT_SELECTION = ("ApprovalCardView.swift", "ApprovalReaderView.swift", "PerriReviewSheet.swift")


def card_selection_violations(files):
    """`files`: {file name: source}. A card file that enables text selection would make the exception
    above apply to a card's own text."""
    return ["%s enables text selection" % n for n in CARD_FILES_WITHOUT_SELECTION
            if n in files and ".textSelection(" in code_of(files[n])]


def view_types(files):
    """{view type name: file name} for every `struct X: View` / `UIViewRepresentable` in `files` (name -> source)."""
    out = {}
    for name, source in files.items():
        for m in VIEW_TYPE.finditer(code_of(source)):
            out.setdefault(m.group(1), name)
    return out


def chat_tree(files, root="HostedChatView.swift"):
    """The files of the hosted chat's view tree: `root` and, transitively, the file of every view type
    that a file in the tree names. `files`: {file name: source}."""
    types = view_types(files)
    tree, queue = {root}, [root]
    while queue:
        code = code_of(files[queue.pop()])
        for type_name, home in types.items():
            if home not in tree and re.search(r"\b%s\b" % re.escape(type_name), code):
                tree.add(home)
                queue.append(home)
    return tree


def cover_violations(files, allowlist=COVER_ALLOWLIST):
    """`files`: {file name: source}. Every presentation in the hosted chat's view tree takes its state
    from a named binding (`isPresented: $name` / `item: $name`), and the same file registers it with
    `.chatCover(name...)`, so the approval card under it is not being read while it is up."""
    tree = chat_tree(files)
    out = []
    if "HostedChatView.swift" not in files:
        return ["HostedChatView.swift is missing: the scan is stale"]
    for name in sorted(tree):
        code = code_of(files[name])
        for m in PRESENTATION.finditer(code):
            kind = m.group(1) or m.group(2)
            args = code[m.end() - 1:balanced(code, m.end() - 1)] if balanced(code, m.end() - 1) > 0 else ""
            bound = BOUND_NAME.search(args)
            if not bound:
                out.append("%s: .%s( is not driven by a named binding ($name), so it cannot be registered" % (name, kind))
                continue
            state = bound.group(1)
            if (name, state) in allowlist:
                continue
            if not re.search(r"\.chatCover\(\s*%s\b" % re.escape(state), code):
                out.append("%s: .%s( on $%s has no .chatCover(%s ...)" % (name, kind, state, state))
    return out


def chat_cover_wiring_violations(source):
    """`HostedChatView.swift` hands the cards the area the covers shrink, and carries the covers."""
    code = code_of(source)
    out = []
    uses = [m.start() for m in re.finditer(r"\bApprovalEndVisibility\.cardArea\(", code)]
    if not uses:
        out.append("the chat view derives the card's area without ApprovalEndVisibility.cardArea(")
    for u in uses:
        end = balanced(code, code.index("(", u))
        if end < 0 or not re.search(r"\bcoverUp\s*:", code[u:end]):
            out.append("ApprovalEndVisibility.cardArea( is called without coverUp:")
    if re.search(r"\bConversationScroll\.cardVisibleArea\(", code):
        out.append("the chat view takes the area from ConversationScroll.cardVisibleArea( directly, past the covers")
    if not re.search(r"\.environment\(\s*\\\.chatCovers\s*,", code):
        out.append("the chat view does not put .environment(\\.chatCovers, ...) on the chat")
    return out


# What can be on screen around a pushed hosted chat, and so is a cover over it that the chat cannot
# see (it is presented above the chat, or drawn beside it): the chat's ANCESTORS, the modifiers they
# apply, and the views drawn beside the tabs.
SCOPE_TYPE = re.compile(r"^[ \t]*(?:(?:private|fileprivate|public|internal|final)\s+)*(?:struct|class)\s+(\w+)"
                        r"\s*(?:<[^>\n]*>)?\s*:\s*([^{\n]*)\{", re.M)
SCOPE_PROTOCOLS = {"View", "ViewModifier", "App", "Scene"}
# These are drawn in a VStack above or inside content, so they push content and cover nothing. A banner
# drawn OVER content (an overlay, a ZStack) must register with `.appCover(...)` like any presentation.
IN_FLOW_BANNERS = {"ConnectionBanner", "PushDeliveryBanner", "ActAlarmBanner", "MissedUpdatesBanner",
                  "WaitingBanner",
                  # Drawn inside a VStack (Views/Pairing/PairingFlowView.swift:129-131): it pushes the
                  # content down and covers nothing.
                  "PairingErrorBanner"}
_CONDITION_WORDS = {"if", "else", "let", "var", "case", "nil", "true", "false", "self", "in", "guard"}


def _type_spans(files):
    """({type name: (file name, start, end, protocols)}, {file name: code}) for every struct/class that
    conforms to View, ViewModifier, App or Scene (generic parameters allowed)."""
    spans, codes = {}, {}
    for name, source in sorted(files.items()):
        code = codes[name] = code_of(source)
        for m in SCOPE_TYPE.finditer(code):
            protocols = SCOPE_PROTOCOLS & set(re.findall(r"[\w.]+", re.split(r"\bwhere\b", m.group(2))[0]))
            end = balanced(code, m.end() - 1)
            if protocols and end > 0:
                spans.setdefault(m.group(1), (name, m.start(), end, protocols))
    return spans, codes


def _mentions(text, name):
    return re.search(r"(?<![\w.])%s\b" % re.escape(name), text) is not None


def app_cover_scope(files, root="HostedChatView"):
    """[(file name, type name, start, end)] of every type that can be on screen around a pushed hosted chat:
    (a) ANCESTORS: View / ViewModifier / App / Scene types whose body names `root` or an ancestor,
        transitively (never `root` itself);
    (a') a view that wraps an ancestor in its trailing closure (`PushGate(...) { ContentView() }`);
    (b) every ViewModifier named in an ancestor (`.modifier(ActGrantPresenter(...))`);
    (b') every view and modifier named by an in-scope ViewModifier (the screenshot presenter's choose-sheet
        host): a view a modifier presents or draws is above or beside the chat as much as the modifier is;
    (c) BESIDE THE CHAT: pragmatic, not general: the view types named in `ContentView`'s `body` before
        `tabs` (its VStack of banners above the tab view, which stay on screen beside a pushed chat), and
        transitively the view types those name (ActAlarmBanner -> WithdrawButton);
    (d) THE PUSHING STACKS: every tab whose `NavigationStack(path:` a chat is pushed onto (the Sessions tab's;
        the Queue tab's while it has one), and its root view and list (SessionsTab -> FocusListView ->
        HostScopePicker; QueueTab -> MotherQueueView -> MergedQueueList): two levels of view types named by each
        view that owns such a stack. The owners are every in-scope type that owns one, plus every type
        `ContentView` names that owns one (a tab that no longer names the chat is still the stack's owner)."""
    spans, codes = _type_spans(files)
    text = {t: codes[f][s:e] for t, (f, s, e, _p) in spans.items()}
    words = {t: set(re.findall(r"(?<![\w.])[A-Za-z_]\w*", x)) for t, x in text.items()}
    ancestors, grew = set(), True
    while grew:
        grew = False
        for t in spans:
            if t != root and t not in ancestors and (({root} | ancestors) - {t}) & words[t]:
                ancestors.add(t)
                grew = True
    scope = set(ancestors)
    # (a') a wrapper hands an ancestor to its trailing closure: `PushGate(...) { ContentView() }`
    for a in ancestors:
        for t in words[a] & set(spans):
            for m in re.finditer(r"(?<![\w.])%s\s*[({]" % re.escape(t), text[a]):
                group = text[a][m.end() - 1:_group_extent(text[a], m.end() - 1)]
                if t != root and t != a and any(_mentions(group, n) for n in ancestors if n != t):
                    scope.add(t)
    scope |= {t for t, (_f, _s, _e, p) in spans.items()
              if "ViewModifier" in p and t != root and any(t in words[a] for a in ancestors)}
    scope |= {n for t in scope if "ViewModifier" in spans[t][3] for n in words[t] & set(spans) if n != root and n != t}
    body = re.search(r"\bvar\s+body\s*:\s*some\s+View\s*\{", text.get("ContentView", ""))
    if body:
        content = text["ContentView"]
        inner = content[body.end():balanced(content, body.end() - 1)]
        tabs_use = re.search(r"\btabs\b", inner)
        before = set(re.findall(r"(?<![\w.])[A-Za-z_]\w*", inner[:tabs_use.start()])) if tabs_use else set()
        queue = [t for t in spans if t != root and t in before]
        while queue:
            t = queue.pop()
            if t in scope:
                continue
            scope.add(t)
            queue += [n for n in words[t] & set(spans) if n != root and n != t and n not in scope]
    # (d) THE PUSHING STACK: a view that owns a `NavigationStack(path:` pushes the chat onto it, so its
    #     root view and that view's list (QueueTab -> MotherQueueView -> MergedQueueList) are on screen
    #     around the chat. Two levels, and never a `NavigationLink`'s destination: a pushed detail is replaced by
    #     the chat, not beside it.
    def named_outside_links(t):
        code = text[t]
        while True:
            m = re.search(r"\bNavigationLink\b[^{(]*[({]", code)
            if not m:
                break
            code = code[:m.start()] + " " + code[_group_extent(code, m.end() - 1):]
        return set(re.findall(r"(?<![\w.])[A-Za-z_]\w*", code)) & set(spans)

    def owns_stack(t):
        return re.search(r"\bNavigationStack\s*\(\s*path\s*:", text[t]) is not None

    owners = {t for t in scope if owns_stack(t)}
    owners |= {t for t in words.get("ContentView", set()) & set(spans) if t != root and owns_stack(t)}
    scope |= owners
    level = {n for t in sorted(owners) for n in named_outside_links(t) if n != root and n != t}
    for _ in range(2):
        scope |= level
        level = {n for t in level for n in named_outside_links(t) if n != root and n != t} - scope
    scope.discard(root)
    return sorted((spans[t][0], t, spans[t][1], spans[t][2]) for t in scope)


def _presentation_state(args):
    """The named state a presentation is driven by: `$name`, or `Binding(get: { name })` /
    `get: { name != nil }` (name may be dotted). None when it is an inline expression."""
    bound = BOUND_NAME.search(args)
    if bound:
        return bound.group(1)
    got = re.search(r"\bget\s*:\s*\{\s*([A-Za-z_][\w.]*)(?:\s*!=\s*nil)?\s*\}", args)
    return got.group(1) if got else None


def _registers(state, cover_args):
    return any(re.search(r"(?<![\w.$])%s(?!\w)" % re.escape(state), a) for a in cover_args)


def _innermost(spans_of_file, index):
    inside = [s for s in spans_of_file if s[2] <= index < s[3]]
    return min(inside, key=lambda s: s[3] - s[2]) if inside else None


def _group_extent(code, i):
    """The end of the `(...)` / `{...}` groups (trailing closures) that start at `code[i]`."""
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
        return i


def app_cover_violations(files, scope=None):
    """`files`: {file name: source}. In every type that can be on screen around a pushed hosted chat
    (`app_cover_scope`): each presentation is driven by a NAMED state, and the same type registers that
    state with `.appCover(...)`; and nothing is drawn over content unregistered (a non-allowlisted
    `...Banner`, an `.overlay`, a `ZStack`) unless an `if` condition around or inside it is registered."""
    scope = app_cover_scope(files) if scope is None else scope
    if not scope:
        return ["the scope is empty: the scan is stale"]
    codes = {name: code_of(source) for name, source in files.items()}
    by_file = {}
    for entry in scope:
        by_file.setdefault(entry[0], []).append(entry)
    out = []
    for name, entries in sorted(by_file.items()):
        code = codes[name]

        def cover_args(entry, code=code):
            opens = [entry[2] + m.end() - 1 for m in re.finditer(r"\.appCover\(", code[entry[2]:entry[3]])]
            return [code[i:balanced(code, i)] for i in opens]

        for m in PRESENTATION.finditer(code):
            entry = _innermost(entries, m.start())
            if not entry:
                continue
            kind = m.group(1) or m.group(2)
            end = balanced(code, m.end() - 1)
            state = _presentation_state(code[m.end() - 1:end]) if end > 0 else None
            if state is None:
                out.append("%s: %s: .%s( is not driven by a named state (a $binding, or Binding(get: { name })), "
                           "so it cannot be registered" % (name, entry[1], kind))
            elif not _registers(state, cover_args(entry)):
                out.append("%s: %s: .%s( on %s has no .appCover(%s ...)" % (name, entry[1], kind, state, state))
        hits = [(m.start(), "an overlay", m.end() - 1) for m in re.finditer(r"\.overlay\s*[({]", code)]
        hits += [(m.start(), "a ZStack", m.end() - 1) for m in re.finditer(r"(?<![\w.])ZStack\s*[({]", code)]
        hits += [(m.start(), "%s drawn" % m.group(1), None) for m in re.finditer(r"(?<![\w.])(\w+Banner)(?=[ \t]*[({])", code)
                 if m.group(1) not in IN_FLOW_BANNERS]
        for start, what, opener in hits:
            entry = _innermost(entries, start)
            if not entry:
                continue
            headers = [h for h in enclosing_headers(code, start) if re.match(r"(?:else )?if\b", h)]
            if opener is not None:
                inside = code[opener:_group_extent(code, opener)]
                headers += [h for h in re.findall(r"\bif\s+([^{]*)\{", inside)]
            idents = {i for h in headers for i in re.findall(r"[A-Za-z_][\w.]*", h) if i not in _CONDITION_WORDS}
            if not any(_registers(i, cover_args(entry)) for i in idents):
                out.append("%s: %s: %s over content with no .appCover(...) for the condition that shows it" % (name, entry[1], what))
    return out


def app_cover_wiring_violations(chat_view_source, app_source):
    """The chat asks `ChatCovers.coverUp(chat: covers.anyUp, app: appCoverUp)` and reads the app's fact from
    the environment; RootView owns the app's `ChatCovers` and puts both on the tree."""
    chat = code_of(chat_view_source)
    out = []
    if not re.search(r"@Environment\(\s*\\\.appCoverUp\s*\)", chat):
        out.append("the chat view does not declare @Environment(\\.appCoverUp)")
    uses = [m.start() for m in re.finditer(r"\bApprovalEndVisibility\.cardArea\(", chat)]
    if not uses:
        out.append("the chat view derives the card's area without ApprovalEndVisibility.cardArea(")
    for u in uses:
        args = chat[u:balanced(chat, chat.index("(", u))]
        if not re.search(r"\bcoverUp\s*:\s*ChatCovers\.coverUp\(\s*chat\s*:\s*covers\.anyUp\s*,\s*app\s*:\s*appCoverUp\s*\)", args):
            out.append("cardArea( is not given coverUp: ChatCovers.coverUp(chat: covers.anyUp, app: appCoverUp)")
    spans, codes = _type_spans({"NostromoApp.swift": app_source})
    if "RootView" not in spans:
        return out + ["NostromoApp.swift has no RootView: the scan is stale"]
    _f, start, end, _p = spans["RootView"]
    root = codes["NostromoApp.swift"][start:end]
    if not re.search(r"@StateObject\s+(?:private\s+)?var\s+appCovers\s*=\s*ChatCovers\(\)", root):
        out.append("RootView does not own the app's ChatCovers (@StateObject private var appCovers = ChatCovers())")
    if not re.search(r"\.environment\(\s*\\\.appCovers\s*,\s*appCovers\s*\)", root):
        out.append("RootView does not put .environment(\\.appCovers, appCovers) on its body")
    if not re.search(r"\.environment\(\s*\\\.appCoverUp\s*,\s*appCovers\.anyUp\s*\)", root):
        out.append("RootView does not put .environment(\\.appCoverUp, appCovers.anyUp) on its body")
    return out


def box_place_violations(files):
    """`files`: {file name: source}. The message box is pinned outside the card's visible area: in
    `HostedChatView.swift` `HostedChatComposer(` is drawn once, inside the `footer` property, and `footer`
    is used once, as `.safeAreaInset(edge: .bottom, ...) { footer }`; the tray and the attach button are
    drawn only by `HostedChatComposer.swift`."""
    out = []
    view = code_of(files["HostedChatView.swift"])
    prop = re.search(r"\bvar\s+footer\s*:\s*some\s+View\s*\{", view)
    if not prop:
        out.append("HostedChatView has no `footer` property: the scan is stale")
    else:
        body_end = balanced(view, prop.end() - 1)
        for m in re.finditer(r"\bHostedChatComposer\s*\(", view):
            if not (prop.end() <= m.start() < body_end):
                out.append("HostedChatComposer( is drawn outside the footer property")
        if not re.search(r"\bHostedChatComposer\s*\(", view[prop.end():body_end]):
            out.append("the footer property does not draw the composer: the scan is stale")
        uses = [m for m in re.finditer(r"(?<!QuietReconnect\.)\bfooter\b", view) if m.start() != prop.start() + len("var ")]
        inset = re.compile(r"\.safeAreaInset\(\s*edge:\s*\.bottom\b[^)]*\)\s*\{\s*footer\s*\}")
        if len(uses) != 1 or not inset.search(view):
            out.append("`footer` is used other than once as .safeAreaInset(edge: .bottom, ...) { footer }")
    for name, source in sorted(files.items()):
        code = code_of(source)
        for type_name in ("ComposerImageTray", "ComposerAttachButton"):
            if name != "HostedChatComposer.swift" and re.search(r"\b%s\s*\(" % type_name, code):
                out.append("%s draws %s( (only HostedChatComposer.swift may)" % (name, type_name))
        if name not in ("HostedChatView.swift",) and re.search(r"\bHostedChatComposer\s*\(", code):
            out.append("%s draws HostedChatComposer( (only HostedChatView.swift's footer may)" % name)
    composer = code_of(files["HostedChatComposer.swift"])
    for type_name in ("ComposerImageTray", "ComposerAttachButton"):
        if not re.search(r"\b%s\s*\(" % type_name, composer):
            out.append("HostedChatComposer.swift no longer draws %s: the scan is stale" % type_name)
    return out


CARD = os.path.join(VIEWS, "ApprovalCardView.swift")


def card_area_violations(source):
    """The card's `endMoved()` hands the chat's area to the Kit rule unaltered, and never substitutes
    another rect for a null (or any) area: a missing area means the end is not visible."""
    code = code_of(source)
    out = []
    fn = re.search(r"func\s+endMoved\(\)\s*\{", code)
    if not fn:
        return ["ApprovalCardView has no endMoved(): the scan is stale"]
    body = code[fn.end() - 1:balanced(code, fn.end() - 1)]
    call = re.search(r"ApprovalEndVisibility\.endIsVisible\(\s*marker:\s*markerFrame\s*,\s*textBox:\s*boxFrame\s*,"
                     r"\s*visibleArea:\s*visibleArea\s*\)", body)
    if not call:
        out.append("endMoved() does not call endIsVisible(marker: markerFrame, textBox: boxFrame, visibleArea: visibleArea)")
    if re.search(r"visibleArea\s*\.\s*(?:isNull|isInfinite|isEmpty)\s*\?", code):
        out.append("the card substitutes another rect for a null area (visibleArea.isNull ? ...)")
    if re.search(r"\barea\s*=\s*[^\n]*\bboxFrame\b", code) or re.search(r"\bvisibleArea\s*:\s*area\b", code):
        out.append("the card hands the Kit an `area` of its own, not the chat's visibleArea")
    return out


def resend_cap_violations(rust, swift):
    """The daemon's picture resend cap and the phone's are the same number."""
    r = re.search(r"\bconst\s+ACT_MAX_PICTURE_RESENDS\s*:\s*\w+\s*=\s*(\d+)\s*;", rust)
    s = re.search(r"\bstatic\s+let\s+maxPictureResends\s*(?::\s*Int)?\s*=\s*(\d+)\b", code_of(swift))
    out = []
    if not r:
        out.append("const ACT_MAX_PICTURE_RESENDS was not found in src/ipc/act/primary.rs")
    if not s:
        out.append("static let maxPictureResends was not found in ActSendState.swift")
    if r and s and r.group(1) != s.group(1):
        out.append("the daemon's ACT_MAX_PICTURE_RESENDS (%s) and OutgoingMessage.maxPictureResends (%s) differ"
                   % (r.group(1), s.group(1)))
    return out


def app_view_sources():
    """{file name: source} of every Swift file under iOS/Nostromo (names are unique in this tree)."""
    return dict(app_files())


def app_files():
    out = []
    for dirpath, _dirs, names in os.walk(APP_DIR):
        out.extend((n, os.path.join(dirpath, n)) for n in names if n.endswith(".swift"))
    return sorted((n, _read(p)) for n, p in out)


class RealTreeTests(unittest.TestCase):
    def test_the_stall_card_has_no_hidden_action_and_is_drawn_with_none(self):
        self.assertEqual(hidden_action_violations("ApprovalStallCard.swift", _read(STALL)), [])
        self.assertEqual(stall_card_use_violations(_read(CHAT_VIEW)), [])
        self.assertEqual(conversation_gesture_violations(_read(CHAT_VIEW)), [])

    def test_the_composer_is_drawn_only_when_the_device_may_send(self):
        self.assertEqual(composer_gating_violations(_read(CHAT_VIEW)), [])
        self.assertEqual(notice_violations(_read(CHAT_VIEW)), [])

    def test_stop_is_one_button_shown_only_mid_turn_for_a_device_that_may_send(self):
        self.assertEqual(stop_violations(_read(CHAT_VIEW)), [])

    def test_question_cards_are_handed_the_kits_gates(self):
        self.assertEqual(question_wiring_violations(_read(CHAT_VIEW)), [])
        self.assertEqual(question_card_violations(_read(ASK)), [])
        self.assertEqual(card_use_violations(_read(BLOCKS)), [])

    def test_the_composer_sends_through_the_kits_gate(self):
        self.assertEqual(composer_violations(_read(COMPOSER)), [])

    def test_no_view_writes_to_the_actions_or_logs(self):
        for name, path in (("HostedChatView.swift", CHAT_VIEW), ("HostedChatComposer.swift", COMPOSER),
                           ("OutgoingMessageRow.swift", ROW), ("AskQuestionPrompt.swift", ASK),
                           ("TranscriptBlocks.swift", BLOCKS), ("ApprovalStallCard.swift", STALL),
                           ("ActGrantSheet.swift", GRANT)):
            self.assertEqual(writes_to_actions_violations(name, _read(path)), [], name)
            self.assertEqual(logging_violations(name, _read(path)), [], name)

    def test_the_row_offers_only_what_the_kit_says(self):
        self.assertEqual(row_violations(_read(ROW)), [])

    def test_the_pasteboard_is_touched_only_by_the_explicit_copy_action(self):
        files = app_files()
        self.assertTrue(any("UIPasteboard" in s for _n, s in files), "the scan is stale: no pasteboard use found")
        self.assertEqual(pasteboard_violations(files), [])

    def test_a_picture_comes_in_only_through_the_attach_views_and_never_leaves(self):
        files = app_files()
        self.assertTrue(any("PasteButton" in s for _n, s in files), "the scan is stale: no PasteButton found")
        self.assertTrue(any("drawHierarchy" in s for _n, s in files), "the scan is stale: no capture found")
        self.assertEqual(picture_source_violations(files), [])
        self.assertEqual(attach_violations(_read(ATTACH)), [])

    def test_the_picture_views_have_no_hidden_action_no_log_and_no_write_to_the_actions(self):
        for name, path in (("ComposerAttachButton.swift", ATTACH), ("ComposerImageTray.swift", IMAGE_TRAY),
                           ("ScreenCapture.swift", CAPTURE)):
            self.assertEqual(hidden_action_violations(name, _read(path)), [], name)
            self.assertEqual(logging_violations(name, _read(path)), [], name)
            self.assertEqual(writes_to_actions_violations(name, _read(path)), [], name)

    def test_the_picture_row_and_chip_have_no_hidden_action(self):
        self.assertEqual(hidden_action_violations("OutgoingMessageRow.swift", _read(ROW)), [])
        self.assertEqual(hidden_action_violations("TranscriptBlocks.swift", _read(BLOCKS)), [])

    def test_no_view_loads_the_key(self):
        self.assertEqual(key_loading_violations(app_files()), [])

    def test_the_grant_sheet_waits_for_the_mac_and_never_shows_an_old_fingerprint(self):
        self.assertEqual(grant_violations(_read(GRANT)), [])

    def test_withdraw_asks_first_and_is_offered_only_where_it_works(self):
        self.assertEqual(withdraw_violations(app_files()), [])

    def test_every_cover_in_the_hosted_chats_view_tree_is_registered_with_the_chat(self):
        files = app_view_sources()
        tree = chat_tree(files)
        for name in ("HostedChatView.swift", "HostedChatComposer.swift", "ComposerAttachButton.swift",
                     "OutgoingMessageRow.swift", "ApprovalCardView.swift", "TranscriptBlocks.swift",
                     "DynamicFocusView.swift"):  # the one focus screen's frame (activity sheet) is in the chat's tree
            self.assertIn(name, tree, "the tree walk is stale")
        self.assertEqual(cover_violations(files), [])

    def test_the_chat_view_hands_the_cards_the_area_the_covers_shrink_and_carries_the_covers(self):
        self.assertEqual(chat_cover_wiring_violations(_read(CHAT_VIEW)), [])

    def test_the_app_cover_scope_names_every_type_that_can_be_on_screen_around_a_pushed_chat(self):
        files = app_view_sources()
        types = {t for _f, t, _s, _e in app_cover_scope(files)}
        for needed in ("NostromoApp", "RootView", "PushGate", "ContentView", "SessionsTab", "QueueTab", "FocusListView",
                       "MotherQueueView", "MergedQueueList", "ActGrantPresenter", "ActAlarmBanner", "WithdrawButton",
                       "HostScopePicker", "DeviceSettingsView"):
            self.assertIn(needed, types, "the scope walk is stale")
        for inside_the_chat in ("HostedChatView", "HostedChatComposer", "ComposerAttachButton", "ApprovalCardView",
                                "OutgoingMessageRow"):
            self.assertNotIn(inside_the_chat, types)

    def test_every_presentation_above_or_beside_the_chat_is_registered_with_the_app_covers(self):
        self.assertEqual(app_cover_violations(app_view_sources()), [])

    def test_the_chat_asks_for_the_chat_and_app_covers_and_the_root_provides_the_app_fact(self):
        self.assertEqual(app_cover_wiring_violations(_read(CHAT_VIEW), _read(APP_FILE)), [])

    def test_the_message_box_is_pinned_outside_the_cards_visible_area(self):
        self.assertEqual(box_place_violations(app_view_sources()), [])

    def test_the_card_hands_the_chats_area_to_the_kit_unaltered(self):
        self.assertEqual(card_area_violations(_read(CARD)), [])

    def test_the_phones_picture_resend_cap_is_the_daemons(self):
        self.assertEqual(resend_cap_violations(_read(RUST_PRIMARY), _read(SEND_STATE)), [])


# --------------------------------------------------------------------------
# Screenshot offer (phone-send-screen part 3): take an iOS screenshot, offer to send that screen
# --------------------------------------------------------------------------

# Where a screen is persisted or leaves the app: the offer files write nothing anywhere.
PERSISTS = re.compile(r"\bFileManager\b|\.write\(|\bUserDefaults\.standard\.set\b|\bdefaults\.set\(|\.jpegData\("
                      r"|\.pngData\(|\bUIImageWriteToSavedPhotosAlbum\b|\bKeychain\w*\b|\bURLSession\b")
SENDS = re.compile(r"\.send\(|\bHostedChatActions\b|\bClient\w*Send\w*\b|\bactions\.\w+|\.attach\(")
OFFER_FILES = (("ScreenshotOfferCenter.swift", OFFER_CENTER), ("VisibleScreenRegistry.swift", OFFER_REGISTRY),
               ("ScreenshotOfferBanner.swift", OFFER_BANNER), ("SendScreenSheet.swift", OFFER_SHEET))


def _func_body(code, name):
    m = re.search(r"func %s\([^)]*\)[^{]*\{" % re.escape(name), code)
    if not m:
        return None
    end = balanced(code, m.end() - 1)
    return code[m.end():end] if end > 0 else None


def offer_center_violations(source):
    """The center draws the app's OWN window at the instant of the screenshot (`afterScreenUpdates: false`),
    only after the Kit's one rule says so (`ScreenCaptureEligibility.allows`, fed the setting), and a banner
    already up is taken down BEFORE the new capture so it is never in the picture. It sends nothing and
    keeps nothing: no disk, no Photos, no pasteboard, no log."""
    code = code_of(source)
    out = []
    captures = list(re.finditer(r"\bScreenCapture\.capture\(([^)]*)\)", code))
    if len(captures) != 1:
        out.append("expected one ScreenCapture.capture( call, found %d" % len(captures))
    elif not re.search(r"afterScreenUpdates:\s*false\b", captures[0].group(1)):
        out.append("the capture is not taken with afterScreenUpdates: false")
    eligible = _func_body(code, "eligible")
    if eligible is None:
        out.append("eligible() is missing")
    else:
        if len(re.findall(r"ScreenCaptureEligibility\.allows\(", code)) != 1 or "ScreenCaptureEligibility.allows(" not in eligible:
            out.append("the Kit's ScreenCaptureEligibility.allows is not asked exactly once, in eligible()")
        if "ScreenshotOfferSetting.isOn(" not in eligible:
            out.append("the setting is not part of the rule")
        if not re.search(r"promptUp:[^)]*isChoosing", eligible):
            out.append("a screenshot while the choose sheet is up is not refused")
    taken = _func_body(code, "screenshotTaken")
    if taken is None:
        return out + ["screenshotTaken() is missing"]
    first_capture = re.search(r"\bcapture\(window,", taken)
    guard = re.search(r"guard\b[^\n]*", taken)
    if not first_capture or not guard or "eligible()" not in guard.group(0) or guard.start() > first_capture.start():
        out.append("a capture can happen before the eligibility rule is asked")
    if not re.search(r"guard\s+mine\s*==\s*generation\s*,\s*eligible\(\)", taken):
        out.append("the capture after a banner left does not ask the rule again")
    dismiss = re.search(r"offers\.dismiss\(\)", taken)
    sleep = re.search(r"Task\.sleep\(", taken)
    if not dismiss or not sleep or dismiss.start() > sleep.start() or sleep.start() > taken.rfind("capture(window,"):
        out.append("a banner already up is not taken down and given time to leave before the new capture")
    if "offers.bannerUp" not in taken:
        out.append("a banner being up (an offer or a notice) is not what triggers the take-down")
    if not re.search(r"guard\b[^\n]*\bwindowMayOffer\(window\)", taken) or "ScreenCaptureEligibility.windowMayOffer(" not in code \
            or not re.search(r"isKeyWindow:\s*\$0\.isKeyWindow\b", code):
        out.append("a window that is not the key window of the scene in front can still answer a screenshot")
    if not re.search(r"deinit\s*\{[^}]*\bnotifications\.removeObserver\(", code) or "NotificationCenter.default.removeObserver" in code:
        out.append("the center does not remove its observer from the center it was given")
    out += ["the center sends: %r" % m.group(0) for m in SENDS.finditer(code)]
    out += ["the center writes or persists: %r" % m.group(0) for m in PERSISTS.finditer(code)]
    out += ["the center touches the photo library: %r" % m.group(0) for m in PHOTO_LIBRARY.finditer(code)]
    out += ["the center touches the pasteboard: %r" % m.group(0) for m in PASTEBOARD.finditer(code)]
    return out


def offer_view_violations(name, source):
    """Banner and sheet: no hidden gesture, no log, no pasteboard, nothing sent, nothing persisted, and
    both of the banner's buttons are plain visible buttons."""
    code = code_of(source)
    out = hidden_action_violations(name, source) + logging_violations(name, source)
    out += ["%s touches the pasteboard: %r" % (name, m.group(0)) for m in PASTEBOARD.finditer(code)]
    out += ["%s sends: %r" % (name, m.group(0)) for m in SENDS.finditer(code)]
    out += ["%s persists: %r" % (name, m.group(0)) for m in PERSISTS.finditer(code)]
    if name == "ScreenshotOfferBanner.swift":
        if not re.search(r"Button\(ScreenshotOfferCopy\.choose\)\s*\{\s*offers\.choose\(\)\s*\}", code):
            out.append("the banner has no visible Choose… button")
        if not re.search(r"Button\s*\{\s*offers\.dismiss\(\)\s*\}\s*label:\s*\{[^}]*xmark", code):
            out.append("the banner has no visible Dismiss (xmark) button")
        if "UIAccessibility.post(notification: .announcement" not in code:
            out.append("the banner posts no VoiceOver announcement")
        if re.search(r"\boffers\.(?!choose\b|dismiss\b|clearNotice\b|offer\b|notice\b)\w+", code):
            out.append("the banner does more than choose, dismiss and clear its notice")
    if name == "SendScreenSheet.swift":
        if not re.search(r"Button\(ScreenshotOfferCopy\.continueInChat\)", code) or "onContinue(" not in code:
            out.append("the sheet has no Continue in chat button that hands the choice on")
        if not re.search(r"\.disabled\(\s*!\s*destinations\.contains\s*\{\s*\$0\.id\s*==\s*selection\s*\}\s*\)", code):
            out.append("Continue in chat is not off until a session is selected")
        if not re.search(r"Button\(ScreenshotOfferCopy\.cancel,\s*action:\s*onCancel\)", code):
            out.append("the sheet has no Cancel")
        if not re.search(r"UIImage\(data:\s*picture\.data\)", code):
            out.append("the sheet does not show the prepared picture itself (the 168 px thumbnail is not what he reads)")
    return out


def screen_report_violations(sources):
    """`sources`: file name -> source. Each root view reports what it shows, so the Kit's rule can see a
    work host's rows, a chat's host, Fred, Teri and Settings."""
    wanted = {
        "FredView.swift": r"\.reportsScreen\(\.primaryTab\(\.fred\)\)",
        "TeriView.swift": r"\.reportsScreen\(\.primaryTab\(\.teri\)\)",
        "FocusListView.swift": r"\.reportsScreen\(\.list\(hosts:\s*Set\(sections\.filter\s*\{\s*!\$0\.host\.isPrimary\s*\}"
                               r"\.map\(\\\.host\.name\)\),\s*includesPrimary:\s*sections\.contains\s*\{\s*\$0\.host\.isPrimary\s*\}\)\)",
        "MergedQueueList.swift": r"\.reportsScreen\(\.list\(hosts:\s*Set\(rows\.compactMap\(\\\.host\)\),\s*includesPrimary:",
        "MotherQueueView.swift": r"\.reportsScreen\(store\.canMutate\s*\?",
        "PerriView.swift": r"\.reportsScreen\(VisibleScreen\.perri\(",
        "HostedChatView.swift": r"\.reportsScreen\(\.chat\(host:\s*host\)\)",
        "DeviceSettingsView.swift": r"\.reportsScreen\(\.settings\)",
        # The paired machine's focus screen: its own content, as the Queue tab reports it; never per tab.
        "DynamicFocusView.swift": r"\.reportsScreen\(\.list\(hosts:\s*\[\],\s*includesPrimary:\s*true\)\)",
    }
    out = []
    for name, pattern in wanted.items():
        if not re.search(pattern, code_of(sources[name])):
            out.append("%s does not report what it shows" % name)
    if not re.search(r"\.reportsPrompt\(covers\.anyUp\)", code_of(sources["HostedChatView.swift"])):
        out.append("the chat does not report the prompts it presents")
    return out


def shown_host_report_violations(sources):
    """`sources`: file name -> source. The primary is reported BY IDENTITY (`includesPrimary` / the
    Kit's `perri(satellites:primaryHasContent:)`), never under the app's display label: `HostNames.primary`
    is "This Mac", which to an agent on another host reads as that host's own Mac. So no argument of a
    `.reportsScreen(`, no `VisibleScreen` construction, no `.withShownHosts(` and no `.satellite(` may
    name it or its literal."""
    out = []
    forbidden = re.compile(r"\bHostNames\.primary\b|\"This Mac\"")
    openers = re.compile(r"\.reportsScreen\(|\bVisibleScreen\s*\.\s*\w+\(|\.withShownHosts\(|\.satellite\(")
    for name, source in sorted(sources.items()):
        code = code_of(source)
        for m in openers.finditer(code):
            end = balanced(code, m.end() - 1)
            if end == -1:
                continue
            if forbidden.search(code[m.start():end]):
                out.append("%s reports the display label for the primary: %s" % (name, " ".join(code[m.start():end].split())[:90]))
    return out


def offer_root_violations(source):
    """NostromoApp.swift: the Fred and Teri tabs are refused whatever their views reported; the picture
    reaches a chat's tray only from the hand-off watcher, once the chat can answer; opening the chat is
    the approval route's own (`openSessionChat`)."""
    code = code_of(source)
    out = []
    if not re.search(r"promptUp:\s*promptUp\(\)\s*\|\|\s*tab\s*==\s*\.fred\s*\|\|\s*tab\s*==\s*\.teri", code):
        out.append("the Fred and Teri tabs are not refused at the root")
    if len(re.findall(r"\.attach\(", code)) != 1:
        out.append("expected the picture to be attached in exactly one place")
    watcher = re.search(r"struct ScreenshotHandoffWatcher\b[^{]*\{", code)
    if not watcher:
        return out + ["ScreenshotHandoffWatcher is missing"]
    body = code[watcher.end():balanced(code, watcher.end() - 1)]
    if "attach: { actions.attach($0) }" not in body or not re.search(r"offers\.deliver\(availability:\s*actions\.attachAvailability\b", body):
        out.append("the picture is attached other than by the hand-off watcher after the chat can answer")
    if not re.search(r"set:\s*\{\s*if\s+!\$0\s*,\s*offers\.offer\.isChoosing\s*\{\s*offers\.dismiss\(\)\s*\}\s*\}", code):
        out.append("the choose sheet's setter drops the picture when Continue closes the sheet (only a sheet still choosing is a dismissal)")
    if not re.search(r"\.appCover\(offers\.offer\.isChoosing\)", code):
        out.append("the choose sheet is not registered as a cover")
    if not re.search(r"offers\.continueInChat\(destination\.target\)\s*openChat\(", code):
        out.append("Continue does not hand the picture to the chosen chat and open it")
    if "ScreenshotOfferBanner(offers: offers)" not in code or ".overlay(alignment: .top)" not in code:
        out.append("the banner is not an overlay at the top of the app root")
    if not re.search(r"\.appCover\(bannerUp\)", code) or not re.search(r"if\s+bannerUp\s*\{\s*ScreenshotOfferBanner", code):
        out.append("the banner is not registered as a cover, or is drawn without the condition that shows it")
    return out


# Each fact `screenshotPromptUp` hands the Kit's `ScreenCaptureEligibility.promptUp`, with the live state it reads.
PROMPT_FACTS = (
    ("unlocking", r"store\.actSession\.state\s*==\s*\.unlocking"),
    ("faceIDPromptUp", r"store\.actSession\.allowPromptUp"),
    ("grantOffered", r"store\.deviceActStore\.actionableOffer\s*!=\s*nil"),
    ("pairingConfirmation", r"session\.pendingLink\s*!=\s*nil"),
    ("decisionSheet", r"decisionSheetUp"),
    ("pushItemTapped", r"session\.push\?\.tapped\s*!=\s*nil"),
    ("denySheet", r"session\.denyRequest\s*!=\s*nil"),
)


def screenshot_prompt_violations(source):
    """NostromoApp.swift: the screenshot offer's prompt fact is the Kit's `promptUp` fed EVERY fact from
    live state (no constant, none dropped), and the offer presenter is handed that property."""
    code = code_of(source)
    out = []
    if not re.search(r"promptUp:\s*\{\s*screenshotPromptUp\s*\}", code):
        out.append("the screenshot offer presenter is not handed `promptUp: { screenshotPromptUp }`")
    prop = re.search(r"\bvar\s+screenshotPromptUp\s*:\s*Bool\s*\{", code)
    if not prop:
        return out + ["screenshotPromptUp is missing"]
    body = code[prop.end():balanced(code, prop.end() - 1)]
    call = re.search(r"\bScreenCaptureEligibility\.promptUp\(", body)
    if not call:
        return out + ["screenshotPromptUp does not ask ScreenCaptureEligibility.promptUp("]
    args = body[call.end() - 1:balanced(body, call.end() - 1)]
    for label, expression in PROMPT_FACTS:
        if not re.search(r"\b%s:\s*%s\s*(?:,|\)|$)" % (label, expression), args):
            out.append("screenshotPromptUp does not pass %s: from its live state (%s)" % (label, expression))
    if len(re.findall(r"\b\w+:", args)) != len(PROMPT_FACTS):
        out.append("screenshotPromptUp passes a fact the rule does not list")
    decision = re.search(r"\bvar\s+decisionSheetUp\s*:\s*Bool\s*\{", code)
    if not decision or "store.pendingDecisions" not in code[decision.end():balanced(code, decision.end() - 1)]:
        out.append("decisionSheetUp does not read the store's pending decisions")
    return out


def attach_callers_violations(files):
    """`files`: (name, source). A picture is put in a tray (`.attach(`) only by the attach button and the
    app root's hand-off watcher."""
    out = []
    for name, source in files:
        if name in ("ComposerAttachButton.swift", "NostromoApp.swift"):
            continue
        out += ["%s calls %r" % (name, m.group(0)) for m in re.finditer(r"\.attach\(", code_of(source))
                if name != "TranscriptView.swift"]  # the primary's transcript store attaches a tag, not a picture
    return out


# --------------------------------------------------------------------------
# Bites: each rule fails on a mutation of the real file
# --------------------------------------------------------------------------

def mutate(path, old, new, count=1):
    real = _read(path)
    assert old in real, "stale mutation: %r not in %s" % (old, path)
    mutated = real.replace(old, new, count)
    assert mutated != real
    return mutated


class ScannerTests(unittest.TestCase):
    def test_expression_reads_a_call_closures_and_the_modifier_chain(self):
        code = 'Button("a") {\n  x()\n} label: {\n  Text("b")\n}\n.font(.caption)\n.disabled(!ok)\nlet next = 1'
        self.assertTrue(expression_at(code, 0).endswith(".disabled(!ok)"))

    def test_enclosing_headers_name_the_if_and_the_else(self):
        code = "if a == .ok {\n  X()\n} else if b {\n  Y()\n} else {\n  Z()\n}"
        self.assertEqual(enclosing_headers(code, code.index("X(")), ["if a == .ok"])
        self.assertEqual(enclosing_headers(code, code.index("Y(")), ["else if b"])
        self.assertEqual(enclosing_headers(code, code.index("Z(")), ["else"])

    def test_braces_in_strings_do_not_count(self):
        code = 'if a == .ok {\n  Text("}")\n  X()\n}'
        self.assertEqual(enclosing_headers(code, code.index("X(")), ["if a == .ok"])

    def test_comments_are_dropped_but_urls_in_strings_are_kept(self):
        self.assertEqual(code_of('a // b\nlet u = "http://x"'), 'a \nlet u = "http://x"')


class StallCardBitesTests(unittest.TestCase):
    def test_bites_on_each_hidden_action_added_to_the_card(self):
        real = _read(STALL)
        for bad in (".contextMenu { }", '.accessibilityAction(named: "Approve") { }', ".swipeActions { }",
                    ".keyboardShortcut(.return)", ".onTapGesture { }", ".onLongPressGesture { }",
                    ".simultaneousGesture(g)", ".onKeyPress(.return) { .handled }", ".onExitCommand { }"):
            mutated = real.replace(".accessibilityElement(children: .combine)",
                                   ".accessibilityElement(children: .combine)\n        " + bad)
            self.assertNotEqual(mutated, real)
            self.assertTrue(hidden_action_violations("ApprovalStallCard.swift", mutated), bad)

    def test_a_comment_naming_one_is_not_one(self):
        self.assertEqual(hidden_action_violations("ApprovalStallCard.swift", _read(STALL) + "\n// no .contextMenu\n"), [])

    def test_bites_on_a_hidden_action_where_the_chat_view_draws_the_card(self):
        for bad in (".onTapGesture { }", ".contextMenu { }", '.accessibilityAction(named: "x") { }', ".swipeActions { }"):
            mutated = mutate(CHAT_VIEW, "ApprovalStallCard(stall: stall, host: host, gate: chat.approvalsGate, place: place)",
                             "ApprovalStallCard(stall: stall, host: host, gate: chat.approvalsGate, place: place)\n                        " + bad)
            self.assertTrue(stall_card_use_violations(mutated), bad)

    def test_bites_on_a_hidden_action_on_the_block_around_the_card(self):
        real = _read(CHAT_VIEW)
        anchor = "ApprovalStallCard(stall: stall, host: host, gate: chat.approvalsGate, place: place)\n                        }\n                    }"
        self.assertIn(anchor, real)
        for bad in (".onTapGesture { }", ".contextMenu { }"):
            mutated = real.replace(anchor, anchor + "\n                    " + bad)
            self.assertNotEqual(mutated, real)
            self.assertTrue(stall_card_use_violations(mutated), bad)

    def test_bites_when_the_card_is_no_longer_drawn(self):
        self.assertTrue(stall_card_use_violations("let x = 1"))


class ConversationGestureBitesTests(unittest.TestCase):
    GESTURE = ".simultaneousGesture(DragGesture().updating($dragging) { _, state, _ in state = true })"

    def test_the_finger_down_gesture_passes(self):
        self.assertIn(self.GESTURE, _read(CHAT_VIEW))
        self.assertEqual(conversation_gesture_violations(_read(CHAT_VIEW)), [])

    def test_bites_on_a_tap_gesture_on_the_conversation(self):
        for bad in (".onTapGesture { }", ".gesture(TapGesture().onEnded { })", ".highPriorityGesture(g)",
                    ".onLongPressGesture { }", ".simultaneousGesture(TapGesture())"):
            mutated = mutate(CHAT_VIEW, self.GESTURE, self.GESTURE + "\n                    " + bad)
            self.assertTrue(conversation_gesture_violations(mutated), bad)

    def test_bites_when_the_drag_gesture_is_swapped_for_a_tap(self):
        mutated = mutate(CHAT_VIEW, self.GESTURE, ".simultaneousGesture(TapGesture().updating($dragging) { _, state, _ in state = true })")
        self.assertTrue(conversation_gesture_violations(mutated))

    def test_bites_on_an_on_ended_or_on_changed(self):
        for bad in (".simultaneousGesture(DragGesture().updating($dragging) { _, state, _ in state = true }.onEnded { _ in })",
                    ".simultaneousGesture(DragGesture().updating($dragging) { _, state, _ in state = true }.onChanged { _ in })"):
            mutated = mutate(CHAT_VIEW, self.GESTURE, bad)
            self.assertTrue(conversation_gesture_violations(mutated), bad)
        self.assertTrue(conversation_gesture_violations(
            mutate(CHAT_VIEW, self.GESTURE, self.GESTURE + "\n                    .onEnded { _ in }")))

    def test_bites_on_an_extra_statement_in_the_updating_closure(self):
        for bad in ("{ _, state, _ in state = true; dismissKeyboard() }", "{ _, state, _ in state = true\n scrolled = true }",
                    "{ _, state, _ in state = false }", "{ value, state, _ in state = true; _ = value }"):
            mutated = mutate(CHAT_VIEW, "{ _, state, _ in state = true }", bad)
            self.assertTrue(conversation_gesture_violations(mutated), bad)

    def test_a_gesture_named_in_a_comment_is_not_one(self):
        self.assertEqual(conversation_gesture_violations(_read(CHAT_VIEW) + "\n// .onTapGesture { }\n"), [])


class ComposerGatingBitesTests(unittest.TestCase):
    def test_bites_when_the_composer_is_drawn_regardless_of_can_send(self):
        real = _read(CHAT_VIEW)
        mutated = real.replace("if kind == .box {", "if true {")
        self.assertNotEqual(mutated, real)
        self.assertTrue(composer_gating_violations(mutated))

    def test_bites_when_the_composer_moves_out_of_the_branch(self):
        mutated = mutate(CHAT_VIEW, "        if kind == .box {\n            HostedChatComposer(actions: actions, draft: actions.composerDraft, host: host, hostEgress: hostEgress,\n                               onFocusChange: { composerFocused = $0 })",
                         "        HostedChatComposer(actions: actions, draft: actions.composerDraft, host: host, hostEgress: hostEgress,\n                               onFocusChange: { composerFocused = $0 })\n        if kind == .box {")
        self.assertTrue(composer_gating_violations(mutated))

    def test_bites_when_the_composer_is_in_the_else_branch_or_the_test_is_inverted(self):
        real = _read(CHAT_VIEW)
        self.assertTrue(composer_gating_violations(real.replace("if kind == .box {", "if kind != .box {")))
        # A box drawn for any state the Kit refuses (.watch, .noAct, .notAccepted, .focusClosed) bites.
        for refused in (".watch", ".noAct", ".focusClosed", ".notAccepted(host: host)"):
            self.assertTrue(composer_gating_violations(
                real.replace("} else if kind == .suspendedBox {", "} else if availability == %s {" % refused)), refused)
        self.assertTrue(composer_gating_violations(
            real.replace("let kind = QuietReconnect.footer(availability: availability,",
                         "let kind = QuietReconnect.footer(availability: .ok,")))

    def test_bites_on_a_notice_that_loses_the_phase_or_the_serves_act_flag(self):
        real = _read(CHAT_VIEW)
        for old in ("phase: chat.phase,", "primaryServesAct: actions.primaryServesAct", "actDisabledReason: actStore.actDisabledReason,"):
            self.assertIn(old, real)
            self.assertTrue(notice_violations(real.replace(old, "", 1)), old)


class StopBitesTests(unittest.TestCase):
    def test_bites_on_a_stop_that_is_always_drawn(self):
        real = _read(CHAT_VIEW)
        self.assertTrue(stop_violations(real.replace("if showsStop {", "if true {")))
        self.assertTrue(stop_violations(real.replace("if showsStop {", "if showsStop || true {")))

    def test_bites_when_mid_turn_is_dropped_from_the_gate_even_if_it_is_named_elsewhere(self):
        real = _read(CHAT_VIEW)
        self.assertIn("chat.sessionState == .midTurn", real)
        mutated = real.replace("actions.canSend == .ok && chat.sessionState == .midTurn", "actions.canSend == .ok")
        self.assertNotEqual(mutated, real)
        self.assertTrue(stop_violations(mutated + "\n    private var elsewhere: Bool { chat.sessionState == .midTurn }\n"))
        self.assertTrue(stop_violations(mutated.replace("chat.sessionState == .midTurn", "chat.sessionState != .midTurn")))

    def test_bites_when_can_send_is_dropped_from_the_gate(self):
        real = _read(CHAT_VIEW)
        self.assertTrue(stop_violations(real.replace("actions.canSend == .ok && chat.sessionState == .midTurn", "chat.sessionState == .midTurn")))
        self.assertTrue(stop_violations(real.replace("actions.canSend == .ok &&", "actions.canSend != .watch &&")))

    def test_bites_on_an_escape_or_any_shortcut_on_stop(self):
        real = _read(CHAT_VIEW)
        for bad in (".keyboardShortcut(.escape, modifiers: [])", ".keyboardShortcut(.cancelAction)", ".onKeyPress(.escape) { .handled }",
                    ".contextMenu { }", '.accessibilityAction(named: "Stop") { }'):
            mutated = real.replace("""Button("Stop") { actions.stop(turnId: runningTurnId) }""",
                                   """Button("Stop") { actions.stop(turnId: runningTurnId) }\n                        """ + bad)
            self.assertNotEqual(mutated, real)
            self.assertTrue(stop_violations(mutated), bad)

    def test_bites_on_a_second_stop_call_outside_the_button(self):
        self.assertTrue(stop_violations(_read(CHAT_VIEW) + "\nfunc f() { actions.stop(turnId: nil) }\n"))


class QuestionBitesTests(unittest.TestCase):
    def test_bites_when_the_chat_view_hands_the_cards_a_literal_or_drops_a_gate(self):
        real = _read(CHAT_VIEW)
        for old, new in (("canAnswer: actions.canSend == .ok,", "canAnswer: true,"),
                         ("inFlight: { actions.answerInFlight($0) },", "inFlight: { _ in false },"),
                         ("unlocking: actions.isUnlocking,", "unlocking: false,")):
            self.assertIn(old, real)
            self.assertTrue(question_wiring_violations(real.replace(old, new)), old)

    def test_bites_on_choice_buttons_that_are_never_disabled(self):
        real = _read(ASK)
        old = ".disabled(!HostedQuestionDisplay.tappable(display, unlocking: context.unlocking))"
        self.assertIn(old, real)
        self.assertTrue(question_card_violations(real.replace(old, "")))
        self.assertTrue(question_card_violations(real.replace(old, ".disabled(false)")))
        self.assertTrue(question_card_violations(real.replace("unlocking: context.unlocking", "unlocking: false")))

    def test_bites_on_an_answer_sent_with_a_different_index_or_label(self):
        real = _read(ASK)
        old = "context.answer(key, QuestionOption(index: index, label: option.label))"
        self.assertIn(old, real)
        for new in ("context.answer(key, QuestionOption(index: 0, label: option.label))",
                    "context.answer(key, QuestionOption(index: index + 1, label: option.label))",
                    "context.answer(key, QuestionOption(index: index, label: options[0].label))",
                    "context.answer(key, QuestionOption(index: index, label: \"Yes\"))"):
            self.assertTrue(question_card_violations(real.replace(old, new)), new)

    def test_bites_when_the_index_is_not_the_cards_enumeration(self):
        real = _read(ASK)
        old = "ForEach(Array(options.enumerated()), id: \\.offset) { index, option in"
        self.assertIn(old, real)
        self.assertTrue(question_card_violations(real.replace(old, "ForEach(options, id: \\.label) { option in\n                    let index = 0")))

    def test_bites_when_the_card_loses_the_in_flight_state(self):
        real = _read(ASK)
        self.assertTrue(question_card_violations(real.replace(", inFlight: context.inFlight(key)", "")))

    def test_bites_on_a_gesture_or_menu_on_a_choice_or_on_the_card(self):
        real = _read(ASK)
        old = ".disabled(!HostedQuestionDisplay.tappable(display, unlocking: context.unlocking))"
        for bad in (".onTapGesture { }", ".contextMenu { }", ".keyboardShortcut(.return)"):
            self.assertTrue(question_card_violations(real.replace(old, old + "\n                    " + bad)), bad)
        blocks = _read(BLOCKS)
        self.assertIn("HostedQuestionCard(", blocks)
        mutated = blocks.replace("context: hosted, device: ownDeviceName ?? \"device\")",
                                 "context: hosted, device: ownDeviceName ?? \"device\")\n                    .onTapGesture { }")
        self.assertNotEqual(mutated, blocks)
        self.assertTrue(card_use_violations(mutated))


class ComposerBitesTests(unittest.TestCase):
    def test_bites_on_a_send_that_is_never_disabled(self):
        real = _read(COMPOSER)
        old = ".disabled(!sendEnabled || suspended)"
        self.assertIn(old, real)
        self.assertTrue(composer_violations(real.replace(old, "")))
        self.assertTrue(composer_violations(real.replace(old, ".disabled(false)")))

    def test_bites_when_send_ignores_in_flight_or_the_prompt(self):
        real = _read(COMPOSER)
        for old, new in (("sendInFlight: actions.sendInFlight", "sendInFlight: false"),
                         ("unlocking: actions.isUnlocking", "unlocking: false"),
                         ("draft: draft.text", 'draft: "x"')):
            self.assertIn(old, real)
            self.assertTrue(composer_violations(real.replace(old, new)), old)
        self.assertTrue(composer_violations(real.replace("ComposerRules.sendEnabled(", "ComposerRules.canSend(")))

    def test_bites_on_a_wrong_or_ungated_shortcut(self):
        real = _read(COMPOSER)
        old = ".keyboardShortcut(focused ? KeyboardShortcut(.return, modifiers: .command) : nil)"
        self.assertIn(old, real)
        for new in (".keyboardShortcut(.return, modifiers: .command)",
                    ".keyboardShortcut(focused ? KeyboardShortcut(.escape, modifiers: .command) : nil)",
                    ".keyboardShortcut(focused ? KeyboardShortcut(.return, modifiers: []) : nil)",
                    ".keyboardShortcut(.defaultAction)", ""):
            self.assertTrue(composer_violations(real.replace(old, new)), new)
        self.assertTrue(composer_violations(real.replace(".focused($focused)", "")))
        self.assertTrue(composer_violations(real + "\n.keyboardShortcut(.escape)\n"))

    def test_bites_on_print_of_the_draft_and_on_writes(self):
        real = _read(COMPOSER)
        for bad in ("print(actions.draft)", "NSLog(\"%@\", actions.draft)", "Logger().info(\"\\(actions.draft)\")", "dump(actions)"):
            self.assertTrue(composer_violations(real + "\nfunc f() { %s }\n" % bad), bad)
            self.assertTrue(logging_violations("HostedChatView.swift", "func f() { %s }" % bad), bad)
        self.assertTrue(composer_violations(real + "\nfunc f() { actions.draft = \"x\" }\n"))
        self.assertTrue(composer_violations(real + "\nfunc f() { _ = $actions.messages }\n"))

    def test_property_writes_in_other_views_are_found(self):
        for bad in ("actions.draft = message.text", "actions.draft += message.text", "actions.stopProgress = nil",
                    "_ = $actions.draft"):
            self.assertTrue(writes_to_actions_violations("OutgoingMessageRow.swift", _read(ROW) + "\nfunc f() { %s }\n" % bad), bad)
        self.assertEqual(writes_to_actions_violations("OutgoingMessageRow.swift", _read(ROW) + "\nfunc f() { if actions.draft == \"\" { } }\n"), [])


class RowBitesTests(unittest.TestCase):
    def test_bites_on_retry_or_copy_shown_regardless(self):
        real = _read(ROW)
        for flag in ("showsRetry", "showsCopy"):
            old = "if controls.%s {" % flag
            self.assertIn(old, real)
            self.assertTrue(row_violations(real.replace(old, "if true {")), flag)

    def test_bites_when_retry_ignores_the_kit(self):
        real = _read(ROW)
        self.assertTrue(row_violations(real.replace("canRetry: actions.canRetry(message)", "canRetry: true")))

    def test_bites_when_dismiss_discards_without_asking(self):
        real = _read(ROW)
        old = "if controls.dismissNeedsConfirmation { confirmingDismiss = true } else { actions.discard(id: message.id) }"
        self.assertIn(old, real)
        self.assertTrue(row_violations(real.replace(old, "actions.discard(id: message.id)")))
        self.assertTrue(row_violations(real.replace("controls.dismissNeedsConfirmation", "false")))

    def test_bites_on_the_row_reading_the_draft_or_a_hidden_action(self):
        real = _read(ROW)
        self.assertTrue(row_violations(real + "\nextension X { func f() { actions.retry(id: message.id) } }\n"))
        self.assertTrue(row_violations(real.replace(".accessibilityElement(children: .contain)",
                                                    ".accessibilityElement(children: .contain)\n        .contextMenu { }")))


class PasteboardBitesTests(unittest.TestCase):
    def files(self, **overrides):
        base = dict(app_files())
        base.update(overrides)
        return sorted(base.items())

    def test_the_real_copy_action_passes_and_is_found(self):
        self.assertEqual(pasteboard_violations(self.files()), [])

    def test_bites_on_the_pasteboard_in_another_file(self):
        for name, source in (("HostedChatComposer.swift", _read(COMPOSER)), ("HostedChatView.swift", _read(CHAT_VIEW)),
                             ("AskQuestionPrompt.swift", _read(ASK))):
            self.assertTrue(pasteboard_violations(self.files(**{name: source + "\nfunc f() { UIPasteboard.general.string = actions.draft }\n"})), name)

    def test_the_perri_link_copy_is_the_only_other_place_and_copies_only_the_url(self):
        real = _read(os.path.join(APP_DIR, "Views", "PerriLinkCopy.swift"))
        self.assertEqual(pasteboard_violations(self.files()), [])
        self.assertTrue(pasteboard_violations(self.files(**{"PerriLinkCopy.swift": real + "\nfunc leak() { UIPasteboard.general.string = x }\n"})))
        self.assertTrue(pasteboard_violations(self.files(**{"PerriLinkCopy.swift": real.replace("url.absoluteString", "title")})))
        self.assertTrue(pasteboard_violations(self.files(**{"PerriView.swift": "func f() { UIPasteboard.general.string = u }"})))

    def test_the_diagnostics_copy_is_allowed_only_in_its_function_and_copies_only_its_text(self):
        real = _read(os.path.join(APP_DIR, "Diagnostics", "DiagController.swift"))
        self.assertEqual(pasteboard_violations(self.files()), [])
        self.assertTrue(pasteboard_violations(self.files(**{"DiagController.swift": real + "\nfunc leak() { UIPasteboard.general.string = x }\n"})))
        self.assertTrue(pasteboard_violations(self.files(**{"DiagController.swift": real.replace("identifier: text]", "identifier: draft]")})))
        self.assertTrue(pasteboard_violations(self.files(**{"DiagnosticsOther.swift": "func f() { UIPasteboard.general.string = u }"})))

    def test_bites_on_the_pasteboard_outside_the_copy_function(self):
        mutated = _read(ROW) + "\nextension OutgoingMessageRow { func leak() { UIPasteboard.general.string = message.text } }\n"
        self.assertTrue(pasteboard_violations(self.files(**{"OutgoingMessageRow.swift": mutated})))

    def test_bites_when_copy_is_called_from_something_else(self):
        real = _read(ROW)
        self.assertTrue(pasteboard_violations(self.files(**{"OutgoingMessageRow.swift": real.replace(
            "Button(ActCopy.copy) { copyText() }", "Button(ActCopy.copy) { }")})))
        self.assertTrue(pasteboard_violations(self.files(**{"OutgoingMessageRow.swift": real.replace(
            "Button(ActCopy.retry) { actions.retry(id: message.id) }", "Button(ActCopy.retry) { copyText() }")})))
        self.assertTrue(pasteboard_violations(self.files(**{"OutgoingMessageRow.swift": real.replace(
            "        .confirmationDialog(", "        .onAppear { copyText() }\n        .confirmationDialog(")})))

    def test_bites_on_other_ways_to_share_the_text(self):
        for bad in ("ShareLink(item: message.text)", "x.copyable([message.text])", "UIActivityViewController(activityItems: [t], applicationActivities: nil)"):
            self.assertTrue(pasteboard_violations(self.files(**{"OutgoingMessageRow.swift": _read(ROW) + "\nlet v = %s\n" % bad})), bad)


class PictureBitesTests(unittest.TestCase):
    def files(self, **overrides):
        base = dict(app_files())
        base.update(overrides)
        return sorted(base.items())

    def test_bites_on_a_paste_button_a_picker_or_a_capture_in_another_file(self):
        for name, source, bad in (
                ("HostedChatComposer.swift", _read(COMPOSER), "PasteButton(supportedContentTypes: [.image]) { _ in }"),
                ("HostedChatView.swift", _read(CHAT_VIEW), "x.photosPicker(isPresented: $p, selection: $s)"),
                ("OutgoingMessageRow.swift", _read(ROW), "PhotosPicker(selection: $s) { Text(\"x\") }"),
                ("ComposerAttachButton.swift", _read(ATTACH), "w.drawHierarchy(in: b, afterScreenUpdates: true)"),
                ("TranscriptBlocks.swift", _read(BLOCKS), "w.drawHierarchy(in: b, afterScreenUpdates: true)")):
            self.assertTrue(picture_source_violations(self.files(**{name: source + "\nlet v = %s\n" % bad})), name)

    def test_bites_on_a_write_to_the_photo_library_or_a_library_permission(self):
        real = _read(ATTACH)
        for bad in ("UIImageWriteToSavedPhotosAlbum(i, nil, nil, nil)", "PHPhotoLibrary.shared()",
                    "x.photosPicker(isPresented: $p, selection: $s, photoLibrary: .shared())"):
            self.assertTrue(picture_source_violations(self.files(**{"ComposerAttachButton.swift": real + "\nlet v = %s\n" % bad})), bad)

    def test_bites_on_the_pasteboard_in_the_attach_views(self):
        for name, source in (("ComposerAttachButton.swift", _read(ATTACH)), ("ScreenCapture.swift", _read(CAPTURE))):
            self.assertTrue(pasteboard_violations(self.files(**{name: source + "\nlet v = UIPasteboard.general.image\n"})), name)

    def test_bites_when_attach_is_shown_without_the_capability(self):
        real = _read(ATTACH)
        condition = "if PictureRules.offersAttach(hostEgress: hostEgress, attach: actions.attachAvailability) {"
        self.assertIn(condition, real, "the scan is stale: the attach condition moved")
        self.assertEqual(attach_violations(real), [])
        self.assertTrue(attach_violations(real.replace(condition, "if true {")))
        self.assertTrue(attach_violations(real.replace(condition, "if actions.attachAvailability == .ok {")),
                        "the capability alone is not enough: a work host must not be offered pictures")
        self.assertTrue(attach_violations(real.replace(
            condition, "if PictureRules.offersAttach(hostEgress: .personal, attach: .ok) {")))
        self.assertTrue(attach_violations(real.replace(".disabled(actions.sendInFlight)", "")))

    def test_bites_when_the_capture_is_taken_before_the_popover_closed(self):
        real = _read(ATTACH)
        self.assertTrue(attach_violations(real.replace(
            "thisScreen: { pending = .screen; showingMenu = false },",
            "thisScreen: { captureScreen(); showingMenu = false },")))
        self.assertTrue(attach_violations(real.replace(".onDisappear(perform: popoverDismissed)", "")))
        self.assertTrue(attach_violations(real + "\nextension ComposerAttachButton { func f(w: UIWindow) { _ = ScreenCapture.capture(window: w) } }\n"))

    def test_bites_on_a_hidden_way_to_attach(self):
        real = _read(ATTACH)
        for bad in (".contextMenu { }", ".onLongPressGesture { }", ".onDrop(of: [], isTargeted: nil) { _, _ in true }",
                    ".keyboardShortcut(\"v\", modifiers: .command)", ".onTapGesture { }"):
            self.assertTrue(hidden_action_violations("ComposerAttachButton.swift", real + "\nlet v = x%s\n" % bad), bad)
        tray = _read(IMAGE_TRAY)
        self.assertTrue(hidden_action_violations("ComposerImageTray.swift", tray + "\nlet v = x.contextMenu { }\n"))

    def test_bites_on_a_log_of_a_picture(self):
        for name, source in (("ComposerAttachButton.swift", _read(ATTACH)), ("ScreenCapture.swift", _read(CAPTURE))):
            self.assertTrue(logging_violations(name, source + "\nfunc f() { print(prepared.byteCount) }\n"), name)

    def test_the_composer_must_pass_whether_pictures_wait(self):
        real = _read(COMPOSER)
        self.assertTrue(composer_violations(real.replace("hasImages: !actions.imageTray.isEmpty", "hasImages: true")))


class CoverBitesTests(unittest.TestCase):
    def files(self, **overrides):
        base = app_view_sources()
        base.update(overrides)
        return base

    def test_the_allowlisted_reader_is_the_only_exception_and_is_still_there(self):
        card = _read(os.path.join(VIEWS, "ApprovalCardView.swift"))
        self.assertIn(".fullScreenCover(isPresented: $showsReader)", card, "the allowlist is stale")
        self.assertTrue(cover_violations(self.files(), allowlist=set()), "without its allowlist entry the reader is a violation")

    def test_bites_when_a_registration_is_removed_from_the_real_attach_button(self):
        real = _read(ATTACH)
        for old in (".chatCover(showingMenu)", ".chatCover(showingPhotos)"):
            self.assertIn(old, real)
            mutated = real.replace(old, "")
            self.assertNotEqual(mutated, real)
            self.assertTrue(cover_violations(self.files(**{"ComposerAttachButton.swift": mutated})), old)

    def test_bites_on_a_presentation_added_to_the_outgoing_row_text(self):
        real = _read(ROW)
        mutated = real.replace(".chatCover(confirmingDismiss)",
                               ".chatCover(confirmingDismiss)\n        .sheet(isPresented: $other) { Text(\"x\") }")
        self.assertNotEqual(mutated, real)
        self.assertTrue(cover_violations(self.files(**{"OutgoingMessageRow.swift": mutated})))
        self.assertTrue(cover_violations(self.files(**{"OutgoingMessageRow.swift": real.replace(
            ".chatCover(confirmingDismiss)", "")})))

    def test_bites_on_every_kind_of_presentation_left_unregistered(self):
        real = _read(ROW)
        for call in (".sheet(isPresented: $a) { }", ".popover(isPresented: $a) { }", ".photosPicker(isPresented: $a, selection: $s)",
                     ".fullScreenCover(item: $a) { _ in }", ".alert(\"t\", isPresented: $a) { }",
                     ".confirmationDialog(\"t\", isPresented: $a) { }", ".inspector(isPresented: $a) { }"):
            mutated = real + "\nextension OutgoingMessageRow { var extra: some View { Text(\"x\")\n    %s } }\n" % call
            self.assertTrue(cover_violations(self.files(**{"OutgoingMessageRow.swift": mutated})), call)

    def test_a_registered_presentation_by_item_passes(self):
        real = _read(ROW)
        mutated = real + ("\nextension OutgoingMessageRow { var extra: some View { Text(\"x\")\n"
                          "    .sheet(item: $selection) { _ in Text(\"y\") }\n    .chatCover(selection != nil) } }\n")
        self.assertEqual(cover_violations(self.files(**{"OutgoingMessageRow.swift": mutated})), [])

    def test_bites_on_a_presentation_driven_by_an_inline_binding(self):
        real = _read(ROW)
        mutated = real + ("\nextension OutgoingMessageRow { var extra: some View { Text(\"x\")\n"
                          "    .alert(\"t\", isPresented: Binding(get: { flag }, set: { _ in }))  { }\n"
                          "    .chatCover(flag) } }\n")
        self.assertTrue(cover_violations(self.files(**{"OutgoingMessageRow.swift": mutated})),
                        "a Binding(get:) cannot be registered by name, even with a .chatCover next to it")

    def test_a_comment_or_a_member_named_alert_is_not_a_presentation(self):
        real = _read(ROW)
        mutated = real + "\n// .sheet(isPresented: $x) is not used here\nlet words = ActGrantCopy.alert(a)\n"
        self.assertEqual(cover_violations(self.files(**{"OutgoingMessageRow.swift": mutated})), [])

    def test_bites_on_a_cover_in_a_new_view_the_composer_names(self):
        new = ("import SwiftUI\n\nstruct ComposerExtras: View {\n    @State private var open = false\n"
               "    var body: some View { Text(\"x\").sheet(isPresented: $open) { Text(\"y\") } }\n}\n")
        composer = _read(COMPOSER) + "\nlet extras = ComposerExtras()\n"
        files = self.files(**{"HostedChatComposer.swift": composer, "ComposerExtras.swift": new})
        self.assertIn("ComposerExtras.swift", chat_tree(files), "found through the transitive tree")
        self.assertTrue(cover_violations(files))
        registered = new.replace(".sheet(isPresented: $open) { Text(\"y\") }",
                                 ".sheet(isPresented: $open) { Text(\"y\") }.chatCover(open)")
        self.assertEqual(cover_violations(self.files(**{"HostedChatComposer.swift": composer,
                                                          "ComposerExtras.swift": registered})), [])

    def test_a_view_the_chat_never_names_is_not_in_the_tree(self):
        files = self.files(**{"Unrelated.swift": "struct Unrelated: View {\n var body: some View { Text(\"x\").sheet(isPresented: $a) { } }\n}\n"})
        self.assertNotIn("Unrelated.swift", chat_tree(files))
        self.assertEqual(cover_violations(files), [])

    def test_bites_when_the_chat_view_stops_using_the_cover_aware_area_or_drops_the_environment(self):
        real = _read(CHAT_VIEW)
        covered = "coverUp: ChatCovers.coverUp(chat: covers.anyUp, app: appCoverUp)"
        for old, new in (("ApprovalEndVisibility.cardArea(", "ConversationScroll.cardVisibleArea("),
                         (covered, ""),
                         (".environment(\\.chatCovers, covers)", "")):
            mutated = real.replace(old, new)
            self.assertNotEqual(mutated, real, old)
            self.assertTrue(chat_cover_wiring_violations(mutated), old)

    def test_the_selection_menu_exception_cannot_reach_a_card(self):
        files = self.files()
        for n in CARD_FILES_WITHOUT_SELECTION:
            self.assertIn(n, files)
        self.assertEqual(card_selection_violations(files), [])
        self.assertTrue(UNREGISTERED_SYSTEM_MENU)
        for n in CARD_FILES_WITHOUT_SELECTION:
            bad = files[n] + "\nlet v = Text(\"x\").textSelection(.enabled)\n"
            self.assertTrue(card_selection_violations(dict(files, **{n: bad})), n)
        commented = files["ApprovalCardView.swift"] + "\n// .textSelection(.enabled) is not used\n"
        self.assertEqual(card_selection_violations(dict(files, **{"ApprovalCardView.swift": commented})), [])

    def test_bites_when_the_mode_popover_is_not_registered_as_a_cover(self):
        real = _read(CHAT_VIEW)
        self.assertEqual(cover_violations(self.files()), [])
        mutated = real.replace(".chatCover(showingModeMenu)", "")
        self.assertNotEqual(mutated, real)
        self.assertTrue(cover_violations(self.files(**{"HostedChatView.swift": mutated})))

    def test_the_cover_modifier_has_a_home_that_reports_to_the_chat(self):
        text = _read(CHAT_COVER_HOME)
        self.assertIn("func chatCover(", text)
        self.assertIn("ChatCovers", text)


def mutate_re(path, pattern, new, count=1):
    real = _read(path)
    mutated = re.sub(pattern, lambda _m: new, real, count=count)
    assert mutated != real, "stale mutation: /%s/ not in %s" % (pattern, path)
    return mutated


class AppCoverBitesTests(unittest.TestCase):
    def files(self, **overrides):
        base = app_view_sources()
        base.update(overrides)
        return base

    def removed(self, path, arg):
        return mutate_re(path, r"[ \t]*\.appCover\(\s*%s\s*\)[ \t]*" % re.escape(arg), "")

    def test_the_real_tree_is_clean_so_a_bite_below_is_the_mutation(self):
        self.assertEqual(app_cover_violations(self.files()), [])

    def test_bites_when_any_one_registration_is_removed(self):
        for path, arg in ((APP_FILE, "pairingLinkUp"), (APP_FILE, "linkErrorUp"), (APP_FILE, "push.tapped != nil"),
                          (APP_FILE, "showSettings"), (APP_FILE, "offers.offer.isChoosing"), (GRANT, "shown != nil"), (GRANT, "confirming"),
                          (FOCUS_LIST, "hostedSelection != nil")):
            mutated = self.removed(path, arg)
            self.assertTrue(app_cover_violations(self.files(**{os.path.basename(path): mutated})), arg)

    def test_REQUIRED_MUTATION_bites_when_the_decision_sheets_registration_is_removed(self):
        mutated = self.removed(APP_FILE, "presentedDecision != nil")
        violations = app_cover_violations(self.files(**{"NostromoApp.swift": mutated}))
        self.assertTrue(violations)
        self.assertTrue(any("presentedDecision" in v for v in violations), violations)

    def test_REQUIRED_MUTATION_bites_when_the_choose_sheets_registration_is_removed(self):
        mutated = self.removed(APP_FILE, "offers.offer.isChoosing")
        violations = app_cover_violations(self.files(**{"NostromoApp.swift": mutated}))
        self.assertTrue(any("ScreenshotOfferSheetHost" in v and "offers.offer.isChoosing" in v for v in violations), violations)
        self.assertTrue(offer_root_violations(mutated))

    def test_REQUIRED_MUTATION_bites_when_the_deny_sheets_registration_is_removed(self):
        # The Deny sheet is bound to a DOTTED state (`$session.denyRequest`); the sibling registration
        # `.appCover(session.securingNotice != nil)` must not satisfy it by sharing the `session` prefix.
        self.assertIn("$session.denyRequest", _read(APP_FILE))
        mutated = self.removed(APP_FILE, "session.denyRequest != nil")
        violations = app_cover_violations(self.files(**{"NostromoApp.swift": mutated}))
        self.assertTrue(any("session.denyRequest" in v for v in violations), violations)

    def test_bites_on_an_unregistered_sheet_bound_to_a_dotted_state_next_to_a_registered_sibling(self):
        mutated = mutate(APP_FILE, ".fullScreenCover(isPresented:",
                         '.sheet(item: $session.somethingElse) { _ in Text("x") }\n        .fullScreenCover(isPresented:')
        violations = app_cover_violations(self.files(**{"NostromoApp.swift": mutated}))
        self.assertTrue(any("session.somethingElse" in v for v in violations), violations)
        registered = mutate(APP_FILE, ".fullScreenCover(isPresented:",
                            '.sheet(item: $session.somethingElse) { _ in Text("x") }\n'
                            '        .appCover(session.somethingElse != nil)\n        .fullScreenCover(isPresented:')
        self.assertEqual(app_cover_violations(self.files(**{"NostromoApp.swift": registered})), [])

    def test_the_bound_name_is_the_dotted_state(self):
        self.assertEqual(BOUND_NAME.search("item: $session.denyRequest) { r in").group(1), "session.denyRequest")
        self.assertEqual(BOUND_NAME.search("isPresented: $showSettings)").group(1), "showSettings")

    def test_the_scope_reaches_the_views_an_in_scope_modifier_names(self):
        types = {t for _f, t, _s, _e in app_cover_scope(self.files())}
        for needed in ("ScreenshotOfferPresenter", "ScreenshotOfferSheetHost", "ScreenshotHandoffWatcher"):
            self.assertIn(needed, types, "the scope walk is stale")

    # A miniature app: the Sessions tab pushes the chat onto its own stack, the Queue tab keeps a path.
    MINI_QUEUE = ("MotherQueueView", "MergedQueueList", "WaitingOnYouSection", "MissedUpdatesBanner")

    def mini_app(self, sessions_path=True, queue_path=True):
        sessions_stack = "NavigationStack(path: $sessionsPath)" if sessions_path else "NavigationStack"
        queue_stack = "NavigationStack(path: $path)" if queue_path else "NavigationStack"
        return {"Mini.swift": """
struct ContentView: View {
    var body: some View { VStack { tabs } }
    var tabs: some View { TabView { SessionsTab(); QueueTab(path: $queuePath) } }
}
struct SessionsTab: View {
    var body: some View {
        %s {
            FocusListView().navigationDestination(for: Target.self) { t in HostedChatView(host: t.host, tag: t.tag) }
        }
        .sheet(isPresented: $showSettings) { DeviceSettingsView() }
    }
}
struct FocusListView: View { var body: some View { HostScopePicker() } }
struct HostScopePicker: View { var body: some View { Text("scope") } }
struct DeviceSettingsView: View { var body: some View { Text("settings") } }
struct QueueTab: View {
    var body: some View { %s { MotherQueueView() } }
}
struct MotherQueueView: View {
    var body: some View { VStack { MergedQueueList(); WaitingOnYouSection(); MissedUpdatesBanner() } }
}
struct MergedQueueList: View { var body: some View { Text("list") } }
struct WaitingOnYouSection: View { var body: some View { Text("waiting") } }
struct MissedUpdatesBanner: View { var body: some View { Text("missed") } }
struct HostedChatView: View { var body: some View { Text("chat") } }
""" % (sessions_stack, queue_stack)}

    def mini_scope(self, **kw):
        return {t for _f, t, _s, _e in app_cover_scope(self.mini_app(**kw))}

    def test_the_scope_holds_both_tabs_stacks_while_both_own_a_path(self):
        types = self.mini_scope()
        for needed in ("SessionsTab", "FocusListView", "HostScopePicker", "DeviceSettingsView", "QueueTab",
                       *self.MINI_QUEUE):
            self.assertIn(needed, types)

    def test_the_queue_types_leave_the_scope_when_the_queue_tab_loses_its_path_but_the_sessions_tab_keeps_one(self):
        types = self.mini_scope(queue_path=False)
        for gone in ("QueueTab", *self.MINI_QUEUE):
            self.assertNotIn(gone, types)
        for kept in ("SessionsTab", "FocusListView", "HostScopePicker", "DeviceSettingsView"):
            self.assertIn(kept, types)

    def test_the_scope_of_the_sessions_tab_leaves_when_it_loses_its_path(self):
        types = self.mini_scope(sessions_path=False)
        self.assertNotIn("HostScopePicker", types)
        for kept in ("QueueTab", *self.MINI_QUEUE):
            self.assertIn(kept, types)

    def test_the_scope_never_names_the_chat_itself(self):
        self.assertNotIn("HostedChatView", self.mini_scope())

    def test_bites_on_a_new_unregistered_sheet_at_the_root_or_in_the_content_view(self):
        for anchor in (".fullScreenCover(isPresented:", ".modifier(ActGrantPresenter("):
            mutated = mutate(APP_FILE, anchor, '.sheet(isPresented: $other) { Text("x") }\n        ' + anchor)
            self.assertTrue(app_cover_violations(self.files(**{"NostromoApp.swift": mutated})), anchor)

    def test_a_new_sheet_passes_once_it_is_registered_by_its_state(self):
        mutated = mutate(APP_FILE, ".fullScreenCover(isPresented:",
                         '.sheet(isPresented: $other) { Text("x") }\n        .appCover(other)\n        .fullScreenCover(isPresented:')
        self.assertEqual(app_cover_violations(self.files(**{"NostromoApp.swift": mutated})), [])

    def test_bites_on_a_presentation_driven_by_an_inline_expression(self):
        mutated = mutate(APP_FILE, ".fullScreenCover(isPresented:",
                         '.sheet(isPresented: Binding(get: { a && b }, set: { _ in })) { Text("x") }\n'
                         '        .appCover(a)\n        .fullScreenCover(isPresented:')
        violations = app_cover_violations(self.files(**{"NostromoApp.swift": mutated}))
        self.assertTrue(any("not driven by a named state" in v for v in violations), violations)

    def test_bites_on_a_banner_added_to_the_content_views_stack(self):
        mutated = mutate(APP_FILE, "            tabs\n", "            ScreenshotOfferBanner(offer: offer)\n            tabs\n")
        self.assertTrue(app_cover_violations(self.files(**{"NostromoApp.swift": mutated})))

    def test_bites_on_a_banner_overlay_added_at_the_root_unless_it_registers(self):
        overlay = ".overlay(alignment: .top) { if offer { ScreenshotOfferBanner() } }\n        "
        mutated = mutate(APP_FILE, ".fullScreenCover(isPresented:", overlay + ".fullScreenCover(isPresented:")
        self.assertTrue(app_cover_violations(self.files(**{"NostromoApp.swift": mutated})))
        registered = mutate(APP_FILE, ".fullScreenCover(isPresented:",
                            overlay + ".appCover(offer)\n        .fullScreenCover(isPresented:")
        self.assertEqual(app_cover_violations(self.files(**{"NostromoApp.swift": registered})), [])

    def test_the_in_flow_banners_and_the_focus_lists_top_inset_are_not_covers(self):
        self.assertEqual(app_cover_violations(self.files()), [])
        # The scope filter left the focus list's top inset for the navigation bar: nothing is pinned there now.
        self.assertNotIn(".safeAreaInset(edge: .top", _read(FOCUS_LIST), "the focus list pins a top inset again")

    def test_REQUIRED_MUTATION_bites_when_the_chat_does_not_or_in_the_app_fact(self):
        mutated = mutate_re(CHAT_VIEW, r"coverUp:\s*ChatCovers\.coverUp\([^)]*\)", "coverUp: covers.anyUp")
        self.assertTrue(app_cover_wiring_violations(mutated, _read(APP_FILE)))

    def test_bites_when_the_chat_does_not_read_the_app_fact_or_the_root_stops_providing_it(self):
        chat, app = _read(CHAT_VIEW), _read(APP_FILE)
        self.assertTrue(app_cover_wiring_violations(
            mutate_re(CHAT_VIEW, r"@Environment\(\\\.appCoverUp\)", "@Environment(\\.other)"), app))
        for pattern in (r"\.environment\(\\\.appCovers\s*,[^\n]*\n", r"\.environment\(\\\.appCoverUp\s*,[^\n]*\n"):
            self.assertTrue(app_cover_wiring_violations(chat, mutate_re(APP_FILE, pattern, "")), pattern)


class BoxPlaceBitesTests(unittest.TestCase):
    def files(self, **overrides):
        base = app_view_sources()
        base.update(overrides)
        return base

    def test_bites_when_the_footer_is_an_overlay_a_background_or_a_stack_instead_of_an_inset(self):
        real = _read(CHAT_VIEW)
        inset = ".safeAreaInset(edge: .bottom, spacing: 0) { footer }"
        self.assertIn(inset, real)
        for new in (".overlay(alignment: .bottom) { footer }", ".background(alignment: .bottom) { footer }",
                    ".safeAreaInset(edge: .bottom, spacing: 0) { VStack { footer } }"):
            mutated = real.replace(inset, new)
            self.assertNotEqual(mutated, real)
            self.assertTrue(box_place_violations(self.files(**{"HostedChatView.swift": mutated})), new)

    def test_bites_when_the_footer_is_used_a_second_time(self):
        real = _read(CHAT_VIEW)
        mutated = real.replace(".safeAreaInset(edge: .bottom, spacing: 0) { footer }",
                               ".safeAreaInset(edge: .bottom, spacing: 0) { footer }\n        .overlay(alignment: .bottom) { footer }")
        self.assertNotEqual(mutated, real)
        self.assertTrue(box_place_violations(self.files(**{"HostedChatView.swift": mutated})))

    def test_bites_when_the_tray_moves_into_the_conversation(self):
        composer = _read(COMPOSER)
        chat = _read(CHAT_VIEW)
        self.assertIn("ComposerImageTray(actions: actions)", composer)
        moved_out = composer.replace("ComposerImageTray(actions: actions)", "EmptyView()")
        moved_in = chat.replace("Color.clear.frame(height: 1)", "ComposerImageTray(actions: actions)\n                Color.clear.frame(height: 1)")
        self.assertNotEqual(moved_in, chat)
        self.assertTrue(box_place_violations(self.files(**{"HostedChatComposer.swift": moved_out,
                                                             "HostedChatView.swift": moved_in})))

    def test_bites_when_the_attach_button_is_drawn_outside_the_composer(self):
        chat = _read(CHAT_VIEW) + "\nlet x = ComposerAttachButton(actions: a, hostEgress: nil, notice: $n)\n"
        self.assertTrue(box_place_violations(self.files(**{"HostedChatView.swift": chat})))

    def test_bites_when_the_composer_is_drawn_outside_the_footer(self):
        real = _read(CHAT_VIEW)
        mutated = real.replace(".reportsPrompt(covers.anyUp)",
                               ".reportsPrompt(covers.anyUp)\n        .overlay { HostedChatComposer(actions: actions, host: host, hostEgress: hostEgress) }")
        self.assertNotEqual(mutated, real)
        self.assertTrue(box_place_violations(self.files(**{"HostedChatView.swift": mutated})))
        other = self.files(**{"TranscriptBlocks.swift": _read(BLOCKS) + "\nlet c = HostedChatComposer(actions: a, host: h, hostEgress: nil)\n"})
        self.assertTrue(box_place_violations(other))


class CardAreaBitesTests(unittest.TestCase):
    def test_bites_when_a_null_area_falls_back_to_the_text_box(self):
        real = _read(CARD)
        call = "visibleArea: visibleArea)"
        self.assertIn(call, real)
        mutated = real.replace("        readGate.geometryReported(digest: model.localDigest)\n",
                               "        readGate.geometryReported(digest: model.localDigest)\n"
                               "        let area = visibleArea.isNull ? boxFrame : visibleArea\n", 1).replace(call, "visibleArea: area)", 1)
        self.assertNotEqual(mutated, real)
        self.assertTrue(card_area_violations(mutated))

    def test_bites_on_each_half_of_the_old_fallback(self):
        real = _read(CARD)
        only_line = real.replace("        readGate.geometryReported(digest: model.localDigest)\n",
                                 "        readGate.geometryReported(digest: model.localDigest)\n"
                                 "        let area = visibleArea.isNull ? boxFrame : visibleArea\n", 1)
        self.assertNotEqual(only_line, real)
        self.assertTrue(card_area_violations(only_line), "the substitution line alone")
        self.assertTrue(card_area_violations(real.replace("visibleArea: visibleArea)", "visibleArea: .infinite)", 1)))

    def test_bites_when_the_call_is_gone(self):
        real = _read(CARD)
        mutated = real.replace("ApprovalEndVisibility.endIsVisible(", "endVisible(", 1)
        self.assertNotEqual(mutated, real)
        self.assertTrue(card_area_violations(mutated))


class ResendCapBitesTests(unittest.TestCase):
    def test_bites_when_either_number_changes(self):
        rust, swift = _read(RUST_PRIMARY), _read(SEND_STATE)
        self.assertEqual(resend_cap_violations(rust, swift), [])
        self.assertTrue(resend_cap_violations(re.sub(r"(ACT_MAX_PICTURE_RESENDS\s*:\s*\w+\s*=\s*)\d+", r"\g<1>7", rust, count=1), swift))
        self.assertTrue(resend_cap_violations(rust, re.sub(r"(static let maxPictureResends\s*=\s*)\d+", r"\g<1>7", swift, count=1)))

    def test_bites_when_a_constant_is_missing_instead_of_passing_silently(self):
        rust, swift = _read(RUST_PRIMARY), _read(SEND_STATE)
        self.assertTrue(resend_cap_violations(rust, swift.replace("static let maxPictureResends", "static let somethingElse")))
        self.assertTrue(resend_cap_violations(rust.replace("const ACT_MAX_PICTURE_RESENDS", "const OTHER_CAP"), swift))
        self.assertTrue(resend_cap_violations("", ""))

    def test_a_cap_named_only_in_a_swift_comment_is_not_the_constant(self):
        swift = _read(SEND_STATE).replace("static let maxPictureResends", "// static let maxPictureResends = 2\n    static let somethingElse")
        self.assertTrue(resend_cap_violations(_read(RUST_PRIMARY), swift))


class KeyLoadingBitesTests(unittest.TestCase):
    def test_bites_on_a_view_that_loads_the_key(self):
        for bad in ("SecureEnclaveActKeyStore().load(context: LAContext())", "let s: ActKeyStore", "import LocalAuthentication\nlet c = LAContext()"):
            self.assertTrue(key_loading_violations([("ActGrantSheet.swift", _read(GRANT) + "\n" + bad)]), bad)

    def test_a_comment_naming_the_store_is_not_a_use(self):
        self.assertEqual(key_loading_violations([("A.swift", "// the ActKeyStore lives in the Kit\n")]), [])


class GrantBitesTests(unittest.TestCase):
    def test_bites_on_allow_that_is_always_enabled(self):
        real = _read(GRANT)
        old = ".disabled(!model.allowEnabled)"
        self.assertIn(old, real)
        self.assertTrue(grant_violations(real.replace(old, "")))
        self.assertTrue(grant_violations(real.replace(old, ".disabled(false)")))
        self.assertTrue(grant_violations(real.replace("!model.allowEnabled", "working")))

    def test_bites_when_done_or_not_now_ignore_the_model(self):
        real = _read(GRANT)
        self.assertTrue(grant_violations(real.replace("if model.showsDone {", "if true {")))
        self.assertTrue(grant_violations(real.replace("if model.showsNotNow {", "if true {")))

    def test_bites_when_an_existing_fingerprint_can_be_shown_before_allow(self):
        real = _read(GRANT)
        self.assertTrue(grant_violations(real.replace("if let fingerprint = model.fingerprintShown {",
                                                      "if let fingerprint = actStore.keyFingerprint {")))
        self.assertTrue(grant_violations(real.replace("newFingerprint: actStore.keyFingerprint", "newFingerprint: nil")))
        self.assertTrue(grant_violations(real.replace("hadExistingKey: actStore.keyFingerprint != nil", "hadExistingKey: false")))

    def test_bites_when_the_fingerprint_can_be_truncated_or_the_sheet_cannot_scroll_or_grow(self):
        real = _read(GRANT)
        self.assertTrue(grant_violations(real.replace("""                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)""", """                    .textSelection(.enabled)""")))
        self.assertTrue(grant_violations(real.replace("ScrollView {", "VStack {", 1)))
        self.assertTrue(grant_violations(real.replace(".presentationDetents([.medium, .large])", ".presentationDetents([.medium])")))
        self.assertTrue(grant_violations(real.replace(".safeAreaInset(edge: .bottom) { buttons(model) }", "")))


class WithdrawBitesTests(unittest.TestCase):
    def test_bites_on_a_withdraw_that_does_not_ask(self):
        files = dict(app_files())
        real = files["ActGrantSheet.swift"]
        mutated = real.replace("Button(ActGrantCopy.withdraw, role: .destructive) { confirming = true }",
                               "Button(ActGrantCopy.withdraw, role: .destructive) { actStore.withdraw() }")
        self.assertNotEqual(mutated, real)
        files["ActGrantSheet.swift"] = mutated
        self.assertTrue(withdraw_violations(sorted(files.items())))

    def test_bites_on_a_second_caller_or_one_outside_the_sheet_file(self):
        files = dict(app_files())
        files["HostedChatView.swift"] = files["HostedChatView.swift"] + "\nfunc f() { actStore.withdraw() }\n"
        self.assertTrue(withdraw_violations(sorted(files.items())))

    def test_bites_when_settings_offers_withdraw_regardless(self):
        files = dict(app_files())
        real = files["ActGrantSheet.swift"]
        mutated = real.replace("if actStore.canWithdraw {", "if actStore.tier == .act {")
        self.assertNotEqual(mutated, real)
        files["ActGrantSheet.swift"] = mutated
        self.assertTrue(withdraw_violations(sorted(files.items())))


class ScreenshotOfferRealTreeTests(unittest.TestCase):
    def test_the_real_files_pass(self):
        self.assertEqual(offer_center_violations(_read(OFFER_CENTER)), [])
        for name, path in OFFER_FILES:
            if name.endswith("Banner.swift") or name.endswith("Sheet.swift"):
                self.assertEqual(offer_view_violations(name, _read(path)), [], name)
            self.assertEqual(logging_violations(name, _read(path)), [], name)
            self.assertEqual(hidden_action_violations(name, _read(path)), [], name)
        self.assertEqual(offer_root_violations(_read(APP_FILE)), [])
        self.assertEqual(screenshot_prompt_violations(_read(APP_FILE)), [])
        self.assertEqual(attach_callers_violations(app_files()), [])
        self.assertEqual(screen_report_violations(dict(app_files())), [])

    def test_the_scan_is_not_stale(self):
        for name, path in OFFER_FILES:
            self.assertTrue(os.path.exists(path), name)
        self.assertIn("ScreenCapture.capture(", _read(OFFER_CENTER))
        self.assertIn("ScreenshotHandoffWatcher", _read(APP_FILE))


class ScreenshotOfferBitesTests(unittest.TestCase):
    def center(self, old, new):
        return mutate(OFFER_CENTER, old, new, count=99)

    def test_bites_when_the_capture_is_not_of_this_instant(self):
        # "captured after the banner appeared" and "does not match the screenshot"
        self.assertTrue(offer_center_violations(self.center("afterScreenUpdates: false", "afterScreenUpdates: true")))

    def test_bites_when_the_banner_is_left_up_for_the_recapture(self):
        real = _read(OFFER_CENTER)
        self.assertTrue(offer_center_violations(real.replace("            offers.dismiss()\n", "")))
        self.assertTrue(offer_center_violations(real.replace("try? await Task.sleep(for: Self.bannerLeaveDelay)", "")))
        self.assertTrue(offer_center_violations(real.replace("if offers.bannerUp {", "if false {")))
        self.assertTrue(offer_center_violations(real.replace("if offers.bannerUp {", "if offers.offer.isOffered {")))

    def test_bites_when_a_capture_can_skip_the_rule(self):
        real = _read(OFFER_CENTER)
        self.assertTrue(offer_center_violations(real.replace(
            "windowMayOffer(window), eligible() else", "windowMayOffer(window) else")))
        self.assertTrue(offer_center_violations(real.replace("guard mine == generation, eligible() else", "guard mine == generation else")))
        self.assertTrue(offer_center_violations(real.replace("ScreenCaptureEligibility.allows(", "ScreenCaptureEligibility.allowsAnything(")))

    def test_bites_when_the_setting_or_the_choose_sheet_is_ignored(self):
        real = _read(OFFER_CENTER)
        self.assertTrue(offer_center_violations(real.replace("setting: ScreenshotOfferSetting.isOn(defaults)", "setting: true")))
        self.assertTrue(offer_center_violations(real.replace("|| offers.offer.isChoosing", "")))

    def test_bites_when_the_center_sends_or_keeps_the_picture(self):
        real = _read(OFFER_CENTER)
        for bad in ("actions.send(text: t)", "client.send(m)", "let a: HostedChatActions", "FileManager.default.createFile(atPath: p, contents: d)",
                    "try d.write(to: u)", "UserDefaults.standard.set(d, forKey: k)", "let d = image.pngData()",
                    "UIImageWriteToSavedPhotosAlbum(i, nil, nil, nil)", "UIPasteboard.general.image = i", "print(image)"):
            self.assertTrue(offer_center_violations(real + "\nlet v = %s\n" % bad) or logging_violations("c", real + "\n" + bad), bad)

    def test_bites_on_a_second_capture(self):
        real = _read(OFFER_CENTER)
        self.assertTrue(offer_center_violations(real + "\nfunc f(w: UIWindow) { _ = ScreenCapture.capture(window: w, afterScreenUpdates: false) }\n"))

    def test_bites_on_a_drawhierarchy_outside_the_capture_file(self):
        files = dict(app_files())
        files["ScreenshotOfferCenter.swift"] += "\nfunc f(w: UIWindow) { w.drawHierarchy(in: w.bounds, afterScreenUpdates: false) }\n"
        self.assertTrue(picture_source_violations(sorted(files.items())))

    def test_bites_on_the_banner_losing_a_button_or_gaining_a_hidden_gesture(self):
        real = _read(OFFER_BANNER)
        self.assertEqual(offer_view_violations("ScreenshotOfferBanner.swift", real), [])
        self.assertTrue(offer_view_violations("ScreenshotOfferBanner.swift", real.replace("Button(ScreenshotOfferCopy.choose) { offers.choose() }", "")))
        self.assertTrue(offer_view_violations("ScreenshotOfferBanner.swift", real.replace("offers.dismiss()", "offers.clearNotice()", 1)))
        self.assertTrue(offer_view_violations("ScreenshotOfferBanner.swift", real.replace("UIAccessibility.post(notification: .announcement", "UIAccessibility.noop(notification: .announcement")))
        for bad in ("x.onLongPressGesture { }", "x.swipeActions { }", "x.contextMenu { }", "x.gesture(g)", "x.onTapGesture { }",
                    "print(1)", "UIPasteboard.general.string = t", "offers.continueInChat(t)", "actions.send(text: t)"):
            self.assertTrue(offer_view_violations("ScreenshotOfferBanner.swift", real + "\nlet v = %s\n" % bad), bad)

    def test_bites_on_the_sheet_sending_or_continuing_unselected(self):
        real = _read(OFFER_SHEET)
        self.assertEqual(offer_view_violations("SendScreenSheet.swift", real), [])
        self.assertTrue(offer_view_violations("SendScreenSheet.swift", real.replace(".disabled(!destinations.contains { $0.id == selection })", "")))
        self.assertTrue(offer_view_violations("SendScreenSheet.swift", real.replace("onContinue(chosen)", "")))
        self.assertTrue(offer_view_violations("SendScreenSheet.swift", real.replace("Button(ScreenshotOfferCopy.cancel, action: onCancel)", "EmptyView()")))
        for bad in ("actions.send(text: t)", "actions.attach(p)", "x.onLongPressGesture { }", "UIPasteboard.general.image = i"):
            self.assertTrue(offer_view_violations("SendScreenSheet.swift", real + "\nlet v = %s\n" % bad), bad)

    def test_bites_when_fred_or_teri_are_offered_or_a_view_stops_reporting(self):
        real = _read(APP_FILE)
        self.assertTrue(offer_root_violations(real.replace("promptUp: promptUp() || tab == .fred || tab == .teri", "promptUp: promptUp()")))
        self.assertTrue(offer_root_violations(real.replace("promptUp() || tab == .fred || tab == .teri", "promptUp() || tab == .fred")))
        files = dict(app_files())
        for name, bad in (("FredView.swift", ".reportsScreen(.primaryTab(.fred))"), ("TeriView.swift", ".reportsScreen(.primaryTab(.teri))"),
                          ("FocusListView.swift", ".reportsScreen(.list(hosts: Set(sections.filter { !$0.host.isPrimary }"),
                          ("MergedQueueList.swift", ".reportsScreen(.list(hosts: Set(rows.compactMap(\\.host))"),
                          ("PerriView.swift", ".reportsScreen(VisibleScreen.perri("),
                          ("HostedChatView.swift", ".reportsScreen(.chat(host: host))"),
                          ("DeviceSettingsView.swift", ".reportsScreen(.settings)")):
            self.assertIn(bad, files[name], "stale: %s" % name)
            mutated = dict(files)
            mutated[name] = files[name].replace(bad, ".reportsScreen(.other)" + "//", 1)
            self.assertTrue(screen_report_violations(mutated), name)

    def test_bites_when_the_picture_is_attached_outside_the_watcher_or_unready(self):
        real = _read(APP_FILE)
        self.assertTrue(offer_root_violations(real.replace("offers.deliver(availability: actions.attachAvailability,", "offers.deliver(availability: .ok,")))
        self.assertTrue(offer_root_violations(real.replace("offers.continueInChat(destination.target)", "")))
        self.assertTrue(offer_root_violations(real + "\nextension DaemonStore { func f(a: HostedChatActions, p: PreparedImage) { a.attach(p) } }\n"))
        self.assertTrue(attach_callers_violations(sorted({**dict(app_files()), "ScreenshotOfferBanner.swift": _read(OFFER_BANNER) + "\nlet v = a.attach(p)\n"}.items())))

    def test_bites_when_the_banner_is_not_an_overlay_at_the_root(self):
        real = _read(APP_FILE)
        self.assertTrue(offer_root_violations(real.replace(".overlay(alignment: .top) {", ".background {")))
        self.assertTrue(offer_root_violations(real.replace(".appCover(bannerUp)", "")))


class ScreenshotPromptBitesTests(unittest.TestCase):
    def test_the_real_file_is_clean_so_a_bite_below_is_the_mutation(self):
        self.assertEqual(screenshot_prompt_violations(_read(APP_FILE)), [])

    def test_REQUIRED_MUTATION_bites_when_the_decision_sheet_no_longer_blocks_a_capture(self):
        real = _read(APP_FILE)
        for new in ("decisionSheet: false", "decisionSheet: decisionSheetUp && false"):
            mutated = real.replace("decisionSheet: decisionSheetUp", new, 1)
            self.assertNotEqual(mutated, real)
            self.assertTrue(any("decisionSheet" in v for v in screenshot_prompt_violations(mutated)), new)
        mutated = mutate_re(APP_FILE, r"var decisionSheetUp: Bool \{\s*store\.pendingDecisions", "var decisionSheetUp: Bool {\n        [].")
        self.assertTrue(screenshot_prompt_violations(mutated))

    def test_REQUIRED_MUTATION_bites_when_the_offer_is_handed_a_constant_prompt_fact(self):
        real = _read(APP_FILE)
        for new in ("promptUp: { false }", "promptUp: { true }", "promptUp: { criticalPromptActive }"):
            mutated = real.replace("promptUp: { screenshotPromptUp }", new, 1)
            self.assertNotEqual(mutated, real)
            self.assertTrue(screenshot_prompt_violations(mutated), new)

    def test_bites_when_any_one_fact_is_replaced_by_a_constant_or_dropped(self):
        real = _read(APP_FILE)
        for label, expression in PROMPT_FACTS:
            mutated = mutate_re(APP_FILE, r"\b%s:\s*%s" % (label, expression), "%s: false" % label)
            self.assertTrue(any(label in v for v in screenshot_prompt_violations(mutated)), label)
        mutated = mutate_re(APP_FILE, r"ScreenCaptureEligibility\.promptUp\(", "ScreenCaptureEligibility.other(")
        self.assertTrue(screenshot_prompt_violations(mutated))
        self.assertTrue(screenshot_prompt_violations(real.replace("denySheet: session.denyRequest != nil)",
                                                                  "denySheet: session.denyRequest != nil, extra: true)")))


class ScreenshotFollowupBitesTests(unittest.TestCase):
    def test_bites_when_the_chooser_setter_drops_the_picture_after_continue(self):
        mutated = mutate(APP_FILE, "set: { if !$0, offers.offer.isChoosing { offers.dismiss() } }", "set: { if !$0 { offers.dismiss() } }")
        self.assertTrue(any("setter" in v for v in offer_root_violations(mutated)))

    def test_bites_when_the_center_stops_asking_whether_this_window_is_the_key_one(self):
        real = _read(OFFER_CENTER)
        self.assertTrue(offer_center_violations(real.replace("isKeyWindow: $0.isKeyWindow", "isKeyWindow: true")))
        self.assertTrue(offer_center_violations(real.replace("windowMayOffer(window), eligible()", "eligible()")))

    def test_bites_when_the_center_leaks_its_observer(self):
        real = _read(OFFER_CENTER)
        self.assertTrue(offer_center_violations(real.replace("notifications.removeObserver(observer)", "NotificationCenter.default.removeObserver(observer)")))
        self.assertTrue(offer_center_violations(real.replace("if let observer { notifications.removeObserver(observer) }", "")))

    def test_bites_when_the_sheet_shows_only_the_thumbnail(self):
        real = _read(OFFER_SHEET)
        self.assertTrue(offer_view_violations("SendScreenSheet.swift", real.replace("UIImage(data: picture.data)", "nil")))
        self.assertTrue(offer_view_violations("SendScreenSheet.swift", real + "\nlet v = image.jpegData(compressionQuality: 0.8)\n"))


class SourceLineWiringTests(unittest.TestCase):
    """The line a screen capture adds ("The screenshot shows content from kobe.") is shown under the tray's
    pictures, and both places that capture the screen say which hosts it showed. The rule and the text
    assembly are pinned by `swift test`; these pin that the views draw and stamp what the Kit gives."""

    TRAY_LINE = "Text(SourceHostLine.trayText(line))"
    STAMPS = ((ATTACH, ".withShownHosts(shown)"), (OFFER_CENTER, "prepared.withShownHosts(shown)"))

    def test_the_tray_draws_the_line_the_kit_will_add(self):
        code = code_of(_read(IMAGE_TRAY))
        self.assertIn("if let line = actions.sourceHostLine", code)
        self.assertIn(self.TRAY_LINE, code)

    def test_both_capture_sites_say_which_hosts_the_screen_showed(self):
        for path, stamp in self.STAMPS:
            code = code_of(_read(path))
            self.assertIn("ScreenCaptureEligibility.shownHosts(of:", code, path)
            self.assertIn(stamp, code, path)

    def test_no_view_reports_the_primary_under_its_display_label(self):
        self.assertEqual(shown_host_report_violations(dict(app_files())), [])

    def test_that_scan_sees_every_screen_report_so_it_is_not_vacuous(self):
        files = dict(app_files())
        reports = [n for n, src in files.items() if ".reportsScreen(" in code_of(src)]
        self.assertGreaterEqual(len(reports), 8, reports)
        for name in ("FocusListView.swift", "MergedQueueList.swift", "MotherQueueView.swift", "PerriView.swift"):
            self.assertIn(name, reports)

    def test_bites_when_a_list_reports_the_display_label_as_a_host(self):
        files = dict(app_files())
        for name, old, new in (
                ("FocusListView.swift", "includesPrimary: sections.contains { $0.host.isPrimary }",
                 "includesPrimary: false).union([HostNames.primary]"),
                ("MergedQueueList.swift", "Set(rows.compactMap(\\.host))", "Set(rows.map { $0.host ?? HostNames.primary })"),
                ("MotherQueueView.swift", ".list(hosts: [], includesPrimary: true)", ".list(hosts: [HostNames.primary])"),
                ("PerriView.swift", "satellites: Set(hosted.map(\\.host.name))",
                 "satellites: Set(hosted.map(\\.host.name)).union([HostNames.primary])")):
            self.assertIn(old, files[name], "stale: %s" % name)
            mutated = dict(files)
            mutated[name] = files[name].replace(old, new, 1)
            self.assertTrue(shown_host_report_violations(mutated), name)

    def test_bites_on_the_literal_label_or_a_satellite_made_of_it(self):
        files = dict(app_files())
        for bad in ('.reportsScreen(.list(hosts: ["This Mac"]))', ".reportsScreen(.chat(host: HostNames.primary))",
                    "let s = VisibleScreen.list(hosts: [HostNames.primary], includesPrimary: false)",
                    "let p = p.withShownHosts([.satellite(HostNames.primary)])"):
            mutated = dict(files)
            mutated["FredView.swift"] = files["FredView.swift"] + "\nlet v = %s\n" % bad
            self.assertTrue(shown_host_report_violations(mutated), bad)

    def test_the_label_in_a_comment_or_used_for_display_only_is_not_a_report(self):
        files = dict(app_files())
        mutated = dict(files)
        mutated["FredView.swift"] = files["FredView.swift"] + "\n// .reportsScreen(.list(hosts: [HostNames.primary]))\nlet title = HostNames.primary\n"
        self.assertEqual(shown_host_report_violations(mutated), [])

    def test_the_tray_has_no_wording_of_its_own_for_the_line(self):
        code = code_of(_read(IMAGE_TRAY))
        self.assertNotIn("shows content from", code)
        self.assertNotIn("show content from", code)

    def test_the_composer_asks_the_text_it_would_send_for_its_note_counter_and_gate(self):
        code = code_of(_read(COMPOSER))
        self.assertIn("sourceLine: actions.sourceHostLine", code)
        self.assertIn("ComposerRules.note(for: outgoing", code)
        self.assertIn("ComposerRules.counterText(for: outgoing", code)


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
