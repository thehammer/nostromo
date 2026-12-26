---
node_id: fred-delivery-focus
title: "Fred delivers: mail, Slack and calendar in one focus, live where possible, nothing sent without the operator"
grain: goal
status: done
parent_id: null
plan_docs: [".claude/plans/fred-delivery-index.md", ".claude/plans/fred-delivery-s1a-fixup.md", ".claude/plans/fred-delivery-s1b-fixup.md", ".claude/plans/fred-delivery-s1c-fixup.md", ".claude/plans/fred-delivery-s1d-fixup.md", ".claude/plans/fred-delivery-s1f-fixup.md"]
created: 2026-12-10
updated: 2026-12-10
---
# PRD: Fred delivers: mail, Slack and calendar in one focus, live where possible, nothing sent without the operator

**Author:** Ada
**Status:** Draft, 2026-12-10. Decisions open (see "Decisions for the operator"); decisions 1–4 block Archie.
**Source:** the operator, 2026-12-10, paraphrased: Fred should become the delivery agent for messages and calendar events, with mail and Slack as peers inside Fred and the calendar beside them. He wants his own Slack inside Nostromo (not only agent access through a connector), and push instead of polling where possible. The coordinator's first answer (a private Slack app with live events over an outbound connection; IMAP IDLE as a wake signal for mail; slower calendar polling) is treated as input and corrected below where it was wrong.
**Builds on, and does not repeat:** `docs/device-approvals.md` and `docs/prds/device-approvals.md` (who may answer, signed answers, first answer wins); `docs/operator-app-trust.md` (the daemon accepts an answer only from the installed, pinned Mac app acting on a person's gesture); `docs/prds/device-chat-and-perri-review.md` (the Act tier); `docs/device-sharing.md` (built-ins never read by a device); `docs/plans/backplane/W10-satellite-uplink.md` "Q2" (mail, calendar and todos stay on their host); `docs/push-enrichment.md` (Fred is a sensitive tag); `docs/google-setup.md` (Fred's Google accounts). The polling reliability fix in flight (#714: timeouts, supervised poll loops, Retry in the pane) is assumed landed.
**Surface:** the Fred focus in the Mac app; the Fred agent's tools; every other session that asks Fred to deliver something. No phone, iPad, watch or satellite surface in this PRD (see decision 3).

> In one paragraph: Fred opens on one list of what needs the operator,
> drawn from mail, Slack and the calendar, with each source also readable
> on its own. Every source says in the same words whether it is live,
> merely checked, stale, or signed out, and offers the same Retry. Slack
> arrives in three slices: read and clear (S1), reply and post with a
> confirm (S2), search, reactions and files (S3). Nothing an agent writes
> leaves Nostromo until he presses Send on the Mac. Mail and Slack land
> within seconds without a public endpoint, at a fraction of today's
> network cost. Slack content stays on the Mac that holds the Slack
> sign-in, as mail does today.

---

## Problem

Fred today is a mail pane and a calendar pane. They are windows, not a desk: the operator reads there and acts elsewhere. Slack, where most of his fast-moving work conversation happens, is not in Nostromo at all except through an agent connector, which means asking a model to read a channel for him and trusting its summary. So triage happens in three apps (Outlook, Slack, calendar), and Nostromo, which already knows what his sessions are doing, knows nothing about what his colleagues are asking him.

The second problem is how the panes stay fresh. Mail is fetched every 5 seconds and the calendar every 30 seconds, all day, whether anything changed or not: about 840 requests an hour from a laptop that is often on battery. When a fetch fails the pane goes stale; until #714 it could stay stale silently. Neither source knows the difference between "nothing new" and "I could not ask".

The third problem is trust. Agents can already draft mail through tools outside Nostromo, and the Fred agent can now message other sessions. There is no single place in Nostromo where an agent-written message waits for him, shows exactly what will go where and as whom, and goes nowhere until he says so.

## Audience

One operator, at a Mac, several times a day:

- **Between meetings, 2–10 minutes.** He opens Fred to clear what accumulated: a DM from a colleague, a mention in a channel, three new mails, an invite for tomorrow. He wants the urgent ones first regardless of where they came from, and wants each one gone (read, answered, or handed to an agent) in a keystroke or two.
- **Heads-down in a coding session.** He does not want to look at Slack. He wants Fred's sidebar badge to tell him truthfully whether anything needs him, and a session that finished work to be able to say "post this summary in the team channel" and have it wait for him in Fred.
- **On the laptop away from the desk** (train, couch, on battery, flaky Wi-Fi). Freshness matters less than not draining the battery, and he must be able to tell at a glance whether Fred is current.

He has Slack's and Outlook's own apps on his phone. Nostromo does not need to replace them there.

Secondary: Redd and the smoke scripts, which must exercise all of this against fake mail, fake calendar and fake Slack services, never the real ones.

## Today (read from `main` at `81f40b07`, 2026-12-10)

- **Fred's sources.** Microsoft 365 mail (a delta read every 5 s) and calendar (every 30 s), through the daemon, plus optional Google accounts (Gmail and Google Calendar, `docs/google-setup.md`). The daemon's Microsoft access is **read-only by design**: it holds `Mail.Read Calendars.Read offline_access`, and a test fails the build if the Graph client issues anything but GETs. Nostromo cannot mark mail read, archive, or send today.
- **The pane** shows "Inbox · N unread", unread first; a calendar list for today; a sign-in group (device code for Microsoft, a browser sign-in for Google); and a banner for stale or rate-limited data that keeps the last good rows visible.
- **The Fred agent** reads Fred's state through `fred.list_unread_emails`, `fred.list_calendar_events` and `fred.get_state`. Its own definition (in the operator's config, outside this repo) adds mail tools and, recently, cross-session messaging.
- **Where Fred's content goes.** Nowhere beyond its own host. Network peers are never sent Fred or Teri data (`src/ipc/peer.rs`); satellites never publish Fred state upstream, so it never reaches the primary either (W10, Q2); the phone's Fred tab says the content is not shared; Fred's tab is excluded from screen capture on the phone; push enrichment treats Fred as sensitive. Each Mac's Fred reads its own accounts.
- **Correction to the coordinator's brief:** built-in focus content is *not* shared to satellite Macs through the primary. Fred content is confined to the host whose daemon fetched it. This PRD keeps that rule as the starting point.
- **The confirm model that exists.** On a Mac, a decision or approval is accepted only from the installed, pinned Nostromo app acting on a person's gesture (`docs/operator-app-trust.md`); loosening actions use the person-press button. On a device with Act, an answer is signed with the device's key, bound to a digest of exactly what the device drew, with Face ID for anything that runs. This PRD reuses those two; it does not add a third.

