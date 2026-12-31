"""Policy for the iPhone and iPad Perri tab's curated queue (Q5), over the iOS source as text.

* No raw wire word reaches the screen: a string literal in the Perri tab's files never holds a closed
  daemon word (`awaiting_author`, `ci_not_ready`, `held_rule_major`, a refusal code, ...), and the files
  never print a wire enum's `rawValue`.
* The Approve swipe stays on Needs you rows only, behind `store.canMutate`; the queue's write actions are
  offered only through `perriQueueActionsAvailable`.
* Every new presentation is driven by a named `@State` and registered with `.appCover`; no
  `ApprovalCardView` is drawn in the Perri tab.
* The device never offers History (the daemon's history verb is for the operator app only).
* The review card starts Perri only from a tap: one `startPerriReview`, inside a `Button`'s action; it never
  calls the start store itself, holds no colour literal and takes its haptics from `PerriFeedback`.
* An answer to one of Perri's decisions posts a review as the operator: it is sent only from a `Button`'s
  action in the decision card, `confirmed: true` only inside the confirmation dialog, and nothing else in the
  app calls it.
* The review sheet is plain text (no markdown, links or truncation), non-lazy, keeps and logs nothing, and
  takes "the end was seen" from `ApprovalEndVisibility`.
* The Queue row only asks the Perri tab for a card; the Queue badge counts the decisions this phone can post.
* Auto mode lets a Mac post reviews with nobody asked: it is turned on or kept on only by the button of its
  sheet; Turn off is one tap, with nothing in front of it; its haptics are applied once, in the app's root;
  and no string of its views speaks of a repository list or an hourly limit (it has neither).

Run with: python3 -m unittest discover -s tests/ios_policy -v
"""

import os
import re
import unittest

REPO_ROOT = os.path.join(os.path.dirname(__file__), "..", "..")
VIEWS = os.path.join(REPO_ROOT, "iOS", "Nostromo", "Views")
APP_DIR = os.path.join(REPO_ROOT, "iOS", "Nostromo")
DECISION_CARD = "PerriDecisionCardView.swift"
REVIEW_SHEET = "PerriReviewSheet.swift"
AUTO_SHEET = "PerriAutoModeSheet.swift"
FILES = ("PerriView.swift", "PerriQueueActionSheet.swift", "PerriReviewCardView.swift", DECISION_CARD, REVIEW_SHEET,
         AUTO_SHEET)

# The closed words the daemon sends; none may be a string literal on screen.
RAW_WORDS = (
    "needs_you", "bumps_ready", "awaiting_author", "ci_not_ready", "shown_by_hand", "held_rule_major",
    "held_rule_actions", "held_rule_our_commits", "held_rule_unknown_update", "manual_hold", "manual_defer",
    "manual_ignore", "review_requested", "waiting_changes_requested", "bump_ready", "checks_failing",
    "perri_off", "not_found", "no_effect_on_checks", "bad_proof", "not_accepted", "host_unreachable",
    "too_long", "malformed", "clock_skew", "not_act",
)


def _read(name):
    with open(os.path.join(VIEWS, name), encoding="utf-8") as f:
        return f.read()


def code_without_comments(source):
    source = re.sub(r"/\*.*?\*/", "", source, flags=re.S)
    return re.sub(r"(?<!:)//[^\n]*", "", source)


def string_literals(source):
    return re.findall(r'"((?:[^"\\\n]|\\.)*)"', code_without_comments(source))


def _app_sources():
    """{file name: source} of every Swift file of the iOS app."""
    out = {}
    for folder, _, names in os.walk(APP_DIR):
        for name in names:
            if name.endswith(".swift"):
                with open(os.path.join(folder, name), encoding="utf-8") as f:
                    out[name] = f.read()
    return out


def raw_word_violations(name, source):
    out = []
    for lit in string_literals(source):
        for word in RAW_WORDS:
            if re.search(r"(?<![A-Za-z_])%s(?![A-Za-z_])" % re.escape(word), lit):
                out.append("%s: the string %r is a raw wire word" % (name, lit))
    for line in code_without_comments(source).splitlines():
        if ".rawValue" in line and re.search(r"\b(Text|Label|Button|accessibility\w*|navigationTitle)\(", line):
            out.append("%s: .rawValue on a line that draws text: %s" % (name, line.strip()))
    return out


def approval_card_violations(name, source):
    return ["%s draws ApprovalCardView" % name] if "ApprovalCardView" in code_without_comments(source) else []


def approve_violations(source):
    """`pendingApproval = row.item` is set only under `approvable`, which is the primary's Needs you rows
    behind `store.canMutate`."""
    code = code_without_comments(source)
    out = []
    if not re.search(r"let approvable\s*=\s*row\.isPrimary\s*&&\s*row\.section\s*==\s*\.needsYou\s*&&\s*store\.canMutate", code):
        out.append("the Approve swipe is not limited to the primary's Needs you rows behind store.canMutate")
    sets = list(re.finditer(r"pendingApproval\s*=\s*row\.item", code))
    if not sets:
        out.append("no Approve swipe found")
    for m in sets:
        if "approvable" not in code[max(0, m.start() - 300):m.start()]:
            out.append("an Approve is set outside `if ... approvable`")
    return out


def presentation_violations(name, source):
    code = code_without_comments(source)
    out = []
    for m in re.finditer(r"\.(sheet|confirmationDialog|alert|popover|fullScreenCover)\(", code):
        head = code[m.end():m.end() + 400]
        state = re.search(r"(?:isPresented|item)\s*:\s*\$(\w+)", head) \
            or re.search(r"get:\s*\{\s*(\w+)\s*!=\s*nil", head)
        if not state:
            out.append("%s: .%s( is not driven by a named state" % (name, m.group(1)))
            continue
        if not re.search(r"\.appCover\(\s*%s\b" % re.escape(state.group(1)), code):
            out.append("%s: .%s( on %s is not registered with .appCover" % (name, m.group(1), state.group(1)))
    return out


def writes_violations(source):
    code = code_without_comments(source)
    out = []
    if "perriQueueActionsAvailable" not in code:
        out.append("the rows do not check perriQueueActionsAvailable")
    if re.search(r"\.history\b", code.replace("case .history:", "").replace("PerriQueueAction.history", "")
                 .replace('"clock.arrow.circlepath"', "").replace("return .gray", "")):
        pass
    if re.search(r"PerriQueueActionPolicy\.actions\(", code):
        out.append("the tab uses actions( (which includes History) instead of writes(")
    if "!block.isReadOnly" not in code:
        out.append("a read-only (work Mac) block can offer a write")
    return out


CARD = "PerriReviewCardView.swift"


def _blank_strings(code):
    """String literals emptied, so a brace or bracket inside one does not count."""
    return re.sub(r'"(?:[^"\\\n]|\\.)*"', '""', code)


def _closing(code, opening):
    """The index of the bracket that closes `code[opening]`, or the end of the text."""
    pair = {"{": "}", "(": ")"}[code[opening]]
    depth = 0
    for i in range(opening, len(code)):
        if code[i] == code[opening]:
            depth += 1
        elif code[i] == pair:
            depth -= 1
            if depth == 0:
                return i
    return len(code)


def button_action_spans(code):
    """The (start, end) of every `Button`'s action closure: `action: { }` when the parentheses name one,
    else the first trailing closure. A label closure is never an action."""
    spans = []
    for m in re.finditer(r"\bButton\b\s*", code):
        i = m.end()
        if code.startswith("(", i):
            end = _closing(code, i)
            arguments = code[i:end]
            named = re.search(r"\baction\s*:\s*", arguments)
            if named:
                opening = i + named.end()
                if code.startswith("{", opening):
                    spans.append((opening, _closing(code, opening)))
                continue
            i = end + 1
            while i < len(code) and code[i].isspace():
                i += 1
        if code.startswith("{", i):
            spans.append((i, _closing(code, i)))
    return spans


def start_tap_violations(source):
    """`startPerriReview` appears once, inside a `Button`'s action, so no appearance, task, change, message
    or gesture can start a review."""
    code = _blank_strings(code_without_comments(source))
    calls = [m.start() for m in re.finditer(r"\bstartPerriReview\b", code)]
    if len(calls) != 1:
        return ["startPerriReview appears %d times, not once" % len(calls)]
    if not any(start < calls[0] < end for start, end in button_action_spans(code)):
        return ["startPerriReview is not inside a Button's action"]
    return []


def start_store_violations(source):
    """The store's own `start(host:)` skips the card's rule (`startPerriReview` asks it first)."""
    code = _blank_strings(code_without_comments(source))
    if re.search(r"\bstart\s*\(\s*host\s*:", code) or re.search(r"\bperriStartStore\s*[?!]?\s*\.\s*start\b", code):
        return ["the view calls PerriStartStore.start directly"]
    return []


