---
node_id: push-relay
title: "Tell the operator what needs them, without telling anyone else"
grain: goal
status: abandoned
parent_id: null
superseded_by: daemon-pairing-flow
plan_docs: [".claude/plans/device-approvals-2-push-b-daemon-fixup.md", ".claude/plans/device-approvals-2-push-followups.md", ".claude/plans/device-approvals-2-push-index.md", ".claude/plans/ios-test-target.md", ".claude/plans/push-direct-apns-index.md", ".claude/plans/push-direct-apns-p1a-fixup.md", ".claude/plans/push-direct-apns-p1b-fixup.md", ".claude/plans/wire-focus-label-summary.md", docs/plans/backplane-sequencing.md]
created: 2026-11-23
updated: 2026-12-12
---
# PRD: Tell the operator what needs them, without telling anyone else

**Author:** Ada
**Status:** **Superseded 2026-12-12: the relay was never deployed and will not be; the daemon sends straight to Apple (`docs/push.md`, `src/push/apns.rs`). What a notification contains, and every rule about it, is unchanged; the relay sections below are history. The privacy note under "Privacy note (paste-ready)" is the current text.** Signed off by Ada 2026-11-23. Design loop closed for Archie (S1–S8 signed, S4 withdrawn, new S7a specified; the operator answered Q3–Q7 of Ada's memo). Open questions 3 and 5 were answered 2026-11-23 (Fred on Sendai reads Google accounts; calendar stays home), and open question 4 of `docs/prds/daemon-pairing-flow.md` (employer policy on Kobe metadata) on 2026-11-24: yes, Kobe's fixed-vocabulary metadata may leave Kobe for the server, this relay, Apple and a personal phone. No operator question is open. See "Sign-off and decision log" at the end.
**Answers:** Q2 in `docs/plans/backplane-sequencing.md`
**Unblocks wedge:** W13 `push-relay` (`docs/plans/backplane/W13-push-relay.md`) and W16 `ios-push-enrichment`
**Surface:** iPhone (and iPad, same app) notifications; the operator's own machines; the hosted relay as seen from outside.

> **How to read this PRD after sign-off.** Text marked **(v1)** is a decision for
> this version. Text marked **(later, when opened up)** is deliberately deferred
> and is **not** an acceptance criterion for v1. Sections that sign-off withdrew
> are kept, struck through in words ("Withdrawn"), so the reasoning stays
> visible. The operator called v1 "a conservative first step".

## Problem

When the Nostromo app is open and the VPN is up, the phone is current. On a
commute or in a meeting it is not open, and iOS suspends it. The things that
most need the operator happen exactly then: a Mother job stops to ask a
question, an agent session raises a decision and blocks until someone answers
or it times out, a PR lands in the review queue. Today the operator learns
about these only by opening the app on a hunch, or when they get back to a
laptop. A decision with a five-minute timeout is simply lost.

The only way to reach a suspended iPhone app is Apple Push, which means text
leaving the operator's machines: through a small relay the operator owns, into
Apple's delivery system, and onto a lock screen anyone nearby can read. Some of
the operator's work is Carefeed's (the employer). A worker's question, a PR
title or an agent's prompt can name a customer, a colleague, a mail subject or
a Carefeed repo. So the useful notification and the safe notification pull in
opposite directions, and nothing about notifications can ship until that line
is drawn.

## Audience

One operator, five machines, two of which can raise work: **kobe** (the
Carefeed-managed MacBook, work) and **sendai**/**tokyo** (personal, always on).
They read notifications:

- **On the commuter train, ~60 min each way**, phone in hand, VPN usually up
  but cellular coverage patchy. **(v1)** They do not act on the phone; they
  want to know whether a thing needs them now (and is worth getting to a
  Mac for) or can wait until the desk.
- **In a meeting**, phone face-up on the table or glanced at under it. Two
  seconds of attention, colleagues within reading distance of the lock screen.
- **First thing in the morning**, before the commute, deciding what the train
  hour is for.

The volume they will tolerate is a handful a day. Past that the app gets
silenced in iOS settings and the whole feature is dead. Every notification has
to answer one question without being opened: **act now, or later?**

## The experience

### What a notification says

Every notification is built only from a **closed vocabulary**: the kind of
thing, the host it came from, a short reference, and a small set of fixed
phrases and numbers that Nostromo itself generates. **No text written by a
worker, an agent, a person, or a third party (GitHub, mail) ever goes through
the relay, on any host, in this version.** That is the line, and it is the
same for every kind. What differs per kind is which fixed facts are worth the
interruption.

Hosts are classified by the operator, on their own machines (not from the
phone), as **work** or **personal**. A host that has not been classified is
treated as **work**. Kobe is work. The one fact that varies by class is the
repository name. **(v1)** For **every kind**, a repository name appears only
if the host is personal **and** the repository's owner is not a work
organisation (default: Carefeed). It never appears for items from a work
host, and never for an employer-owned repository on any host. The list of
work owners can only be changed on the operator's machines; the phone shows
it read-only, like host class. **(v1)** When a repository's owner cannot be
told (for example, only a bare repository name is known), it counts as a
work owner, so no name is shown. Today every review in the queue is a Carefeed
PR, so in practice no review shows a repository name. *(Gating Mother job
repository names on owner as well as host is Ada's conservative default at
sign-off, 2026-11-23; the operator may open it up.)*

**(v1) What a work-host notification says.** The operator decided on
2026-11-23 (Q5) that a Kobe notification says the kind, the host, a short
reference and a fixed reason. The per-kind fields below go a little beyond
those four words. They are part of Ada's payload contract, which the
operator's blanket acceptance of Ada's recommendations covers. He was not
shown each one separately:
- a Mother job: the 8-character job reference and the reason phrase;
- a decision: no reference at all, but the agent from the fixed set (or *A
  session*), the number of choices and the minutes left before it times out;
- a review: the PR number, the size phrase and the count of PRs waiting on
  that host;
- a Summary: counts by host and the age of the oldest item.

Nothing more, on the relay or on the phone. Kobe items are never enriched
(see "On-phone enrichment").

The host appears as its operator-chosen name (`kobe`, `sendai`). Host names are
the operator's own nicknames and are not Carefeed-identifying.

#### Payload contract, per kind

**Mother job awaiting an answer** — sent when a Mother job enters `awaiting`
for any reason except a quota pause (which resumes on its own). Same trigger
Mother already uses for its Mac notification.

| May appear | Never appears |
|---|---|
| Kind ("Mother") | The worker's question, or any fragment of it |
| Host name | Adherence notes, hold details, failure text |
| Short job reference: the 8-character random suffix of Mother's job id (`3f9a1c2e`), exactly as `mother list` shows it | Plan title, job title, branch name, file paths |
| Reason, from a fixed set: *asked a question* / *blocked after review* / *held after a failure* / *paused at its spend cap* / *pipeline blocked* / *needs you* (any other reason) | Dollar amounts |
| Repository name — **personal hosts only, and only when its owner is not a work organisation** | Repository name from a work host, or of an employer-owned repository on any host |

- Work host — **Title:** `Mother · kobe` **Body:** `Job 3f9a1c2e asked a question`
- Personal host, personally owned repository — **Title:** `Mother · sendai · nostromo` **Body:** `Job 7c01d4aa is blocked after review`
- Personal host, Carefeed-owned repository — **Title:** `Mother · sendai` **Body:** `Job 7c01d4aa is blocked after review`

**Decision request** — **(v1, amended 2026-11-23)** a decision only exists
while the verified Mac app is connected to answer it, so "nobody is
presenting it" can never be the trigger. Instead, a decision is pushed:

- **at once**, if the Mac showing it is locked, asleep, or has had no
  operator input for 2 minutes;
- **otherwise, 30 seconds after it was raised**, if it is still unanswered.

A decision answered at the Mac inside those 30 seconds never buzzes the
phone. If whether the Mac is locked or idle cannot be observed, the
30-second rule alone applies.

| May appear | Never appears |
|---|---|
| Kind ("Decision") | The decision prompt, its detail, or any fragment |
| Host name | Choice labels or choice details |
| Which agent is asking, from a fixed set: *Mother*, *Perri*, *Fred*, *Teri*, *Claudia*; any other session is *A session* | A dynamic session's own name (e.g. "Claudia in `<project>`") |
| Number of choices | Repository or project name, on any host |
| Time left before it times out, rounded down to the minute ("times out in 4 min"), when the decision has a timeout; **(v1)** with under a minute left, *times out in under 1 min* (never "0 min") | |

- **Title:** `Decision · kobe` **Body:** `Claudia is waiting on you · 3 choices · times out in 4 min`
- No timeout — **Title:** `Decision · sendai` **Body:** `A session is waiting on you · 2 choices`

A decision notification is a signal to go to the Mac. It never carries
answer buttons (see "Lock-screen actions on decisions", withdrawn).

**PR review requested** — sent when a PR enters the operator's review queue.

| May appear | Never appears |
|---|---|
| Kind ("Review") | PR title, description, labels, branch name |
| Host name | Author or any other person's name or handle |
| PR number (`#4821`) | Organisation or owner name |
| Size, from a fixed set: *small change* (under 50 changed lines) / *medium change* / *large change* (over 400) | CI log text, file paths |
| Number of PRs currently waiting on the operator from that host | Repository name from a work host |
| Repository name — **personal hosts only, and only when its owner is not a work organisation** | Repository name of an employer-owned repository on any host |

- Work host — **Title:** `Review · kobe` **Body:** `PR #4821 · small change · 3 waiting`
- Personal host, personal owner (illustrative only; cannot occur while the
  queue holds only Carefeed PRs) — **Title:** `Review · sendai · bishop`
  **Body:** `PR #212 · large change · 1 waiting`
- **(v1)** Size unknown (GitHub never returned the line counts during the
  grace delay): the size phrase is omitted, never guessed — `PR #4821 · 3 waiting`.

**Approval request** — **(added 2026-12-07 for device approvals slice 2,
operator approved)** sent when a tool-permission request is held in a
**satellite** session that a paired device may answer from its chat
(`docs/device-approvals.md`): the Mac's "Approvals from devices" switch is on,
the session is open to devices, and the device holds Act and is accepted by
that Mac. **Nothing is pushed for a request no device could answer** (switch
off, session kept on the Mac, protected repository, work host, device not
accepted, a session on the primary itself): it stays red on the Mac and a
"Needs you" row in the phone's Queue. One notification per **session**, not per
request. A Deny-only request is pushed the same, with the same text.

| May appear | Never appears |
|---|---|
| Kind ("Approval") | The request's text, the tool or its kind (*run a command*, *edit a file*, an MCP tool name) |
| Host name | The command, a file path, the session's working directory |
| Which agent is asking, from the fixed set: *Mother*, *Perri*, *Fred*, *Teri*, *Claudia*; any other session is *A session* | Any approval card, stall, nonce or digest |
| Number of requests waiting in that session, when there are two or more (*· 3 requests*; the count when it is sent, not updated) | The session's tag or name |
| Repository name — **personal hosts only, and only when its owner is not a work organisation** | Repository name from a work host, or of an employer-owned repository on any host |

- **Title:** `Approval · sendai` **Body:** `A session is waiting for your approval`
- Personal host, personally owned repository, three held — **Title:**
  `Approval · sendai · nostromo` **Body:** `Claudia is waiting for your approval · 3 requests`

Timing and level: pushed **30 seconds** after the session's first held request
if still unanswered (answered at the Mac in that time, nothing is sent),
**time-sensitive**, expiring 15 minutes after it is sent (the broker's own
timeout). Never coalesced into a Summary and never counted toward a burst;
counted in the morning and evening Summary totals; held by quiet hours like
every kind. A device attached to that session's chat with cards is sent
nothing (the card is on its screen). A session that asks again within 2
minutes of its last audible alert replaces its notification **silently**, in
place. Withdrawn like every kind: `Approval · <host>` / `<Agent> no longer needs
you`. A per-device "Approvals" kind switch (default on). Only a phone build
that declares it can decode the kind is ever sent one. The phone's app (never
the relay, never the extension) learns the session's tag from `push_detail` to
open that chat after a tap; the extension never runs for an approval.

**Withdrawn item** — **(v1)** when an item stops needing the operator (see
"Answered elsewhere means gone"), its notification is replaced in place, passively and without sound,
by `<Kind> · <host>` / `<ref> no longer needs you` (for example
`Mother · kobe` / `Job 3f9a1c2e no longer needs you`). *no longer needs you*
is part of the closed vocabulary.

**Summary** (coalesced burst, or the morning digest — see below).

| May appear | Never appears |
|---|---|
| Count of items, split by host | Anything per-item beyond what its own kind allows |
| Age of the oldest item, rounded ("oldest 14 h") | Repository names, even from personal hosts |

- **Title:** `Waiting for you` **Body:** `3 items · 2 on kobe, 1 on sendai · oldest 14 h`

If the operator later wants more text through the relay for a kind, that is a
new PRD revision, not a setting.

#### On-phone enrichment — **ambitious bet** (personal hosts only in v1)

When the phone can reach the operator's machines at the moment a notification
arrives (VPN up), a notification from a **personal** host is upgraded **on
the phone** with the real content, fetched directly from the operator's
machines and never via the relay: the first line of the worker's question,
or the PR title. This is the "useful" notification the brief describes,
without paying for it in relay or Apple exposure.

- **(v1)** Enrichment is **on** by default for personal hosts, with a
  per-host off switch on each device.
- **(v1) Enrichment is also gated on the repository's owner.** An item from
  a repository owned by a work organisation (default Carefeed), or whose
  owner cannot be told, shows only the contract text, even from a personal
  host. A session's or job's owner is the owner of the repository its
  project lives in, as named by that repository's remote. **An item with no
  repository** (for example Claudia's private folder, or the Fred, Teri and
  Perri sessions) has no owner and counts as "owner cannot be told". So, in
  practice, Sendai shows enriched detail only for Mother jobs and decisions
  in a repository with a known, non-work owner, and **never for reviews**,
  since Sendai's review queue holds only Carefeed PRs. Without this gate,
  enrichment would put Carefeed PR titles on the lock screen. (This gate
  covers the lock screen only. Read-only transcripts in the app follow the
  pairing PRD: personal host, not sensitive, not PHI.) *(Ada's
  conservative default at sign-off, 2026-11-23; the operator may open it
  up.)*
- **(v1) Work hosts are never enriched**, and neither are items from the PHI
  repositories on any host. The server never holds a Kobe question or PR
  title, so there is nothing the phone could fetch. A work host's row in the
  notification settings reads **"Details stay on kobe"**, with no toggle.
  This reverses the operator's 2026-10-10 answer that work-host enrichment
  should be opt-in (see the decision log). *(later, when opened up: a
  possible bet where the phone fetches one item's detail on demand through
  Kobe's own outbound connection, encrypted end to end so the server never
  holds it. Its own PRD and security review.)*
- **(v1) Decisions from a personal host are enriched read-only** (Ada's
  sign-off choice, made within the operator's 2026-11-23 acceptance of
  Ada's recommendations; not one of his explicit decisions). The
  notification shows the first line of the decision's prompt, ending
  `· answer on your Mac`, and offers no choice buttons. The owner gate
  above applies: a decision from a session in an employer-owned repository
  shows only the contract text. Seeing the question
  is what lets the operator decide whether to walk back to the Mac; the app
  already shows the same prompt read-only on tap. Decisions from a work host
  or a PHI repository show only the contract text.
- Enriched text never exceeds what that device is allowed to see in the app.
- If the content cannot be fetched within a few seconds, the notification
  shows the contract text unchanged. The operator never sees a spinner, a
  blank, or an error in a notification.

### On the lock screen

- **Previews are not force-hidden.** Contract text is safe by construction, so
  Nostromo follows the operator's iOS preview setting. The notification setup
  screen recommends "Show Previews: When Unlocked" while personal-host
  enrichment is on, and says why in one sentence (enriched text is real
  content on the lock screen).
- **Grouped by host.** Everything from kobe stacks together; everything from
  sendai stacks together. Work and personal never interleave in one stack.
- **The badge is the truth.** The app icon badge equals the number of items
  currently waiting on the operator across all hosts, and is updated with
  every notification and every time the app opens.
- **Answered elsewhere means gone.** When an item stops needing the operator
  — answered at the Mac, cancelled, timed out, resumed — its notification
  stops claiming it needs an answer, and the badge drops. **Ambitious bet:**
  this happens within 2 minutes while the phone has a network connection,
  without the operator opening the app. **(v1) This is the design:**
  - **Replace in place.** Within 2 minutes, the stale notification is
    **replaced** where it sits (same notification slot), passively and
    without sound, by `<Kind> · <host>` / `<ref> no longer needs you`, and
    the badge is corrected. A notification that honestly says "no longer
    needs you" keeps trust; one that is stale some of the time does not.
  - **Removal when the app opens or comes to the foreground.** Every
    notification whose item is no longer waiting, replaced or not, is
    removed then (the floor, below).
  - **If the operator already dismissed the original**, the replacement
    still arrives, once, as a new passive entry with no sound. It uses the
    same collapse identifier, so a later removal or the app opening clears
    it. The phone never shows two entries for one item.
  - **No silent removal in v1.** Nostromo sends no background push to
    remove a delivered notification. iOS rations those, never delivers them
    to a force-quit app, and does not keep them in order with alert pushes,
    so combined with a replacement they could put back a notification for a
    resolved item. Replace-in-place plus removal on app open is the whole v1
    design.

  **(later, when opened up)** Best-effort silent removal, and silent removal
  with no "no longer needs you" line at all, are optional later
  enhancements. The second needs Apple's notification-filtering
  entitlement. That is an
  optional enhancement, pursued only if Apple's eligible categories ever
  truthfully fit Nostromo. It was investigated on 2026-11-23 and not
  requested (see the decision log).

  The floor, which is not a bet: the moment the app opens and connects, every
  stale notification, replaced or not, is removed.
- **No late arrivals.** A notification that could not reach the phone in time
  is never delivered late: a decision's notification expires at its timeout;
  all others expire after 4 hours. A dead item never buzzes the phone.
- **Urgency levels.** Decision requests are marked time-sensitive, so they can
  break through an iOS Focus if the operator allows Nostromo to. Mother and
  review notifications are ordinary and respect Focus.

### Tapping

Tapping opens the matching item in the app (already decided). With the VPN
off, the item screen says the operator's machines are unreachable and still
shows the kind, host and reference from the notification, so the operator
knows what they are waiting to see.

**(v1)** Every notification's only action is **Open**. Tapping a decision
shows it read-only with **"Answer it on your Mac"** (a personal-host
decision shows its prompt; a work-host decision shows its metadata). Tapping
a Kobe item shows its metadata and **"Details stay on kobe."** The phone
answers nothing in this version: no decisions, approvals, Mother questions
or PR actions.

### Lock-screen actions on decisions — **Withdrawn at sign-off (2026-11-23)**

*Withdrawn (sign-off S7, operator decision Q4).* Only the verified Mac app,
by a real click, may answer a decision. A stolen phone plus a VPN profile
must never become a way to approve an agent's action on a machine that holds
PHI repositories. The text below is the original bet, kept for the record;
none of it is v1, and none of it is a criterion. *(later, when opened up:
only through a device-trust PRD and its own security review.)*

A decision request is the one kind where acting from the lock screen matters:
it blocks a session and times out, and the operator is often in a meeting.
Long-pressing a decision notification offers its choices as buttons, labelled
with the real choice labels (fetched on the phone, as with enrichment, so the
labels never go through the relay). Choosing one requires the phone to be
unlocked (Face ID / passcode), answers the decision, and the notification is
replaced with a confirmation: `Answered: <choice>`. If the answer cannot be
delivered — VPN off, decision already resolved, timed out — the operator gets
an immediate local notification saying which, and nothing is retried silently.

When the choices cannot be fetched (VPN off), the only action is **Open**.
Mother questions and PR reviews get no lock-screen actions in this version;
tap-through is the experience.

### How often

- **One notification per item.** An item notifies once when it starts needing
  the operator. It does not re-notify on its own. (A Mother job that is
  answered and later asks again is a new item.)
- **Grace delay for things that can wait.** Mother and review notifications
  wait 2 minutes before sending; if the item is resolved in that time (the
  operator was at the desk and saw Mother's Mac notification), the phone never
  buzzes. **(v1)** Decisions follow their own timing (above): at once if the
  Mac is locked, asleep or idle, otherwise after 30 seconds if unanswered.
- **Bursts coalesce.** If more than 3 Mother or review notifications become
  due within 2 minutes, the operator gets one Summary instead, mirroring
  Mother's own coalescing. **(v1)** Decisions are never coalesced and never
  count toward the threshold: a Summary cannot carry a timeout, and a
  decision is the one kind where minutes matter.
- **Quiet hours.** Default 22:00–07:00 in the phone's local time, editable in
  the app. During quiet hours **nothing that alerts is pushed, of any kind.**
  Items that arise and resolve overnight never appear. Replacing a
  resolved notification with "no longer needs you" and correcting the badge
  make no sound and still happen.
- **The morning digest replaces the daily reminder.** At the end of quiet
  hours, if anything is still waiting, the operator gets one Summary push.
  The phone does **not** mirror Mother's 24-hour and daily Mac reminders; the
  digest is the phone's daily reminder, timed for before the commute. If the
  operator turns quiet hours off, the digest still fires at the configured
  end time.
- **The evening summary** (operator answer, 2026-10-10). A second Summary at
  17:30 phone-local time by default, configurable per device, under the same
  rules as the morning one (count by host, oldest age, never a repository
  name). It is sent only if at least one enabled item is waiting, and is
  skipped if 17:30 falls inside the device's quiet hours.
- **(v1) Count-only signals.** A job whose progress has stalled, a spend pace
  running ahead of budget, and a PR whose checks are incomplete count toward
  the badge and the next Summary, but never push on their own. None of them
  is act-now.
- **(v1) Nothing from the message queue.** Messages waiting in a busy
  session's queue on a Mac never produce a notification.
- **Per-kind switches.** Each kind can be turned off per device. A kind that is
  off produces nothing, including in summaries.

### What the operator can see about what was sent

The app has a **Sent notifications** screen listing every notification
attempted for this device in the last 7 days: time, kind, host, the exact
title and body as sent, and the outcome — *delivered to Apple*, *rejected by
Apple*, *Apple unreachable*, *held for quiet hours*, *coalesced into a
summary*, *withdrawn* (the "no longer needs you" replacement was sent), *skipped:
resolved during grace delay*. This record is
kept on the operator's own machines, not in the relay, and is deleted after 7
days.

If notifications have not been deliverable for more than 15 minutes (relay
unreachable, or Apple rejecting this device), the app shows a banner whenever
it is open: `Notifications haven't been delivered since 2:14 pm`. If
notifications are turned off for Nostromo in iOS, the notification settings
screen says so and links to iOS Settings.

### Privacy note (paste-ready)

> Notifications go from the operator's own primary machine straight to
> Apple's push service; there is no relay and no cloud account. Apple holds a
> notification it could not deliver until it expires: four hours, or the
> decision's deadline, or the approval's timeout. A notification carries only
> the kind of item, the host's name, a short reference (a random job
> reference or a PR number), counts and ages and fixed
> phrases and, for a host marked personal, a non-work repository's name;
> never a question, a title, a name, a command or a work repository's name.
> The record of what was sent is kept on the primary for seven days.

### Where the relay runs (v1)

The relay runs in a **new AWS account used only for it**: either a dedicated
personal account or a member account in the operator's personal AWS
Organization. Never a Carefeed account, and never beside unrelated personal
workloads. The APNs signing key and the 7-day delivery records live there
and nowhere else, so they are easy to account for or delete.

## Acceptance criteria

Criteria amended at sign-off say **(amended 2026-11-23)**; criteria added at
sign-off say **(new 2026-11-23)**; withdrawn criteria are kept, marked
**Withdrawn**, and are not tests.

Payload contract (all observable at the boundary where a notification leaves
the operator's machines, and on the phone):

- For a Mother job on a **work** host whose question, title, plan, branch and
  repository each contain a unique marker string, the notification that leaves
  the operator's machines contains none of the markers, and its title and body
  match `Mother · <host>` / `Job <8-char ref> <reason phrase>` exactly.
- **(amended 2026-11-23)** The same job on a **personal** host, in a
  repository whose owner is not on the work-owners list, produces title
  `Mother · <host> · <repo>` and still contains none of the question, title,
  plan or branch markers. In a repository owned by a work organisation
  (default Carefeed) on a personal host, the title is `Mother · <host>`, with
  no repository name.
- A host that has never been classified behaves exactly like a work host.
- Each Mother `awaiting` reason maps to its fixed phrase (*asked a question*,
  *blocked after review*, *held after a failure*, *paused at its spend cap*,
  *pipeline blocked*); an unrecognised reason produces *needs you*. A quota
  pause produces no notification.
- **(amended 2026-11-23)** A decision request whose prompt, detail, choice
  labels, choice details and session name each contain a marker produces a
  notification containing none of them; its body names the agent from the
  fixed set (or *A session*), the choice count, and, when a timeout exists,
  the minutes remaining rounded down, or *times out in under 1 min* when
  less than a minute remains (never "0 min").
- **(amended 2026-11-23)** A PR review request whose title, author, owner,
  branch and labels each contain a marker produces a notification containing
  none of them; it shows `#<number>`, the size phrase for the PR's
  changed-line count (49 → small, 50 → medium, 400 → medium, 401 → large),
  and the current waiting count for that host. The repository name appears
  only for a personal host **and** an owner not on the work-owners list
  (default Carefeed): a Carefeed-owned PR on a personal host shows no
  repository name.
- **(new 2026-11-23)** A review whose line counts are unknown when it comes
  due has the body `PR #<n> · <k> waiting`, with no size phrase.
- A Summary never contains a repository name, even when every item is from a
  personal host.
- **(amended 2026-11-23)** Every notification's title and body consist only
  of host names, repository names (personal hosts and non-work owners only,
  for every kind),
  the reference/number/count/duration values, and the fixed phrases listed in
  this document, including *no longer needs you* and *times out in under 1
  min* — checked against the full vocabulary, not a deny-list.
- **(amended 2026-11-23)** Changing a host's classification, or the
  work-owners list, can only be done from the operator's machines; the phone
  shows both but offers no control to change them.

Lock screen and lifecycle:

- Notifications from different hosts appear in separate stacks; notifications
  from the same host stack together.
- After any notification arrives or the app opens, the badge equals the number
  of items currently waiting on the operator across all hosts.
- **(amended 2026-11-23)** When an item is resolved elsewhere, within 2
  minutes while the phone is online and without the app being opened, the
  badge is corrected and the notification stops claiming the item needs an
  answer — **ambitious bet**: a stale "needs an answer" on the lock screen is
  the fastest way to teach the operator to ignore the real ones.
  The notification is replaced in its own slot, with no sound and at the
  passive level, by `<Kind> · <host>` / `<ref> no longer needs you`,
  including when the app has been force-quit. It is never left unchanged.
  If the operator dismissed the original, the replacement arrives once as a
  passive entry with no sound, and the item never has two entries. (Test
  with the app force-quit as well as suspended.)
- **(new 2026-11-23)** In v1 the operator's machines never send a
  background (silent) push to remove a notification. Checkable at the
  boundary where pushes leave the operator's machines: no push of that kind
  is ever sent.
- **(amended 2026-11-23)** Opening the app, or bringing it to the
  foreground, removes every notification whose item is no longer waiting,
  including "no longer needs you" replacements, once the app reaches the
  operator's machines and before the operator can
  interact with the first screen.
  **(amended 2026-11-26, fix round 2)** The hold on the first screen (up to
  2 s) applies to a launch only. A foreground, or any reconnect, still asks
  what waits and removes what no longer does, but in the background: the
  screen is not held again. Holding it on every foreground would delay the
  operator's input for a cleanup that, on a foreground, rarely has anything
  to remove. The hold is also taken when notifications are not authorized
  (there is nothing to remove then); that is a known small cost, not a
  requirement.
- A phone that is offline for longer than 4 hours (or past a decision's
  timeout) does not receive that notification when it reconnects.
- Decision notifications are delivered at the time-sensitive interruption
  level; Mother and review notifications at the normal level.
- Tapping a notification with the VPN off opens a screen that shows the kind,
  host and reference from the notification and states that the operator's
  machines are unreachable — never an empty screen.
- **(new 2026-11-23)** Every notification offers **Open** as its only
  action. Tapping a decision shows it read-only with "Answer it on your Mac"
  and no control that answers it. Tapping a Kobe item shows its metadata and
  "Details stay on kobe."

Enrichment:

- **(amended 2026-11-23)** With the VPN up and a personal-host Mother or review item from a
  repository whose owner is not a work organisation, the displayed
  notification shows the real question / PR title within 5 seconds of
  arrival, while the notification that left the operator's machines still
  contains none of it — **ambitious bet**: this is what makes the
  notification worth reading without making it worth stealing.
- **(new 2026-11-23)** With the VPN up, a decision from a personal, non-PHI
  host, in a repository whose owner is not a work organisation, displays the first line of its prompt, ending `· answer on your
  Mac`, within 5 seconds, and the displayed notification offers no choice
  actions.
- **(amended 2026-11-23)** With the VPN up, an item from a work host, or from
  a PHI repository on any host, always displays the contract text exactly.
  The notification settings show the work host as "Details stay on `<host>`"
  with no toggle.
- **(new 2026-11-23)** With the VPN up, an item or decision from a personal
  host whose repository is owned by a work organisation (default Carefeed),
  or whose owner cannot be told, displays the contract text exactly.
- **(new 2026-11-23)** Turning enrichment off for a personal host on a device
  makes that host's notifications on that device display the contract text.
- With the VPN down, every notification displays the contract text exactly;
  no notification ever shows a placeholder, spinner text or error.
- **Withdrawn (S7):** long-press decision buttons with real labels and
  `Answered: <label>`; authentication before a lock-screen action; the local
  notification when a lock-screen answer cannot be delivered; "with the VPN
  down a decision offers only Open" (now true of every notification, above).

Frequency:

- **(amended 2026-11-23)** A decision request is delivered to a reachable
  phone within 10 seconds of being raised **when its Mac is locked, asleep,
  or has had no operator input for 2 minutes**, and otherwise between 30 and
  40 seconds after being raised if still unanswered. A decision answered at
  the Mac within 30 seconds produces no notification and a *skipped:
  resolved during grace delay* line in Sent notifications. (If the Mac's
  locked or idle state cannot be observed, only the 30–40 second rule is
  tested.)
- A Mother or review item is delivered between 2 minutes and 2 minutes 10
  seconds after it starts waiting; an item resolved within the first 2 minutes
  produces no notification and a *skipped: resolved during grace delay* line in
  Sent notifications.
- An item produces at most one notification over its whole life (excluding
  summaries and its own "no longer needs you" replacement).
- **(amended 2026-11-23)** Four or more Mother or review notifications
  becoming due within 2 minutes produce exactly one Summary push and no
  individual pushes. Decisions are never folded into a Summary and do not
  count toward the four.
- **(amended 2026-11-23)** No notification that alerts (sound, banner, new
  lock-screen entry) is delivered between the start and end of quiet hours;
  "no longer needs you" replacements and badge corrections still happen,
  with no sound. At the
  end of quiet hours exactly one Summary is delivered if, and only if, at
  least one enabled item is still waiting.
- **(new 2026-11-23)** An evening Summary is delivered at the device's
  configured time (default 17:30) if, and only if, at least one enabled item
  is waiting and that time is outside the device's quiet hours.
- No reminder is ever sent for an item 24 hours after it started waiting, other
  than through the morning and evening summaries.
- **(new 2026-11-23)** A stalled job, a spend pace ahead of budget, or a PR
  with incomplete checks never produces a notification of its own; each is
  counted in the badge and the next Summary.
- **(new 2026-11-23)** A message waiting in a busy session's queue on any
  Mac never produces a notification.
- With a kind turned off on a device, that device receives nothing for that
  kind, and summaries on that device do not count it.
- A device that is revoked receives no further notifications from 1 minute
  after revocation.

Visibility and retention:

- Sent notifications in the app lists, for each attempt in the last 7 days, the
  time, kind, host, exact title and body as sent, and one of the outcomes named
  above; entries older than 7 days are gone.
- With the relay unreachable for more than 15 minutes, the open app shows the
  "not delivered since `<time>`" banner; it clears after the next successful
  delivery.
- Every delivery record the operator can retrieve from the relay contains only
  time, kind, outcome and an anonymous device reference — no title, body, host
  name, job/PR reference or repository — and no record older than 7 days can be
  retrieved.
- With the relay unreachable, nothing is queued for later delivery; the item
  is visible in the app on next open, and Sent notifications records *relay
  unreachable*.

## In scope

- Three kinds: Mother awaiting, decision request, PR review requested; plus the
  Summary (burst coalescing, morning digest, evening summary).
- The closed-vocabulary payload contract above, the work/personal host
  classification and the work-owners list it depends on.
- Lock-screen grouping by host, badge, withdrawal of resolved items
  (replace-in-place and removal on app open or foreground; no silent
  removal in v1), expiry, interruption levels.
- On-phone enrichment for personal hosts (bet), including read-only decision
  prompts.
- Grace delay, decision timing, coalescing, quiet hours, morning and evening
  summaries, per-kind switches.
- Sent notifications screen, delivery-failure banner, the privacy note.
- iPhone and iPad, each as an independently configured device.

## Out of scope

- **Any worker-, agent- or third-party-authored text through the relay**, for
  any kind or host, including as an opt-in setting.
- **(v1) Answering anything from the phone**: decisions and permission
  requests (lock-screen buttons or in the app), Mother questions (including a
  text-reply action), PR approve / request-changes / merge, Mother enqueue.
  *(later, when opened up: only through a device-trust PRD.)*
- **(v1) Enrichment for work hosts or PHI repositories**, including as an
  opt-in. *(later, when opened up: possibly an end-to-end-encrypted
  on-demand fetch through Kobe's own connection, as its own PRD.)*
- **(v1) Any notification about the message queue.** *(later: a count is a
  cheap option in the app first.)*
- **Notifications for other events**: Mother jobs succeeding or failing,
  calendar events, budget posture changes, mail. Each is a candidate later
  kind with its own row in this contract.
- **(2026-12-07)** Approvals are no longer out of scope for a device that may
  answer them (the *Approval request* row above). A count-only "answer on your
  Mac" kind for requests no device could answer remains out of scope.
- **Re-notifying an unanswered item** on a timer, including mirroring Mother's
  24-hour and daily Mac reminders.
- **Changing Mother's Mac notifications.** They keep working as they do today.
- **Live Activities and widgets.**
- **Overriding quiet hours** for urgent decisions.
- **Android or any non-Apple push.**
- **Routing notifications through Carefeed-owned infrastructure**, including
  hosting the relay in any Carefeed AWS account.

## Product risks

- **Too thin to act on, especially for Kobe.** "Job 3f9a1c2e asked a
  question" may not tell the operator enough to choose now-or-later on a
  work host, which is where most jobs run. In v1 Kobe items are never
  enriched, so this risk is accepted, not mitigated: expect to open the app
  more for Kobe items, and the app shows only metadata there too. Watch how
  often a work-host notification is opened within a minute; that is the
  evidence for or against the later on-demand-detail bet.
- **A decision push means "walk back or lose it".** With no answering from
  the phone, a decision raised while the operator is in a meeting is likely
  to time out unless they return to the Mac. The decision timing (at once
  when the Mac is idle) and the personal-host prompt line are there so the
  operator can judge quickly whether to go.
- **Misclassified host.** A Carefeed host marked personal by mistake gets
  personal treatment for anything not caught by the owner gate. Defaulting
  unclassified hosts to work limits this to an explicit operator mistake.
- **Carefeed code under a personal owner.** A Carefeed checkout on a
  personal host whose owner is not on the work-owners list (for example, a
  fork under a personal account) would show that repository's name in
  notifications, and its questions and prompts would be enriched on the
  phone (never sent through the relay). Keep Carefeed checkouts off Sendai,
  or classify Sendai as work.
- **Lock-screen exposure via enrichment.** Enriched personal-host text is on
  the phone's own screen. The setup screen recommends "When Unlocked"
  previews once; the operator owns the choice.
- **Silent quiet hours cost a decision.** A session that raises a decision at
  23:00 will time out unseen. Acceptable because overnight sessions should not
  be waiting on a human; if they routinely are, that is a signal about the
  session, not about quiet hours.
- **Trust erosion from stale notifications.** If withdrawal lags, the operator
  will answer something already answered, find nothing, and start ignoring
  pushes. This is why withdrawal is fought for rather than deferred, and why
  the design is an honest "no longer needs you", not a reliance on best-effort removal.

## Open questions

Both answered by the operator on 2026-10-10. Answer 2 was partly reversed on
2026-11-23 (see the decision log).

1. ~~**Is the rhythm right?**~~ **Answered:** quiet hours 22:00–07:00 with
   the 07:00 digest fit the commute; add an evening summary at 17:30 (now in
   "How often").
2. ~~**Is Carefeed content allowed on a personal phone's screen at all?**~~
   **Answered 2026-10-10:** yes, with work-host enrichment opt-in.
   **Reversed 2026-11-23:** work hosts and PHI repositories are never
   enriched, and the phone answers nothing. Carefeed content stays off the
   phone's screen in v1 except as fixed-vocabulary metadata.

**Answered 2026-11-23** (`docs/prds/daemon-pairing-flow.md`, open questions 3
and 5): Fred on Sendai reads Google accounts, and calendar stays home
(calendar is not a push kind either way).

**Answered 2026-11-24** (`docs/prds/daemon-pairing-flow.md`, open
question 4): **yes**, the employer's policy allows Kobe's job states, short
references and host name to leave Kobe for the server, this relay, Apple and
a personal phone, as fixed-vocabulary metadata only and never Carefeed text.
That is what this PRD's Kobe notifications already carry (Q5), so Kobe pushes
stay in v1 as specified. If the policy ever changes, Kobe is not enrolled and
sends no pushes.

No question in this PRD is open for the operator.

---

## Design-loop notes for Ada

**Signed off by Ada 2026-11-23.** Archie's turns below are kept as the record
of the loop. The sections above carry every agreed change; where a turn below
disagrees with them, the sections above win. The sign-off and the operator's
decisions follow the last turn.

**Author:** Archie (Phase 3, 2026-10-10). Ada's sections above were unchanged at the time.
Plans: `docs/plans/backplane/W13-push-relay.md` (daemon engine, relay, app
basics) and `docs/plans/backplane/W16-ios-push-enrichment.md` (Notification
Service Extension, enrichment, lock-screen decision actions, withdrawal on the
phone). Items marked **Sign-off** change or qualify an acceptance criterion and
wait for Ada. Items marked **Clarification** are how the plan reads the PRD;
Ada only needs to object if the reading is wrong.

### Operator answers to the open questions (2026-10-10, via the coordinator)

1. **Rhythm.** Quiet hours 22:00–07:00 with the 07:00 summary fit the commute.
   The operator also wants an **evening summary**, default **17:30** phone-local
   time, configurable per device, with the same fixed-vocabulary rules as the
   morning one (count by host, oldest age, never a repository name). It is sent
   only if at least one enabled item is waiting, and is skipped if 17:30 falls
   inside the device's quiet hours. Planned in W13.
2. **Carefeed content on the personal phone's screen is allowed.** Enrichment
   and lock-screen decision actions stay in scope for work hosts. Host-class
   gating stays as specified: repository names only for hosts marked personal;
   an unmarked host is work; enrichment is on by default for personal hosts and
   **opt-in per host, per device** for work hosts. Planned in W13 (classification)
   and W16 (enrichment and actions).

Ada: please move these into the Open questions section as answered.

### Flagged criteria: what the plan does

| AC | Decision | Where |
|---|---|---|
| Withdrawal within 2 min without opening the app | Planned, with one dependency on Apple (**Sign-off S1**) | W13 sends the withdrawal; W16 removes it on the phone |
| Enrichment within 5 s over the VPN | Planned as written | W16 (Notification Service Extension, 4 s internal budget) |
| Lock-screen decision actions in v1 | Planned as written, with one edge case (**Sign-off S4**) | W16 |
| Grace delay 2:00–2:10 with skip-if-resolved | Planned as written | W13 hold queue on the primary |
| PR size bucket | Planned. The data exists at no extra cost; one edge case (**Sign-off S3**) | W13 |
| Relay records with no host name | Planned, and stricter: the relay stores no device registry at all | W13 `infra/push-relay/` |
| Vocabulary allow-list test | Planned as written: a grammar check over the whole outbound request, not only title and body | W13 `src/push/vocab.rs` |

Evidence behind the table:

- **Withdrawal.** The badge can always be corrected without the app: a
  badge-only APNs alert push (`aps.badge`, no alert or sound) is applied by iOS
  itself. *Removing* a delivered notification needs code on the phone. There
  are two ways. (a) A background push (`content-available`, `apns-push-type:
  background`, priority 5) wakes the app to call
  `removeDeliveredNotifications`. iOS rations these pushes under its
  background-push budget and never delivers them to an app the user has
  force-quit, so this cannot carry a 2-minute promise. (b) A `mutable-content`
  alert push runs the Notification Service Extension. The extension runs even
  when the app has been force-quit and is not subject to that budget. It
  removes the stale notification and then hides itself. Hiding itself needs the
  `com.apple.developer.usernotifications.filtering` entitlement, which Apple
  grants on request. W16 builds (b) and the app tells the daemon per device
  whether it has the entitlement. W13 uses (a) plus the badge-only push until
  then. *[Superseded at sign-off, 2026-11-23: Apple's request form limits
  the entitlement to four use cases, none of which fits Nostromo, so it is
  not to be requested. Replace-in-place is the design. See the decision
  log.]*
- **Enrichment.** A Notification Service Extension gets about 30 s of wall
  time to modify a `mutable-content` push before display, and its network
  traffic uses the WireGuard tunnel when the tunnel is up. W16 caps its own
  fetch at 4 s, so the 5 s criterion holds. When the VPN is down, the contract
  text is shown after at most 4 s. Nothing intermediate is ever shown. The
  extension cannot bring the tunnel up itself; that depends on WireGuard
  on-demand rules.
- **Decision actions.** The extension fetches the choices and registers a
  per-notification `UNNotificationCategory` whose `UNNotificationAction`s carry
  the real labels and `.authenticationRequired` (Face ID or passcode before
  anything runs). It then sets the notification's `categoryIdentifier`. The
  action runs the app in the background, which sends `DecisionAnswer` over the
  WebSocket. W16 starts with a spike on device for the known race between
  registering a category and displaying the notification. The fallback is a
  Notification Content Extension that draws the buttons in the expanded view.
- **Grace delay.** The primary (Tokyo) is always on, polls Mother every 2 s
  (the 2 s interval in `src/bin/nostromd.rs`) and receives satellite frames over the uplink.
  A hold queue keyed on the item's start time plus 120 s, checked every
  second, dispatches between 2:00 and about 2:02. An item resolved during the
  delay is dropped and logged as *skipped: resolved during grace delay*.
- **PR size.** *(As designed on 2026-10-10; W13 built it: `PrQueueItem` now has
  `changed_lines`, filled from the cached pull-request body.)* `PrQueueItem` and
  `PrListItem` had no line counts. However,
  every bucket-1/2 candidate already gets a `GET /repos/{r}/pulls/{n}` on each
  poll (`get_pr_head_sha`, `src/data/perri_queue_native.rs`), and
  GitHub's response carries `additions` and `deletions`. Deserialising those
  two fields (`PrDetail`) costs no extra request. The targeted
  GraphQL probe (`src/data/perri_queue_targeted.rs`) can add the same
  two fields.
- **Allow-list.** Every phrase is a constant in one module. A grammar checker
  tokenises title and body on ` · ` and accepts only the PRD's productions
  (fixed phrases, `#<n>`, 8-hex refs, counts, durations, configured host
  names, and repository names for personal hosts). Tests drive marker strings
  through every kind, host class and reason, then check the entire JSON body
  sent to the relay, custom keys included.

### Sign-off needed

**S1. Withdrawal within 2 minutes depends on an Apple entitlement.**
> Withdrawal within 2 minutes without opening the app is met on any device
> running the W16 build with Apple's notification-filtering entitlement
> granted. Until that entitlement is granted (or if Apple declines): the badge
> is corrected within 2 minutes (badge-only push, reliable); removing the
> notification itself is best-effort via a background push (iOS rations these
> and does not deliver them to a force-quit app); and every stale notification
> is removed the moment the app opens and connects (the PRD's floor). If Apple
> declines the entitlement, the proposed fallback is to **replace** the stale
> notification in place (same APNs collapse id, passive interruption level, no
> sound) with `<Kind> · <host>` / `<ref> no longer needs you`. That adds one
> phrase to the vocabulary, *no longer needs you*.

**S2. Decisions are never coalesced into a Summary.**
> "Four or more notifications becoming due within 2 minutes produce exactly one
> Summary" applies to Mother and review items. Because both wait 2 minutes, an
> item's due time is known 2 minutes in advance, so the primary can count
> exactly. When the first item comes due, every other item due within the next
> 2 minutes is already known. Decision requests are always sent individually
> within 10 seconds and are not counted. They cannot be predicted, a Summary
> cannot carry their timeout or lock-screen choices, and the 10-second
> criterion would otherwise conflict with waiting to see whether three more
> arrive.

**S3. A review whose size is unknown omits the size phrase.**
> If GitHub has not returned the PR's line counts by the time the grace delay
> ends (both reads failed for the whole 2 minutes), the body is
> `PR #<n> · <k> waiting`, with the size phrase omitted rather than guessed.

**S4. A decision with more choices than iOS will show offers Open only.**
> iOS shows a limited number of notification actions. The legacy documented
> limit is four, and W16's spike measures it on the current iOS. A decision
> with more choices than can be shown offers only **Open**, never a partial
> set of buttons, because a partial set would silently bias the answer.

**S5. Repository names for reviews are also gated on the repository owner.**
> A review notification shows the repository name only if the host is
> personal **and** the repository's owner is not listed in the primary's
> `[push] work_owners` (default `["Carefeed"]`). The Perri queue searches only
> `org:Carefeed` on every host (`src/data/perri_queue_native.rs:989-990`), so
> a personal host running Perri would otherwise send Carefeed repository names
> through the relay. As a result, the PRD's example `Review · sendai · bishop`
> cannot occur until the queue covers personal orgs.

**S6. One new phrase for decisions about to time out.**
> When less than a minute remains, the body says `times out in under 1 min`
> instead of `times out in 0 min`.

### Clarifications (object only if the reading is wrong)

- **C1. "Starts waiting".** For a Mother job, this is Mother's own `paused_at`
  (falling back to when Nostromo first saw it awaiting). For a review, it is
  when Nostromo's queue first shows the PR in the *review requested* bucket:
  seconds after GitHub with the relay, or up to one poll interval (60 s
  default) without it.
- **C2. Which PRs count as "review requested".** Only the `requested` bucket
  (`review-requested:@me`). The queue's other buckets (`needs_review`, which is
  org-wide `review:required`, and `changes_req`) do not notify; they would
  break the handful-a-day budget. "N waiting" is the count of `requested` PRs
  on that host.
- **C3. "No operator client is presenting it".** A decision is pushed when,
  at the moment it is raised, no client that renders decisions is connected:
  no local Mac app on the originating host and no app connected to the
  primary. There is also a consequence for agents. Today `nostromo.ask_decision`
  fails immediately with `no_operator` when no client is connected
  (`src/mcp/tools/ask_decision.rs`, the `has_operator_for` check). *[Withdrawn at sign-off (S7, operator Q4): a phone is not an operator, so
  `has_operator_for` still counts only the verified Mac app and agents behave as
  they do today. The rest of this item is the pre-sign-off proposal.]* After W13, a paired device that can
  receive a decision push right now also counts as an operator for
  non-sensitive sessions (decision kind on, outside quiet hours). So the agent
  blocks until its timeout instead of failing at once. Without this there
  would be nothing to notify about.
- **C4. Quiet hours and withdrawals.** A withdrawal and a badge-only update
  make no sound and show nothing, so they still go out during quiet hours.
  "Nothing is pushed" is read as "nothing alerts".
- **C5. Opening the app removes stale notifications once the app reaches the
  primary.** With the VPN down the phone cannot know what was resolved, so
  nothing is removed until it connects. This matches the PRD's prose ("the
  moment the app opens and connects").
- **C6. Host names.** The name in a notification is the host's configured
  `host_name` (W10). Only names matching `^[a-z][a-z0-9-]{0,15}$` are sent;
  a host whose name does not match is labelled `host` in its notifications
  until renamed. W13's README tells the operator to set `host_name`
  explicitly, because the default comes from the OS hostname, which an MDM may
  have set to an asset tag or a person's name.
- **C7. Lock-screen labels on work hosts.** Per the PRD, decision buttons
  carry real labels on every host whose choices can be fetched. The per-host
  enrichment opt-in governs the notification *text* only. If Ada wants
  work-host button labels to follow the enrichment toggle too (Open only until
  opted in), that is a one-line change in W16.
- **C8. The relay holds no device registry.** The APNs token travels from the
  operator's machine with each push and is not stored. The relay keeps only
  the delivery record the privacy note describes, keyed by a random per-device
  push id, plus AWS Lambda's own platform log lines (request id and duration,
  no payload) with 7-day log retention. The privacy note is accurate as
  written.

### Turn 2 (Archie, 2026-10-18): reconciliation with main

S1–S6 above still await your sign-off. Two new deviations follow from code
merged since turn 1. Both narrow the PRD; neither can be planned around,
because each is a deliberate security rule, not a technical limit.

**S7. No lock-screen decision buttons; a phone is not an operator.**
> Main now enforces that only the verified Mac app, by a real human click,
> may answer a decision or a permission request (AP1/AP1b). A phone is not
> that app, and answering through the backplane would make the network a
> path to approve agent actions. So: a decision notification is still sent
> immediately and is still time-sensitive, but its only action is **Open**,
> which shows the decision read-only with "Answer it on your Mac". The
> "Lock-screen actions on decisions" section and its criteria are withdrawn.
> Clarification C3 is withdrawn too: a phone that can receive a push no
> longer makes an agent's question wait instead of failing at once; agents
> behave as they do today.
> Evidence: `src/ipc/peer.rs` refuses `DecisionAnswer` and `ApprovalAnswer`
> from every network peer; `src/ipc/server.rs` re-inspects the verified app
> at answer time; on the planned Linux server no app can ever be verified.

**S8. No enrichment for work hosts, PHI repositories or decisions.**
> Kobe holds Carefeed work and PHI repositories, so the plans make it a
> "work" host that sends only states, counts and short references to the
> server (bet B9). The server never holds a Kobe question or PR title, so the
> phone cannot fetch one. Items from the PHI repositories (`admin-portal`,
> `referral-monitor`) are reference-only from any host. Decisions are not
> enriched either (their prompt invites answering from the phone; see S7).
> So: enrichment is on by default for personal hosts, with a per-host off
> switch; work hosts always show contract text, and their setting reads
> "Details stay on kobe". This supersedes operator answer 2's work-host
> opt-in. If you want personal-host decision prompts shown read-only on the
> lock screen, it is a one-line change.

Also for information: a count-only "approval needed" notification kind is a
natural follow-up (the server already receives approval counts), but it is
not in this PRD and not planned.

### Turn 3 (Archie, 2026-11-23): status only

S1–S8 still await your sign-off; no new deviation. Two notes:

- **S4 is moot under S7.** With no lock-screen decision buttons there is no
  action limit to work around. Please sign S4 as withdrawn together with S7.
- **Apple's notification-filtering entitlement has not been requested yet.**
  S1's 2-minute withdrawal depends on it; until it is granted, the badge is
  corrected within 2 minutes and removing the notification is best effort.
  The operator step is in `docs/plans/backplane-sequencing.md`, open
  question 6. *[Superseded at sign-off, 2026-11-23: the entitlement was
  investigated and is **not** to be requested; see the decision log.]*

Nothing merged on main since turn 2 adds a push source: the new authored-PR
list, Perri's verdicts, merge results, the tracker board and the message queue
all stay on the Mac that owns them and never reach the server.


---

## Sign-off and decision log

**Signed off by Ada 2026-11-23.** S1–S8 are signed below (S4 withdrawn with
S7; S7a is new). The operator answered Q3–Q7 of Ada's sign-off memo (the
same Q1–Q8 numbering the pairing PRD's log uses) on
2026-11-23. He took the recommendation on every question and called v1 "a
conservative first step; things can open up later". All of it is written
into the sections above.

### Operator decisions

| Date | # | Decision (v1) | What it reverses or narrows | Later, when opened up |
|---|---|---|---|---|
| 2026-10-10 | OQ1 | Quiet hours 22:00–07:00, 07:00 digest; add a 17:30 evening summary. | Nothing. | — |
| 2026-10-10 | OQ2 | Carefeed content allowed on the phone's screen; work-host enrichment opt-in. | — | Reversed in part on 2026-11-23 (next row). |
| 2026-11-23 | Q3 | **Work hosts (Kobe) and PHI repositories are never enriched on the phone.** The setting reads "Details stay on kobe", with no toggle. | **Reverses the operator's 2026-10-10 answer 2** (work-host enrichment as a per-device opt-in) and the draft's opt-in criterion. | A possible end-to-end-encrypted on-demand fetch through Kobe's own connection, as its own PRD. |
| 2026-11-23 | Q4 | **The phone answers nothing in this sequence**: no decisions, approvals, Mother questions or PR actions. | Withdraws the "Lock-screen actions on decisions" bet (wanted in v1 by the draft) and narrows `docs/visions/iphone.md` and `docs/visions/ipad.md` (amended in the same change). | A device-trust PRD and security review. |
| 2026-11-23 | Q5 | **A Kobe notification says kind, host, short reference and a fixed reason.** The per-kind fields in the payload contract (a decision's agent name, choice count and time left, with no reference; a review's size phrase and waiting count; a Summary's counts and oldest age) are Ada's contract, covered by his blanket acceptance of Ada's recommendations. He did not review each field. | Nothing; confirms the contract. | — |
| 2026-11-23 | Q6 | **The relay runs in a new, dedicated personal AWS account, or a member account in the operator's personal AWS Organization.** Never a Carefeed account. | Narrows "the operator's own cloud account" to a dedicated one. | — |
| 2026-11-23 | Q7 | **Nothing from the message queue**, in notifications or in the app. | Nothing (today's behaviour). | A count in the app, "2 messages waiting". |
| 2026-11-23 | S8 amendment (Ada) | **Personal-host decisions show the first line of the prompt, read-only**, ending "· answer on your Mac". This is **Ada's sign-off choice**, made within the operator's 2026-11-23 acceptance of Ada's recommendations; it is not one of his explicit decisions. His explicit reversal is Q3 (Kobe, work and PHI detail). | Reverses Archie's turn-2 proposal (no decision enrichment). | — |
| 2026-11-23 | Ada default | **Repository names gated on owner for every kind**, not only reviews, and **an unknown owner counts as a work owner**: Ada's conservative default, which the operator may open up. | Tightens the draft's Mother row (host class only). | Open up if Mother runs on personally owned repositories and the operator wants their names. |
| 2026-11-23 | Ada default | **Enrichment gated on owner too**: items (including decisions) from employer-owned or unknown-owner repositories show only contract text, even from a personal host. Ada's conservative default, which the operator may open up. | Narrows personal-host enrichment (the draft gated on host class only). | Open up per owner if the operator wants it. |
| 2026-11-24 | Pairing PRD open question 4 | **Yes: Kobe's job states, short references and host name may leave Kobe** for the server, this relay, Apple and a personal phone (fixed-vocabulary metadata only, never Carefeed text; the employer's policy allows it). | Nothing; confirms the permissive v1 default. | If the policy ever changes, Kobe is not enrolled and sends no pushes. |

### Apple's notification-filtering entitlement: investigated 2026-11-23, not requested

The operator opened Apple's request form for the Notification Service
Extension filtering entitlement on 2026-11-23. It requires the App Store URL
and numeric Apple ID of a published app, and a choice between four use cases
only: end-to-end encrypted messaging, earthquake warnings, education or
learning platforms retracting urgent alerts, and healthcare professionals'
patient-care alerts being retracted. Location-sharing apps are named as
ineligible. Nostromo is a personal operations tool, is not on the App Store,
and truthfully fits none of the four. **The request was not made**, and must
not be made by choosing a category that does not apply. So S1's
replace-in-place is the v1 design, not a fallback. The entitlement stays a
"later, when opened up" enhancement only if Apple's categories ever fit.

### Ada's sign-offs

- **S1, withdrawal: accepted, with a change.** Replace in place (same
  notification slot, passive, no sound) with `<ref> no longer needs you` is
  the primary design from day one. Removal on app open or foreground is the
  floor. **No silent (background) removal in v1**, as Ada's memo signed:
  removal and replacement are not combined, because Apple does not order
  them and a replacement after a removal would put back a resolved item.
  Best-effort silent removal is a later, optional enhancement. A dismissed
  original still gets its replacement, once, as a passive entry. (Settled
  2026-11-23 after review. An earlier revision of this PR allowed silent
  removal after the replacement; that is withdrawn, along with its ordering
  criterion and the *silently removed* outcome, which could not be tested.)
  *no longer needs you* joins the vocabulary. Archie: if you
  have evidence that replacement is unreliable for a force-quit app, or that
  it lights the screen at the passive level, bring it back to Ada.
- **S2, decisions never coalesced: accepted;** decisions also don't count
  toward the threshold.
- **S3, unknown size omitted: accepted as written.**
- **S4, action limit: withdrawn** with S7.
- **S5, repository names also gated on owner: accepted,** plus: the
  work-owners list changes only on the operator's machines, and the phone
  shows it read-only. `Review · sendai · bishop` is illustrative only.
- **S6, "times out in under 1 min": accepted as written.**
- **S7, no lock-screen answers; a phone is not an operator: accepted**
  (operator Q4). C3 is withdrawn with it; agents behave as today.
- **S7a (new), when a decision is pushed:** at once if its Mac is locked,
  asleep or idle for 2 minutes; otherwise 30 seconds after it was raised if
  still unanswered (delivered by 40 s). Answered within 30 s means no push and
  a *skipped: resolved during grace delay* line. Archie decides whether
  "locked or idle" can be observed on both Macs; if not, the 30-second rule
  stands alone.
- **S8, no enrichment for work hosts and PHI repositories: accepted**
  (operator Q3). **Amended for decisions:** personal-host decisions show the
  prompt's first line read-only (Ada's choice, within the operator's
  acceptance of Ada's recommendations; not an explicit operator decision).
- **Clarifications:** C1, C2, C4, C5, C6 and C8 are accepted as read. C3 and
  C7 are withdrawn (no decision buttons exist). Plus a sign-off call not in
  S1–S8: progress-stalled, burn-ahead and gates-incomplete signals are
  count-only in v1.

### Code facts checked on `origin/main` (d191dd4d) for this sign-off

- A network peer cannot answer a decision or an approval
  (`src/ipc/peer.rs:1085-1086`), so the phone cannot be an operator.
- An agent's decision fails at once with `no_operator` unless the verified
  Mac app is connected (`src/mcp/tools/ask_decision.rs:89-90`). That is why
  S7a's trigger replaces "no operator client is presenting it".
- The Perri queue searches only `org:Carefeed`
  (`src/data/perri_queue_native.rs:1037-1039`; Archie's S5 note cites
  `:989-990`, which has since moved). That is why no review shows a
  repository name today.
- The message queue never reaches a network peer
  (`src/ipc/peer.rs:798-800`, `:1103-1105`).
