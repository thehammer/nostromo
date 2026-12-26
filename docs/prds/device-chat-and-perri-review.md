---
node_id: device-chat-and-perri-review
title: "Talk to a session and settle Perri's reviews from the phone"
grain: goal
status: in-progress
parent_id: null
plan_docs: [".claude/plans/device-act-key-broken-state.md", ".claude/plans/device-act-tier-1-fixup.md", ".claude/plans/device-act-tier-2-fixup.md", ".claude/plans/device-act-tier-3-fixup.md", ".claude/plans/device-act-tier-4-fixup.md", ".claude/plans/device-act-tier-5-fixup.md", ".claude/plans/device-act-tier-6-fixup.md", ".claude/plans/device-act-tier.md", ".claude/plans/perri-from-devices-index.md"]
created: 2026-11-30
updated: 2026-11-30
---
# PRD: Talk to a session and settle Perri's reviews from the phone

**Author:** Ada
**Status:** Refreshed 2026-11-30. Phase 1 built and merged (#572, #578, #590). All operator decisions taken (see "Decided"). Ready for Archie to plan phase 2 onward.
**Replaces (bounded):** "A phone or tablet answers nothing and starts nothing" (`docs/prds/daemon-pairing-flow.md`, section "The device answers nothing in this version (v1)", and sequencing memo Q4; also `docs/visions/iphone.md` and `docs/visions/ipad.md`, which now carry a pointer here). This PRD replaces that rule with a narrower one for devices granted Act. Everything not listed here as allowed stays impossible.
**Builds on:** `docs/prds/daemon-pairing-flow.md` (pairing, revoke, admin levels, egress profiles), `docs/prds/push-relay.md` (fixed-phrase notifications), `docs/plans/backplane-sequencing.md`, W10 routed reads, W11 slice 2 (hosted focuses on the phone), phase 1 of this PRD.
**Surface:** iPhone and iPad (same app); the Mac app on each satellite (what the operator sees there); the primary's terminal and device admin.

> **How to read this.** Two features share one trust change. Feature A (chat
> with a focus) and feature B (Perri reviews) are specified separately, then
> phased. Criteria marked **ambitious bet** are wanted as written; they are
> flagged, not softened. Decisions are the operator's and are recorded, not
> re-argued; where one widens the risk, the consequence is stated plainly
> next to the rule it affects.

---

## Problem

The phone is a window. It shows the merged queue, host-badged focuses, Perri
rows and decisions, and since phase 1 it shows a live, read-only conversation
for a focus on a personal satellite. Every one of those still ends in a dead
end: "Answer it on your Mac". On the commuter train (about an hour each way)
or on the couch, the operator can now read that a Claude session on Sendai or
Kobe has finished a step and is waiting for one sentence of direction, and
can do nothing about it for an hour. The session sits idle; the work stalls.

Perri has the same problem in a sharper form. PR review is the most
phone-shaped work the operator has: Perri does the reading, then asks a short
series of decisions, each with her recommendation. The operator's part is
judgement, a tap per PR. Today that only happens at Kobe, and only if he
remembers to start a review there. The queue the morning of the first draft
held 27 open PRs. Nobody started a review overnight because nothing could.

Both features break a rule that was written deliberately. **Sending a
message to a Claude session is remote code execution on that Mac**: a
session can run shell commands, edit files, push branches and call MCP
tools, many without a permission prompt. Whoever can type into a session can,
in effect, run code on the machine. This PRD makes that trade explicitly,
records the operator's choices about it, and makes every remaining bound
testable from outside.

## Audience

One operator, Hammer. Three machines matter:

- **Sendai**, personal Mac mini, always on, runs personal Claude sessions
  (Nostromo itself, home projects). Egress `personal`.
- **Kobe**, the Carefeed-managed MacBook. Runs Carefeed work sessions and
  Perri's real queue (Carefeed PRs). **Egress `personal`** since 2026-11-28
  (operator decision, accountable: no Carefeed repository contains PHI; PHI
  lives only in production AWS, unreachable from his devices). Real session,
  PR and repository names from Kobe reach the primary, the phone and the
  iPad. Often asleep, often off the home network.
- **Tokyo**, the Linux primary. Hosts no sessions, no Mac app, no Perri. The
  meeting point.

Any future satellite enrolled with egress **`work`** stays metadata-only and
is never opened or driven from a device (see "What stays impossible").

He uses the phone:

- **On the train**, phone in one hand, VPN usually up, cellular patchy,
  tunnels drop for minutes at a time. Wants to unblock a session on Sendai or
  Kobe ("yes, go with option 2", "stop, the tests are in the other crate")
  and read what it did since. Thumb-typing: messages are short.
- **In the morning before the commute**, wants to press one button so Perri
  reviews Kobe's queue while he travels, then answer her decisions on the
  train.
- **On the couch or at home with the iPad**, same as the train with more
  screen, usually on the plain home LAN.

He will not tolerate a send that silently vanishes, a send that fires twice,
or a message that lands an hour later after the moment has passed. He reads
the conversation before he types into it; the conversation view must be
current or say plainly that it is not.

## The trust change, stated plainly

### What a device can do after this PRD

A paired device has one of two tiers, set per device:

| Tier | Can | Default |
|---|---|---|
| **Watch** (phase 1 behaviour) | See queue, focuses, Perri rows and decisions; read the conversation of a focus on a personal satellite that shares transcripts, is not sensitive and is not in a protected repository. Sends only reads. Answers nothing. | Every device, including every newly paired device. |
| **Act** | Watch, plus exactly: (1) send a text message into a focus's Claude session on a personal satellite that has accepted this device; (2) answer that session's own multiple-choice questions; (3) stop that session's current turn; (4) start a Perri review on a personal satellite where Perri is enabled and which has accepted this device; (5) answer Perri's review decisions there with Approve, Request changes or Leave for <host>. | Never default. Granted per device, and accepted per satellite, by a human. |

### What stays impossible from any device, any tier

- **Tool-permission prompts** ("Approve" / "Deny" on a tool call). No device
  has an approval verb (D2 not yet). See A19.
- **Anything on a `work`-egress satellite**: no transcript, no message, no
  question answer, no Stop, no Perri start or answer. Its cards stay
  metadata-only and say "Details stay on <host>."
- A satellite with **`share_transcripts` switched off**: no transcript and no
  actions of any kind for its sessions (a host that will not show a
  conversation does not take messages into it). The opt-out covers sessions
  only; Perri start and answers on that host follow Feature B.
- Sessions **marked sensitive**, and sessions working in a **protected
  repository** (the built-in list, admin-portal and referral-monitor, plus
  any configured addition), on any host: no transcript, no message, no
  answer, no Stop.
- **Merging** a PR; enqueueing, answering or resuming Mother work; creating a
  session; moving a session between satellites; opening terminals or panes;
  following a terminal; staging commands; running shell commands directly. A
  message into a session is the only way a device's words reach a Mac, and
  the session's own permission rules still apply to what it then does.
- **Granting** Act to itself or to any other device, or accepting a device on
  a satellite. Those are never device actions.
- Mail, calendar and todos: unchanged, they stay on their Mac.
- Unauthenticated TCP peers: refused transcripts (built) and refused every
  action.

### How Act is granted: three human steps, in order

1. **Raise.** On the primary's terminal or a full-admin Mac app, the operator
   raises the device to Act ("Allow iPhone to act"). This step alone changes
   nothing a device can do; the device stays on Watch.
2. **Confirm on the device.** The device shows "Allow this iPhone to send to
   sessions?" and the operator passes Face ID (or the device passcode). If
   this step is not completed within 10 minutes of step 1, the raise lapses
   and the device stays on Watch.
3. **Accept per satellite.** On each satellite's Mac app, the operator
   accepts the device for that host ("Let iPhone send to sessions on kobe").
   Until a satellite accepts, that satellite refuses the device's actions
   whatever the primary says, and the device shows "kobe has not accepted
   this iPhone" in place of the message box. Acceptance is per device and
   per satellite: accepting the iPhone on Sendai does not accept it on Kobe
   or accept the iPad anywhere.

Why three steps: any local program can run the `nostromo` command (accepted
risk, 23 November), including an agent session. Without steps 2 and 3, that
would read "an agent can grant itself a remote control". Steps 2 and 3
require a human hand on the phone and on the satellite.

### The Act session (D3: whole app session)

Act actions are allowed only inside an **Act session**. Precisely:

- **Starts** when the operator passes Face ID (or passcode) on the device.
  The prompt appears on the first action attempted while no Act session is
  open (the tap on Send, Stop, a choice, Start review or a decision answer);
  the action proceeds once Face ID succeeds and is dropped if it fails or is
  cancelled. Watching never asks for Face ID.
- **Lasts** while the app stays in the foreground, with **no idle timeout**.
  Transient overlays that leave the app on screen do not end it: Control
  Center, Notification Center, a notification banner, the system Face ID
  sheet, an alert. On iPad, the app stays in its session while it is visible
  in Split View, Slide Over or Stage Manager.
- **Ends** at the first of: the app moves to the background (home gesture,
  switching to another app, opening a link in another app, a full-screen
  call taking over); the screen locks (side button or auto-lock); the app is
  terminated; the device's Act is withdrawn or the device is revoked
  anywhere; the operator taps **Lock** on the device.
- **Visible.** While an Act session is open, the app shows a persistent
  marker ("Sending unlocked") with a Lock control. When it ends, the next
  action asks for Face ID again.

This is the operator's answer ("unlock once; actions allowed until it is
closed or backgrounded") made testable. The screen locking counts as
backgrounding because iOS treats it so and because the operator's stated
boundary is the phone leaving his hands' active use.

### What the risk now is, plainly (D3 and D8 as decided)

The operator decided (D8) that actions do **not** require an encrypted path
now: the phone talks to the primary over plain `ws://` on the home LAN with a
bearer token. TLS (`wss://` on the primary) is planned as a separate, later
item. Until it lands, this is the risk he has accepted:

- **Anyone who can read traffic on the network the phone uses can copy the
  device's bearer token.** Unless R1 below is built, a copied token is enough
  to act as the phone: to send messages into sessions on every satellite
  that has accepted it, which is **code execution on that Mac**, for as long
  as the token is valid. Face ID protects the phone's screen, not the wire.
- **Someone holding his unlocked phone with the app in the foreground** can
  send messages, answer questions, stop turns and start or answer Perri
  reviews on every satellite that accepted it, with no further prompt and no
  idle timeout, until the app is backgrounded, the screen locks, or the
  device is revoked.
- What either party **cannot** do: approve a tool-permission prompt (so a
  session that needs approval stalls at the Mac), reach a work-egress
  satellite, a sensitive or protected-repository session, or a host that
  opted out; merge; create sessions; grant anything.

The bounds below do not make a message harmless. They limit who can act,
make every action visible on the Mac, and make it stoppable within seconds.

### When a phone is lost

- **Revoke** from the primary, from any Mac app (both satellites are
  `revoke_only` or better), or by withdrawing one satellite's acceptance.
  Revoke takes effect before the device's next action: an action arriving
  after revoke is refused, including one already in flight.
- On revoke the device ends its Act session, wipes its cached conversations
  and unsent drafts the next time it reaches the primary, and shows the
  revoked state (as unpair does today).

## Feature A: Chat with a focus on a personal satellite

### Phase 1, as built (done)

Merged in #572 (routed attach), #578 (store and cache), #590 (iOS view). These
behaviours are now requirements; later phases must not regress them.

- **A1.** Tapping a focus on a satellite whose egress is `personal` (Sendai
  or Kobe) that shares transcripts, is not sensitive and is not in a
  protected repository opens a chat view: the focus's title, host badge, and
  conversation (user messages, assistant replies, tool activity rows),
  newest at the bottom, within 3 seconds on a healthy connection. No
  tracker, pane, terminal or file content.
- **A2.** A new assistant reply appears on the device within 2 seconds of
  appearing in the Mac app, and streams.
- **A3.** A status line shows Thinking, Running <tool>, Waiting for you,
  Idle, or Stopped unexpectedly, matching the Mac's state for that focus.
- **A4.** When the device loses the primary, the view keeps the last content,
  shows "Not current: last updated <h:mm am/pm>", and never shows an empty
  view or an endless spinner. Read failures show a plain reason ("No
  connection to Nostromo", "<host> is not reachable", "<host> did not
  answer", "<host> is busy. Try again in a moment.") with **Try again**, which
  re-reads and sends nothing.
- **A5.** A focus that is sensitive, in a protected repository, unknown to
  its host, or on a host with `share_transcripts` off shows "This focus stays
  on <host>." and no transcript text reaches the device (typed refusal, no
  partial frames). A focus on a `work`-egress satellite keeps the original
  "Open this focus on <host>" sheet, and that satellite is never asked for a
  transcript.
- **A6.** A focus that becomes sensitive or protected while open stops
  updating within 2 seconds (even if idle), shows the "stays on" card, and
  its cached copy is gone.
- **A7.** Content is redacted with the Mac's secret redactor and capped: the
  newest 20 turns, at most 512 KiB per snapshot; each text block 16 KiB; each
  tool call's input and output 16 KiB, shown as a one-line summary that
  expands; each cut carries a visible marker ("Full output on <host>",
  "Earlier messages stay on <host>."). Every frame names its host.
- **A-cache.** The device keeps the conversations of the last 5 focuses
  opened, each at most 24 hours since last opened, with the strongest file
  protection and excluded from backup; expired entries are removed on launch
  and on return to the foreground; everything is wiped on revoke or unpair.
- **A-watch.** In phase 1 the device sends only attach and detach for a
  conversation. The session's own questions are shown read-only with "Answer
  it on <host>".

### The experience from phase 2 (sending)

If the device has Act and the focus's host has accepted it, a **message box**
sits at the bottom of the chat view. The operator types "go with option 2 and
run the tests" and taps Send (Face ID if no Act session is open). The
message appears at once in the conversation, labelled as his, with one
status under it:

- **Sending** while it travels;
- **Queued on <host>** if Claude is mid-turn or stalled (it waits exactly as
  a message typed at the Mac would);
- **Delivered** once the session has taken it;
- **Not sent** with a plain reason and **Retry**: "No connection", "<host> is
  not reachable", "Revoked on this device", "<host> has not accepted this
  iPhone", "This focus no longer accepts messages from devices", "Too many
  messages, wait a moment", "Expired, send again". The text goes back into
  the box; nothing is lost.

**Expiry (D4).** A message that has not reached the host within 2 minutes of
the tap is refused on arrival and shown as "Expired, send again". The phone
never sends a stored message later on its own, and never sends in the
background.

When the session raises **its own question** (a multiple-choice decision),
the phone shows it inline as a card with the choices and the recommended
choice marked. Tapping a choice answers it. If the Mac or another device
answered first, the card reads "Answered on <surface>: <choice>" and the tap
does nothing.

A **Stop** button appears while Claude is mid-turn. It does what Escape does
at the Mac: interrupts the current turn. Both surfaces show "Stopped from
iPhone".

**Tool-permission prompts (D2: not yet).** When a session the phone is
watching or driving hits a tool-permission prompt, it stalls. The phone's
status line reads **"Waiting for approval on <host>"** (distinct from
"Waiting for you", which means a question the phone can answer), and an
inline card reads "Claude wants to run <tool>: <first command word or
target>. Approve it on <host>." The card has no buttons. Messages sent while
stalled show Queued on <host>. When the prompt is answered at the Mac, the
card reads "Approved on <host>" or "Denied on <host>" and the session
continues.

**At the Mac.** The phone's message appears in the Mac transcript where it
landed, labelled "from iPhone". A draft he was typing at the Mac is
untouched. Mac and phone messages are taken in the order they reach the
host; a queued phone message shows in the Mac's queue chips labelled with
the device, and he can take it back before Claude takes it (the phone then
shows "Taken back on <host>"). While a device with Act has the focus open,
the Mac focus shows "iPhone can send here". The Mac can switch off device
messages for a focus at any time ("Stop accepting messages from devices").

### Acceptance criteria: Feature A, phase 2

- **A8.** A Watch device shows no message box, no Stop and no choice
  buttons; question cards read "Answer it on <host>". An action sent by a
  Watch device (scripted client) is refused at the host with a reason.
- **A9.** An Act device accepted by the focus's host can send a text message;
  the session acts on it as if typed at the Mac, under the same permission
  rules.
- **A10.** Every sent message ends in exactly one of Delivered, Taken back
  on <host>, or Not sent (with a reason from the list above), passing
  through Sending and, where applicable, Queued on <host>. No message is
  left with no state. A Not sent message's text is back in the box with
  Retry.
- **A11.** **No double delivery.** Retrying a message whose first attempt
  arrived (connection dropped after delivery, before the device heard back)
  does not deliver it again; the device shows Delivered.
- **A12.** **No late delivery.** A message reaching the host more than 2
  minutes after the tap is refused and shown "Expired, send again". With the
  app backgrounded or offline, nothing is sent; on return, unsent messages
  show Not sent or Expired, never a silent send.
- **A13.** A message sent mid-turn waits in the same queue as Mac-typed
  messages, appears in the Mac's queue chips labelled with the device, and
  can be taken back at the Mac; the device then shows "Taken back on <host>".
- **A14.** A device message appears in the Mac transcript labelled with the
  device name ("from iPhone"). A concurrent Mac draft loses no characters.
  Messages reach the session in the order they reach the host.
- **A15.** The device can answer a session's own multiple-choice question;
  the recommended choice is marked. If already answered elsewhere, the
  device shows who answered and what, and its tap has no effect.
- **A16.** Stop interrupts the current turn as Escape does at the Mac; both
  surfaces record "Stopped from <device>". Stop is offered only mid-turn.
- **A17.** The Mac can switch off device messages for a focus; within 2
  seconds the device's box disables with "This focus no longer accepts
  messages from devices", and a message arriving after the switch is
  refused.
- **A18.** Messages are text only, at most 8,000 characters; the box says so
  and prevents a longer send.
- **A19.** **Tool-permission stall.** When the session hits a tool-permission
  prompt, the device shows "Waiting for approval on <host>" and a card naming
  the tool and its first command word or target with "Approve it on <host>"
  and no control. No message, scripted or otherwise, can answer a
  tool-permission prompt from a device (tested with a crafted client). After
  the Mac answers, the card shows the outcome within 2 seconds.
- **A20.** **Act session.** Face ID is requested on the first action with no
  open session and never for watching; a failed or cancelled Face ID drops
  the action. After the app is backgrounded, the screen locks, the app is
  terminated, Lock is tapped, or the device is revoked, the next action asks
  for Face ID again. Control Center, Notification Center, a banner, or (iPad)
  sharing the screen in Split View does not end the session. "Sending
  unlocked" is visible exactly while a session is open.

## Feature B: Start Perri's review and answer her decisions

### Where the review runs

Perri runs **on Kobe**, the Mac that holds the Carefeed code and GitHub
credentials, where she runs today (D1). Today she is spawned by a Claude
session at Kobe when the operator starts a review there. Nothing about this
PRD moves code, diffs or review work to the primary or the phone; the phone
starts her and answers her, and Kobe does the work and posts the results.

- Perri on Sendai stays **off** (D7). If it is turned on later, the same
  experience applies there, and Perri on a personal host must never review a
  PR from a work organisation she can see through a shared GitHub identity.
- Tokyo never runs a review.
- A `work`-egress satellite is never started or answered from a device.

### What must be true on Kobe for "Start review" to start reliably

These are product preconditions. Each one that is false must surface on the
phone as a specific Failed reason, never as silence:

1. Kobe is awake and its uplink to the primary is connected. (The phone
   does not wake Kobe; a sleeping Kobe is "kobe is not reachable".)
2. Nostromo is running on Kobe with Perri enabled, and Kobe has accepted
   this device.
3. Starting a review needs nobody at Kobe: no open Mac window, no terminal,
   no session the operator started first. Kobe can begin Perri's standard
   review of her current queue on its own when asked.
4. Kobe can reach GitHub with the credentials Perri uses, and Claude is
   signed in and within its limits on Kobe.
5. No Perri run is already in progress on Kobe.
6. The run, once started, belongs to Kobe: it continues if the phone locks,
   disconnects or is revoked mid-run (revoke stops further answers from that
   device, not the run).

### The experience

The phone's **Perri tab** shows a review card for Kobe:

- **Idle**: "Perri on kobe · 27 PRs waiting · Start review" (Act device) or
  "Start it on kobe" (Watch device).
- The operator taps **Start review** (Face ID if no Act session is open).
  The card moves through visible states, each with its time:
  - **Queued**: Kobe has the request and Perri is starting;
  - **Running**, with progress: "Reviewing · 6 of 27";
  - **Waiting for you**: "3 decisions waiting" (she keeps reviewing other PRs
    while decisions wait);
  - **Done**: "Done · 21 decided, 6 left for kobe";
  - **Failed**, with a reason from a fixed list: "kobe is not reachable",
    "kobe went to sleep during the review", "GitHub is not reachable from
    kobe", "Claude is not available on kobe", "Perri stopped unexpectedly",
    "kobe has not accepted this iPhone".
- Pressing Start while a run is in progress (on any device or at the Mac)
  starts nothing and shows the run in progress.

"Start review" is a single fixed action: Perri's standard review of her
current queue on that host. The phone supplies no text, no prompt, no choice
of agent or PR. There is no chat with Perri on the phone: buttons only.

**Decisions.** Each decision is a card, in the Perri tab and in "Needs you",
with Perri's recommendation first and marked:

> **admin-portal #6463** · Fix referral status filter · by <author>
> 418 lines · CI passed
> **Perri recommends: Request changes** · 2 blocking, 1 minor
> "The new filter drops archived referrals; the migration lacks a down."
> [Request changes] [Approve] [Leave for kobe]

Batch decisions carry a count and list the titles: "**5 dependency bumps**
· CI passed · Perri recommends: Approve all · [Approve all] [Leave for kobe]".

- The card shows repository, PR number, title, author, size, CI state,
  Perri's recommendation (from Approve, Request changes, Comment, Discuss,
  Skip), finding counts by severity, and her short reasoning (redacted and
  capped like transcripts). No diff, no file contents.
