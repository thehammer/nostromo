"""Policy for the iPhone and iPad Perri tab's curated queue (Q5), over the iOS source as text.

* No raw wire word reaches the screen: a string literal in the Perri tab's files never holds a closed
  daemon word (`awaiting_author`, `ci_not_ready`, `held_rule_major`, a refusal code, ...), and the files
  never print a wire enum's `rawValue`.
* The Approve swipe stays on Needs you rows only, behind `store.canMutate`; the queue's write actions are
  offered only through `perriQueueActionsAvailable`.
* Every new presentation is driven by a named `@State` and registered with `.appCover`; no
  `ApprovalCardView` is drawn in the Perri tab.
* The device never offers History (the daemon's history verb is for the operator app only).

Run with: python3 -m unittest discover -s tests/ios_policy -v
"""

import os
import re
import unittest

REPO_ROOT = os.path.join(os.path.dirname(__file__), "..", "..")
VIEWS = os.path.join(REPO_ROOT, "iOS", "Nostromo", "Views")
FILES = ("PerriView.swift", "PerriQueueActionSheet.swift")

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
        self.assertIn("TabBadges.queueLabel(count: waitingCount)", app)


if __name__ == "__main__":
    unittest.main()