## Platform facts this PRD relies on (checked 2026-12-10)

- **Slack history limits.** Slack's May 2025 change (history and replies down to 1 request a minute, 15 items) applies to commercially distributed apps outside the Marketplace. **Internal, customer-built apps are explicitly not affected** and keep 50+ requests a minute and up to 1,000 items (Slack changelog, 2025-05-29). A private app in his own workspace is internal. Confirmed.
- **Slack live events without a public URL.** Socket Mode delivers Events API events over a WebSocket the app opens outward, authorised by an app-level token (`connections:write`); it needs granular permissions. Confirmed. **To verify:** that events subscribed with *user* scopes (his DMs, his mentions) are delivered over Socket Mode the same way as bot events; secondary sources say yes, Slack's own reference was not found.
- **Slack read state.** A documented method sets a conversation's read cursor (`conversations.mark`). **To verify:** its scopes (believed to be the per-type `*:write` scopes, which also allow other channel changes such as archiving), and whether a documented method still returns per-conversation unread counts for a user token. The Slack client's own unread counts come from an undocumented interface that only works with browser session tokens: **not usable**, and this PRD forbids it.
- **Slack app installation.** **To verify, by the operator:** whether his workspace lets members install a custom app, or requires an admin's approval, and whether user-token scopes need approval separately.
- **Mail push, Microsoft.** Graph change notifications go to a webhook (needs a public URL), to Azure Event Hubs, or to Event Grid (read over an outbound connection; needs Azure resources). **Correction to the coordinator's brief:** subscriptions expire and must be renewed **whichever delivery is used**, Event Hubs included; only the public URL goes away. **To verify:** maximum lifetimes for mail and calendar subscriptions (believed about 3 days).
- **Mail push, IMAP IDLE.** Exchange Online accepts OAuth for IMAP with the scope `https://outlook.office.com/IMAP.AccessAsUser.All`, which belongs to a different resource than Graph, so it is a **second token and a second consent**, not the existing Graph token. IMAP must be enabled for his mailbox (tenants often disable it). **To verify:** whether user consent suffices in his tenant or an admin must consent; how long Exchange Online holds an idle IDLE before dropping it.
- **Mail push, Google.** Gmail can publish mailbox changes to a Google Cloud Pub/Sub topic, which can be read by pulling (outbound, no public URL); the watch must be renewed at least every 7 days (to verify). IMAP IDLE also works for Gmail.

---

## The experience

### One focus, three sources