- For a PR in a protected repository, the card shows title, repository,
  author, size, CI and counts, and her reasoning and finding text stay on
  Kobe ("Details on kobe").
- A **Discuss** decision has no answer buttons: "Perri wants to talk this
  through · Answer it on kobe".
- **Approve** posts the approval Perri would post after the same answer at
  the Mac. **Request changes** posts the review she drafted on Kobe. **Leave
  for kobe** takes the item out of the phone's queue and leaves it
  answerable at the Mac.
- **No Merge**, for any PR, ever.
- **First answer wins**, from the Mac, the phone or the iPad. Others show
  "Answered on iPad: Approve" and their tap does nothing. Never two reviews
  posted.

**At the Mac on Kobe.** The Perri pane shows the run, the decisions and which
device answered each ("Approved from iPhone, 7:42 am"); Device activity lists
them.

### Acceptance criteria: Feature B

Phase 3 (start and run states)

- **B1.** An Act device accepted by Kobe sees Start review on Kobe's card; a
  Watch device, or one Kobe has not accepted, sees the card with "Start it on
  kobe" or "kobe has not accepted this iPhone".
- **B2.** After Start review, the card shows Queued or Failed within 5
  seconds, and Running or Failed within 30 seconds of the tap. No other end
  state. **Ambitious bet**: a button pressed on a train platform that does
  nothing for a minute will not be trusted twice.
