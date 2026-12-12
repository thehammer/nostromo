# Phone chat reopens scrolled past the end of the conversation (blank screen until scrolled)

Filed: 2026-12-11 by the Nostromo (Claudia) session, from the operator's phone screenshot (3:54, Sessions tab, hosted chat "Nostromo" on kobe, Idle). Status: open, not diagnosed. Forwarded to Hudson (conversation view).

## What happened

On returning to a chat he had left, the transcript area was entirely blank: the header and the message box drew normally, but the scroll position sat beyond the end of the conversation by about a screen. He scrolled back up to find the conversation. After that one manual scroll the position clamped and stayed correct; he could not scroll back down to the blank area.

## Expected

Returning to a chat shows the latest message at the bottom, as when it was left.

## Notes

- The session is long and received new turns while he was away, including his own messages with a pasted picture.
- His installed build predates some of the 12-09 / 12-10 merges: check which it includes.
- Guesses, unverified: the scroll-to-latest / bottom anchor runs against a content height that then shrinks (delivered-message pruning #686; background-subagent folding #697; the kept read-only approval card; picture rows from #706 sizing after first layout; the composer's inset height changing), or before the lazy stack has laid out the tail.
- Seen once so far. Not known whether it is new.

## Update 2026-12-11 (operator, from the phone, 4:02)

- "Confirmed-ish": the blank screen shows up only when he returns to a session that received new agent messages while he was away.
- A second trigger WITHOUT leaving the chat: right after he sent a message (session "Clara issues" on kobe, agent running, keyboard up), the transcript went blank the same way. In that screenshot the jump-to-latest button is visible with its new-content dot, so the view believes it is not at the bottom.
- His build: the phone matches Kobe, built from main at `81f40b07` (2026-12-10).
- Owner: Hudson (Mother job 6fd93d7d, branch `fix/ios-chat-scroll-past-end`).
- 2026-12-11, operator: when the transcript is blank, tapping the jump-to-latest button does nothing; only a manual scroll recovers the conversation. So re-issuing the scroll-to-bottom is a no-op in that state.

## Fix (PR #720; not yet checked on a device)

Branch `fix/ios-chat-scroll-past-end`. The cause below is a hypothesis read from the code, not reproduced.

- `conversation` uses a plain `VStack` instead of a `LazyVStack` (the transcript is capped at 20 turns), so heights are real and `scrollTo(bottomID)` always has a target.
- "At bottom" comes from geometry: `ConversationScroll.place(content:visible:)` returns `atEnd`, `above` or `pastEnd` (slack 24 pt). The bottom marker's `onAppear`/`onDisappear` are gone.
- `pastEnd` with no drag in progress scrolls to the bottom, at most `maxCorrections` (3) times in a row.
- Every automatic scroll goes through `scrollToLatest` (now, and once more on the next main-queue turn). This phone's own send pins the chat to the end; returning to the chat scrolls if following.
- Policy scan and kit tests cover the above. Stays open until checked on the phone.

Follow-up (branch `fix/ios-chat-scroll-followup`; not yet checked on a device):

- Content shorter than the viewport is `pastEnd` too when its top sits above the viewport's top by more than the slack (a re-attach that swaps in a short session while the offset is large); otherwise `atEnd`.
- The pin on this phone's own send keys on the newest message's id (`ConversationScroll.pinsOnSend`), not the message count: at the cap an append is trimmed in the same call and the count does not grow.
- The finger-down `DragGesture` sits on `conversation`, which is an ancestor of every approval card. It runs no action; the policy scan allows only that one gesture, by name.
- Known limit: if the bounded corrections (3) fail, the screen can stay blank WITHOUT a Latest button, because the chat believes it follows. A manual scroll still recovers it.
- Device checks still owed for the gesture:
  1. A normal scroll with a fling into the bottom still bounces.
  2. Dragging the keyboard down interactively still works.
  3. Selecting text in a reply still works.