Fred opens on **Needs you**: one list, newest-urgent first, each row marked with its source (a small mail, Slack or calendar glyph, plus the word for VoiceOver). Beside it, always visible, the **Today** strip: the calendar's next events, so time is never out of sight. Above the list, three source tabs, **Mail**, **Slack**, **Calendar**, each the full view of that source, in the shape he knows from the source's own app (inbox; channels and DMs; the day).

*Why a unified list first, with per-source views kept:* in a 5-minute gap he triages by urgency, not by app; a DM asking him something matters more than the eighth newsletter, whichever source holds it. But he also reads deliberately ("catch up on the team channel"), and a merged view is the wrong place for that. So the merged list answers "what needs me", and each source tab answers "what is in here".

**What counts as needing him.** Each source decides by a fixed rule, not a model's guess:

| Source | In "Needs you" | Not in "Needs you" (but in its tab) |
|---|---|---|
| Mail | Unread messages in the Inbox, per account (today's definition) | Read mail; other folders |
| Slack | DMs and group DMs with unread messages; messages that mention him by name or one of his user groups; new replies in threads he has posted in or follows | Channel activity without a mention, including `@here` / `@channel`; muted conversations; his own messages |
| Calendar | Invites awaiting his response; a meeting starting within 10 minutes (with its join link) | Accepted events further out; declined events |

A row leaves "Needs you" when the source says it is handled: mail read anywhere, the Slack conversation read up to that message anywhere (in Nostromo, the Slack app, his phone), the invite answered, the meeting started more than 10 minutes ago. Fred's sidebar badge is the number of rows in "Needs you".

### The same honesty for every source

Every source tab header, and a one-line summary above "Needs you", shows one of a closed set of states, in the same words for mail, Slack and calendar:

| State | Shown | Meaning |
|---|---|---|
| Live | "Live" | A push channel is connected and the last reconciliation succeeded |
| Checked | "Checked 2:41 pm" | No push channel (or none for this source); the last poll succeeded |
| Catching up | "Catching up…" | After wake, a network change or a reconnect, until the first successful read |
| Live updates off | "Live updates off · checking every minute" | The push channel dropped; Fred is polling instead |
| Stale | "Not updated since 2:30 pm · Retry" | Reads are failing; last good rows stay visible, dimmed |
| Rate limited | "Paused by <source> until 2:45 pm" | The service asked Fred to slow down |
| Signed out | "Sign in to <source>" | No usable credential; the sign-in group shows in that tab |

Rules: **absence of a read is never shown as emptiness** ("0 unread" and "Nothing needs you" appear only after a successful read within the freshness window); **Retry** is available in Stale and Live updates off, does one immediate read of that source, and is debounced so repeated clicks do not hammer the service; when one source fails the others keep working; when one account of a source fails (one of two mailboxes) the other's rows stay and the failing account is named. "Needs you" shows the worst state among sources in its summary ("Slack not updated since 2:30 pm"), so a quiet list is never mistaken for a clear one.

### Slack, slice S1: read and clear

The smallest useful Slack: he can see everything that needs him in Slack and clear it, without opening Slack.

**He can:**

- See the Slack tab: DMs and group DMs, then channels he is a member of with unread activity, then the rest of his channels; muted ones last and dimmed. Each row shows an unread count, and a mention count where there are mentions. Sections and order follow Slack's sidebar where Slack exposes them; otherwise this order.
- Open a conversation: messages in order, with sender names, times, mentions resolved to names, links clickable, emoji shown, edits marked "(edited)", deleted messages gone. Files appear as a line naming the file and its type, with no preview. Threads open in a side view.
- Open a thread from "Needs you" directly at the reply that put it there.
- **Mark read**: one keystroke or click per conversation or thread, up to the newest message shown. This changes the read state in Slack itself, so Slack on his phone agrees.
- **Open in Slack**: jump to the same conversation in the Slack app.
- Hand a conversation to an agent ("Ask Fred about this"), which seeds Fred's session with that conversation, confirmed as today's "Ask Fred" seeds are.

**He cannot (in S1):** post, reply, react, edit, delete, upload, search Slack's history, join or leave channels, see huddles, change his status, or use more than one workspace. Opening a conversation does **not** mark it read; only the explicit Mark read does (Slack's own client marks on view; Nostromo is a triage surface where he may peek without clearing).

### Slack, slice S2: reply and post, always confirmed

**He can:** reply in a thread, post in a conversation he is a member of, and start a DM with one person, from a composer in the Slack tab. And he can confirm or discard drafts that agents wrote (below). Every message posts **as him**.