- **B3.** A second Start (same device, other device, or the Mac) during a run
  starts nothing and shows the existing run.
- **B4.** A run continues to completion with the device locked, disconnected
  or revoked; on reconnect the device shows the run's current state.
- **B5.** If Kobe sleeps or drops mid-run, the card shows "kobe went to sleep
  during the review" within 2 minutes of its uplink going quiet, never
  Running indefinitely.
- **B6.** Each precondition above that is false yields its own Failed reason
  (tested by making each one false on Kobe).

Phase 4 (decisions)

- **B7.** Each decision appears with Perri's recommendation first and
  marked; the recommended answer is the default focus; the card carries the
  fields listed above and no diff or file content.
- **B8.** For a protected-repository PR, planted marker strings in Perri's
  reasoning and finding text do not reach the primary or the device.
- **B9.** Approve and Request changes from the device produce, on GitHub,
  exactly the review Perri would post after the same answer at the Mac,
  posted from Kobe.
- **B10.** First answer wins: when two surfaces answer the same decision,
  exactly one review is posted; the others show who answered and what.
- **B11.** A Discuss decision has no answer controls on the device.
- **B12.** Leave for kobe removes the item from the device's queue and leaves
  it answerable at the Mac.
- **B13.** No device offers or accepts Merge for any PR (tested with a
  crafted client).