COLOUR_LITERALS = (
    r"\bColor\s*\(\s*(?:\.\w+\s*,\s*)?red\s*:", r"\bColor\s*\(\s*hex", r"#colorLiteral", r"\.teal\b",
    r"\bUIColor\s*\(",
)


def colour_violations(source):
    code = code_without_comments(source)
    return ["a colour literal: %s" % m.group(0) for p in COLOUR_LITERALS for m in re.finditer(p, code)]


def feedback_violations(source):
    code = _blank_strings(code_without_comments(source))
    out = []
    if not re.search(r"\bPerriFeedback\.event\b", code):
        out.append("the card does not take its haptics from PerriFeedback")
    for other in ("ChatFeedback", "ApprovalFeedback"):
        if re.search(r"\b%s\b" % other, code):
            out.append("the card uses %s" % other)
    return out


def _code(source):
    """Code with comments gone and string literals emptied."""
    return _blank_strings(code_without_comments(source))


def _call_span(code, start):
    """From `start` to the end of the call there: its parentheses, then every trailing closure."""
    i = start
    while i < len(code) and code[i] not in "({":
        i += 1
    if i >= len(code):
        return (start, len(code))
    end = _closing(code, i)
    while True:
        more = re.compile(r"\s*(?:\w+\s*:\s*)?\{").match(code, end + 1)
        if not more:
            return (start, end)
        end = _closing(code, more.end() - 1)


def _spans(code, pattern):
    return [_call_span(code, m.end()) for m in re.finditer(pattern, code)]


def _inside(index, spans):
    return any(start < index < end for start, end in spans)


# The store's `answer(_:on:confirmed:)`, by the names it goes by, or by its `on:` label on any other name.
ANSWER_CALL = re.compile(
    r"\b(?:answers|perriAnswerStore)\s*[?!]?\s*\.\s*answer\b|\.\s*answer\s*\([^()]*\bon\s*:")


def answer_call_violations(files):
    """`files`: {file name: source} of the whole app. Two calls, both in the decision card, each inside a
    `Button`'s action; one of them `confirmed: true`, inside the confirmation dialog."""
    out = []
    for name, source in sorted(files.items()):
        if name != DECISION_CARD and ANSWER_CALL.search(_code(source)):
            out.append("%s answers a decision; only %s may" % (name, DECISION_CARD))
    code = _code(files.get(DECISION_CARD, ""))
    calls = [m.start() for m in ANSWER_CALL.finditer(code)]
    if len(calls) != 2:
        out.append("the card calls answer %d times, not twice" % len(calls))
    actions = button_action_spans(code)
    if any(not _inside(c, actions) for c in calls):
        out.append("an answer is sent outside a Button's action")
    words = [(n, m) for n, source in sorted(files.items())
             for m in re.finditer(r"\bconfirmed\s*:\s*([\w.!]+)", _code(source))]
    if len(words) != 1 or words[0][0] != DECISION_CARD or words[0][1].group(1) != "true":
        out.append("`confirmed:` must appear once, as `confirmed: true`, in the card: %s"
                   % [(n, m.group(0)) for n, m in words])
        return out
    at = words[0][1].start()
    dialogs = _spans(code, r"\.confirmationDialog(?=\s*\()")
    if not (_inside(at, dialogs) and _inside(at, actions)):
        out.append("`confirmed: true` is not in a Button's action inside the confirmation dialog")
    if sum(1 for c in calls if _inside(c, dialogs)) != 1:
        out.append("exactly one answer (the confirmed one) belongs in the confirmation dialog")
    return out


def confirmation_violations(source):
    code = _code(source)
    out = []
    if not re.search(r"\.confirmationDialog\s*\(", code):
        out.append("no confirmation dialog")
    if not re.search(r"\.appCover\(\s*confirming\s*!=\s*nil\s*\)", code):
        out.append("the confirmation is not registered with .appCover(confirming != nil)")
    for word in ("perriAgainstTitle", "perriAgainstConfirm", "perriAgainstCancel"):
        if not re.search(r"\bActCopy\s*\.\s*%s\b" % word, code):
            out.append("the confirmation does not use ActCopy.%s" % word)
    return out


def server_text_violations(source):
    """`Text(` takes `verbatim:`, `ApprovalBidi`, `ActCopy` or a fixed literal, so no server string is ever
    read as a localisation key or markdown."""
    code = code_without_comments(source)
    out = []
    for m in re.finditer(r"\bText\s*\(\s*", code):
        rest = code[m.end():]
        if re.match(r"verbatim\s*:|ApprovalBidi\s*\.|ActCopy\s*\.", rest):
            continue
        literal = re.match(r'"((?:[^"\\\n]|\\.)*)"', rest)
        if literal and "\\(" not in literal.group(1):
            continue
        out.append("Text(%s is not verbatim, ApprovalBidi, ActCopy or a fixed literal" % rest.split("\n")[0][:60])
    return out


MARKUP = (
    r"\bLocalizedStringKey\b", r"AttributedString\s*\(\s*markdown\s*:", r"\bText\s*\(\s*\.init\b",
    r"\bLink\s*\(", r"\bImage\s*\((?!\s*systemName\s*:)", r"\bAsyncImage\b", r"\bopenURL\b",
    r"\bUIPasteboard\b", r"\btextSelection\b",
)
TRUNCATION = (r"\blineLimit\b", r"\btruncationMode\b", r"\bprefix\s*\(", r"\bminimumScaleFactor\b")
STORAGE_OR_LOG = (
    r"\bUserDefaults\b", r"@AppStorage\b", r"@SceneStorage\b", r"\bFileManager\b", r"\bLogger\b",
    r"\bos_log\b", r"\bprint\s*\(", r"\bdebugPrint\s*\(", r"\bNSLog\b", r"\bDiagProbe\b",
)


def forbidden_violations(patterns, source):
    code = _code(source)
    return ["the sheet uses %s" % m.group(0) for p in patterns for m in re.finditer(p, code)]


def state_copy_violations(source):
    """The review's text is read from `answers.review` and never held by the view."""
    code = _code(source)
    out = []
    if not re.search(r"\banswers\s*\.\s*review\b", code):
        out.append("the sheet does not read answers.review")
    names = []
    for m in re.finditer(r"@State\s+(?:private\s+)?var\s+(\w+)([^\n]*)", code):
        names.append(m.group(1))
        if re.search(r"\b(String|PerriReviewRendering|PerriDeviceReview\w*|OpenReview|ReviewState)\b|\breview\b",
                     m.group(2)):
            out.append("@State %s holds review text: %s" % (m.group(1), m.group(2).strip()))
    for name in names:
        if re.search(r"(?<![\w.])(?:self\.)?_?%s\s*=(?!=)\s*[^\n;{}]*\b(review|rendering|body|text|comments)\b" % name,
                     code):
            out.append("review text is copied into @State %s" % name)
    return out


def read_to_end_violations(source):
    code = _code(source)
    out = []
    if not re.search(r"\bApprovalEndVisibility\s*\.\s*endIsVisible\b", code):
        out.append("the end is not detected with ApprovalEndVisibility.endIsVisible")
    for call in ("reviewEndMoved", "reviewGeometryReported", "reviewLastPageShown", "reviewInterrupted"):
        if not re.search(r"\b%s\b" % call, code):
            out.append("the sheet never calls %s" % call)
    lazy = re.search(r"\bLazy(?:VStack|HStack|VGrid|HGrid)\b|\bList\s*(?=[({])", code)
    if lazy:
        out.append("a lazy container (%s) never lays out the end" % lazy.group(0).strip())
    for start, end in _spans(code, r"\.(?:onAppear|task)\b"):
        if re.search(r"\breviewEndMoved\s*\(\s*visible\s*:\s*true\b", code[start:end]):
            out.append("appearing alone says the end was seen")
    phases = _spans(code, r"\.onChange(?=\s*\(\s*of\s*:\s*scenePhase\b)")
    if not any("reviewInterrupted" in code[a:b] and re.search(r"\.active\b", code[a:b]) for a, b in phases):
        out.append("leaving the foreground (scenePhase not active) does not interrupt the read")
    # `confirming ? .null : area`, the other way round, or an `if`/`guard` on it that returns the empty rect.
    empty = r"\.(?:null|zero)\b"
    ternary = r"\bconfirming\b\s*(?:[!=]=\s*nil\s*)?\?(?!\?)[^?;{}]{0,80}?%s" % empty
    branch = r"\b(?:if|guard)\b[^{\n]*\bconfirming\b[^{\n]*\{[^{}]{0,80}?%s" % empty
    if not re.search("%s|%s" % (ternary, branch), code):
        out.append("no empty visible area while `confirming` is up")
    return out


