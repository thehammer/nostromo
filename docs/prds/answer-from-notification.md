---
node_id: answer-from-notification
title: Answer from the device that received the notification
grain: goal
status: in-progress
parent_id: null
plan_docs: [".claude/plans/answer-from-notification-a1-fixup.md", ".claude/plans/answer-from-notification-a1-fixup2.md", ".claude/plans/answer-from-notification-a2-fixup.md", ".claude/plans/answer-from-notification-d1-fixup.md", ".claude/plans/answer-from-notification-d2-fixup.md", ".claude/plans/answer-from-notification-d4-fixup.md", ".claude/plans/answer-from-notification-index.md", ".claude/plans/answer-from-notification-n1-fixup.md", ".claude/plans/answer-from-notification-p1-fixup.md"]
created: 2026-12-13
updated: 2026-12-13
---
# PRD: Answer from the device that received the notification

*Draft, 2026-12-13. Uncommitted. Ada. Pairs with a future `plans/answer-from-notification.md`.*

## Problem

The primary now sends notifications straight to Apple, and they reach the iPhone, the iPad and (mirrored) the
Apple Watch. A notification can do one thing: open the app. When a session at a Mac raises a decision (a prompt
with two or more labelled choices) and the operator is away from that Mac, the phone tells him it is waiting and
then cannot help: the decision screen says "Answer it on your Mac". The session stays blocked until he walks back,
or the decision times out. That rule (S7 in the push PRD, "a phone is not an operator") was right when no device
could sign anything. Devices now can: an accepted Act phone or iPad already answers tool-permission prompts with a
signed, Face ID-proved Allow once or Deny. The operator reversed S7 on 2026-12-13.

The second gap: once a decision has been pushed there is no lasting place in the app that says "this is waiting on
you". The notification is the only pointer. Swipe it away, or let a withdrawal replace it, and the operator has to
find the item through the Sent notifications screen or remember which Mac to look at. The badge says a number; the
app does not show the list that number counts.

## Audience

One operator, away from the Mac a session is waiting on: in a meeting with the phone face down, on the couch with
the iPad, walking with only the watch reachable. Decisions arrive a few times a day, mostly from his own long-running
sessions and Mother; they are usually a pick between two to four short options, and a minute's delay costs a
blocked session. He wants to clear the easy ones where the buzz landed, and leave the hard ones (long text, risky
choices) for the Mac without losing track of them.

## What is true today (checked on `main`, 2026-12-13)

Corrections and confirmations of the brief:

- **Notification content** is a closed vocabulary (kind, host, short reference, counts, ages, fixed phrases, and a
  non-work repository name for a host marked personal); never a question, title, name, command, choice label or
  work repository name. Confirmed (`docs/push.md`, push PRD "What a notification says", `src/push/vocab.rs`).
- **Decision timing:** pushed at once if the Mac showing it is locked, asleep or idle for 2 minutes, otherwise after
  a 30 s grace; withdrawn in place, silently, as "no longer needs you" when it ends. Confirmed
  (`src/push/schedule.rs`). One alert per item; approvals are one alert per session.
- **Categories** `nostromo.mother|decision|review|summary|approval` are registered with no actions. A tap opens a
  read-only item screen; an approval tap opens the session's chat, where the card is answered. Confirmed.
- **Correction: the app is not entirely blank for a decision.** While connected, the app can show the decision as a
  read-only sheet ("Answer it on your Mac"), and the Queue already has a "Needs you" group (Mother jobs, and
  approvals no device could answer). What is missing is one place that lists every open decision and approval,
  survives a swiped-away notification, and matches the badge.
- **Correction: who can answer approvals today is narrower than "accepted Act device".** Approvals are answerable
  only for sessions on a **personal satellite** with that Mac's "Approvals from devices" switch on; sessions on the
  primary itself and on a work satellite are never answerable from a device, and nothing is pushed for them.
- **iPad:** the app is universal and registers its own push token at launch, but **only after notifications were
  turned on in that iPad's own Nostromo settings once**. Opening the app alone does not register an iPad that never
  enabled them.
- **Watch:** receives mirrored alerts; has its own key, Act grant and an HTTP path for approvals (wrist limits:
  one line of at most 120 characters, 280 for everything signed, hold-to-allow, wrist presence).

## The experience

### Slice 1: answer a decision on the phone or iPad, inside the app

1. A decision is pushed as today. The notification text is unchanged except that a personal-host enriched
   notification no longer ends "· answer on your Mac" when the decision is answerable from this device.
2. He taps it (or uses its one action, **Answer…**). The app opens on the **decision card**: who is asking, which
   host, the full prompt and detail, every choice with its label and detail, and the time left.