- **B14.** A `work`-egress satellite's Perri card, if one exists, is
  metadata-only and has no Start or answer controls; a crafted action to it
  is refused.

## Rules that bound the risk (both features)

- **R1. A copied token alone cannot act. Ambitious bet.** A client holding a
  valid device bearer token but not the device itself (its Face ID-unlocked
  proof) can watch, but every action is refused. Testable with a scripted
  client holding a copied token. This does not require an encrypted wire,
  and it is the single bound that shrinks the D8 risk from "anyone on the
  LAN can run code on Sendai and Kobe" to "anyone on the LAN can read what
  the phone reads". If Archie demonstrates it cannot be built in phase 2, the
  risk stands as the operator accepted it and this criterion moves, visibly,
  to the TLS item.
- **R2. Every action at most once.** Each action is delivered at most once;
  an action captured and replayed, now or later, is refused; a retried send
  never double-delivers (A11).
- **R3. Rate limits.** Per device: at most one message every 2 seconds and
  120 actions per hour, across all hosts. Over the limit: "Too many messages,
  wait a moment", and nothing is queued for later. Perri: at most one run in
  progress per host.
- **R4. The satellite has the last word.** A satellite refuses any action
  from a device it has not accepted, from a device revoked anywhere, from a
  device without Act, for a focus that is sensitive, protected-repository or
  device-disabled, on a host with `share_transcripts` off, and any action not
  in the Act list. Every refusal reaches the device as a reason, never
  silence.