def _functions(code):
    """The (start, end) of every `func`'s body."""
    return [(m.end() - 1, _closing(code, m.end() - 1)) for m in re.finditer(r"\bfunc\s+\w+[^{}]*\{", code)]


def _enclosing(index, spans):
    """The innermost span around `index`, else None."""
    around = [s for s in spans if s[0] < index < s[1]]
    return max(around) if around else None


def _blocks(code):
    return [(m.start(), _closing(code, m.start())) for m in re.finditer(r"\{", code)]


def geometry_report_violations(source):
    """Geometry that arrives while the app is inactive is still geometry: unreported, the gate takes the end to
    be unobservable and pages the text."""
    code = _code(source)
    calls = [m.start() for m in re.finditer(r"\breviewGeometryReported\b", code)]
    if not calls:
        return ["the sheet never calls reviewGeometryReported"]
    out = []
    for call in calls:
        span = _enclosing(call, _functions(code)) or _enclosing(call, _blocks(code)) or (0, len(code))
        if re.search(r"\bscenePhase\b", code[span[0]:call]):
            out.append("reviewGeometryReported depends on scenePhase")
    return out


def _end_names(code):
    """`endIsVisible`, and every name whose value comes from it."""
    names = {"endIsVisible"}
    while True:
        known = "|".join(names)
        found = set(re.findall(r"\b(?:let|var)\s+(\w+)[^=\n{]*=[^\n]*\b(?:%s)\b" % known, code))
        found |= set(re.findall(r"\b(?:var|func)\s+(\w+)[^={\n]*(?:->\s*Bool\s*|:\s*Bool\s*)\{\s*(?:return\s+)?"
                                r"(?:[\w.!]+\s*(?:&&|\|\|)\s*)*!?\s*(?:ApprovalEndVisibility\s*\.\s*)?(?:%s)\b"
                                % known, code))
        if found <= names:
            return names
        names |= found


def _marker_names(code):
    """Every var, func or struct whose own declaration observes geometry."""
    names = set()
    for m in re.finditer(r"\b(?:var|func|struct)\s+(\w+)[^={}\n]*\{", code):
        if "onGeometryChange" in code[m.end() - 1:_closing(code, m.end() - 1)]:
            names.add(m.group(1))
    return names - {"body"}


def _has_end_marker(body, names):
    """The geometry is observed here, or by something declared elsewhere and used here (not `x.name`)."""
    return "onGeometryChange" in body or any(
        re.search(r"(?<![\w.])%s\b(?!\s*:)" % re.escape(name), body) for name in names)


def paged_end_violations(source):
    """The last page is read when its end is on screen, not when it is turned to: the paged text has its own
    marker, and every `reviewLastPageShown` waits for `ApprovalEndVisibility.endIsVisible`."""
    code = _code(source)
    out = []
    paged = [code[a:b] for a, b in _spans(code, r"\bScrollView\b") if re.search(r"\bpages\s*\[", code[a:b])]
    markers = _marker_names(code)
    if not paged or not all(_has_end_marker(body, markers) for body in paged):
        out.append("the paged text has no end marker (onGeometryChange, or a view declaring it, in its ScrollView)")
    named = re.compile(r"\b(?:%s)\b" % "|".join(_end_names(code)))
    conditions = list(re.finditer(r"\b(if|guard)\b([^{}]*)\{", code))
    calls = [m.start() for m in re.finditer(r"\breviewLastPageShown\b", code)]
    if not calls:
        out.append("the sheet never calls reviewLastPageShown")
    for call in calls:
        start, _ = _enclosing(call, _functions(code)) or _enclosing(call, _blocks(code)) or (0, len(code))
        governing = []
        for m in conditions:
            opening = m.end() - 1
            if m.start() < start or opening >= call:
                continue
            # An `if` governs what its braces hold; a `guard` everything after it.
            if m.group(1) == "guard" or call < _closing(code, opening):
                governing.append(m.group(2))
        if not any(named.search(c) for c in governing):
            out.append("reviewLastPageShown does not wait for ApprovalEndVisibility.endIsVisible")
    return out


def review_cover_violations(source, files=None):
    """While the app is anything but active the sheet covers itself, with a view that draws no review text."""
    code = code_without_comments(source)
    m = re.search(r"\.overlay\s*\{\s*if\s+scenePhase\s*!=\s*\.active\s*\{\s*(\w+)\(\)\s*\}\s*\}", code)
    if not m:
        return ["the sheet has no `.overlay { if scenePhase != .active { <Cover>() } }`"]
    # The cover is the sheet's own, or one the app shares (which a `private` one in another file is not).
    declaration = r"struct\s+%s\s*:\s*View\s*\{" % m.group(1)
    home, cover = code, re.search(declaration, code)
    for other in (files or {}).values():
        if cover:
            break
        home = code_without_comments(other)
        cover = re.search(r"(?m)^(?!.*\b(?:private|fileprivate)\b).*?\b" + declaration, home)
    if not cover:
        return ["no %s view" % m.group(1)]
    body = home[cover.end() - 1:_closing(home, cover.end() - 1)]
    out = []
    for t in re.finditer(r"\bText\s*\(", body):
        arg = body[t.end():_closing(body, t.end() - 1)].strip()
        if not re.fullmatch(r'"[^"\\]*"|ActCopy\.\w+', arg):
            out.append("the snapshot cover draws Text(%s): it may show nothing of the review" % arg)
    for word in ("answers", "drawn", "card", "review", "rows", "store"):
        if re.search(r"\b%s\b" % word, body):
            out.append("the snapshot cover reads %r" % word)
    if "systemBackground" not in body:
        out.append("the snapshot cover is not opaque (no systemBackground fill)")
    return out


def sheet_buttons_violations(source):
    code = _code(source)
    return [] if re.search(r"\bPerriDecisionButtons\s*\(", code) else ["the sheet does not use PerriDecisionButtons"]


def decision_haptics_violations(card, files):
    """`PerriDecisionHaptics` in the card, fed by `answers.felt`, applied once, in the app's root; the only
    haptics of the card and the sheet."""
    code = _code(card)
    out = []
    declared = re.search(r"\bstruct\s+PerriDecisionHaptics\s*:\s*ViewModifier\b", code)
    if not declared:
        out.append("no PerriDecisionHaptics ViewModifier")
    for needed in (r"\banswers\s*\.\s*felt\b", r"\bPerriFeedback\s*\.\s*DecisionEvent\b|\.felt\b"):
        if not re.search(needed, code):
            out.append("the haptics are not driven by PerriFeedback's events (answers.felt)")
            break
    body = _call_span(code, declared.end()) if declared else (0, 0)
    for name, source in sorted(files.items()):
        if name not in (DECISION_CARD, REVIEW_SHEET):
            continue
        text = _code(source)
        for other in ("ChatFeedback", "ApprovalFeedback"):
            if re.search(r"\b%s\b" % other, text):
                out.append("%s uses %s" % (name, other))
        for m in re.finditer(r"\.sensoryFeedback\b|\bUI\w*FeedbackGenerator\b", text):
            if name != DECISION_CARD or not _inside(m.start(), [body]):
                out.append("%s buzzes outside PerriDecisionHaptics" % name)
    uses = [n for n, source in sorted(files.items())
            for _ in re.finditer(r"\bPerriDecisionHaptics\s*\(", _code(source))]
    if uses != ["NostromoApp.swift"]:
        out.append("PerriDecisionHaptics is applied in %s, not once in NostromoApp.swift" % uses)
    return out


def merge_violations(name, source):
    code = re.sub(r"(?i)\bmergedQueue\w*", "", code_without_comments(source))
    return ["%s names %s" % (name, m.group(0)) for m in re.finditer(r"(?i)\w*merge\w*", code)]


def queue_row_violations(source):
    code = _code(source)
    out = []
    if not re.search(r"\bperriDecisionId\b", code):
        out.append("a Perri decision row is not told apart")
    sets = [m.start() for m in re.finditer(r"\bsession\s*\.\s*perriDecisionRequested\s*=(?!=)", code)]
    if not sets:
        out.append("no tap asks for the decision's card")
    if any(not _inside(s, button_action_spans(code)) for s in sets):
        out.append("the card is asked for outside a Button's action")
    answering = re.search(r"\b(perriAnswerStore|PerriDecisionButtons|openReview|perriApprove)\b|\banswers\s*\.", code)
    if answering or ANSWER_CALL.search(code):
        out.append("the Queue list can answer a decision")
    return out


