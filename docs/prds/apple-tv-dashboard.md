---
node_id: apple-tv-dashboard
title: "An Apple TV wall that shows, from across the room, whether anything needs the operator"
grain: goal
status: framing
parent_id: null
plan_docs: [".claude/plans/tv-index.md"]
created: 2026-12-03
updated: 2026-12-19
---
# PRD: An Apple TV wall that shows, from across the room, whether anything needs the operator

**Author:** Ada
**Status:** Decisions 1-11 settled 2026-12-19, all as recommended (marked below). Ready for Archie; plans in `.claude/plans/tv-index.md`.
**Source:** the operator, 2026-12-03: "I'm also curious about what we might do with an Apple TV app (I'd think it would be like the iOS version, and maybe I could use it like a RAG/Dashboard)." RAG means red/amber/green.
**Builds on:** `docs/prds/daemon-pairing-flow.md` (pairing, revocation), `docs/sidebar-badges.md` (the red/amber/blue vocabulary), `docs/device-activity.md` and `docs/prds/device-chat-and-perri-review.md` (Watch and Act tiers), PR #569 (`disclosable_text`), PR #601 (Mother status lines), `docs/mcp/panes.md` (who receives what an agent wrote).
**Surface:** a new tvOS app, read-only, plus a per-TV disclosure profile that the primary (Tokyo) enforces and the operator sets from the Mac. Siblings written in parallel: Apple Watch, Siri App Intents, CarPlay (see "Shared with the sibling PRDs").

> Three slices, shipped in order: (1) pairing and the summary wall; (2) detail and the privacy controls;
> (3) Top Shelf. Criteria marked **ambitious bet** are wanted as written; they are flagged, not softened.

---

## Problem

The operator's agents stop and wait for him many times a day, on three machines. To learn that one is blocked he has to be at a Mac or pick up his phone and open the app. When he is in the room but away from the desk (on the couch, eating, on a call at the standing desk) he either checks his phone compulsively or misses a blocked agent for an hour. Push (decision D6) tells him only about "waiting on you" items, one at a time; nothing gives him the whole picture at a glance.

A TV on the wall can answer one question from ten feet away without being touched: *is anything red?* But a TV is also the one screen in the house that guests, family and video-call backgrounds see. Nothing in Nostromo today is designed to be shown to people who are not the operator.

## Audience

The operator, at home, in the room with the Apple TV, not at a desk. He glances at the wall for a second or two, many times an hour, and picks up the remote a few times a day to see why something is red. The TV is often on with other people in the room or on camera behind him, and he forgets it is showing. He reads the Mac sidebar's colours all day, so the wall must speak the same language. Satellites: Sendai (personal) and Kobe (his work laptop, enrolled with personal egress, so its non-sensitive focuses already reach his phone).

## Today (read from `origin/main` at `3acc3135`, 2026-12-03)

- **Pairing** issues a six-digit, five-minute code from the primary (CLI `nostromo device pair` or the Tokyo app; Kobe cannot issue one). The device scans a QR or types the code, confirms, and stores a bearer token in its Keychain. Device kinds are `iPhone`, `iPad` and `Mac` (satellite). `nostromo device list --all` shows kind, tier, paired and last seen. Revocation moves a device to the Revoked group, and the app shows a "no longer paired" screen.
- **Tiers:** every device starts at Watch; Act is raised from the Mac (`DeviceSetTier`) and needs a signing key held in the Secure Enclave.
- **What a paired device receives.** It connects as a `Paired` peer over plain `ws://` on the LAN. It never receives Teri, Fred or work data (`ServerClass::Sensitive`; the `Withheld` notice names Fred, Teri, Work), PHI-scoped repos (filtered on the satellite before the uplink), work-derived Mother jobs, budget posture, Mother failure reasons, or the authored-PR list (`AuthoredPrs` is `LocalOnly`: **PRs and their checks reach no device today**). A focus's work-item `label` and `session_summary` are sent through `disclosable_text` (secret-redacted, one line, 80 and 240 characters) and Mother's `status_line` likewise. **It does receive** transcripts, pane content and activity of every non-sensitive focus.
- **Host filtering is a client choice.** The phone's All / Work / Personal / per-host picker (`HostScope`) filters what it has already received. Because Kobe's egress is personal, "Personal" includes Kobe.
- **Verbs.** A `Paired` peer may send the verbs any TCP peer may, which include `decision_answer`, `mother_action`, `perri_action` and session interrupt and control (`peer.rs`, "What is NOT gated"). A Watch-tier phone can therefore already change some state.
- **NostromoKit** declares iOS 17 and macOS 14 only. It holds pairing, Bonjour discovery, `HostScope`, focus rows and the Mother queue models. Pieces tvOS will not want or may not support: the Act key store (Secure Enclave, `LAContext`), the push and notification code, and the Hudson dependency (tvOS support unknown).
- **CI**: `ios-simulator-build` and the Swift test jobs run on `macos-26` runners, gated on Swift changes.