- **R5. Revoke is immediate.** An action reaching a satellite after the device
  was revoked (primary, any Mac app, or that satellite's acceptance
  withdrawn) is refused. Revoke also ends the device's Act session.
- **R6. Granting needs humans.** Running the raise from a non-interactive
  process (for example inside an agent session) without the device's Face ID
  confirmation and the satellite's acceptance leaves the device on Watch.
  Testable end to end.
- **R7. Everything is on the Mac.** The target satellite's Mac app has a
  **Device activity** list: time, device, focus or PR, kind (sent message,
  answered question, stopped turn, started review, answered review decision,
  refused action with reason), and result. Every device action and every
  refusal appears there, kept at least 30 days, readable after the fact.
- **R8. Labelled at the point of effect.** Every device message is labelled
  with the device name in the Mac transcript; every Stop reads "Stopped from
  <device>"; every Perri answer shows "<verb> from <device>" in the Perri
  pane.

## Data that now leaves a Mac

| What | Leaves? | Where it may rest |
|---|---|---|
| Conversation of a focus on a personal satellite (Sendai, Kobe) that shares transcripts, is not sensitive, not in a protected repository | Yes, redacted and capped (A7), to the primary in transit and to the device | Primary: nothing kept after delivery. Device: last 5 focuses opened, at most 24 h since last opened, strongest file protection, excluded from backup, wiped on revoke or unpair (built). |
| Messages typed on the device | To the satellite | Device: the unsent draft only, until sent or 24 h; wiped on revoke. |
| Perri decision cards from Kobe | Repository, number, title, author, size, CI, recommendation, counts, Perri's short reasoning (redacted, capped); protected-repository reasoning stays on Kobe | Same rules as conversations. |
| Device activity log | No; stays on each satellite's Mac | Satellite only. |
| Work-egress satellite content, sensitive sessions, protected-repository conversations, opted-out hosts' conversations | Never | n/a |
| Notification text | Fixed phrases only, as in the push PRD | Unchanged. |