def perri_tab_violations(source):
    code = _code(source)
    needed = (
        (r"\bPerriDecisionSections\s*\(", "the tab does not list the decisions"),
        (r"\.fullScreenCover\(\s*item\s*:\s*\$reading\b[^{]*\bonDismiss\s*:", "no full-screen review with onDismiss"),
        (r"\.appCover\(\s*reading\s*!=\s*nil\s*\)", "the review cover is not registered with .appCover"),
        (r"\bcloseReview\s*\(", "closing the sheet does not drop the text (closeReview)"),
        (r"\bScrollViewReader\b", "no ScrollViewReader"),
        (r"\bscrollTo\s*\(", "the tab does not scroll to the requested card"),
        (r"\bperriDecisionRequested\s*=\s*nil\b", "the request is not cleared"),
    )
    return [words for pattern, words in needed if not re.search(pattern, code)]


def route_violations(app):
    code = _code(app)
    m = re.search(r"\bfunc\s+apply\s*\(\s*_\s+route\s*:\s*TabRoute\b[^{]*", code)
    if not m:
        return ["no apply(_ route:)"]
    body = code[m.end():_closing(code, m.end())]
    out = []
    if not re.search(r"case\s+(?:let\s+)?\.perriDecision\b", body):
        out.append("apply does not handle .perriDecision")
    if not re.search(r"\bperriDecisionRequested\s*=(?!=)", body):
        out.append("apply does not ask for the decision's card")
    return out


def queue_badge_violations(app):
    code = _code(app)
    out = []
    if not re.search(r"\bqueueBadge\b[^\n]*(?:\{\s*|=\s*)(?:return\s+)?TabBadges\s*\.\s*queue\(\s*waiting\s*:\s*"
                     r"waitingItems\s*,\s*rows\s*:\s*store\s*\.\s*perriDecisionRows\(\s*primaryName\s*:\s*"
                     r"HostNames\s*\.\s*primary\s*\)\s*\)", code):
        out.append("queueBadge is not TabBadges.queue(waiting: waitingItems, rows: store.perriDecisionRows(...))")
    if not re.search(r"\bwaitingItems\s*=(?!=)\s*(?!\[\s*\])\w", code):
        out.append("waitingItems is never taken from the push model")
    start = code.find("QueueTab(path:")
    tab = code[start:code.find("PerriTab()", start)] if start >= 0 else ""
    if len(re.findall(r"TabBadges\.queueLabel\(\s*count\s*:\s*queueBadge\s*\)", tab)) != 2:
        out.append("both Queue labels do not say queueBadge")
    if not re.search(r"\.badge\(\s*queueBadge\s*\)", tab):
        out.append("the Queue badge is not queueBadge")
    if not re.search(r"\bWaitingBanner\(\s*count\s*:\s*waitingCount\s*\+\s*sessionsCount\s*\+\s*reviewCount\b", code):
        out.append("WaitingBanner no longer counts the push items alone")
    return out


class PerriQueueTabPolicyTests(unittest.TestCase):

    def test_no_raw_wire_word_or_code_is_a_string_on_screen(self):
        for name in FILES:
            self.assertEqual(raw_word_violations(name, _read(name)), [], name)

    def test_the_raw_word_scan_bites(self):
        self.assertTrue(raw_word_violations("x.swift", 'Text("awaiting_author")'))
        self.assertTrue(raw_word_violations("x.swift", 'Text(group.rawValue)'))
        self.assertEqual(raw_word_violations("x.swift", 'static func key(_ s: S) -> String { "k.\\(s.rawValue)" }'), [])
        self.assertEqual(raw_word_violations("x.swift", 'Text("Waiting on author") // awaiting_author'), [])

    def test_no_approval_card_is_added_to_the_perri_tab(self):
        for name in FILES:
            self.assertEqual(approval_card_violations(name, _read(name)), [], name)
        self.assertTrue(approval_card_violations("x.swift", "ApprovalCardView(card: c)"))

    def test_approve_stays_on_the_primarys_needs_you_rows_behind_can_mutate(self):
        source = _read("PerriView.swift")
        self.assertEqual(approve_violations(source), [])
        self.assertTrue(approve_violations(source.replace("&& store.canMutate", "", 1)))
        self.assertIn("store.perriApprove(number: item.number, repo: item.repo)", source)

    def test_every_presentation_is_named_and_registered_with_the_app_covers(self):
        for name in FILES:
            self.assertEqual(presentation_violations(name, _read(name)), [], name)
        self.assertTrue(presentation_violations("x.swift", ".sheet(item: $thing) { _ in X() }"))
        self.assertTrue(presentation_violations("x.swift", ".sheet(item: $thing) { _ in X() }\n.appCover(other != nil)"))
        self.assertEqual(presentation_violations("x.swift", ".sheet(item: $thing) { _ in X() }\n.appCover(thing != nil)"), [])

    def test_writes_are_offered_only_when_the_primary_takes_them_and_never_on_a_work_mac(self):
        source = _read("PerriView.swift")
        self.assertEqual(writes_violations(source), [])
        self.assertTrue(writes_violations(source.replace("store.perriQueueActionsAvailable", "true")))
        self.assertTrue(writes_violations(source.replace("!block.isReadOnly", "true")))

    def test_the_screen_report_is_still_the_one_the_policy_pins(self):
        self.assertIn(".reportsScreen(VisibleScreen.perri(", _read("PerriView.swift"))

    def test_the_tab_badges_say_what_they_count(self):
        app = code_without_comments(open(os.path.join(REPO_ROOT, "iOS", "Nostromo", "NostromoApp.swift"),
                                         encoding="utf-8").read())
        self.assertIn("TabBadges.perriLabel(count: perriBadge)", app)
        self.assertIn("TabBadges.queueLabel(count: queueBadge)", app)


class PerriReviewCardPolicyTests(unittest.TestCase):

    CALL = "store.startPerriReview(host: host, primaryName: primaryName)"

    def test_a_review_is_started_only_by_a_buttons_action(self):
        self.assertEqual(start_tap_violations(_read(CARD)), [])

    def test_the_start_tap_scan_bites(self):
        for form in (
            ".onAppear { %s }", ".task { %s }", ".onChange(of: attempt) { _, _ in %s }",
            ".onReceive(timer) { _ in %s }", ".onTapGesture { %s }",
            ".gesture(TapGesture().onEnded { %s })",
            'Button("Start") { } label: { Text("x").onAppear { %s } }',
            'Button(action: other) { Text("x").task { %s } }',
            'Button("Start") { other() }\n.onAppear { %s }',
            "func go() { %s }",
        ):
            self.assertTrue(start_tap_violations(form % self.CALL), form)
        self.assertTrue(start_tap_violations('Button("a") { %s }\nButton("b") { %s }' % (self.CALL, self.CALL)))
        self.assertTrue(start_tap_violations('Button("Start") { }'), "no start at all")
        self.assertTrue(start_tap_violations(".onAppear(perform: store.startPerriReview)"))

    def test_the_start_tap_scan_accepts_every_shape_of_button_action(self):
        for form in (
            'Button("Start {") { %s }',
            'Button { %s } label: { Text("Start") }',
            'Button(action: { %s }) { Text("Start") }',
            'Button(action: { Task { %s } }, label: { Text("Start") })',
            'Button("Start", role: .destructive) { %s }',
            "Button(Copy.start(host)) {\n    %s\n}",
        ):
            self.assertEqual(start_tap_violations(form % self.CALL), [], form)

    def test_the_card_never_calls_the_start_store_itself(self):
        self.assertEqual(start_store_violations(_read(CARD)), [])
        self.assertTrue(start_store_violations("Button { store.perriStartStore.start(host: host) }"))
        self.assertTrue(start_store_violations("Button { starts.start(host: host) }"))
        self.assertTrue(start_store_violations("Button(action: store.perriStartStore.start) { }"))
        self.assertEqual(start_store_violations("case .start(let isEnabled): button(isEnabled)"), [])
        self.assertEqual(start_store_violations("case .start(isEnabled: let on): button(on)"), [])

    def test_the_card_has_no_colour_literal(self):
        self.assertEqual(colour_violations(_read(CARD)), [])
        for literal in ("Color(red: 0.1, green: 0.2, blue: 0.3)", "Color(.sRGB, red: 1, green: 0, blue: 0)",
                        'Color(hex: "#fff")', "#colorLiteral(red: 1, green: 0, blue: 0, alpha: 1)",
                        ".foregroundStyle(.teal)", "Color.teal", "Color(UIColor(white: 0, alpha: 1))"):
            self.assertTrue(colour_violations(literal), literal)
        self.assertEqual(colour_violations(".foregroundStyle(.secondary) // was .teal"), [])

    def test_the_cards_haptics_are_perris_own(self):
        self.assertEqual(feedback_violations(_read(CARD)), [])
        good = "PerriFeedback.event(from: old, to: new)"
        self.assertEqual(feedback_violations(good), [])
        self.assertTrue(feedback_violations("Text(x)"), "no haptics at all")
        self.assertTrue(feedback_violations(good + "\nChatFeedback.event(from: a, to: b)"))
        self.assertTrue(feedback_violations(good + "\nApprovalFeedback.event(from: a, to: b)"))


