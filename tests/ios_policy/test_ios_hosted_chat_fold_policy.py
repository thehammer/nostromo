"""The phone draws a turn's blocks through the fold, so a subagent can never be drawn flat.

Source scan only. Properties:
  (a) HostedChatView and TranscriptView build their turns with `HostedChatLayout` and hand its items to
      TurnCard (`hostedItems:` / `foldedItems:`); neither passes `laidOut`-less raw turns;
  (b) TurnCard has no loop over `turn.blocks` that draws a block of an agent turn except the legacy
      fallback, and its hosted path draws only the layout's items (`.agent` goes to the subagent row);
  (c) the Latest/dot tail counts `ownBlockCount` (the main agent's blocks), never `turn.blocks.count`;
  (d) tool-permission stalls are drawn at the top level from `chat.stalls` (the card, the kept card and
      the stall card), never inside a subagent row, and nothing names an agent as asking for one;
  (e) the primary's TurnCard path draws plain items only: `BlockView` and a non-expanding agent row.

Each check is a function over text returning violations; a "bites" test feeds it a broken string.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import os
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
VIEWS = os.path.join(REPO_ROOT, "iOS", "Nostromo", "Views")


def _read(name):
    with open(os.path.join(VIEWS, name), encoding="utf-8") as f:
        return f.read()


def _brace_body(code, open_at):
    depth = 0
    for i in range(open_at, len(code)):
        if code[i] == "{":
            depth += 1
        elif code[i] == "}":
            depth -= 1
            if depth == 0:
                return code[open_at:i + 1]
    return ""


def hosted_view_violations(code):
    out = []
    if "chat.layout.turns" not in code:
        out.append("HostedChatView does not lay its turns out through the store's cached layout")
    if "HostedChatLayout(" in code:
        out.append("HostedChatView builds the layout itself, per render")
    if re.search(r"ForEach\(chat\.turns", code):
        out.append("HostedChatView draws chat.turns directly, flat")
    if "hostedItems: laidOut.items" not in code:
        out.append("HostedChatView does not pass the layout's items to TurnCard")
    if "lastTurnBlockCount: chat.layout.turns.last?.ownBlockCount" not in code:
        out.append("the Latest tail does not count only the main agent's blocks")
    loop = re.search(r"ForEach\(chat\.stalls\)\s*\{\s*stall\s+in", code)
    body = _brace_body(code, code.index("{", loop.start() + len("ForEach(chat.stalls)") - 1)) if loop else ""
    if not loop:
        out.append("stalls are not drawn at the top level from chat.stalls")
    else:
        for needed in ("ApprovalStallCard(", "ApprovalCardView("):
            if needed not in body:
                out.append("the stall loop does not draw " + needed)
    if "Asked by" in code or "agentAsking" in code:
        out.append("a prompt is attributed to an agent")
    return out


def primary_view_violations(code):
    out = []
    if "store.layout.turns" not in code or "foldedItems: laidOut.plainItems" not in code:
        out.append("TranscriptView does not draw its turns through the fold")
    return out


def turn_card_violations(code):
    out = []
    if "case .agent(let agent):" not in code or "HostedSubagentRowView(" not in code:
        out.append("TurnCard does not draw an agent as one subagent row")
    if "ForEach(hostedItems" not in code:
        out.append("TurnCard's hosted path does not draw the layout's items")
    folded = re.search(r"else if let items = foldedItems\s*\{", code)
    if not folded:
        out.append("TurnCard has no primary path for foldedItems")
    else:
        body = _brace_body(code, folded.end() - 1)
        if "HostedToolRow" in body or "expandableBody" in body or "expandable: true" in body:
            out.append("the primary path draws an expandable row")
        if "expandable: false" not in body or "BlockView(block: block, canAnswer: canAnswer" not in body:
            out.append("the primary path does not draw blocks as BlockView and agents as plain rows")
    if "[HostedChatLayout.PlainItem]?" not in code:
        out.append("foldedItems is not the plain item type")
    if "this Mac" in code:
        out.append("a hard-coded host name")
    return out


class HostedChatFoldPolicy(unittest.TestCase):
    def test_hosted_chat_goes_through_the_fold(self):
        self.assertEqual(hosted_view_violations(_read("HostedChatView.swift")), [])

    def test_primary_transcript_goes_through_the_fold(self):
        self.assertEqual(primary_view_violations(_read("TranscriptView.swift")), [])

    def test_turn_card_draws_agents_as_one_row(self):
        self.assertEqual(turn_card_violations(_read("TranscriptBlocks.swift")), [])

    def test_the_approval_files_are_not_touched_by_this_job(self):
        # The card's own views and gate stay as they were: no subagent word reaches them.
        for name in ("ApprovalCardView.swift",):
            self.assertNotIn("HostedSubagentRow", _read(name))

    def test_checks_bite(self):
        self.assertTrue(hosted_view_violations("ForEach(chat.turns, id: \\.id) { }"))
        self.assertTrue(primary_view_violations("TurnCard(turn: turn)"))
        self.assertTrue(turn_card_violations("ForEach(turn.blocks)"))

    def test_stall_check_bites(self):
        real = _read("HostedChatView.swift")
        # an empty loop over the stalls (the old substring check passed this)
        empty = re.sub(r"ForEach\(chat\.stalls\)\s*\{\s*stall\s+in", "ForEach(chat.stalls) { stall in }\n{ _ in", real, count=1)
        self.assertNotEqual(empty, real)
        self.assertTrue(hosted_view_violations(empty))
        self.assertTrue(hosted_view_violations(real.replace("ApprovalStallCard(", "Text(")))
        self.assertTrue(hosted_view_violations(real.replace("ForEach(chat.stalls)", "ForEach(drawn.stalls)")))

    def test_nothing_names_an_agent_as_asking(self):
        self.assertTrue(hosted_view_violations(_read("HostedChatView.swift") + '\nText("Asked by \\(agent)")'))
        kit = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit", "Store", "HostedChatLayout.swift")
        with open(kit, encoding="utf-8") as f:
            self.assertNotIn("agentAsking", f.read())

    def test_the_primary_path_bites_on_an_expandable_row(self):
        real = _read("TranscriptBlocks.swift")
        self.assertEqual(turn_card_violations(real), [])
        bad = real.replace("expandable: false", "expandable: true", 1)
        self.assertNotEqual(bad, real)
        self.assertTrue(turn_card_violations(bad))
        self.assertTrue(turn_card_violations(real.replace("[HostedChatLayout.PlainItem]?", "[HostedChatLayout.Item]?")))
        self.assertTrue(turn_card_violations(real.replace("BlockView(block: block, canAnswer: canAnswer", "Text(", 1)))


if __name__ == "__main__":
    unittest.main()