**His own message:** he types, then presses **Send**. Send is the confirm: a person's click or keystroke in the Mac app, accepted only from the installed, pinned app (the existing operator-app rule). No second dialog for what he typed himself. Before it posts, the composer shows, in one line, where it is going ("Reply in thread · #channel-name") and, for a channel shared with another organisation, "External: people outside your workspace will see this".

**He cannot (in S2):** edit or delete a posted message (he does that in Slack), schedule a message, post to a channel he is not in, broadcast a thread reply to the channel, post to more than one conversation in one action, or send a message an agent wrote without seeing it.

### Slack, slice S3: search, reactions, files

**He can:** search Slack messages he can see (results open in the conversation); add or remove a reaction on a message (a reaction is a write, but a small, reversible, self-evident one: one click, no confirm screen, and never by an agent without a draft); see file previews for images and PDFs in a conversation; attach a file to his own message (shown in the confirm line by name and size). **He cannot:** manage files, upload a file an agent chose without a draft he confirms, or use canvases, lists, workflows or apps' interactive messages (shown as "Open in Slack").

### Drafts: who may send

The rule, one sentence: **anything an agent writes for another person is a draft until the operator presses Send on it in Fred on the Mac, and posts as him.**

- **Where drafts appear.** A "Drafts" group at the top of "Needs you" and in the target source's tab. Each draft shows, in full and never truncated: the destination (the Slack conversation and thread, or every mail recipient, To / Cc / Bcc, each address in full, with any address outside his organisation marked "External"), the subject for mail, the exact text, any attachment by name and size, who wrote it ("Drafted by Fred" or "Drafted by Fred for <session label>"), and when.
- **Confirming.** He can edit the draft's text and destination in place, then press **Send**. Send is a person-press button in the Mac app, accepted only from the installed, pinned app on a person's gesture, the same rule as a decision answer. It sends exactly what is on screen at that moment. If an agent changes a draft while he is looking at it, Send is disabled and the draft says "This draft changed: look again" until he has looked at the new version for a second.
- **Discarding.** Discard removes it; the requesting session is told "Discarded by you". A draft untouched for 7 days is discarded with the same notice, and never sent.
- **No other way out.** No agent tool, MCP call, CLI, socket client or cross-session message can send a mail or Slack message through Nostromo. No batch Send, no "send all drafts", no auto-send after a delay, no rule that pre-approves a destination.
- **Devices.** A device can never confirm a draft while Slack and mail content stay on the Mac (decision 3). If he later opens content to his phone, confirming from it uses the Act model as approvals do: the device signs a digest of exactly what it drew, with Face ID per Send. That is a later PRD, not this one.
- **Mail.** Mail drafts follow the same rule and land in S2. This PRD does not otherwise change how mail is sent: no new recipients rules, no signatures, no send-later.

**Posting as him versus as a bot (the rule):** every message Nostromo sends is sent as the operator, and only after his Send. Nostromo has no bot identity in these slices. A bot identity is only useful for posting things he did not confirm, which this PRD forbids, or for posting where his own account cannot, which nothing here needs. If an unattended, clearly-labelled bot post is ever wanted (for example a nightly status into one channel), it is a separate PRD with its own destination allow-list.

### How other sessions ask Fred to deliver