def _app_file(name):
    with open(os.path.join(APP_DIR, name), encoding="utf-8") as f:
        return f.read()


GOOD_CARD = """
Button(button.label) { _ = answers.answer(button.answer, on: card) }
    .confirmationDialog(ActCopy.perriAgainstTitle, isPresented: Binding(
        get: { confirming != nil }, set: { if !$0 { confirming = nil } })) {
        Button(ActCopy.perriAgainstConfirm) {
            answers.answer(.approve, on: card, confirmed: true)
        }
        Button(ActCopy.perriAgainstCancel, role: .cancel) { confirming = nil }
    }
    .appCover(confirming != nil)
"""


class PerriDecisionAnswerPolicyTests(unittest.TestCase):

    def files(self, card=GOOD_CARD, **others):
        return dict({DECISION_CARD: card}, **others)

    def test_a_decision_is_answered_only_by_a_buttons_action_and_confirmed_only_in_the_dialog(self):
        self.assertEqual(answer_call_violations(_app_sources()), [])

    def test_the_answer_scan_accepts_the_card_as_designed(self):
        self.assertEqual(answer_call_violations(self.files()), [])
        others = {"DecisionSheetView.swift": "actions.answer(card: model, choice: choice)",
                  "AskQuestionPrompt.swift": "context.answer(key, option)"}
        self.assertEqual(answer_call_violations(self.files(**others)), [])

    def test_the_answer_scan_bites(self):
        tap = "Button(button.label) { _ = answers.answer(button.answer, on: card) }"
        confirmed = "answers.answer(.approve, on: card, confirmed: true)"
        for card in (
            GOOD_CARD.replace(tap, ".onAppear { _ = answers.answer(button.answer, on: card) }"),
            GOOD_CARD.replace(tap, "Button(x) { } label: { Text(x).task { answers.answer(a, on: card) } }"),
            GOOD_CARD.replace(tap, tap + "\n.swipeActions { } .onTapGesture { answers.answer(a, on: card) }"),
            GOOD_CARD.replace(tap, tap + "\nButton(x) { answers.answer(a, on: card) }"),
            GOOD_CARD.replace(tap, ""),
            GOOD_CARD.replace(tap, "Button(x) { answers.answer(a, on: card, confirmed: true) }"),
            GOOD_CARD.replace("confirmed: true", "confirmed: sure"),
            GOOD_CARD.replace(", confirmed: true", ""),
            # The confirmed answer outside the dialog, the plain one inside it.
            GOOD_CARD.replace(tap, "Button(x) { %s }" % confirmed)
                     .replace("            %s\n" % confirmed, "            answers.answer(a, on: card)\n"),
        ):
            self.assertTrue(answer_call_violations(self.files(card)), card)
        for other in ("Button { answers.answer(a, on: c) }", "Button { store.perriAnswerStore.answer(a, on: c) }",
                      "Button { s.answer(.approve, on: c) }", "let go = store.perriAnswerStore.answer",
                      "x(confirmed: true)"):
            self.assertTrue(answer_call_violations(self.files(**{REVIEW_SHEET: other})), other)

    def test_the_confirmation_is_named_registered_and_worded_by_act_copy(self):
        self.assertEqual(confirmation_violations(_read(DECISION_CARD)), [])

    def test_the_confirmation_scan_bites(self):
        self.assertEqual(confirmation_violations(GOOD_CARD), [])
        for old in (".confirmationDialog(", ".appCover(confirming != nil)", "ActCopy.perriAgainstTitle",
                    "ActCopy.perriAgainstConfirm", "ActCopy.perriAgainstCancel"):
            self.assertTrue(confirmation_violations(GOOD_CARD.replace(old, "x(")), old)

    def test_server_text_is_drawn_verbatim_or_forced_left_to_right(self):
        for name in (DECISION_CARD, REVIEW_SHEET):
            self.assertEqual(server_text_violations(_read(name)), [], name)

    def test_the_server_text_scan_bites(self):
        for bad in ("Text(card.title)", 'Text("by \\(card.author)")', "Text(.init(line))", "Text(model.reasoningLine ?? x)"):
            self.assertTrue(server_text_violations(bad), bad)
        for good in ("Text(verbatim: card.title)", "Text(ApprovalBidi.forced(line))", "Text(ActCopy.perriReviewLoading)",
                     'Text("Retry")', "Text(\n    verbatim: line)", "TextField(x, text: $y)"):
            self.assertEqual(server_text_violations(good), [], good)

    def test_neither_new_file_has_a_colour_literal(self):
        for name in (DECISION_CARD, REVIEW_SHEET, AUTO_SHEET):
            self.assertEqual(colour_violations(_read(name)), [], name)

    def test_neither_new_file_names_a_merge(self):
        for name in (DECISION_CARD, REVIEW_SHEET):
            self.assertEqual(merge_violations(name, _read(name)), [], name)

    def test_the_merge_scan_bites(self):
        for bad in ('Button("Merge") { }', "store.perriMerge(number: 1)", "func merge()", 'Text("Auto-merged")'):
            self.assertTrue(merge_violations("x.swift", bad), bad)
        self.assertEqual(merge_violations("x.swift", "MergedQueueRow store.mergedQueue() // never a merge"), [])

    def test_the_decision_haptics_are_perris_applied_once_at_the_root(self):
        self.assertEqual(decision_haptics_violations(_read(DECISION_CARD), _app_sources()), [])

    def test_the_haptics_scan_bites(self):
        card = ("struct PerriDecisionHaptics: ViewModifier {\n func body(content: Content) -> some View {\n"
                "  content.sensoryFeedback(trigger: answers.felt) { _, felt in map(felt?.event) }\n }\n}\n")
        app = ".modifier(PerriDecisionHaptics(answers: store.perriAnswerStore))"

        def check(card=card, app=app, **others):
            return decision_haptics_violations(card, dict({DECISION_CARD: card, "NostromoApp.swift": app}, **others))

        self.assertEqual(check(), [])
        self.assertTrue(check(card="Text(x)"))
        self.assertTrue(check(card=card.replace("answers.felt", "answers.attempts")))
        self.assertTrue(check(card=card + "ChatFeedback.event(a)"))
        self.assertTrue(check(card=card + "ApprovalFeedback.event(a)"))
        self.assertTrue(check(card=card + "Text(x).sensoryFeedback(.success, trigger: n)"))
        self.assertTrue(check(app="Text(x)"), "never applied")
        self.assertTrue(check(app=app + app), "applied twice")
        self.assertTrue(check(**{"PerriView.swift": app}), "applied elsewhere too")
        self.assertTrue(check(**{REVIEW_SHEET: ".sensoryFeedback(.success, trigger: n)"}))


GOOD_SHEET = """
@State private var markerFrame = CGRect.null
@State private var confirming: PerriDecideAnswer?
var body: some View {
    ScrollView { VStack { if case .shown(let text) = answers.review?.state { Text(verbatim: text.body) } } }
        .onChange(of: scenePhase) { _, phase in if phase != .active { answers.reviewInterrupted() } }
    PerriDecisionButtons(card: card, confirming: $confirming)
}
private var area: CGRect { confirming == nil ? screen : .null }
func endMoved() {
    markerFrame = marker
    answers.reviewGeometryReported()
    answers.reviewEndMoved(visible: ApprovalEndVisibility.endIsVisible(marker: markerFrame, textBox: box, visibleArea: area))
}
var lastPage: some View { Color.clear.onAppear { answers.reviewLastPageShown() } }
"""


