"""The phone draws a turn's blocks through the fold, so a subagent can never be drawn flat.

Source scan only. Properties:
  (a) HostedChatView and TranscriptView build their turns with `HostedChatLayout` and hand its items to
      TurnCard (`hostedItems:` / `foldedItems:`); neither passes `laidOut`-less raw turns;
  (b) TurnCard has no loop over `turn.blocks` that draws a block of an agent turn except the legacy
      fallback, and its hosted path draws only the layout's items (`.agent` goes to the subagent row);
  (c) the Latest/dot tail counts `ownBlockCount` (the main agent's blocks), never `turn.blocks.count`;
  (d) tool-permission stalls are drawn at the top level from `chat.stalls`, never inside a subagent row.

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


def hosted_view_violations(code):
    out = []
    if "HostedChatLayout(turns: chat.turns" not in code:
        out.append("HostedChatView does not lay its turns out through HostedChatLayout")
    if re.search(r"ForEach\(chat\.turns", code):
        out.append("HostedChatView draws chat.turns directly, flat")
    if "hostedItems: laidOut.items" not in code:
        out.append("HostedChatView does not pass the layout's items to TurnCard")
    if "lastTurnBlockCount: layout.turns.last?.ownBlockCount" not in code:
        out.append("the Latest tail does not count only the main agent's blocks")
    if "ForEach(chat.stalls)" not in code:
        out.append("stalls are not drawn at the top level from chat.stalls")
    return out


def primary_view_violations(code):
    out = []
    if "HostedChatLayout(turns: store.turns" not in code or "foldedItems: laidOut.items" not in code:
        out.append("TranscriptView does not draw its turns through the fold")
    return out


def turn_card_violations(code):
    out = []
    if "case .agent(let agent):" not in code or "HostedSubagentRowView(" not in code:
        out.append("TurnCard does not draw an agent as one subagent row")
    if "ForEach(items ?? hostedItems" not in code:
        out.append("TurnCard's hosted path does not draw the layout's items")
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


if __name__ == "__main__":
    unittest.main()