3. He taps a choice. A confirm line repeats the exact label and host ("Send 'Use the other crate' to the session on
   <host>?"). He confirms; Face ID runs; the answer is sent, signed by this device.
4. The card resolves in place: "Answered from <this device> · 2:47 pm". On the Mac, the decision modal closes with
   "Answered from <device>". On every other device that received the notification, the alert is replaced with the
   silent "no longer needs you", and opening it shows "Answered from <device> · 2:47 pm" or "Answered on <host>".
5. **Dismiss** (the Mac's "no answer" close) is offered too, with the same confirm and Face ID.

Decisions that stay on the Mac show the card read-only with **"Answer it on <host>"** and say why in one line:
more than 4 choices, a choice that needs typed text, multi-select, hidden or control characters in the prompt or a
label, or text too long to read on the device (the same length rule as approvals, "Too long for this device").

### Slice 1: Deny a tool approval from the notification

An approval notification gains one action, **Deny**, marked destructive and requiring an unlocked device. Pressing
it denies **every request that session is holding that this device was offered**, signed by this device with Face
ID, and the notification is replaced with "Denied from <this device>" locally. If it cannot be delivered (VPN off,
already answered, timed out), he gets an immediate local notification saying which; nothing is retried silently.
**Allow is never a notification action.** Allow stays where it is: in the app, on the card, read to the end, Face ID.

**Ambitious bet:** Deny completes from the banner or lock screen after unlock, without bringing the app to the
front. If the platform cannot run Face ID without the app in front, Archie must show that; the fallback is that
Deny opens the app straight onto a Deny confirm, never onto a card that also offers Allow.

### The Waiting list

A **Waiting on you** list is the first thing in the app's Queue tab (and a banner on other tabs when it is not
empty: "2 waiting on you"). It holds every item the badge counts, newest first within two groups:

- **You can answer here:** open decisions and approvals this device may answer, each with host, agent, age and
  time left; a tap opens the card.
- **Needs your Mac:** everything else the badge counts (Mother jobs waiting, reviews requested of you, decisions
  and approvals that stay on the Mac), each with "Answer it on <host>" or its existing screen.

The list's count equals the app icon badge on that device at all times the app is connected. An item leaves the
list the moment it is answered anywhere, and the list says by whom for 10 minutes in a "Just answered" footer.

**What a tap opens:** a decision or approval notification opens its card; a withdrawn or stale notification opens
the Waiting list with the ended item in "Just answered" ("Answered on <host>", "Answered from <device>", "Timed
out", "Cancelled"), never a bare "no longer needs you" screen; a Summary opens the Waiting list; Mother and review
notifications open their item screens as today.

### Badge labels

The phone and Mac count different things by design: the Mac's badge counts every PR needing review, the phone's
counts items waiting on the operator, including only reviews requested of him. Name them so nobody reads one as
the other: the phone list and badge are **Waiting on you**; the Mac's review count is labelled **PRs to review**
wherever it is shown with words.

### Later slices (not in the first one)

- **Watch (slice 4):** a decision with 2 to 4 choices whose prompt and labels fit the wrist (the approvals wrist
  limits) is answered on the watch: tap the choice, confirm screen repeating the label, Send (a tap, per the watch
  PRD's single-choice rule), wrist presence checked, signed with the watch's own key over its own path. Deny of an
  approval from the wrist as in the watch PRD. Anything else on the watch: "Open on iPhone".
- **Choice buttons on the notification (slice 5):** long-press a decision notification to see its choices as
  buttons, labels fetched on the device over the pinned connection at arrival (never through Apple), from any host
  the device may answer for, behind a per-device switch, off by default. A button opens the app on the confirm
  step; Face ID still runs. Without the labels (VPN off, slow), the only action is **Answer…**.
- **Mother "asked a question" jobs (slice 6):** answer from the job screen, free text typed in the app.
- **Review requests and Summaries:** never answered from a notification; reviews have their own review flow.

## Decisions for the operator (answer "agreed" or change one)

1. **First slice = 2-4 choice decisions answered in the app with Face ID, plus Deny for approvals from the
   notification.** Allow stays an in-app, read-to-the-end, Face ID card. Mother questions, reviews and Summaries
   come later. *Why:* smallest change that unblocks the common case; reuses the Act signing he already trusts.
2. **No choice labels in the notification in slice 1.** The notification keeps the closed vocabulary and gains
   one generic action ("Answer…" for a decision, "Deny" for an approval); labels appear only in the app, fetched
   over the pinned connection. Labels-as-buttons is slice 5, opt-in per device. *Trade-off, plainly:* labels on
   buttons would sit in iOS's notification store and could be read on the lock screen by anyone holding the phone,
   depending on the preview setting; Apple still never sees them. Slice 1 costs one extra tap and buys no new
   exposure.
3. **Which hosts: decisions from every host this device is accepted on, the primary and work satellites
   included,** except a session marked sensitive or in a repository protected on that Mac (after its exemptions).
   *Why:* his standing statements (no PHI in any repo, PHI only in a production environment unreachable from his
   devices, every device approved for full transcripts, he owns the egress decision) remove the PHI reason for
   excluding work hosts, and most decisions come from sessions on the primary. Approvals keep their current
   personal-satellite rule in slice 1 (Allow is code execution; a separate decision to widen).
4. **A new per-Mac switch, "Decisions from devices", off by default, turned on only by a click on that Mac,**
   separate from "Approvals from devices". *Why:* the operator's past consent covered approvals, not decisions; a
   separate switch keeps each consent explicit and lets him open decisions everywhere without opening Allow.
5. **First answer wins; others see who answered.** The Mac and every device race fairly; the loser sees "Answered
   from <device>" or "Answered on <host>"; the pushed alert is withdrawn on every device within 2 minutes, at once
   while connected.
6. **The Waiting on you list heads the Queue tab and equals the badge.** A stale tap lands there with the ended
   item explained, never on an empty screen.
7. **Labels:** phone "Waiting on you"; Mac review count "PRs to review".
8. **Slice order 1 daemon, 2 app, 3 notification actions, 4 watch, 5 label buttons, 6 Mother questions** (sizing
   below).

## Authority and signing

- **What Act already gives:** a device key in the Secure Enclave that needs Face ID per use; acceptance on each Mac
  under the current key; a signed answer bound to the exact request, a digest of what the device displayed and a
  nonce; 60 s delivery expiry; action ids that make a replay get the recorded result; first-answer-wins with "who
  answered"; device activity and audit naming the device; refusal finality.
- **What is new:** a signed **decision answer** (one choice, or Dismiss) on the same path, checked by the Mac that
  raised the decision against its own pinned key; the "Decisions from devices" switch; decisions on the primary's
  own sessions become answerable from a device (today devices never act on the primary); the decision card; the
  approval Deny action outside the chat; the Waiting list.
- **Binding:** the answer covers this decision, a digest of the prompt, detail and every choice as the device drew
  them, the chosen id and a nonce. A decision whose text changed, or was re-raised, refuses: "This decision changed:
  look again".
- **Expiry:** an answer arriving after the decision's own deadline is refused "Timed out on <host>"; an answer not
  delivered within 60 s of signing is refused "Expired: not sent within 1 minute". Neither is ever delivered later.
- **Replay:** sending the same signed answer again returns the first result and changes nothing.
- **Revocation:** a device revoked or no longer accepted between display and answer is refused, and the card says so.

## Acceptance criteria

Checked on a real iPhone, a real iPad and a real Apple Watch, each paired and holding Act, accepted on the Mac in
question, with "Decisions from devices" on unless a criterion says otherwise.

Decisions, slice 1 and 2:

- A decision with 3 choices raised at a Mac and left 30 s is pushed to the iPhone and iPad; the notification text
  contains no prompt, detail or choice label.
- Tapping the notification on the iPhone opens a card showing the full prompt, detail, all 3 labels and time left.
- Choosing one, confirming and passing Face ID resolves the decision at the Mac within 5 s while connected; the
  session receives that choice; the Mac shows "Answered from <iPhone name>".
- Cancelling Face ID sends nothing; the decision stays open on the Mac and the card stays answerable.
- Within 2 minutes the iPad's notification for that decision reads "no longer needs you" without sound; opening it
  shows "Answered from <iPhone name> · <time>".
- Answering on the iPhone and the iPad within the same second: exactly one answer reaches the session; the other
  device shows "Answered from <other device>".
- A Mac click and a device answer racing: exactly one wins; the loser names the winner.
- With "Decisions from devices" off on that Mac, the card is read-only with "Answer it on <host>", and an answer
  forced through is refused and changes nothing.
- A decision with 5 choices, with a label containing a zero-width or direction character, or over the length rule,
  shows read-only with "Answer it on <host>" and the reason.
- A decision from a session marked sensitive, or in a protected repository, is never answerable from a device.
- A decision from a work satellite's session is answerable from the iPhone (decision 3).
- A decision from a session on the primary itself is answerable from the iPhone (decision 3).
- Signing, then holding the answer for 61 s (airplane mode) and reconnecting: refused "Expired"; the decision is
  still open on the Mac.
- An answer delivered after the decision's deadline is refused "Timed out on <host>"; the session saw a timeout,
  not a choice.
- Re-sending a delivered answer returns the first result; the session receives one answer.
- A decision whose prompt changes after the card was drawn refuses the answer with "This decision changed: look
  again".
- A personal-host enriched decision notification no longer contains "answer on your Mac" when the decision is
  answerable from that device, and still does when it is not.
- Device activity on the Mac lists the decision answer with the device's name and no prompt or label text.

Approvals, slice 3:

- An approval notification offers exactly one action, **Deny**; never Allow, on any device.
- Deny on a locked iPhone asks for unlock, then Face ID; the session's held requests this device was offered are
  denied; the Mac shows "Denied from <iPhone name>".
- **Ambitious bet:** the Deny completes without the app coming to the front.
- Deny with the VPN off produces, at once, a local notification saying it was not sent; the request stays held.
- Deny on an already-answered request shows "Answered on <host>" or "Answered from <device>", and changes nothing.

Waiting list and badge, slice 2:

- With two open decisions and one approval answerable, and one Mother job waiting, the Queue tab's Waiting on you
  list shows 3 under "You can answer here" and 1 under "Needs your Mac", and the badge reads 4.
- Answering one from the Mac removes it from the list within 5 s while the app is open, and the badge drops by one.
- Swiping away every notification leaves the list unchanged.
- Tapping a notification for an item that already ended opens the Waiting list with that item under "Just
  answered", stating how it ended.
- A Summary tap opens the Waiting list.
- The Mac's review count is labelled "PRs to review"; the phone shows "Waiting on you".

iPad:

- A fresh iPad pairing that turns on notifications in its own settings appears in `nostromo push status` with its
  own token, and receives decisions independently of the iPhone.

Watch, slice 1 (must hold before slice 4):

- A mirrored decision or approval alert on the watch never sends an answer signed by the phone, and never shows a
  result that did not happen; any action it shows either opens the iPhone app or is absent.

Watch, slice 4:

- A 2-choice decision whose text fits the wrist is answered from the watch: tap, confirm repeating the label, Send;
  off the wrist, nothing is sent and the watch says "Put your watch on and unlock it".
- A decision that does not fit the wrist shows "Open on iPhone".

## In scope

- Signed decision answers (one choice, or Dismiss) from accepted Act iPhones and iPads; later the watch.
- The decision card, the Waiting on you list, tap routing and stale taps.
- One Deny action on approval notifications.
- The "Decisions from devices" switch on each Mac.
- Badge labels on phone and Mac.

## Out of scope

- Free-text answers from a notification, on any device.
- Allow from any notification action, lock screen, watch face or Siri.
- Choice labels in what is sent to Apple, ever.
- Any new relay, cloud service or account.
- Answering Mother questions, approving or commenting on PRs, or acting on a Summary in slice 1.
- Widening approvals beyond personal satellites (its own decision).
- Batch answers ("answer all", "deny all sessions").
- Multi-select and multi-question decisions from a device.

## Product risks

- **A misleading label.** A session writes the choices; a label can say less than the choice does. The confirm
  repeats the exact text and the card shows each choice's detail, but the operator reads less carefully on a phone
  than at the Mac. The 2-4 choice and length limits keep it a glance, not a scroll.
- **Answering from habit.** A Face ID prompt becomes a reflex. Allow stays harder than a decision on purpose.
- **Widening to the primary and work hosts** changes a line the operator drew twice. It rests on his standing
  statements; if those stop being true (a repository gains PHI), the protected list and the per-Mac switch are the
  only brakes.
- **A lost, unlocked phone** can answer decisions until revoked. Face ID per answer limits that to a thief with his
  face or passcode; revocation is the remedy.
- **Badge drift.** If the list and the badge ever disagree, trust in both goes. The criteria pin them equal.
- **Notification Deny that fails quietly** would be worse than no button. The immediate local failure notice is
  the guard.

## Open questions (max 2)

1. Should Dismiss be offered from a device at all, or only a choice? *Recommendation: offer it; the Mac offers it
   and a session handles it.*
2. Should the Deny action on an approval deny every held request of that session, or only the oldest?
   *Recommendation: every request this device was offered, since the notification is per session and a partial
   Deny leaves him guessing what is left.*

## Suggested slice order and rough sizing

Recent jobs cost 15-55 USD each.

| Slice | What | Rough cost |
|---|---|---|
| 1 | Daemon: signed decision answer on the Act path, the per-Mac switch, first-answer-wins, withdrawal on all devices, primary and work-host sessions answerable | 40-55 USD (may split in two) |
| 2 | iOS/iPadOS: decision card with Face ID, Waiting on you list, tap and stale-tap routing, badge labels (Mac label rides along) | 35-55 USD |
| 3 | Notification actions: "Answer…" on decisions, Deny on approvals, failure notices, watch-mirror guard | 20-35 USD |
| 4 | Watch: decisions within wrist limits, Deny from the wrist | 40-55 USD |
| 5 | Choice labels as notification buttons, fetched on device, opt-in | 30-45 USD |
| 6 | Mother questions answered in the app | 30-45 USD |

Slices 1 to 3 are the first release: roughly 95-145 USD.