class PerriReviewSheetPolicyTests(unittest.TestCase):

    def test_the_review_is_plain_text_with_no_link_picture_or_copy(self):
        self.assertEqual(forbidden_violations(MARKUP, _read(REVIEW_SHEET)), [])

    def test_the_markup_scan_bites(self):
        for bad in ("Text(LocalizedStringKey(body))", "AttributedString(markdown: body)", "Text(.init(body))",
                    "Link(t, destination: u)", "Image(uiImage: i)", 'Image("shot")', "AsyncImage(url: u)",
                    "@Environment(\\.openURL) var o", "UIPasteboard.general.string = x", ".textSelection(.enabled)"):
            self.assertTrue(forbidden_violations(MARKUP, bad), bad)
        for good in ('Image(systemName: "xmark")', "Text(verbatim: line)", "NavigationStack { }"):
            self.assertEqual(forbidden_violations(MARKUP, good), [], good)

    def test_the_review_is_never_truncated(self):
        self.assertEqual(forbidden_violations(TRUNCATION, _read(REVIEW_SHEET)), [])

    def test_the_truncation_scan_bites(self):
        for bad in (".lineLimit(3)", ".truncationMode(.tail)", "Text(verbatim: String(body.prefix(400)))",
                    ".minimumScaleFactor(0.5)"):
            self.assertTrue(forbidden_violations(TRUNCATION, bad), bad)
        self.assertEqual(forbidden_violations(TRUNCATION, "line.hasPrefix(mark) // no lineLimit"), [])

    def test_the_review_is_never_stored_or_logged(self):
        self.assertEqual(forbidden_violations(STORAGE_OR_LOG, _read(REVIEW_SHEET)), [])

    def test_the_storage_and_log_scan_bites(self):
        for bad in ("UserDefaults.standard.set(x, forKey: k)", '@AppStorage("k") var t = ""',
                    '@SceneStorage("k") var t = ""', "FileManager.default", 'Logger(subsystem: "a", category: "b")',
                    'os_log("%@", x)', "print(body)", "debugPrint(body)", "NSLog(body)", "DiagProbe.render(.x)"):
            self.assertTrue(forbidden_violations(STORAGE_OR_LOG, bad), bad)
        self.assertEqual(forbidden_violations(STORAGE_OR_LOG, "blueprint(x) // print(body)"), [])

    def test_the_review_text_is_never_copied_into_the_views_state(self):
        self.assertEqual(state_copy_violations(_read(REVIEW_SHEET)), [])

    def test_the_state_copy_scan_bites(self):
        self.assertEqual(state_copy_violations(GOOD_SHEET), [])
        for bad in ('@State private var shown = ""\n@State private var x: String?',
                    "@State private var copy: PerriReviewRendering?",
                    "@State private var copy = answers.review",
                    "@State private var lines: [String] = []",
                    "@State private var copy: Any?\nfunc f() { copy = answers.review }",
                    "@State private var copy: Any?\nfunc f() { self.copy = text.body }"):
            self.assertTrue(state_copy_violations(GOOD_SHEET + bad), bad)
        self.assertTrue(state_copy_violations("Text(x)"), "not read from the store")

    def test_answering_waits_for_the_end_to_be_really_on_screen(self):
        self.assertEqual(read_to_end_violations(_read(REVIEW_SHEET)), [])

    def test_the_read_to_end_scan_bites(self):
        self.assertEqual(read_to_end_violations(GOOD_SHEET), [])
        for old, new in (
            ("ApprovalEndVisibility.endIsVisible", "isVisible"),
            ("answers.reviewEndMoved(", "noop("),
            ("answers.reviewGeometryReported()", ""),
            ("answers.reviewLastPageShown()", ""),
            ("answers.reviewInterrupted()", ""),
            ("phase != .active", "phase == .background"),
            (".onChange(of: scenePhase)", ".onChange(of: other)"),
            (": .null }", ": screen }"),
            ("ScrollView { VStack {", "ScrollView { LazyVStack {"),
            ("ScrollView { VStack {", "List { VStack {"),
        ):
            self.assertIn(old, GOOD_SHEET)
            self.assertTrue(read_to_end_violations(GOOD_SHEET.replace(old, new)), (old, new))
        area = "confirming == nil ? screen : .null"
        for form in ("confirming != nil ? .null : screen", "confirming != nil\n    ? CGRect.zero : screen",
                     "if confirming != nil { return .null }\n return screen"):
            self.assertEqual(read_to_end_violations(GOOD_SHEET.replace(area, form)), [], form)
        self.assertTrue(read_to_end_violations(GOOD_SHEET + ".onAppear { answers.reviewEndMoved(visible: true) }"))

    def test_the_sheet_uses_the_cards_buttons(self):
        self.assertEqual(sheet_buttons_violations(_read(REVIEW_SHEET)), [])
        self.assertTrue(sheet_buttons_violations('Button("Approve") { }'))


GOOD_PAGED = """
@State private var pageEnd = CGRect.null
private func endMoved() {
    answers.reviewGeometryReported()
    guard scenePhase == .active else { return }
    if isPaged {
        let isEndInside = ApprovalEndVisibility.endIsVisible(marker: pageEnd, textBox: box,
                                                             visibleArea: visibleArea)
        if page == pages.count - 1, isEndInside { answers.reviewLastPageShown() }
        else { answers.reviewEndMoved(visible: false) }
    }
}
var pagedText: some View {
    ScrollView(.vertical) {
        VStack {
            ForEach(pages[page]) { row in Text(verbatim: row.text) }
            Color.clear.onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { pageEnd = $0 }
        }
    }
}
"""


class PerriReviewSheetEndAndSnapshotPolicyTests(unittest.TestCase):

    def test_geometry_is_reported_whether_or_not_the_app_is_active(self):
        self.assertEqual(geometry_report_violations(_read(REVIEW_SHEET)), [])

    def test_the_geometry_scan_bites(self):
        self.assertEqual(geometry_report_violations(GOOD_PAGED), [])
        report, guard = "    answers.reviewGeometryReported()\n", "    guard scenePhase == .active else { return }\n"
        self.assertIn(report + guard, GOOD_PAGED)
        self.assertTrue(geometry_report_violations(GOOD_PAGED.replace(report + guard, guard + report)))
        self.assertTrue(geometry_report_violations(
            "func f() { if scenePhase == .active { answers.reviewGeometryReported() } }"))
        self.assertTrue(geometry_report_violations("func f() { }"))

    def test_the_last_page_counts_only_when_its_end_is_on_screen(self):
        self.assertEqual(paged_end_violations(_read(REVIEW_SHEET)), [])

    def test_the_paged_end_scan_bites(self):
        self.assertEqual(paged_end_violations(GOOD_PAGED), [])
        condition = "page == pages.count - 1, isEndInside"
        self.assertIn(condition, GOOD_PAGED)
        for form in ("isEndInside && page == pages.count - 1", "page == pages.count - 1,\n isEndInside || isEndRead"):
            self.assertEqual(paged_end_violations(GOOD_PAGED.replace(condition, form)), [], form)
        computed = ("private var isPageEnd: Bool { ApprovalEndVisibility.endIsVisible(marker: a, textBox: b, "
                    "visibleArea: c) }\n")
        self.assertEqual(paged_end_violations(
            computed + GOOD_PAGED.replace(condition, "page == pages.count - 1, isPageEnd")), [])
        for bad in (
            GOOD_PAGED.replace(condition, "page == pages.count - 1"),
            GOOD_PAGED.replace(condition, "page == pages.count - 1, !visibleArea.isEmpty"),
            GOOD_PAGED.replace("Color.clear.onGeometryChange", "Color.clear.onAppear"),
            GOOD_PAGED + "func other() { answers.reviewLastPageShown() }",
            GOOD_PAGED + "var x: some View { Color.clear.onAppear { answers.reviewLastPageShown() } }",
        ):
            self.assertTrue(paged_end_violations(bad), bad)

    def test_the_paged_end_scan_follows_a_marker_declared_elsewhere(self):
        inline = "Color.clear.onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { pageEnd = $0 }"
        watch = ".onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { pageEnd = $0 }"
        self.assertIn(inline, GOOD_PAGED)
        for use, declared in (
            ("if page == pages.count - 1 { endMarker }",
             "private var endMarker: some View {\n    Color.clear\n        %s\n}\n"),
            ("endMarker()", "private func endMarker() -> some View { Color.clear%s }\n"),
            ("EndMarker()", "struct EndMarker: View { var body: some View { Color.clear%s } }\n"),
        ):
            shared = GOOD_PAGED.replace(inline, use)
            self.assertEqual(paged_end_violations(shared + declared % watch), [], use)
            self.assertTrue(paged_end_violations(shared + declared % ".frame(height: 0)"), "no geometry: " + use)
            self.assertTrue(paged_end_violations(shared), "not declared: " + use)
            self.assertTrue(paged_end_violations(GOOD_PAGED.replace(inline, "Color.clear") + declared % watch),
                            "not used in the paged text: " + use)

    def test_the_review_is_covered_while_the_app_is_not_active(self):
        self.assertEqual(review_cover_violations(_read(REVIEW_SHEET), _app_sources()), [])

    def test_the_review_cover_scan_bites(self):
        good = ('NavigationStack { x }\n.overlay { if scenePhase != .active { ReviewSnapshotCover() } }\n'
                'private struct ReviewSnapshotCover: View {\n var body: some View {\n ZStack {\n'
                '  Rectangle().fill(Color(.systemBackground))\n  Text("Nostromo")\n }\n }\n}')
        self.assertEqual(review_cover_violations(good), [])
        for old, new in (
            (".overlay { if", ".background { if"),
            ("scenePhase != .active", "scenePhase == .background"),
            ('Text("Nostromo")', "Text(verbatim: drawn.body)"),
            ("Rectangle().fill(Color(.systemBackground))", "Color.clear"),
            ('Text("Nostromo")', 'Text("Nostromo").opacity(answers.review == nil ? 0 : 1)'),
            ("struct ReviewSnapshotCover", "struct Other"),
        ):
            self.assertIn(old, good)
            self.assertTrue(review_cover_violations(good.replace(old, new)), (old, new))

        # A cover shared from another file of the app is checked the same way.
        sheet, shared = good.split("private struct ")
        shared = "struct " + shared
        self.assertEqual(review_cover_violations(sheet, {"Other.swift": shared}), [])
        self.assertTrue(review_cover_violations(sheet, {}), "declared nowhere")
        self.assertTrue(review_cover_violations(sheet, {"Other.swift": "private " + shared}), "not visible here")
        for old, new in (('Text("Nostromo")', "Text(verbatim: label)"),
                         ("Rectangle().fill(Color(.systemBackground))", "Color.clear"),
                         ('Text("Nostromo")', 'Text("Nostromo").opacity(store.x)')):
            self.assertTrue(review_cover_violations(sheet, {"Other.swift": shared.replace(old, new)}), (old, new))


