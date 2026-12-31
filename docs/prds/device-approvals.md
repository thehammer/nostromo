---
node_id: device-approvals
title: "Answer a session's approval prompt from the phone, then the watch"
grain: goal
status: done
parent_id: null
plan_docs: [".claude/plans/device-approvals-1a-daemon-fixup.md", ".claude/plans/device-approvals-1c-ios-fixup.md", ".claude/plans/device-approvals-2-push-index.md", ".claude/plans/device-approvals-index.md"]
created: 2026-11-30
updated: 2026-12-05
---
# PRD: Answer a session's approval prompt from the phone, then the watch

**Author:** Ada
**Status:** Draft, 2026-12-05. Decisions open (see "Decisions for the operator"). Not ready for Archie until they are answered.
**Source:** the operator, 2026-12-05, reversing D2: "Either way, reverse D2." Approvals via the watch is one of his three most-wanted features.
**Builds on, and does not repeat:** `docs/prds/device-chat-and-perri-review.md` (the Act tier, three-step grant, Act session D3, R1–R8, Device activity, "Not sent" reasons); `docs/prds/apple-watch.md` (slice C: the watch as its own Act device; slice D, which this PRD replaces); `docs/prds/session-device-access-unlock-and-indicator.md` (the access chip, Share with My Devices); `docs/terminal.md` "Offered commands" and "Mac app (slice 2b)" (what you see is what runs, hidden characters); `docs/push-enrichment.md` and the push relay PRD; decisions D1–D8 in `.claude/notes/2026-11-30-device-act-tier-decisions-d1-d8.md`.

> In one paragraph: on a focus the phone can already send to, a pending
> tool-permission prompt becomes a card on the phone showing the exact
> command or path, the focus and the host, with **Allow once** and **Deny**.
> Allow needs Face ID for that answer and is bound to the exact text shown;
> a changed prompt cannot be approved. "Always allow" never leaves the Mac.
> A new push says only that a session on a host is waiting for approval.
> The watch follows, with its own key, for prompts that fit a wrist.

---

## Today (read from `main` at `d534fe78`, 2026-12-05)

- **The prompt on the Mac.** The daemon holds a tool call and the Mac app shows an approval card: who asks ("Cody wants to run Bash"), the tool input exactly as the session sent it, the working directory, the reason it was held, the agent's own description (labelled as its claim), and for `rm` / `rmdir` / `mv` a preview of what would be touched. Options: Deny, Deny with note, Deny & stop, Allow once, and, only when the daemon offers them, "This session" (a session rule) and "Always allow…" (a persisted rule) inside a menu. Keyboard focus starts on Deny when the text has invisible or direction-changing characters. A held request times out after **15 minutes** (`src/approvals/broker.rs`, `APPROVAL_TIMEOUT`).
- **None of that reaches a device.** The approval request is local-only on the wire: only a **count** per focus reaches a LAN peer (`src/approvals/wire.rs`). The phone's chat for a personal satellite's focus shows a control-less stall card, "Claude wants to run <tool>: <target>. Approve it on <host>.", then "Approved on <host>" / "Denied on <host>" (`iOS/Nostromo/Views/ApprovalStallCard.swift`).
- **Push.** The push engine's closed vocabulary has three individual kinds, Mother, Decision and Review, plus the Summary (`src/push/wire.rs`, `src/push/vocab.rs`). No approval or session push exists. D6 ("waiting on you") is not built. Notifications carry no action buttons.
- **Session questions** (single-question, single-choice) are already answerable from an Act phone. That is the precedent this PRD extends.

### What the operator is seeing "on the Queue tab" (investigated)

It is **not a push and not a banner**. It is a row in the iPhone app's **Queue tab**, in a group headed **"Needs you N"** at the top of the list, reading **"A session has 1 request waiting"** with the footnote **"Answer it on your Mac"** (and, for a held decision, the decision's prompt with the same footnote).