---

## The experience

### The wall

He opens Nostromo on the Apple TV and leaves it there. It is dark-only and fills the screen:

- **The summary band** across the top is one large pill and one sentence, readable from ten feet:
  - **Red** "2 need you now": at least one focus is blocked on him (a pending approval) or has a problem (crashed, stopped, errored, held message, turn ended without a reply). This is exactly the Mac's red bar (slot 1).
  - **Amber** "3 waiting on you": nothing is red, and something is waiting (the Mac's amber bar: tracker needs-you, Mother holds and awaiting jobs, a PR that needs him) or a decision is open.
  - **Green** "All clear": nothing red or amber, and the data is fresh.
  - **Grey** "Not connected since 9:42": the primary is unreachable or the data is stale. Never green.
  Beside the pill, small: the time of the last update ("Updated 9:47") and one chip per Mac that is offline ("Kobe offline since 8:10").
- **Per-host columns** below: Tokyo, Sendai, Kobe, each headed by its name, its own small red/amber/green dot and its connection state. Within a column, tiles in fixed section order: **Needs you now** (red), **Waiting on you** (amber), **Working** (blue, a session mid-turn), then **Idle** collapsed to one line ("7 idle"). A tile shows what that host's disclosure level allows (below): at most a name, a state word ("Blocked", "Problem", "Waiting", "Working"), and how long it has been in that state ("12 min").
- **The Mother band** along the bottom: counts of jobs running, awaiting (held at a gate or review) and failed, with a progress fraction on running jobs when one is known. Jobs follow the disclosure level of the host whose focus queued them.
- **No cost or spend** is shown (budget posture is already withheld from devices).
- **PR checks** are not in slice 1 (no PR data leaves the Mac today); see decision 6.
- Tiles do not reorder on a tick: a tile moves only when its section changes. Each column shows at most what fits at 10-foot type sizes; the rest becomes "+5 more".

### Staleness, honestly

The wall never shows a frozen green. Data arrives live over the same connection the phone uses; the wall shows the time of the last update at all times. With no update or heartbeat for 30 seconds, the "Updated" time turns amber-grey. After 2 minutes the summary turns grey ("Not connected since 9:42"), every tile is desaturated and stamped with its last-known time, and the app keeps retrying, recovering on its own with no remote press. A satellite the primary reports offline keeps its column, greyed, with "offline since" in its header; its last-known tiles never count toward red, amber or green. On launch, before the first update, the wall says "Connecting to Tokyo…" and shows no tiles: the TV keeps no copy of the content between launches.

### The remote

- Swiping moves the highlight between tiles, the Mother band and the summary. Select on a tile opens a **read-only detail** panel; Back closes it. Nothing else happens.
- **Detail** shows: the name, the host, the state in words ("Blocked: 1 approval waiting", "Problem: the session crashed"), when it entered that state, last activity time, the counts of waiting items, and (only at the Details level) the work-item label, the one-line session summary and, for a Mother job, its status line, all as the primary already redacts them.
- **Never in the detail:** the transcript, message text, the command an approval is for, a decision's question or options, staged or run command text, file paths. A TV is the wrong screen for reading a conversation, and the point of the detail is *why is it red*, which the state words answer. To read more he picks up the phone.
- **Play/Pause toggles privacy mode** (below). It is the only control on the wall besides navigation.
- No text entry anywhere after pairing. No chat, approvals, answers, Merge, Stop, retry, cancel or anything Act.

### Burn-in and the screensaver

While the app is in front the TV stays awake (the system screensaver does not start) so the wall can be ambient. To protect OLED panels, the whole layout drifts by a few pixels every few minutes, and after 30 minutes of nothing red or amber the wall dims to a minimal "All clear · 9:47" state that brightens on the next change. A setting turns keep-awake off, returning the system screensaver.

### Top Shelf (slice 3)

When Nostromo sits in the top row of the home screen, the Top Shelf shows the summary only: the coloured pill and counts ("2 need you · 3 waiting"), never a name, whatever the disclosure profile. If the counts are older than 5 minutes it shows "Open Nostromo to refresh" instead of stale numbers.

---

## Privacy on a shared screen

This is the centre of the feature. The phone's rule answers "may this leave the Mac?"; the TV adds "may anyone in the room see it?". So a TV has **its own disclosure profile, separate from the phone's and narrower than it.**

### Levels, per host

| Level | The TV shows for that host |
|---|---|
| **Hidden** | Nothing: no column, no contribution to the summary. |
| **Counts** | The column with section counts and states only ("1 blocked, 2 working"). No names, no tiles to select. Contributes to the summary. |
| **Names** | Tiles with each focus's display name ("Cody in Nostromo") and Mother job names. Detail without label, summary or status line. |
| **Details** | Names, plus the redacted label, session summary and Mother status line in the detail panel. |

**Defaults:** Tokyo and Sendai **Names**; Kobe **Counts** (a red on the work laptop still turns the wall red, with no work words on screen). A per-focus override can raise or lower one focus (raise a personal focus to Details; lower one to Counts). New hosts start at **Counts**.

### Never shown, whatever the profile

Everything a phone is already denied (Teri, Fred and work data, PHI-scoped repos, work-derived Mother jobs, budget, failure reasons), plus, for a TV only: transcripts, pane content, activity streams, message and queue text, approval and decision content, command text, file and project paths, PR titles and repo names from work orgs.

### Privacy mode

Play/Pause drops the whole wall to **Counts** at once, all hosts, with a small "Privacy mode" label; pressing again restores the profile. It takes effect within half a second and survives relaunch until turned off. It is a curtain for the moment a guest walks in, not the control: the TV can only ever lower what it shows.

### Where the rule lives

- **The primary filters before sending.** A TV is sent only what its profile allows; a Hidden host's focus names, tags or counts never cross the wire to it. A TV asking for less is a convenience, not a control: a modified TV app holding a valid token must still receive nothing beyond its profile.
- **The profile is set from the Mac** (the Devices list in the Tokyo app, and the CLI), never from the TV. The TV cannot raise its own levels.
- **Who can pair a TV.** Only someone who can get a pairing approved on the primary (the operator, at Tokyo's app or shell). A stranger on the LAN with an Apple TV and a copy of the app gets a code nobody approves, and it expires.

---

## Pairing and identity

- **A new device kind, "Apple TV".** `nostromo device list` shows it as such. The kind is what the primary keys the TV rules on: the narrower profile, the read-only verbs and the fixed tier.
- **The TV shows the code; the operator approves it on the primary** (decision 3). The TV finds Tokyo by Bonjour (or he picks it from a list), then shows a large six-digit code and "Approve this on your Nostromo server: `nostromo device approve 482 913`, or in Tokyo's Devices list". The Mac shows the requesting device's kind and name before he approves. Codes last five minutes; an expired code says so and offers a new one. No QR scanning and no text entry on the TV.
- **Tier is fixed at Watch.** The primary refuses any request to raise an Apple TV to Act, from any client, and the Mac does not offer it. This is a rule the primary enforces, pinned by a test, not a missing button.
- **Read-only verbs.** The primary refuses every state-changing request from a TV connection (answers, Mother or Perri actions, session interrupt, control, attach, message sends). It accepts only subscribing and reading what the profile allows, and unpairing itself.
- **Token storage.** The token lives in the tvOS Keychain, which survives the system purging an app's local storage. The TV keeps no content on disk. If the token is gone (app deleted, Keychain reset), the TV simply asks to pair again; the old entry stays until revoked or replaced.
- **Revocation** works as for the phone: from the Mac or CLI, effective on the next frame; the TV clears the wall and shows "This Apple TV is no longer paired".

## Network

LAN only, like the phone. Plain `ws://` with a bearer token: the same accepted risk as the phone until TLS lands, with less exposure because a TV receives less. The TV does not leave the house, so "off the LAN" means only "Tokyo unreachable", which is the grey state above.

## Reuse and effort, honestly

- **Reusable as is, probably:** the wire models, the focus row and Mother models, `HostScope`, the pairing models, Bonjour discovery and the Keychain credential store.
- **Needs work:** NostromoKit must declare tvOS; the Act code (Secure Enclave, `LAContext`), push and notification code must stay out of the TV build; Hudson's tvOS support is unknown. Every screen is new: tvOS focus navigation and 10-foot type are not the phone's views.
- **New on the primary:** the Apple TV kind, the per-TV profile and its filtering, the read-only verb gate, the reverse pairing approval. This is the larger half of the work, and it is shared with the Watch (below).
- **The Xcode project gains a third app target** (and a Top Shelf extension in slice 3). CI gains a tvOS simulator build on a `macos-26` runner, gated on Swift changes like the iOS build (decision 9).

## Distribution

It is for one Apple TV on his own developer account.
- **TestFlight (recommended):** a tvOS build on the app's App Store Connect record, internal testing (no App Review), installed from the TestFlight app on the TV, auto-updates, builds expire after 90 days. Needs an archive and upload per release, by hand or from Xcode Cloud (a manifest is already in the working copy).
- **Direct from Xcode:** pair the Apple TV with the Mac (on the TV: Settings ▸ Remotes and Devices ▸ Remote App and Devices), then build and run. The development profile lasts a year on a paid account; every update needs the Mac and the TV on the same network.

## Shared with the sibling PRDs

- **New device kinds** (Apple TV here, Apple Watch there), each listed, revocable and with its own tier ceiling. CarPlay and Siri run on the paired iPhone and add no kind.
- **One summary rule.** The red / amber / green / grey summary must mean the same thing on the TV, a watch complication, a Siri answer and a CarPlay screen at the same moment. It should be defined once.
- **Glanceable disclosure.** TV, Watch and CarPlay are all seen by others or at a glance; each needs a profile narrower than the phone's, enforced on the primary. The Hidden / Counts / Names / Details levels here are offered as that common vocabulary.
- **Pairing a device with no keyboard or camera** (TV, maybe Watch): the reverse flow here should serve both.

---

## Acceptance criteria: slice 1, pairing and the summary wall

1. A TV that is not paired shows the server list (Bonjour) and then a six-digit code; approving that code on the primary (CLI or Tokyo app) pairs it within 3 seconds, with no text typed on the TV.
2. An unapproved code expires after five minutes; the TV says so and offers a new one. A code cannot be approved from Kobe.
3. `nostromo device list` shows the TV with kind `Apple TV` and tier `watch`.
4. A request to raise an Apple TV to Act is refused by the primary from every client (test), and the Mac offers no such control.
5. From a TV connection, the primary refuses `decision_answer`, `mother_action`, `perri_action`, session interrupt, control, attach and send, and any device-admin request; each is refused and changes nothing (test per verb).
6. The summary is red when any shown focus has a pending approval or a problem; amber when none is red and something is waiting or a decision is open; green otherwise; and grey when stale. Each case pinned against the same inputs that drive the Mac's bars.
7. Defaults on first pairing: Tokyo and Sendai at Names, Kobe and any new host at Counts.
8. At Counts, the frames the TV receives for that host contain no focus name, tag, label, summary or job name (test on the primary's output, not the TV's display).
9. A TV never receives a transcript, pane content, activity, session queue, approval content, decision content, `AuthoredPrs` frame or any frame withheld from phones (test on the primary's output).
10. With no update for 30 seconds the "Updated" time changes colour; after 2 minutes the summary is grey with "Not connected since <time>" and no tile shows red, amber or green colour. It recovers without a remote press when the primary returns.
11. A satellite reported offline keeps its column, greyed, with "offline since <time>", and its tiles do not count toward the summary.
12. After a relaunch with Tokyo unreachable, the TV shows "Connecting to Tokyo…" and no last-known content.
13. Revoking the TV clears the wall within one frame of the revocation reaching it and shows the no-longer-paired screen.
14. All text on the wall is at least 29 pt; the summary sentence at least 76 pt; colours pass 3:1 against the dark background.
15. While the app is in front with keep-awake on, the system screensaver does not start and the layout shifts position at least every 5 minutes.

## Acceptance criteria: slice 2, detail and the privacy controls

16. Select on a tile at Names or Details opens a detail panel with name, host, state words, time in state and last activity; Back closes it. Tiles at Counts cannot be selected.
17. The detail panel shows label, session summary and Mother status line only at Details, and only as `disclosable_text` produced them on the primary.
18. No detail ever shows a transcript, message, approval command, decision question or command text (test on the primary's output for a TV at Details).
19. The Mac (Tokyo's Devices list) and the CLI set a TV's level per host and per focus; the change reaches the wall within 2 seconds; the TV itself has no control that raises a level.
20. Lowering a host to Hidden removes its column and its effect on the summary, and the primary stops sending its content to that TV (test).
21. Play/Pause drops every host to Counts within 0.5 seconds with a "Privacy mode" label, restores on the next press, and is still on after a relaunch.
22. A TV client modified to request more than its profile receives nothing beyond its profile (test with a raw connection holding the TV's token). **Ambitious bet:** the primary must be the only control, and this is the test that proves it.

## Acceptance criteria: slice 3, Top Shelf

23. With Nostromo in the top row, the Top Shelf shows the summary pill and counts, and no name, at every disclosure level.
24. Counts older than 5 minutes are replaced by "Open Nostromo to refresh". **Ambitious bet:** fresh counts on the home screen without the app open, because a stale Top Shelf is worse than none.
25. Privacy mode applies to the Top Shelf too (it already shows counts only; it must never show more).

## In scope

- The tvOS app, the wall, read-only detail, privacy mode, Top Shelf.
- The Apple TV device kind, the reverse pairing approval, the TV disclosure profile and its controls on the Mac and CLI, the read-only verb gate and the fixed tier on the primary.
- A tvOS build in CI.

## Out of scope

- Any action from the TV: chat, approvals, answers, Merge, Stop, retry, anything Act. Not later, not behind a setting.
- Transcripts and pane content on the TV.
- PR checks in slice 1 (decision 6).
- Notifications or sound on the TV (tvOS cannot show banners; a red wall is the notification).
- Off-LAN use and TLS (a later item for all devices).
- Multiple users or guest profiles on the Apple TV.
- Siri on the TV (the Siri PRD's).
- Tightening the phone's own verbs (noted under risks; not this PRD's change).

## Product risks

- **Forgotten disclosure.** He leaves the wall on during a call or a party. Mitigated by narrow defaults, Counts for work, privacy mode one button away. If it still bites, the next step is a wall that starts in privacy mode.
- **A red wall becomes wallpaper.** If red is often on for things he does not care about from the couch, he stops looking. Reusing the Mac's exact red keeps the meaning tight; the risk is greatest if decision 5 broadens red.
- **False calm.** A wall that looks green while Tokyo is down is worse than no wall. The grey state and the offline chips are acceptance criteria, not polish.
- **Burn-in and energy.** A permanently lit wall on an OLED TV. Drift and the dim all-clear state are mitigations; keep-awake can be turned off.
- **Divergence from siblings.** Four surfaces built in parallel could each invent a summary. One rule, defined once.
- **The phone's gap shows.** Specifying a read-only TV exposes that a Watch-tier phone can today send `decision_answer` and `mother_action`. That is worth a separate look.

## Decisions for the operator

**All eleven settled 2026-12-19 by the operator, each exactly as recommended.** The alternatives are kept for the record.

My recommendation first, then the main alternative.

1. **Kobe's default.** **SETTLED 2026-12-19: as recommended.** *Recommend:* Counts: a blocked agent on the work laptop turns the wall red, with no work words shown. *Alternative:* Hidden until you opt in (what I first suggested to you): no trace of work on the TV, and no red from Kobe either.
2. **Personal hosts' default.** **SETTLED 2026-12-19: as recommended.** *Recommend:* Names (display names like "Cody in Nostromo"; label and summary only at Details). *Alternative:* Counts everywhere by default, raising per host by hand.
3. **Pairing direction.** **SETTLED 2026-12-19: as recommended.** *Recommend:* the TV shows a code and you approve it on Tokyo (CLI or app). No typing on the TV, and it reuses on the Watch. *Alternative:* today's flow, typing Tokyo's six-digit code on the TV with the remote (no primary change to pairing, clumsier at the TV).
4. **Device kind.** **SETTLED 2026-12-19: as recommended.** *Recommend:* a new "Apple TV" kind that the primary keys the narrow profile, read-only verbs and fixed tier on. *Alternative:* an ordinary device with a "TV profile" flag, which a later change could unset by mistake.
5. **What is red.** **SETTLED 2026-12-19: as recommended.** *Recommend:* exactly the Mac's red bar (pending approval or session problem). A failed Mother job is amber, as it is on the Mac. *Alternative:* failed jobs (and failing PR checks, if shown) turn the wall red too, which diverges from the sidebar.
6. **PR checks.** **SETTLED 2026-12-19: as recommended.** *Recommend:* not in slices 1 to 3; a later slice could add counts only ("2 PRs failing checks"), never titles, because no PR data leaves the Mac today and opening that is its own decision. *Alternative:* a PR band in slice 2 with titles for personal-org repos only.
7. **Offline satellite and the summary.** **SETTLED 2026-12-19: as recommended.** *Recommend:* an offline satellite shows a grey chip and greyed column but does not stop the summary from being green (Kobe is off every night). The primary offline makes everything grey. *Alternative:* any offline host keeps the summary from green.
8. **Keep-awake default.** **SETTLED 2026-12-19: as recommended.** *Recommend:* on, with drift and dimming. A wall that sleeps is not a wall. *Alternative:* off, so the system screensaver runs and he wakes the wall with the remote.
9. **CI.** **SETTLED 2026-12-19: as recommended.** *Recommend:* a tvOS simulator build job gated on Swift changes, build only (NostromoKit's tests stay on macOS). *Alternative:* build tvOS only nightly or on release tags, to spare the slow Mac runners, accepting a later catch when the TV build breaks.
10. **Distribution.** **SETTLED 2026-12-19: as recommended.** *Recommend:* TestFlight internal testing (no cable, auto-updates, 90-day builds). *Alternative:* direct install from Xcode over the network (no App Store Connect record, but every update needs the Mac).
11. **Transcripts.** **SETTLED 2026-12-19: as recommended.** *Recommend:* never on the TV, at any level. *Alternative:* a per-focus Details+ level that shows the last agent message only.