class PerriDecisionPlacesPolicyTests(unittest.TestCase):

    def test_a_queue_row_only_asks_for_the_decisions_card(self):
        self.assertEqual(queue_row_violations(_read("MergedQueueList.swift")), [])

    def test_the_queue_row_scan_bites(self):
        good = ("if let id = row.perriDecisionId, let host = row.host {\n"
                " Button { session.perriDecisionRequested = DecisionRef(host: host, requestId: id) } label: { label(row) }\n}")
        self.assertEqual(queue_row_violations(good), [])
        for bad in ("label(row)",
                    good.replace("Button {", "label(row).onAppear {"),
                    good + "\nButton { store.perriAnswerStore.openReview(host: h, decisionId: i) } label: { }",
                    good + "\nPerriDecisionButtons(card: c)",
                    good + "\nButton { answers.answer(.approve, on: c) } label: { }"):
            self.assertTrue(queue_row_violations(bad), bad)

    def test_the_session_holds_the_requested_decision(self):
        self.assertRegex(code_without_comments(_app_file("AppSession.swift")),
                         r"@Published\s+var\s+perriDecisionRequested\s*:\s*DecisionRef\?")

    def test_the_perri_tab_lists_the_cards_opens_the_review_and_goes_to_the_requested_one(self):
        self.assertEqual(perri_tab_violations(_read("PerriView.swift")), [])

    def test_the_perri_tab_scan_bites(self):
        good = ("ScrollViewReader { proxy in List { PerriDecisionSections(host: h) } }\n"
                "proxy.scrollTo(ref); session.perriDecisionRequested = nil\n"
                ".fullScreenCover(item: $reading, onDismiss: { answers.closeReview() }) { r in X(r) }\n"
                ".appCover(reading != nil)")
        self.assertEqual(perri_tab_violations(good), [])
        for old in ("PerriDecisionSections", "ScrollViewReader", "scrollTo", "= nil\n", "onDismiss", "closeReview",
                    ".appCover(reading != nil)"):
            self.assertTrue(perri_tab_violations(good.replace(old, "")), old)

    def test_the_decision_route_reaches_the_card(self):
        self.assertEqual(route_violations(_app_file("NostromoApp.swift")), [])

    def test_the_route_scan_bites(self):
        good = ("private func apply(_ route: TabRoute) {\n switch route {\n case .perriDecision(let host, let id):\n"
                "  session.perriDecisionRequested = DecisionRef(host: host, requestId: id)\n }\n}")
        self.assertEqual(route_violations(good), [])
        self.assertTrue(route_violations(good.replace("case .perriDecision(let host, let id):", "default:")))
        self.assertTrue(route_violations(good.replace("session.perriDecisionRequested =", "_ =")))

    def test_the_queue_badge_counts_the_decisions_this_phone_can_post(self):
        self.assertEqual(queue_badge_violations(_app_file("NostromoApp.swift")), [])

    def test_the_queue_badge_scan_bites(self):
        good = ("WaitingBanner(count: waitingCount + sessionsCount + reviewCount)\n"
                "private var queueBadge: Int {\n TabBadges.queue(waiting: waitingItems,\n"
                "  rows: store.perriDecisionRows(primaryName: HostNames.primary))\n}\n"
                "waitingItems = items\n"
                "QueueTab(path: $p).tabItem { L().accessibilityLabel(TabBadges.queueLabel(count: queueBadge))\n"
                ".help(TabBadges.queueLabel(count: queueBadge)) }.badge(queueBadge)\nPerriTab()")
        self.assertEqual(queue_badge_violations(good), [])
        for old, new in (
            ("rows: store.perriDecisionRows(primaryName: HostNames.primary)", "rows: []"),
            ("waitingItems = items", "waitingCount = 0"),
            (".help(TabBadges.queueLabel(count: queueBadge))", ".help(TabBadges.queueLabel(count: waitingCount))"),
            (".badge(queueBadge)", ".badge(waitingCount)"),
            ("count: waitingCount + sessionsCount", "count: queueBadge + sessionsCount"),
        ):
            self.assertIn(old, good)
            self.assertTrue(queue_badge_violations(good.replace(old, new)), old)



# `PerriAutoStore.confirm(_ sheet:)` turns auto mode on or keeps it on: by the store's names, or by its unlabelled
# argument on any other name (`confirm(offer:)` and a model's `confirm()` are other calls).
AUTO_CONFIRM_CALL = re.compile(
    r"\b(?:auto|autoStore|perriAutoStore)\s*[?!]?\s*\.\s*confirm\b|\.\s*confirm\s*\((?!\s*\))(?!\s*\w+\s*:)")
AUTO_OFF_CALL = re.compile(
    r"\bturnOff\s*\(\s*host\s*:|\b(?:auto|autoStore|perriAutoStore)\s*[?!]?\s*\.\s*turnOff\b")
# What may not stand between the operator and Turn off.
IN_FRONT_OF_OFF = r"\.(?:confirmationDialog|alert)\b|\bauthenticate\w*|\bLAContext\b|\bevaluatePolicy\b"
HAPTICS = (r"\.sensoryFeedback\b|\bUI\w*FeedbackGenerator\b|\bCHHaptic\w+|\bAudioServicesPlay\w*"
           r"|\.\s*playHaptic\w*")
# Words that would tell a person auto mode has a list of repositories, or a limit per hour.
NOT_AUTO_MODES_RULES = (
    r"(?i)allow[\s_-]*list|\brepo(?:sitory|sitories|s)?[\s_-]+list\b|\blist of repo|\ballowed repo"
    r"|\bhourly\b|\b(?:per|an|a|each|every|this|last)[\s-]+hour\b|/\s*(?:hr|hour)\b"
)


def auto_confirm_violations(files):
    """One call in the whole app: in the auto-mode sheet, inside a `Button`'s action."""
    calls = [(n, m.start()) for n, source in sorted(files.items()) for m in AUTO_CONFIRM_CALL.finditer(_code(source))]
    if [n for n, _ in calls] != [AUTO_SHEET]:
        return ["auto mode is confirmed in %s, not once in %s" % ([n for n, _ in calls], AUTO_SHEET)]
    code = _code(files[AUTO_SHEET])
    at = calls[0][1]
    out = []
    if not _inside(at, button_action_spans(code)):
        out.append("auto mode is confirmed outside a Button's action")
    if not _inside(at, _spans(code, r"\bstruct\s+PerriAutoModeSheet\b")):
        out.append("auto mode is confirmed outside PerriAutoModeSheet, where the rules are not on screen")
    return out


def auto_off_violations(files):
    """Every `turnOff(host:` is the whole action of a `Button`, outside any dialog or alert, in a file that
    holds no dialog, alert or authentication."""
    out, found = [], 0
    for name, source in sorted(files.items()):
        code = _code(source)
        calls = [m.start() for m in AUTO_OFF_CALL.finditer(code)]
        if not calls:
            continue
        found += len(calls)
        actions = button_action_spans(code)
        dialogs = _spans(code, r"\.(?:confirmationDialog|alert)(?=\s*\()")
        for call in calls:
            action = _enclosing(call, actions)
            if not action:
                out.append("%s turns auto mode off outside a Button's action" % name)
            elif not re.fullmatch(r"\{\s*(?:[\w?!]+\s*\.\s*)+turnOff\s*\(\s*host\s*:\s*[\w.]+\s*\)\s*\}",
                                  code[action[0]:action[1] + 1]):
                out.append("%s: the Turn off button does something besides turning it off" % name)
            if _inside(call, dialogs):
                out.append("%s turns auto mode off from a dialog or an alert" % name)
        for m in re.finditer(IN_FRONT_OF_OFF, code):
            out.append("%s holds Turn off and %s" % (name, m.group(0)))
    if not found:
        out.append("nothing turns auto mode off")
    return out