- Where: the Queue tab's merged list (`iOS/Nostromo/Views/MergedQueueList.swift`) adds, beside Mother jobs, every **satellite's** sessions, held decisions and pending-approval counts (`Shared/NostromoKit/Sources/NostromoKit/Store/MergedQueue.swift`, `approvalRow` / `decisionRow`); the "Needs you" grouping and the hand icon come from `QueueStateGroups.swift`; the wording from `NeedsYou/ReasonPhrases.swift` (`approvalLine`, `answerOnYourMac`). It came in with W11 slice 2 (#554).
- Intended? Yes, as built: the comment on the merged list says a satellite's held decision or approval "is a row that says to answer it on the Mac". It is only on the Queue tab. Other tabs show it only weakly: the Sessions tab shows the focus with a small orange question-mark state, with no words; the Queue tab's badge counts active Mother jobs, not things that need him. (The one thing that does appear over every tab is the full-screen **decision sheet** for an `ask_decision` request; that is a different item.) The primary's own approvals are not listed at all (the primary is passed no approval counts).
- So D6 does **not** partly exist. What exists is an in-app, read-only "needs you" row, on the wrong tab, that cannot be tapped (it has no destination) and does not say which focus.
- **Right behaviour** (slice 0 below): a pending approval shows on the **focus's own row on the Sessions tab** in words ("Waiting for approval"), the Queue tab keeps its "Needs you" row but names the focus and opens that focus's chat when tapped, and once slice 1 ships the footnote says "Answer it here" where the phone may answer.

---

## Audience

The operator, away from his desk with sessions running on Sendai and Kobe (personal satellites). Phone in hand on the commuter train or at home; watch on the wrist when the phone is in a pocket. A session stalls on "Cody wants to run Bash: `npm test -- --watch=false`" and sits for up to 15 minutes, then times out and the work is lost. He wants to read the exact thing and say yes or no, without walking to the Mac. He also wants not to become a person who taps Allow on reflex.

---

## The experience

### Which prompts a device may answer

A prompt is answerable from a device only where the device can already **send** to that focus (Act tier, accepted by that Mac, personal egress, transcripts shared, not sensitive or protected, device actions not switched off for the focus) **and** the Mac's "Approvals from devices" switch is on. Within that, these are **never** answerable from a device; the card shows them with **Deny** only and the reason:

| Prompt | Reason shown |
|---|---|
| A command the remote / production shell rules would refuse (an ECS exec, an SSH to a remote target, `tmux send-keys`, and the same with line continuations joined) | "Remote and production commands stay on <host>" |
| A command that shows nothing remote but cannot be checked whole (inline interpreter code, a command named by a variable, a pipe into a shell) | "Too complex to check here: Allow it on <host>" |
| A safety-check (guard) prompt, a write to the session's own settings or permissions, or a prompt that needs Claude Code's own interface | "This kind of request stays on <host>" |
| Text with hidden characters (direction controls, zero-width, control characters, unusual spaces) | "Contains hidden characters: Allow it on <host>". The characters are drawn as `‹U+XXXX›` in place. |
| Text longer than the device can show whole (phone: over 4,000 characters or 80 lines) | "Too long to check here: Allow it on <host>" |

Deny is always available because a denial fails safe and still unblocks the session.

### What the card shows (phone)

In the focus's chat, the stall card becomes an approval card, and the same card opens from a push or a "Needs you" row:

- Who and what: "Cody on kobe wants to run Bash", the focus name.
- **The exact text**, monospaced, wrapped, never truncated, with hidden characters made visible: the whole command; for a file edit or write the full path and the new text; for an MCP call the tool's full name and its arguments. The working directory in full.
- For `rm` / `rmdir` / `mv`, the Mac's preview of what would be touched, in the same words.
- The reason it was held, and the time left before it times out on the Mac.
- The agent's description, if any, below the text and labelled "Cody says:". It is a claim, never a substitute for the text.
- Never shown on a device: environment values, file contents beyond the edit itself, "This session" or "Always allow…" options, the persisted rules.

**Allow once** stays disabled until the whole text has been on screen (scrolled to its end, for a long one). **Deny** is always enabled.

### Answering (phone)

1. He taps **Allow once** (or **Deny**).
2. **Allow** asks for Face ID for this answer, even inside an open Act session; the Face ID sheet names it ("Allow Cody to run Bash on kobe"). **Deny** needs only the Act session (D3).
3. The answer is signed with the phone's Act key and names the exact request **and** the exact text he was shown. The card says "Sent", then **"Allowed from iPhone"** / **"Denied from iPhone"** once the Mac confirms.
4. If the Mac cannot match it, nothing runs and the card says why: "Answered on kobe" (someone answered first, first answer wins), "This request changed: look again" (the text or request was replaced), "Timed out on kobe", "Expired: not sent within 1 minute", or any refusal from the Act PRD's list ("Approvals from devices are off on kobe", "kobe has not accepted this iPhone", revoked).
5. No "Allow all", no batch answers. Several pending prompts in one focus are shown one at a time, oldest first, each answered on its own.

### What the Mac shows

- The Mac's card resolves in place: "Allowed from iPhone · 2:47 pm" (or Denied), and the conversation's tool row is labelled the same way.
- The Approvals log records the device name for that answer; **Device activity** lists it (approved / denied / refused with reason), kept 30 days like every device action.
- If the Mac card is open when the phone answers, it closes with that line; a Mac click arriving after it is refused with "Already allowed from iPhone".

### Getting there: the approval push

A new kind, **Approval**, in the closed vocabulary:

- Title "Approval · kobe"; body **"A session is waiting for approval"**, or "3 approvals waiting" when more than one is pending on that host. Never the command, path, tool input or focus name, on any host, enriched or not. For a personal host with "Show full details" on, enrichment may add only the tool phrase and the agent: "Cody wants to run Bash".
- **Coalesced per host:** one notification per host, replaced in place as the count changes. It sounds at most once every 2 minutes per host; later changes inside that window replace it silently. When none is pending it is replaced silently by "… no longer waiting".
- **Time-sensitive**, like a Decision: an unanswered prompt costs the session's work in 15 minutes.
- Sent only for prompts a device could answer or at least see (not work hosts' prompts beyond the count-only Summary).
- Tapping it opens the app on the oldest pending approval for that host. No action buttons on the notification, on the phone or the watch.

### The watch

The watch answers as its own Act device (apple-watch slice C, option 1: its own pairing, its own Secure Enclave key, three-step grant, accepted per Mac, presence = on the wrist and unlocked since the passcode was entered). Beyond the phone's rules:

- **What fits a wrist:** a prompt is answerable from the watch only if its whole text is at most 120 characters with no line breaks, has no hidden characters, has no `rm` / `rmdir` / `mv` preview, and is not a file write or edit. Anything else shows "Answer it on your iPhone or kobe" with **Deny** only.
- The card shows "Cody · kobe", the tool phrase, and the full text (under the crown if it wraps). Choosing Allow once opens a confirm screen repeating the text: "Allow `npm test` on kobe?" with **Allow** and **Cancel**. Allow is never the double-tap target. Presence is checked at that moment; off the wrist or locked, nothing is sent.
- The Mac shows "Allowed from Apple Watch". Same expiry, binding, first-answer-wins and refusals as the phone.

### Sensitive and held sessions

A prompt in a session the device cannot send to is not answerable: sensitive-marked (including held while following a remote shell), protected repository, work egress, transcripts off, or switched off for devices. The phone shows the existing stall card with the reason: "Approve it on kobe: this session is kept on kobe". If the operator has used **Share with My Devices** on a sensitive session (the access chip PRD), its prompts follow the share, minus the "never" table above. A protected repository is never answerable from a device.

### Off switches

- **Per Mac:** "Approvals from devices", in that Mac's Devices settings, **off by default**. Turning it on is a person-only click on that Mac; turning it off is one click on that Mac or from the primary.
- **Per focus:** the existing "device actions off" switch for a focus also stops approvals.
- **Per device:** approvals need the device's Act tier; withdrawing Act or revoking stops them at once. The watch is its own device and switched separately.
- **Global:** turning Act off for every device. No separate global approval switch.

---

## Slices, in ship order

### Slice 0: say it on the right tab (phone, small)

Useful alone: he can see which focus is stuck without hunting.

- S0.1 A focus with a pending approval shows "Waiting for approval" in words on its Sessions-tab row, on the primary and on every satellite in scope.
- S0.2 The Queue tab's "Needs you" approval row names the focus and host, and tapping it opens that focus's chat (personal host) or its "open it on <host>" card (work host).
- S0.3 The primary's own pending approvals appear in the same places as a satellite's.
- S0.4 No copy says a request waits after the Mac reports it resolved (within 5 seconds of resolution while connected).

### Slice 1: answer on the phone, in the app

Useful alone: when he opens the app and sees a stall, he can clear it.

- S1.1 With the Mac's switch on, an eligible pending prompt in a focus the phone can send to shows the approval card with Allow once and Deny; with the switch off, the stall card with "Approvals from devices are off on <host>".
- S1.2 The card shows the full command (or path and new text, or MCP tool and arguments) and the full working directory, never truncated, byte-identical to the Mac card's text, with hidden characters drawn as `‹U+XXXX›`.
- S1.3 Each row of the "never" table shows Deny only with its reason; a remote-shell command split by a line continuation is still caught.
- S1.4 Allow once is disabled until the end of the text has been on screen. **Ambitious bet:** it is the only thing standing between a long command and a thumb.
- S1.5 Allow asks Face ID for that answer even with an Act session open; cancelling sends nothing. Deny inside an open Act session asks nothing more.
- S1.6 An Allow for request A is refused if A's text changed or A was replaced since the phone showed it ("This request changed: look again"), and nothing runs.
- S1.7 A captured answer replayed is refused; an answer not delivered within 1 minute of Face ID expires and is never delivered later; an answer after the Mac's timeout is refused "Timed out on <host>".
- S1.8 Phone and Mac answering together: exactly one answer takes effect, and the other side says who answered.
- S1.9 After a phone answer, the Mac card reads "Allowed from iPhone · <time>" (or Denied), the Approvals log names the device, and Device activity lists it; a refused attempt appears in Device activity with its reason.
- S1.10 No device surface offers "This session", "Always allow…", Deny with note, Deny & stop, or a batch answer.
- S1.11 A prompt in a sensitive, protected-repository, work-egress, transcripts-off or device-disabled focus is not answerable, and the card says why.
- S1.12 A scripted client holding a copied device token cannot answer any prompt (R1).

### Slice 2: the approval push

Useful alone (with slice 1): he learns of a stall within seconds instead of when he next opens the app. Needs the relay deployed (the operator's step).

- S2.1 A new eligible prompt on a host produces one "Approval · <host>" notification within 10 seconds, phone locked.
- S2.2 No notification text, enriched or not, contains the command, path, input, directory or focus name; enrichment adds at most "<agent> wants to <tool phrase>".
- S2.3 Five prompts on one host within a minute produce one notification that sounds once and ends reading "5 approvals waiting".
- S2.4 Answering the last one anywhere replaces the notification silently within 10 seconds.
- S2.5 Tapping the notification opens the oldest pending approval for that host.
- S2.6 The notification has no action buttons.
- S2.7 The notification is time-sensitive.

### Slice 3: the watch

Needs apple-watch slices B and C (watch app, own pairing and key). Useful alone: a short command answered from the wrist with the phone in a pocket.

- S3.1 A wrist-fit prompt (rules above) shows Allow once and Deny on the watch; any other shows Deny only and "Answer it on your iPhone or <host>".
- S3.2 Allow always passes through a confirm screen repeating the full text; a double tap never sends Allow.
- S3.3 Off the wrist or locked since the passcode, Allow sends nothing and says "Put your watch on and unlock it".
- S3.4 The Mac shows "Allowed from Apple Watch"; binding, expiry, first-answer-wins and refusals behave as S1.6–S1.9.
- S3.5 Revoking the iPhone does not stop the watch, and revoking the watch does not stop the iPhone.

---

## In scope

- Allow once and Deny for tool-permission prompts, from the phone then the watch, on focuses the device can already send to.
- The per-Mac switch, the approval card, the Approval push kind, the Queue / Sessions wording fix.

## Out of scope

- "This session" and "Always allow…" rules from any device, and editing rules from a device.
- Deny with note and Deny & stop from a device.
- Approvals for Mother jobs' sessions, for work-egress hosts, and on the iPad beyond what the phone build already gives it.
- Notification action buttons (answering from the lock screen or a long look).
- An allowlist of approvable tool kinds (see decision 1's alternative).
- Siri and CarPlay approvals.

## Product risks

- **Reflex taps.** A buzz, a card, a thumb. Bounds: per-Allow Face ID, Allow disabled until the text has been seen, no batch, coalesced push. Watch whether he starts approving in under 2 seconds; Device activity has the times.
- **Shoulder-surfing.** The full command is on a phone screen on a train. The lock screen never shows it; inside the app it is his choice to open.
- **A compromised or stolen phone.** An Allow is code execution on that Mac. Face ID per Allow means an unlocked, handed-over phone still cannot allow; revoke stops it; the "never" table keeps production out. D8's plain-LAN wire is mitigated only by R1.
- **Wider auto-allow rules by the back door.** If device approvals are awkward he may widen session rules on the Mac instead. That is worse; keep the phone path pleasant.
- **Notification fatigue** from bursty sessions. Coalescing is the bound; if a single focus fires constantly, the per-focus switch is the remedy.

## Decisions for the operator

Recommendation first, alternative second.

1. **Which prompts.** *Recommend:* everything in a focus the device can send to, minus the "never" table (remote/production, guard/settings, hidden characters, too long). *Alternative:* only an allowlist of tool kinds he configures per Mac.
2. **Which answers.** *Recommend:* Allow once and Deny only; never session or persisted rules. *Alternative:* add Deny & stop.
3. **Face ID.** *Recommend:* Face ID for every Allow, even inside the Act session; Deny rides the session. *Alternative:* the D3 whole-app session covers Allow too (faster, weaker against a handed-over phone).
4. **Default.** *Recommend:* off per Mac until he turns it on at that Mac. *Alternative:* on wherever the phone is already accepted for sending.
5. **Push urgency.** *Recommend:* time-sensitive, coalesced per host, sounding at most once per 2 minutes. *Alternative:* active (respects Focus modes), same coalescing.
6. **Shared sensitive sessions.** *Recommend:* prompts follow Share with My Devices (minus the "never" table). *Alternative:* a session ever marked sensitive never takes device approvals.
7. **First watch slice.** *Recommend:* Allow once and Deny for wrist-fit prompts (one line, at most 120 characters, no preview, not a file edit). *Alternative:* Deny only on the watch at first.
8. **Queue tab.** *Recommend:* slice 0 now: words on the Sessions row, tappable named rows on the Queue tab. *Alternative:* leave it until slice 1.

## Operator decisions, 2026-12-05: "Agreed on all. Proceed."

Every recommendation in "Decisions for the operator" is accepted:

1. **Prompts:** everything in a focus the device can send to; Deny only for remote or production commands, safety-check and settings prompts, text with hidden characters, and text too long to show (over 4,000 characters or 80 lines).
2. **Answers:** Allow once and Deny only; "this session" and "always allow" never leave the Mac.
3. **Face ID** for every Allow, even when the phone is already unlocked for sending; Deny needs nothing extra.
4. **Default:** off on each Mac until he turns it on at that Mac.
5. **Push:** time-sensitive, one notification per host, sounding at most once every 2 minutes; never shows the command, path or focus name.
6. **Shared sensitive sessions:** approvals follow "Share with My Devices", minus the exceptions in 1. Protected repositories are never answerable from a device. (The coordinator pointed out this excludes `admin-portal` and `referral-monitor`; he agreed to the recommendation as written. Note for Archie: "protected" means protected on that Mac AFTER `phi_repos_exempt`; state in the plan which reading the PRD intends and flag it as a decision in the PR if it is ambiguous.)
7. **First watch slice:** Allow once and Deny for short prompts only (one line, at most 120 characters, no rm/mv preview, not a file edit), with a confirm screen and the on-wrist check.
8. **Slice 0 (the Queue-tab fix) ships now**, as its own small job.

Status: READY FOR ARCHIE (slice 0 and slice 1; slice 2 needs the relay; slice 3 needs the watch PRD's slices B and C).