## Decided

All decided by Hammer. Recorded in
`.claude/notes/2026-11-30-device-act-tier-decisions-d1-d8.md` and
`.claude/notes/2026-11-28-kobe-egress-decision-personal.md`.

- **Kobe egress (2026-11-28): personal.** Accountable decision; no Carefeed
  repository contains PHI. Full transcripts from Kobe and Sendai on all his
  devices; start open everywhere, with the per-host opt-out
  `share_transcripts`. The built-in protected-repository list still applies.
  The `work` profile remains for any future work satellite.
- **D1 (2026-11-30): Perri on Kobe from the phone, yes, full cards.** Real PR
  titles and Perri's recommendation; Start review, Approve, Request changes,
  Leave for kobe. No Merge from the phone.
- **D2 (2026-11-30): tool-permission approvals from the phone, not yet.**
  Approvals stay at the Mac; revisit after living with sending. Follows: A19.
- **D3 (2026-11-30): Face ID window is the whole app session** (not Ada's
  recommended 15 minutes). Follows: the Act session definition and A20, and
  the plain risk statement.
- **D4 (2026-11-30): offline sends expire after 2 minutes**, never delivered
  later. Follows: A12.
- **D5 (2026-11-28): phone cache last 5 focuses for 24 hours**, wiped on
  revoke. Built in #578.