1. A session (Cody on a repository, Mother's job summary, Huey) asks Fred, by the existing cross-session message, to deliver something: "post this summary in the team channel", "reply to that mail thread saying the fix is merged".
2. Fred turns the request into a draft in Fred, labelled with the requesting session, or answers the requester that it cannot ("No such channel you are a member of", "Draft limit reached").
3. The operator sees the draft in "Needs you", edits if he likes, and presses Send or Discard.
4. The requesting session is told the outcome in fixed words: "Sent by you at 2:47 pm", "Discarded by you", "Expired unsent", "Failed: <reason>". It is never told the text he edited it to, nor any reply that comes back.

### Agent tools and limits

- **The Fred agent may read:** the "Needs you" list; each source's tab as Fred holds it (mail and calendar as today; Slack conversations he is a member of, their recent messages and threads); and older Slack history or search results (from S3) on request, within the limits below.
- **The Fred agent may write:** drafts only (S2): a Slack draft for exactly one conversation or thread; a mail draft. It may not mark read, react, join, leave or send. Marking read stays a person's action so an agent cannot hide something from him.
- **Other agents** get no Slack or mail tools. They ask Fred. Anything Fred tells another session from mail or Slack (a quote, a summary, a name) makes that session **kept on this Mac** for device sharing, with the existing "propagated text" reason, so Fred's content cannot leak to a device through a session it was pasted into.
- **Limits** (each refusal is a clear message to the agent and one line in Fred, "2 draft requests refused from <session> · limit", never silent):
  - At most **20 pending drafts** in total, and at most **5 new drafts per requesting session per hour**.
  - One draft targets **one** Slack conversation, or one mail with at most **25 recipients**.
  - Agent reads that go to Slack beyond what Fred already holds (older history, search): at most **30 per minute** across all agents, and never so many that Fred's own updates are slowed or rate-limited.
  - An agent cannot raise these limits; the operator can, in Fred's settings.

### Freshness and push (requirements; mechanism is the plan's)

| Source | While connected and healthy | Push channel down | Idle network cost (nothing changing) |
|---|---|---|---|
| Slack | New message visible within **5 s** of Slack showing it | "Live updates off · checking every minute"; changes visible within 60 s on power, 2 min on battery | Holding one outward connection; at most 12 reconciliation reads an hour |
| Mail (each Microsoft account) | New mail visible within **10 s** of arrival. **Ambitious bet:** today's 5 s polling is already this fresh; the bet is matching it at about 1/25th of the requests | As for Slack | At most **30 requests an hour** (today about 720) |
| Calendar | A change visible within **5 minutes** (decision 4: poll every 2 minutes) | Not applicable unless push is built | At most **30 requests an hour** (today about 120) |
| Google accounts | Unchanged from today unless the plan adds push; their state reads "Checked <time>" honestly | | |

And for all sources:

- **No public endpoint.** Nothing in this PRD may require an internet-facing URL, port forward or tunnel to his Macs. Outbound connections only.
- **Missed pushes are caught.** While Live, each source still reconciles at least every 5 minutes, so a dropped event costs at most 5 minutes, never a missing message.
- **Sleep, wake and network changes.** On wake or a network change every source shows "Catching up…" and is current within **30 s** of the network returning, before it says Live or Checked.
- **On battery** a laptop's Fred makes no more requests than when idle on power, and holds no more than one connection per push source.
- **A push channel that keeps failing** (five failed reconnects in a row) stops retrying aggressively: it backs off to one try every 5 minutes, and the source shows "Live updates off" with Retry.

**The options recorded for the plan** (the plan chooses; preconditions are the operator's to satisfy):

| Option | Gives | Preconditions |
|---|---|---|
| Slack Socket Mode | Live Slack events over an outward WebSocket | A private app in his workspace; an app-level token; his consent to user scopes; admin approval if his workspace requires it (to verify) |
| IMAP IDLE as a wake signal, content still read through Graph, plus the 5-minute reconciliation | Live mail wake-ups for Microsoft mail, no Azure resources | IMAP enabled for his mailbox; a second sign-in for the IMAP scope; possibly admin consent (to verify). Wake only: no mail content is read over IMAP |
| Graph change notifications to Azure Event Hubs or Event Grid, read outward | Live mail **and** calendar | Azure resources in a subscription he controls; subscription renewal every few days (to verify), same as webhooks |
| Graph webhook | Live mail and calendar | A public URL. **Excluded** by this PRD |
| Gmail watch to Pub/Sub, pulled | Live Gmail | A Google Cloud project; renewal at least weekly (to verify) |
| Keep polling | Today's behaviour | None; fails the idle-cost targets for mail |

Recommended in the brief, and agreed here as the starting point: Slack by Socket Mode; Microsoft mail by IMAP IDLE wake plus reconciliation; calendar polled every 2 minutes; Event Hubs as the later upgrade that would bring calendar to live.

### Privacy and where content may go

The conservative default for S1, recommended in decision 3: **Slack content is treated exactly like Fred's mail today.**

- **Confined to one Mac:** the Mac that holds the Slack sign-in. Not sent to the primary, to other satellites, to the phone, iPad or watch, not in any push, not in any replay or cache that leaves that Mac. The phone's Fred tab keeps saying the content is not shared.
- **Notifications:** Nostromo sends no push and no Mac notification for Slack or mail in these slices (he has Slack's and Outlook's own). If a count is ever pushed, it is a closed-vocabulary sentence ("Fred · 3 need you"), never a name, channel, subject or text.
- **Logs and diagnostics:** may record counts, source states, error kinds, durations and opaque ids. **Never** message text, subjects, sender or recipient names or addresses, channel or conversation names, file names, or search terms. This applies to the daemon log, the app log, crash reports, diagnostics bundles and Mother job logs.
- **Screen capture:** Fred's tabs are excluded from any capture that can leave the Mac (screenshots sent to a session on another host, pane snapshots to a device), as Fred is on the phone today.
- **Agents:** a session that receives mail or Slack content becomes kept on this Mac (above).

### Sign-in, tokens and revocation

- **Where credentials live.** The Slack credentials live in the Keychain of the one Mac that holds Slack, and nowhere else: not in the repository, `config.toml`, logs, environment of agent sessions, pane content, tool output, frames to any peer, or backups that leave the Mac. Fred on any other host shows Slack as "Slack is on <host>" with no content. Slack is not offered on a host without a Keychain (the Linux primary). Microsoft and Google credentials keep today's home; a second Microsoft credential for live mail, if the plan needs one, lives with the first and is labelled for its purpose.
- **Sign-in is in the pane.** "Sign in to Slack" in the Slack tab opens Slack's sign-in in the browser on that Mac and returns to Fred. Before he approves, Fred says in plain words what it will be able to do ("Read your channels and messages. Mark conversations read. Post as you, only when you press Send.") and, after, shows the workspace and "Signed in as you". A live-mail sign-in is offered in the Mail tab as "Turn on live mail updates", and declining it only means "Checked <time>", never a broken mailbox.
- **Revoked or expired.** Within 60 s of Slack refusing the credential (signed out elsewhere, app removed, password reset), the Slack tab shows "Slack sign-in ended · Sign in", Slack rows leave "Needs you", and Slack content held by Nostromo is cleared from the Mac (a revoke may be a security act). Slack drafts are kept as text, marked "Can't send until you sign in". The other sources are untouched.
- **Sign out** is one button in Fred's settings, with the same effect as revoke, and also revokes the credential at Slack.
- **Scopes grow with slices.** S1 asks for read scopes plus whatever Mark read needs; S2 adds posting; S3 adds search, reactions and files. Each slice asks him again in the pane; nothing is requested ahead of the slice that uses it.

---

## Slices, in recommended order

| Slice | What he gets | Depends on |
|---|---|---|
| **F0** One delivery surface | "Needs you" over mail and calendar; the shared state vocabulary; Retry everywhere; the badge counts "Needs you" | #714 |
| **S1** Slack: read and clear | Slack tab, conversations, threads, mentions and DMs in "Needs you", Mark read, Open in Slack | F0; the Slack app installed in his workspace |
| **P** Live mail, slower calendar | Mail within 10 s at about 30 requests an hour; calendar every 2 minutes; Live / Live updates off states | F0; IMAP enabled (his check). Can run beside S1 |
| **S2** Drafts and confirmed sends | His own replies and posts; agent drafts for Slack and mail; cross-session delivery; limits | S1 |
| **S3** Search, reactions, files | As above | S2 |

---

## Acceptance criteria

All criteria run against fake Microsoft, Google and Slack services that Redd controls (deliver a message, mark it read elsewhere, drop the live connection, revoke the credential, return a rate limit, count requests). None needs a real account.

### F0: one delivery surface

1. Fred opens on "Needs you", with the Today strip visible and Mail, Slack and Calendar tabs available.
2. An unread Inbox mail, an invite awaiting response, and a meeting starting within 10 minutes each appear in "Needs you" with their source marked; a read mail and an accepted event two hours away do not.
3. Marking a mail read in the fake service removes its row within that source's freshness target; answering the invite removes its row likewise.
4. Fred's sidebar badge equals the number of rows in "Needs you" at all times, within the freshness target.
5. Each source shows exactly one state from the closed set, in the same words for every source; a test drives each source through Checked, Catching up, Stale, Rate limited and Signed out and reads the header.
6. With reads failing, the last good rows stay visible and dimmed, and the header reads "Not updated since <time> · Retry". No "0 unread" or "Nothing needs you" is ever shown without a successful read within the freshness window, including at first launch.
7. Retry performs exactly one read of that source; ten clicks in two seconds perform at most two.
8. One source failing, or one account of a source failing, leaves the others' rows and states unchanged, and the failing account is named.
9. The "Needs you" summary names the worst source state when any source is not Live or Checked.

### S1: Slack, read and clear

10. A new DM, a message mentioning him, a message mentioning one of his user groups, and a new reply in a thread he posted in each appear in "Needs you" within 5 s of the fake delivering it while Live. An `@here` in a channel, a message in a muted channel, and his own message do not.
11. The Slack tab lists DMs and group DMs, then unread channels, then the rest, muted last, with unread and mention counts.
12. A conversation shows sender names, times, mentions as names, clickable links, "(edited)" on edited messages; a message deleted in the fake disappears within 5 s; a file shows as its name and type with no preview.
13. Opening a conversation does not change its read state in the fake. Mark read sets the fake's read cursor to the newest message shown, and the row leaves "Needs you".
14. Marking a conversation read in the fake (as if on his phone) removes it from "Needs you" and clears its unread count in Nostromo within 5 s while Live. **Ambitious bet:** Nostromo's unread and mention state agrees with Slack's own for every conversation, both directions, without the undocumented client interface.
15. "Open in Slack" opens the same conversation (or thread) in the Slack app.
16. No S1 surface offers posting, reacting, editing, deleting, uploading, searching history, joining or leaving.
17. No credential and no Slack content (text, names, channel names, file names) appears in the daemon log, app log, diagnostics bundle or any frame sent to a network peer, after a test session that exercises every S1 path. A test greps all of them.
18. A paired phone, a satellite's uplink and the primary receive no Slack frame and no Slack count from the Mac that holds Slack.

### P: live mail, slower calendar

19. While Live, a mail delivered by the fake appears within 10 s. **Ambitious bet.**
20. Over one idle hour with nothing changing, Fred makes at most 30 requests to the fake mail service per Microsoft account and at most 30 to the fake calendar service.
21. A calendar change in the fake appears within 5 minutes.
22. With the push channel dropped, the source shows "Live updates off · checking every minute" within 30 s, and a delivered mail appears within 60 s on power (2 minutes on battery). When the channel returns, the state returns to Live.
23. With the push channel connected but silently missing an event, the event still appears within 5 minutes.
24. After a simulated wake or network change, every source shows "Catching up…" and then Live or Checked within 30 s of the network returning.
25. After five failed reconnects in a row, the push channel tries at most once every 5 minutes until Retry or a network change.
26. Declining the live-mail sign-in leaves mail working with "Checked <time>".
27. No configuration of this slice opens a listening port reachable from outside the Mac or requires a public URL.

### S2: drafts and confirmed sends

28. A message he types and sends posts to the fake as him, in the conversation or thread shown in the composer's destination line. A channel shared with another organisation shows the External line before Send.
29. Send is accepted only from the installed, pinned Mac app on a person's gesture: a socket client, a script, a synthetic event, or an agent tool attempting the same send is refused and nothing reaches the fake.
30. An agent-created Slack draft and mail draft each appear in Drafts with destination, every recipient in full (External marked), subject, full text, attachments by name and size, and "Drafted by Fred (for <session>)". Nothing reaches the fake until he presses Send.
31. Send posts exactly the text and destination on screen; after he edits a draft, the fake receives the edited version.
32. An agent changing a draft while it is on screen disables Send and shows "This draft changed: look again" until the new version has been on screen for a second.
33. No agent tool, MCP call, CLI command or cross-session message can cause a send: a test tries each and the fake receives nothing.
34. No surface offers sending several drafts at once, scheduled or delayed send, or a pre-approved destination.
35. A cross-session request produces a draft labelled with the requesting session; the requester is told "Sent by you at <time>", "Discarded by you", "Expired unsent" or "Failed: <reason>", and never the edited text or any reply.
36. A draft untouched for 7 days is discarded, never sent, and the requester is told.
37. The 21st pending draft, the 6th draft in an hour from one session, a Slack draft naming two conversations, and a mail draft with 26 recipients are each refused with a reason the agent receives, and Fred shows the refusal count.
38. The Fred agent cannot mark read, react, join, leave or send; other agents have no Slack or mail tool at all.
39. A session that receives mail or Slack content from Fred is kept on this Mac for device sharing with the "propagated text" reason.

### S3: search, reactions, files

40. A search returns only messages he can see; a result opens its conversation at that message.
41. Adding and removing a reaction changes it in the fake; no agent can add a reaction.
42. Image and PDF files preview in the conversation; a file he attaches appears by name and size on the composer's destination line and reaches the fake only on Send.
43. Agent reads of history and search beyond Fred's own view are limited to 30 a minute; the 31st is refused with "rate limited, try in <n> s", and Fred's own Live state is unaffected.

### Sign-in and revocation (S1 onward)

44. Before approving Slack sign-in, Fred shows what it will be able to do, in plain words matching the slice's scopes; after, the workspace and "Signed in as you".
45. Each slice asks for only its own scopes; S1 cannot post even if a test calls the post path directly.
46. Within 60 s of the fake revoking the credential, the Slack tab shows "Slack sign-in ended · Sign in", Slack rows leave "Needs you", Slack content is gone from the Mac, drafts remain marked "Can't send until you sign in", and mail and calendar are unaffected.
47. Sign out has the same effect as revoke and revokes the credential at the fake.
48. Fred on a host that does not hold Slack shows "Slack is on <host>" and no content. Slack sign-in is not offered on a host without a Keychain.

## In scope

- The Fred focus on the Mac: "Needs you", source tabs, the state vocabulary, Retry, the badge.
- Slack for one workspace, as the operator, in slices S1–S3.
- Drafts and confirmed sends for Slack and mail; cross-session delivery through Fred.
- Freshness and network-cost targets for mail, Slack and calendar; live mail and slower calendar polling.
- Sign-in, credential storage, revocation and sign-out for Slack and for a live-mail credential.

## Out of scope

- **A full Slack client:** huddles and calls, canvases, lists, workflows and the workflow builder, interactive app messages, status and presence, channel creation, membership or settings, admin features, editing or deleting posted messages, scheduled messages, more than one workspace.
- **A bot identity** or any unconfirmed post (see the rule above).
- **A public endpoint**, port forward or tunnel for any source.
- **Slack or mail on the phone, iPad, watch, satellites or the primary** (decision 3 keeps it on one Mac).
- **Push notifications or Mac notifications** for Slack or mail.
- **Changes to mail beyond the confirm model:** no archive (its own PRD), no rules, signatures, send-later or new recipient policies.
- **Microsoft Teams chat**, even though it shares the Microsoft sign-in.
- **A model deciding what needs him.** "Needs you" is a fixed rule; ranking or summarising by a model is a later idea.
- **The Fred agent's tools outside Nostromo** (in his own config). This PRD cannot enforce them; see risks.

## Product risks

- **Impersonation by accident.** Every post is as him. A wrong-channel post from Nostromo is a post by him. Bounds: one destination per draft, the destination line on every composer and draft, External marked, Send only from a person's gesture, no batch.
- **Agent tools outside Nostromo.** If the Fred agent's own config still holds tools that send mail or post to Slack directly, the confirm model is decorative. Recommend he removes direct-send tools from Fred's definition once S2 ships (his config step, noted so it is not forgotten).
- **Work content in the wrong place.** Slack carries customer and resident details. The mitigations are the confinement default, the log rule, the "kept on this Mac" propagation and the capture exclusion. The pressure to see Slack on the phone will come; it should come as its own decision.
- **A second Slack that is worse than Slack.** If unread state disagrees with Slack's own (criterion 14), he will stop trusting Fred and go back. Watch for disagreement in the first week; it is the one thing S1 must get right.
- **Wider permissions than intended.** Mark read may need scopes that also allow archiving channels; IMAP is a protocol many tenants turn off for good reason. Each is surfaced in the pane in plain words, and each scope arrives with the slice that uses it.
- **Notification of nothing.** A Live indicator that lies (connected but not receiving) is worse than polling. The 5-minute reconciliation is the bound.
- **Draft fatigue.** If agents produce many drafts he will start pressing Send without reading. The per-session and total limits are the bound; watch the time between a draft opening and Send.

## Decisions for the operator

Recommendation, and one line why. Decisions 1–4 block Archie; 5–8 do not.

1. **(Blocks Archie) Slack identity: your user token only, no bot.** Every message posts as you after your Send; a bot only helps with unconfirmed posts, which this PRD forbids.
2. **(Blocks Archie) Slice order F0, S1, then P beside S1, then S2, S3.** F0 is small and gives the shared states everything else needs; reading Slack is useful alone; live mail is independent.
3. **(Blocks Archie) Slack and mail content stay on the one Mac that holds the sign-in, with no push and no device or satellite view, for these slices.** It is today's rule for mail, it keeps customer and resident details off the phone, and you have Slack's own app there.
4. **(Blocks Archie) Calendar polled every 2 minutes** (changes visible within 5 minutes), with an immediate read on opening Fred, Retry, and wake. Calendar changes are rarely urgent, and this cuts its requests by three quarters.
5. **IMAP IDLE is acceptable as a wake signal for Microsoft mail, and you will check whether IMAP is enabled for your mailbox** (and whether your tenant needs an admin to consent). If it is off and stays off, mail stays on polling and the 30-requests-an-hour target waits for Event Hubs.
6. **Slack lives on the Mac that already holds your Microsoft 365 sign-in.** One Mac holds all work sources, so one Mac is the place to look and the only place to protect.
7. **Mark read is in S1, as an explicit action only** (opening a conversation does not mark it). Without it unreads pile up and "Needs you" stops meaning anything; keeping it explicit lets you peek.
8. **You will check whether your workspace lets you install a private app yourself, or needs an admin's approval.** It decides whether S1 can start the day it is planned.