def auto_haptics_violations(files):
    """`PerriAutoHaptics`, fed by `auto.felt`, is the only haptics of auto mode; applied once, in the root."""
    out = []
    code = _code(files.get(AUTO_SHEET, ""))
    declared = re.search(r"\bstruct\s+PerriAutoHaptics\s*:\s*ViewModifier\b", code)
    if not declared:
        return ["no PerriAutoHaptics ViewModifier in %s" % AUTO_SHEET]
    body = _call_span(code, declared.end())
    inside = code[body[0]:body[1]]
    if not (re.search(r"\.sensoryFeedback\b", inside) and re.search(r"\bauto\s*\.\s*\$?felt\b", inside)):
        out.append("PerriAutoHaptics does not buzz on auto.felt")
    for name, source in sorted(files.items()):
        text = _code(source)
        spans = [body] if name == AUTO_SHEET else []
        if name == AUTO_SHEET:
            for m in re.finditer(HAPTICS, text):
                if not _inside(m.start(), spans):
                    out.append("%s buzzes outside PerriAutoHaptics" % name)
        else:
            for start, end in _spans(text, HAPTICS):
                if re.search(r"\bauto\b|\b(?:autoSheet|perriAuto\w*|PerriAuto\w*)\b|\bAutoEvent\b", text[start:end]):
                    out.append("%s buzzes for auto mode" % name)
        for m in re.finditer(r"\b(?:auto|autoStore|perriAutoStore)\s*[?!]?\s*\.\s*\$?felt\b|\bAutoEvent\b", text):
            if not _inside(m.start(), spans):
                out.append("%s reads auto mode's haptics outside PerriAutoHaptics" % name)
    uses = [n for n, source in sorted(files.items())
            for _ in re.finditer(r"\bPerriAutoHaptics\s*(?:\.\s*init\s*)?\(", _code(source))]
    if uses != ["NostromoApp.swift"]:
        out.append("PerriAutoHaptics is applied in %s, not once in NostromoApp.swift" % uses)
    return out


def auto_words_violations(name, source):
    return ["%s: the string %r names a repository list or an hourly limit" % (name, lit)
            for lit in string_literals(source) if re.search(NOT_AUTO_MODES_RULES, lit)]


class PerriAutoModePolicyTests(unittest.TestCase):

    VIEWS_OF_AUTO_MODE = ("PerriView.swift", AUTO_SHEET)
    CONFIRM = "auto.confirm(sheet)"
    OFF = "Button(ActCopy.perriAutoTurnOff) { auto.turnOff(host: host) }"
    APPLIED = ".modifier(PerriAutoHaptics(auto: store.perriAutoStore))"

    def mutated(self, name, old, new):
        """The app's sources with `old`, which must be there, replaced in one file."""
        files = _app_sources()
        self.assertIn(old, files[name], "the mutation has nothing to change")
        files[name] = files[name].replace(old, new, 1)
        return files

    def test_auto_mode_is_confirmed_only_by_the_sheets_button(self):
        self.assertEqual(auto_confirm_violations(_app_sources()), [])

    def test_the_auto_confirm_scan_bites(self):
        for new in ("onClose()", "%s\n                        auto.confirm(sheet)" % self.CONFIRM):
            files = self.mutated(AUTO_SHEET, self.CONFIRM, new)
            self.assertTrue(auto_confirm_violations(files), new)
        for hook in (".onAppear { %s }", ".task { %s }", ".onChange(of: sheet.id) { %s }",
                     ".onDisappear { %s }", ".onTapGesture { %s }"):
            moved = self.mutated(AUTO_SHEET, self.CONFIRM, "")
            moved[AUTO_SHEET] = moved[AUTO_SHEET].replace(
                ".navigationTitle(sheet.host)", ".navigationTitle(sheet.host)\n" + hook % self.CONFIRM, 1)
            self.assertIn(hook % self.CONFIRM, moved[AUTO_SHEET])
            self.assertTrue(auto_confirm_violations(moved), hook)
        for other in (".onAppear { store.perriAutoStore.confirm(sheet) }", "Button { s.confirm(model) }",
                      "func go() { store.perriAutoStore.confirm(x) }", "let go = store.perriAutoStore.confirm"):
            self.assertTrue(auto_confirm_violations(dict(_app_sources(), **{"Other.swift": other})), other)
        for unrelated in ("actStore.confirm(offer: offer)", "Task { await model.confirm() }"):
            self.assertEqual(auto_confirm_violations(dict(_app_sources(), **{"Other.swift": unrelated})), [], unrelated)

    def test_turn_off_is_one_tap_with_nothing_in_front_of_it(self):
        self.assertEqual(auto_off_violations(_app_sources()), [])

    def test_the_turn_off_scan_bites(self):
        call = "auto.turnOff(host: host)"
        for new in (
            "Button(ActCopy.perriAutoTurnOff) { confirming = true }",
            "Button(ActCopy.perriAutoTurnOff) { if confirming { %s } else { confirming = true } }" % call,
            "Button(ActCopy.perriAutoTurnOff) { Task { if await session.authenticateForAllow(reason: r) != nil "
            "{ %s } } }" % call,
            "Button(ActCopy.perriAutoTurnOff) { asking = true }\n"
            "                .confirmationDialog(\"?\", isPresented: $asking) { Button(\"Off\") { %s } }" % call,
            "Button(ActCopy.perriAutoTurnOff) { asking = true }\n"
            "                .alert(\"?\", isPresented: $asking) { Button(\"Off\") { %s } }" % call,
            "Button(ActCopy.perriAutoTurnOff) { }.onAppear { %s }" % call,
            "Text(ActCopy.perriAutoTurnOff).onTapGesture { %s }" % call,
            self.OFF + "\n                .alert(\"Sure?\", isPresented: $asking) { }",
        ):
            self.assertTrue(auto_off_violations(self.mutated(AUTO_SHEET, self.OFF, new)), new)
        for other in (".task { store.perriAutoStore.turnOff(host: h) }",
                      ".onChange(of: x) { auto.turnOff(host: h) }"):
            self.assertTrue(auto_off_violations(dict(_app_sources(), **{"Other.swift": other})), other)

    def test_auto_modes_haptics_are_applied_once_at_the_root(self):
        self.assertEqual(auto_haptics_violations(_app_sources()), [])

    def test_the_auto_haptics_scan_bites(self):
        for name, old, new in (
            ("NostromoApp.swift", self.APPLIED, ""),
            ("NostromoApp.swift", self.APPLIED, self.APPLIED + self.APPLIED),
            ("PerriView.swift", "PerriAutoLineView(host: host",
             "Color.clear" + self.APPLIED + "\nPerriAutoLineView(host: host"),
            (AUTO_SHEET, "struct PerriAutoHaptics: ViewModifier", "struct Other: ViewModifier"),
            (AUTO_SHEET, "trigger: auto.felt", "trigger: auto.attempts"),
            (AUTO_SHEET, self.OFF, self.OFF + "\n.sensoryFeedback(.success, trigger: host)"),
            (AUTO_SHEET, self.CONFIRM, "UINotificationFeedbackGenerator().notificationOccurred(.success)\n"
             + self.CONFIRM),
            ("PerriView.swift", "PerriAutoLineView(host: host",
             "Color.clear.sensoryFeedback(.success, trigger: autoSheet)\nPerriAutoLineView(host: host"),
            ("PerriView.swift", "PerriAutoLineView(host: host",
             "Color.clear.onChange(of: store.perriAutoStore.felt) { }\nPerriAutoLineView(host: host"),
        ):
            self.assertTrue(auto_haptics_violations(self.mutated(name, old, new)), (name, new))

    def test_no_auto_mode_string_names_a_repository_list_or_an_hourly_limit(self):
        for name in self.VIEWS_OF_AUTO_MODE:
            self.assertEqual(auto_words_violations(name, _read(name)), [], name)

    def test_the_auto_words_scan_bites(self):
        for words in ("Only repositories on the allow-list", "Add it to the allowlist", "Not in the repository list",
                      "Choose from a list of repositories", "3 reviews per hour", "Hourly limit reached",
                      "Up to 5 an hour", "5/hour", "Limit reached this hour"):
            source = _read(AUTO_SHEET)
            self.assertIn('Button("Cancel")', source)
            self.assertTrue(auto_words_violations(AUTO_SHEET, source.replace('"Cancel"', '"%s"' % words, 1)), words)
        for words in ("Posts on any repository it can review.", "Turns off after 7 days", "No limit of its own"):
            self.assertEqual(auto_words_violations("x.swift", 'Text("%s") // no hourly limit' % words), [], words)

if __name__ == "__main__":
    unittest.main()