- **D6 (2026-11-30): push only "waiting on you"** for sessions messaged from
  the phone in the last hour, once the relay is deployed. Follows: phase 5.
- **D7 (2026-11-30): Perri on Sendai stays off** for now.
- **D8 (2026-11-30): an encrypted path is not required for actions now;
  plain home LAN is fine; TLS planned later** (not Ada's recommendation). TLS
  (`wss://` on the primary) is its own later item. Follows: the plain risk
  statement, R1 as the bet that bounds it in the meantime.

## Push notifications (phase 5)

The relay is built and not deployed. No other phase depends on it. Once it
is deployed:

- "<agent> on <host> is waiting on you" when a session the operator messaged
  from that device in the last hour finishes its turn, raises a question, or
  stalls on a tool approval (D6);
- "Perri · kobe · 3 decisions waiting" (fixed phrase, replaced as the count
  changes, cleared when answered anywhere);
- "Perri · kobe · review finished" and "review failed".

No action from the lock screen or a notification: every action opens the app
and needs an Act session. No notification per assistant reply.

## Phasing from here

Every phase ships alone, is useful alone, and is verified on a real iPhone
(and iPad where noted). No simulator substitutes for Face ID, backgrounding,
screen lock or file protection.

**Phase 1: read a conversation on the phone. Done** (#572, #578, #590).

**Phase 2: Act tier and sending to a focus.** The trust change. Three-step
grant, per-satellite acceptance, Act session, composer with send states,
expiry, session questions, Stop, tool-permission stall, Mac labels, device
switch-off, Device activity, revoke. Criteria A8–A20, R1–R8. Device-verify:
full three-step grant with Face ID, and the raise lapsing after 10 minutes;
send to a Sendai focus and a Kobe focus; send behind a busy turn and take it
back at the Mac; airplane mode mid-send then Retry (no double); wait past 2
minutes (Expired); background the app, lock the screen, and tap Lock (each
asks Face ID on the next send); pull down Control Center (does not); answer a
session question on the phone and on the Mac (first wins); Stop a turn;
trigger a tool-permission prompt and see the stall card with no control;
revoke from Kobe's Mac app and see the next send refused and the cache
wiped; a scripted client with a copied token (R1) and one replaying a
captured send (R2). Value: unblock a session from the train.

**Phase 3: Perri Start review and run states.** Criteria B1–B6. Device-verify:
Start from the phone before the commute, lock it, see Queued, Running, Done;
close Kobe's lid mid-run and see the sleep reason within 2 minutes; press
Start on iPhone and iPad together and see one run; make each precondition
false and see its reason. Value: Perri works while the operator travels,
even if he answers at a Mac.

**Phase 4: Perri decisions.** Criteria B7–B14. Device-verify: answer a batch
and a single decision on the phone; answer one decision on iPad and Mac at
once and confirm on GitHub that exactly one review was posted; Leave for kobe
and answer it at the Mac; check a protected-repository PR's card with
planted markers. Value: the review loop closes on the train.

**Phase 5: push for "waiting on you".** After the relay is deployed. The
phrases above. Device-verify: phone locked, a messaged session finishes and
the notification arrives; decisions count updates in place and clears when
answered at the Mac; a session not messaged in the last hour sends nothing.

## Out of scope (these phases)

- Creating new sessions from a device.
- Moving a session between satellites (`.claude/features/backlog/2026-11-27-move-a-session-between-satellites.md`).
- Tool-permission approvals from a device (D2; revisit later).
- Merge from a device, for any PR.
- Importing cloud sessions.
- Answering, resuming or enqueueing Mother work.
- **TLS (`wss://`) on the primary.** Planned as its own later item (D8).
  When it lands it becomes the transport for both watching and acting.
- Anything on a `work`-egress satellite beyond its metadata cards.
- Trackers, panes, terminals, file views and diffs on the phone (a diff
  viewer on iPad remains a vision item).
- Attachments, images or voice in messages. Text only.
- Free-text chat with Perri.
- Fred and Teri (mail, calendar, todos) on devices.

## Product risks

- **The remote-code-execution trade is real and, until TLS or R1, wide.**
  With D3 and D8 as decided, a copied token or an unlocked phone in the
  foreground is a remote input to agents that run code on Sendai and Kobe.
  The bounds give a record and a fast revoke, not prevention.
- **Approval stalls may make sending feel pointless.** With D2 not yet, a
  phone message that leads Claude to a gated tool stalls until the operator
  is at the Mac. The pressure will be to widen sessions' auto-allow, which
  widens the risk above more than any phone feature would.
- **Rubber-stamping.** Full cards make Approve easy. For a large PR, Leave for
  kobe is one tap so the honest move costs nothing; the risk is habit.
- **Employer exposure.** Driving the Carefeed-managed laptop and posting
  Carefeed reviews from a personal phone is the operator's accountable call
  (2026-11-28); the Device activity log is the record if anyone asks.
- **Trust in the Mac view.** If phone messages are hard to tell from Mac-typed
  ones, he will one day find a session that did something he does not
  remember asking for. Labels (R8) and Device activity (R7) must be obvious.

## Addendum: phase 2 plan decisions (operator, 2026-11-30)

Decided by Hammer when Archie's phase 2 plan raised them; where they differ from the text above, these win.

- **Grant confirmation:** no 6-digit code. A second, different key confirming cancels the grant; the phone and each Mac's accept screen show the key fingerprint to compare.
- **Slash commands from a device:** refused; the send ends "Not sent: Slash commands stay on <host>".
- **Stop from a device:** behaves like Escape at the Mac: it interrupts the turn and drops queued messages. Queued device messages end "Not sent: Stopped on <host> before it was sent"; messages typed at the Mac return to the Mac's message box.
- **Answering a session's questions (A15):** only a single question with a single choice is answerable from a device in phase 2; multi-select and multi-question prompts show "Answer it on <host>".
- **"Not sent" reasons (A10):** three more are allowed: "Stopped on <host> before it was sent", "<host> could not deliver it", "Slash commands stay on <host>".
