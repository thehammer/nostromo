---
node_id: session-device-access-unlock-and-indicator
title: "Share a held-back session with his devices from the Mac, and show who can reach each session"
grain: goal
status: framing
parent_id: null
plan_docs: [".claude/plans/session-sharing-index.md"]
created: 2026-12-03
updated: 2026-12-03
---
# PRD: Share a held-back session with his devices from the Mac, and show who can reach each session

**Author:** Ada
**Status:** Draft for the operator. The shape is a recommendation, not his decision: see "Decisions for the operator". Not ready for Archie until he answers them.
**Source:** the operator, 2026-12-03: "I'd like to be able to "unlock" sessions via the mac app so they can be used by the phone, an override. And we should probably introduce some sort of icon, maybe in the area where the model and send buttons live, to indicate what can connect."
**Builds on:** `docs/prds/persistent-bidirectional-session-host.md` (routed attach, Act tier), `docs/prds/live-daemon-settings.md` (loosening needs more ceremony than tightening, D4), `docs/prds/run-a-command-and-click-to-run.md` (the person-only gate). Later surfaces that must not need a new vocabulary: `apple-tv-dashboard.md`, `apple-watch.md`, `siri-app-intents.md`, `carplay.md`.
**Surface:** the Mac app's composer (both Macs), each Mac's daemon, and the phone/iPad's wording for a focus it cannot open. Tokyo has no Mac app (see Out of scope).

> Recommended shape in one paragraph: a small **access chip** in the composer's
> chip row, left of the model chip, says who can reach this session right now
> ("Mac only", "Devices: read", "Devices: send"). Clicking it opens a popover
> with the plain reasons. When the only blocker is the **sensitive mark**, the
> popover offers **Share with My Devices**, a human click on the session's own
> Mac, with a one-step confirmation. Sharing lasts until he chooses **Keep on
> This Mac** again, survives a restart, is audited with closed facts, and is
> undone automatically if *new* remote-shell output enters the session. The
> daemon starts recording *why* a session is held back, so both the Mac and
> the phone can say so. The protected-repository rule and the machine-level
> switch are shown truthfully but not overridden from the chip.

---

## Problem

From his iPhone or iPad, some focuses cannot be opened: the phone says "This focus stays on Kobe." and nothing else. The one that prompted this is his own coordinator session on Kobe. He has decided, as the senior-most engineer and the owner of every device involved, that his repos hold no PHI and that full transcripts on his devices are approved. Today there is no way to act on that decision for one session, and no way to see, from the Mac, which sessions his devices can reach and why not.

The block is opaque on both ends. The Mac shows nothing about it. The phone shows the agent name (for example "claudia") with no label and a refusal with no reason. The daemon itself does not know the reason: it records *that* a focus is sensitive, never *why* or *when*.

## Audience

The operator, at one of his Macs (Kobe at work, Sendai at home), working in a long-lived coordinator session, who is about to step away (to a meeting, the couch, the train) and wants to keep steering that session from his iPhone or iPad. It happens a few times a week, usually a minute before he leaves, so the action has to be one click plus a confirmation, findable from the session he is in, with no config file and no restart. He also glances at the indicator while working to confirm what his devices can see.

## Today (read from `main` at `5582dae3`, 2026-12-03)

### The rule

- A routed attach from a paired device to a satellite's focus is allowed only when `share_transcripts && phi.tag_is_shareable(tag) && !tags.tag_is_sensitive(tag)` (`src/ipc/uplink.rs`, `Forwarder::attach_allowed`). The same check gates an Act send from the phone on a satellite (`focus_open`), together with the per-focus device switch (`device_gate`). An attach that becomes disallowed while open is ended within one second (`ATTACH_RECHECK` = 1 s) with `stays_on_host`.
- The refusal reason is a single code, `stays_on_host`, covering PHI repo, sensitive, unknown tag and `share_transcripts = false` alike (`AttachRefusal`, `src/ipc/protocol.rs`). The phone renders it as "This focus stays on <host>." (`HostedChatCopy.staysOnHost`). An unknown future reason decodes as `.unknown` and reads the same way.
- On a personal satellite, a sensitive focus is still published, but under a random opaque tag, with its display name replaced by the agent name and no label or summary (`redact_meta`, `src/ipc/peer.rs`). The primary routes an attach only to a tag the satellite published (`router.rs`), so a sensitive focus cannot be attached through the primary even by a satellite that forgot to check. A PHI-repo focus is not published at all.
- On Tokyo itself, a network peer is refused every session verb (attach, send, interrupt, answer, …) on a sensitive tag (`targets_sensitive_session`).

### The three blockers and where they live

1. **Machine-level:** `[uplink] share_transcripts` (default on). Kobe's config sets `egress = "personal"` and does not set it, so it is on.
2. **Protected repositories:** `DEFAULT_PHI_REPOS` = `admin-portal`, `referral-monitor` (`src/config.rs`), plus `phi_repos`, minus the explicit `phi_repos_exempt` (no wildcards; logged at start). Kobe sets no exemption. Per `live-daemon-settings.md` D4, widening it is a hand edit plus restart, never a Settings toggle.
3. **The sensitive mark:** `SensitiveTags` (`src/ipc/peer.rs`), persisted at `~/.nostromo/sensitive-tags.json` as `{tags: {tag → opaque id}, jobs: [...]}`. **Kobe today: 40 registered tags, 0 jobs.** They include 30 `claudia-*` focuses, `mother`, `perri`, `huey`, `huey-run` and `teri-picks`. The file holds no reason and no time.

And a fourth thing that is *not* a read blocker:

4. **The per-focus device switch** on each Mac: the focus tab's context menu item "Stop accepting messages from devices" (`TabBarView.makeDeviceSendItem`, `DeviceAdminModel.setFocusSend`, daemon `FocusDeviceSendSet` → `Relay::set_focus_gate`). It gates **sending** from a device, not reading. Switching it on needs a human gesture; off never does. It exists only on a satellite. **Known issue confirmed:** when the switch cannot be saved, `set_focus_gate` answers success (`Err(AcceptError::NotSaved)` is mapped to `Ok(closed)`), so the Mac's existing "not saved" copy (`DeviceAdminCopy.focusNotSaved`) can never appear, and the change silently reverts at the next restart.

Sending from a device also needs: the device at the Can act tier, accepted on that Mac in Nostromo ▸ Devices…, and the phone's own Face ID session ("Sending unlocked", with a Lock button, `SendingUnlockedBar.swift`). Kobe has 2 accepted devices and no focus switched off.

There is already a device line above the composer ("iPhone can send here", `DeviceAdminModel.deviceLine`, shown by `QueuedMessagesView`) and a matching presence badge on the sidebar row (`TabBarView.updateBadges`).

### Every path that sets the sensitive mark

Permanent registrations (`mark_tag`, persisted, never removed):

| # | Cause | Where |
|---|---|---|
| M1 | **Remote shell, output delivered:** a follow of an ECS terminal delivers output to the follower (`is_remote && has_output`) | `terminal/follow/manager.rs` (delivery) |
| M2 | **Remote shell, screen read:** `read_terminal_screen` on an ECS terminal | `follow/manager.rs` (screen read) |
| M3 | **Remote shell, staging:** the first `terminal_staging` call of a staging-only follower of a non-local terminal, accepted or refused | `terminal/agent_api.rs` |
| M4 | **Remote shell, selection:** the operator sends a selection from an ECS terminal into a focus | `follow/manager.rs` (selection) |
| M5 | **Propagation from a sensitive focus's terminal:** M1, M2 or M4 where the terminal belongs to a focus that is itself sensitive (local terminals included) | same three sites |
| M6 | **Work item send** (Teri "send to focus"): the target focus, any focus or session it spawns, and text written during it; the Mother job too | `ipc/server.rs`, `session_manager/mod.rs` (`in_work_send`) |
| M7 | **Seeded focus:** `nostromo.create_focus` with `initial_context`, or created *by* a sensitive session | `mcp/tools/create_focus.rs` |
| M8 | **Restricted session** (the picks session, `teri-picks`) | `session_manager/mod.rs` (spawn) |
| M9 | **Fred/Teri/Huey agent** focus registered (also sensitive by name or agent without registration) | `session_manager/mod.rs` (`mark_teri_fred_focuses`, spawn) |
| M10 | **Resumed from a sensitive conversation** into a new tag (conversation history marks are sticky) | `session_manager/conversation_history.rs` |
| M11 | **Registry lost history:** after a failed write, a missing registry with stored sessions, or an unwritable disk, *every* resumed session is registered (`note_resumed`) | `ipc/peer.rs`, `session_manager/mod.rs` |

Not persisted: **held** while a remote shell is being followed, released when the follow ends unless M1–M4 fired (`hold_sensitive`); **unreadable registry** makes every tag sensitive in memory, fail-closed. Built-in: the tags `fred`, `teri`, `huey`, `huey-run` and any Fred/Teri/Huey agent are sensitive by name.

### What redaction does and does not cover

Followed-terminal output and every phone transcript frame go through the same secret redactor (`terminal/redact.rs`, applied again by `chat_safe`): credentials, tokens, keys, SSN-shaped numbers and labelled dates of birth. By its own documentation it does **not** cover names, MRNs or addresses. So redaction does not make production terminal output PHI-safe. A phone attach snapshot carries at most the newest 20 turns (`CHAT_MAX_TURNS`), each capped, then live deltas.

### Where the composer's chips live

`macOS/Nostromo/UI/Views/ReplInputBar.swift`. Left to right: text, session-rules slot (`Approvals/SessionRulesChip.swift`), background slot (`Background/BackgroundChip.swift`), transcript-mode chip (`Model/TranscriptModeChip.swift`), model chip (`Model/ModelChip.swift`), Stop, Send. Each chip has a fixed-width slot so a change never rewraps the text, and a documented order of giving way when the bar is narrow. The human-gesture gate is `macOS/Nostromo/Security/HumanGesture.swift` (`HumanGesture.permit`, which refuses app-control synthetic input, cross-process AX presses without VoiceOver, stale and future events).

## The experience

**Seeing it.** Every session pane on a Mac shows an access chip in the composer row, immediately left of the model chip. It says who can reach this session from outside this Mac right now:

| State | Chip (glyph, text) | Meaning |
|---|---|---|
| Kept here | `lock.laptopcomputer`, "Mac only" | No device can open it (any blocker below). |
| Devices can read | `ipad.and.iphone`, "Devices: read" | His devices can open and read it; none can send to it right now. |
| Devices can send | `ipad.and.iphone` (accent tint), "Devices: send" | At least one device accepted on this Mac can open and send to it. |

No chip appears when the daemon does not report access (older daemon, not yet connected) or for a session with no device story at all (a hidden or restricted session). The chip is never red: being kept on the Mac is a state, not an error.

**Asking why.** Clicking the chip (or Space/Return when it has keyboard focus) opens a popover:

- A headline: "Kept on this Mac", "Your devices can read this session", or "Your devices can read and send here".
- One line per blocker, in plain words, with when it happened where known:
  - "Followed a remote shell (production), today 9:14." (M1–M4)
  - "Got text from a session that is kept on this Mac, yesterday 16:02." (M5)
  - "Started from a Teri work item." (M6) / "Started with context from another session." (M7) / "Resumed from a conversation that was kept on this Mac." (M10)
  - "Marked while Nostromo was recovering lost records." (M11)
  - "Marked before Nostromo recorded reasons." (any registration from before this change)
  - "admin-portal is a protected repository on this Mac." with the one-line how-to: "To share it, add it to phi_repos_exempt in this Mac's config and restart." (no button)
  - "This Mac doesn't share transcripts (share_transcripts is off)." (no button)
  - "Mail, calendar and todos stay on this Mac in this version." (Fred, Teri, Huey, picks: no button)
  - "Nostromo can't read its list of sensitive sessions, so everything is kept on this Mac." (unreadable registry: no button)
- For the send state, one line each: "Devices can't send here: messages from devices are switched off for this focus." / "No device is accepted on this Mac (Nostromo ▸ Devices…)."
- Who is here now, from the existing presence: "iPhone is open here."
- "Devices can't reach this Mac right now: not connected to Tokyo." when the uplink is down, whatever the state.
- If shared: "Shared with your devices by you, today 10:42."
- The action, when there is one: **Share with My Devices…** or **Keep on This Mac**.

**Sharing.** Share with My Devices… is offered only when every remaining blocker is an overridable sensitive mark. It opens a one-step confirmation in the popover:

> Share this session with your devices?
> Your iPhone and iPad will be able to open it, including its recent history (up to the last 20 turns).
> [If a remote-shell reason applies:] **It contains output from a production shell.** Secrets, SSNs and dates of birth are masked; names and record numbers are not.
> [Cancel] [Share]

After Share, the chip turns to "Devices: read" or "Devices: send" within 2 seconds, and his phone can open the focus (now under its real name and label) within 5 seconds of the Mac's click while the Mac is connected to Tokyo.

**Keeping it here again.** Keep on This Mac takes effect at once with no confirmation (tightening never asks). A phone that has it open sees "This focus stays on Kobe." within 2 seconds, as today.

**When something new happens.** If, after sharing, new remote-shell output enters the session (M1–M4 again), it goes back to Mac only automatically, the popover gives the new reason and time, and the phone loses it within 2 seconds. Sharing again is the same one click and confirmation (see Decision 3 for the alternative).

**On the phone.** A focus kept on its Mac still opens to the refusal, now with a reason and a way out when the host provides them: "Kept on Kobe: it followed a remote shell. You can share it from this session on Kobe." For a reason that cannot be shared from the chip: "Kept on Kobe: Kobe doesn't share transcripts." (Protected-repo focuses never appear on the phone at all, as today.) The phone never offers to share or change anything. The list row is unchanged (agent name, no label) until the focus is shared.

## Acceptance criteria

### The chip and popover (Mac)

1. Every session pane bound to a session whose daemon reports access shows the access chip immediately left of the model chip, in exactly one of the three states in the table, with the given text. Its slot has a fixed width once bound, so a state change never changes the composer's width or rewraps typed text.
2. **Truthful state.** The chip shows "Mac only" whenever a device attach to this session would be refused right now, for any reason (sensitive mark, protected repository, `share_transcripts = false`, unknown tag, unreadable registry); "Devices: send" only when an attach would be served **and** at least one Can-act device is accepted on this Mac **and** this focus's device switch is open; otherwise "Devices: read". A test that sets each blocker alone gets "Mac only" and that blocker's line in the popover, and no other blocker's line.
3. The state follows changes within 2 seconds without reopening the pane: a new mark, a share, a re-keep, the per-focus switch, a device accepted or withdrawn on this Mac.
4. The popover lists every blocker that applies, each with its plain line and, where recorded, the local time; when several apply it lists all of them, not only the first.
5. **Narrow bar.** When the bar is too narrow, the chip drops its text and keeps the glyph before the model chip gives way, and gives way entirely only after the transcript-mode chip has. The composer never gets narrower than today's minimum.
6. **Both appearances.** In Light and Dark, the chip's glyph and text meet a 4.5:1 contrast with the bar, the "Mac only" state uses a neutral (secondary) colour, and "Devices: send" uses the accent tint.
7. **VoiceOver.** The chip is a button labelled "Device access", with value "Kept on this Mac", "Your devices can read" or "Your devices can read and send", and a hint "Shows why and lets you change it" (or "Shows why" with no action). The popover's lines and buttons are each reachable and read in order. Pressing the chip with VoiceOver on opens the popover; Share then still needs its confirmation.
8. The existing device line above the composer and the sidebar presence badge keep working as today.

### Sharing and keeping (who, where)

9. **Human on the host's own Mac only.** Share takes effect only for a click (or key press) that `HumanGesture.permit` accepts in the session's own Mac app, from the verified operator app connection, followed by the confirmation's Share button (also gated). It is refused, with nothing changed, for app-control synthetic input, an AX press from another process, an MCP tool call from any agent, a plain local client, a paired device, the primary, and another satellite. Each refusal is a closed code and is audited.
10. **No agent path.** No MCP tool shares or keeps a session, and no agent-facing text describes how to. An agent that asks the Mac app to share (through app control or by text) changes nothing.
11. **Tightening is free.** Keep on This Mac needs no confirmation and no gesture check beyond being from the operator app, and is also what any failure falls back to.
12. **Only the sensitive mark is overridden.** Share is offered only when every blocker is one of M1–M7, M10, M11 or a pre-reason registration. It is never offered for a protected repository, `share_transcripts = false`, a Fred/Teri/Huey or picks session, or an unreadable registry; the daemon refuses a share request for those even if one arrives.
13. **What sharing opens.** After Share, a paired device can attach to and read the session exactly as it can a never-marked focus on the same host (same 20-turn snapshot, same trimming and redaction), and the focus is published under its real tag, name and label. Sending from a device follows the existing gates unchanged (Can act tier, accepted on this Mac, per-focus switch open, the phone's Face ID session).
14. **Latency.** With the Mac connected to Tokyo, the chip changes within 2 s of Share, and the phone can open the focus within 5 s. After Keep on This Mac, an open device attach ends with `stays_on_host` within 2 s and the focus is published opaquely again.
15. **Lasting.** A share survives a daemon restart, an app restart and a session respawn or resume under the same tag. It applies to that focus tag only: a past conversation resumed into a *new* tag starts kept on the Mac if that conversation was (M10), with that reason.
16. **Re-keep on new remote-shell output.** After a share, any new M1–M4 event on that tag returns it to Mac only before the output is written to the transcript, with the new reason recorded; no device frame after that point carries the new output. Other new marks (M5–M7) also return it to Mac only.
17. **Fail closed.** If the record of shares cannot be read at start, no session is shared and the popover says so. If a share cannot be saved, the session is not shared (or, if the daemon keeps it in memory, the popover says "Shared until Nostromo restarts: couldn't save"). A failed save is never answered as success.
18. **The per-focus switch tells the truth.** A per-focus device switch change that cannot be saved is reported to the Mac app, which shows the existing "not saved" line; the chip reflects what is in effect now.

### Reasons

19. From this change on, every registration records a reason code (one per M-row, remote shell with its environment name from this Mac's remote-shell targets) and a time. Registrations from before carry "no reason recorded" and are treated exactly as before.
20. Reasons and times are closed facts: no transcript text, terminal output, command, label or title is stored with them or shown in the popover, logs or audit.
21. Every share, keep, automatic re-keep and refused share is audited on the host with time, focus tag, action, the reason codes overridden or newly applied, and the gesture kind. Nothing else.

### Phone and relay

22. A refusal for a focus kept on its host carries the reason class (sensitive with its closed reason, or host not sharing) where the host can give it. (A protected-repo focus is not published to devices at all, so the phone does not list it and needs no wording for it.) The phone shows the reason sentence and, only for an overridable reason, "You can share it from this session on <host>." With no reason (older host), it shows "This focus stays on <host>." as today.
23. **Host decides, primary relays.** The share decision is made only by the session's host daemon. With a primary whose list of published tags is stale (it still lists a now-kept focus under its real tag, or the satellite is disconnected), no device receives any transcript, label or summary frame of a kept session. A test drives a stale primary list and expects only `stays_on_host` or host-unavailable.
24. A shared session never reaches a device whose trust would not see an ordinary focus (unauthenticated TCP peer, a `work` egress host's metadata path).

### Older combinations

25. **New daemon, older Mac app:** no chip, no share action; every session behaves as today, except that sessions shared earlier stay shared (the older app still offers the per-focus send switch).
26. **Newer Mac app, older daemon:** no chip and no share action; nothing errors.
27. **Older phone:** refusals read "This focus stays on <host>." and shared sessions open as ordinary focuses.
28. **Older primary with a newer satellite:** sharing and keeping work (the decision is the satellite's); the phone may get the plain refusal without a reason. The older primary never drops a shared focus's frames because of new fields, and never relays a kept one.

## In scope

- The access chip and popover in `ReplInputBar` on both Macs; Share with My Devices / Keep on This Mac for the sensitive mark only.
- Recording reason and time for every new mark; showing them on the Mac and, as a closed reason class, on the phone's refusal.
- Automatic re-keep on new marks after a share.
- Fixing the per-focus switch's hidden failed save (it feeds the chip).
- Audit of every change.

## Out of scope

- **Overriding the protected-repository rule from the app.** The popover explains it and names `phi_repos_exempt`; changing it stays a hand edit plus restart (live-daemon-settings D4). See Decision 1.
- **Turning `share_transcripts` on or off from the app.**
- **Fred, Teri, Huey and the picks session.** "Mail, calendar and todos stay on your Mac in this version" stands.
- **Sessions hosted on Tokyo.** Tokyo has no Mac app, and a Mac app talks only to its own daemon. Tokyo-hosted sensitive sessions stay as they are (see Decision 2).
- **Sharing from the phone**, or asking the Mac to share from the phone.
- **Clearing the mark** (deleting the registration). Sharing overrides it and keeps the record.
- **"Only from now on" transcripts** (hiding turns from before the share). See Decision 4.
- **Per-device sharing** (iPhone yes, iPad no), Mother jobs' sensitivity, and the TV/Watch/CarPlay/Siri behaviour itself.
- A new sidebar or iOS list glyph (see Decision 6).

## How this extends to later surfaces

The chip never names a device kind: its states are about capability (none, read, send), which every later surface maps onto. The popover lists one line per device the host knows of, in that surface's own words, so the TV ("Living-room TV · names only"), Watch, CarPlay and Siri each add a line, not a state. **Sharing is a ceiling:** a session kept on the Mac shows no more on any later surface than it does today, and those surfaces' own disclosure settings can only show less.

## Product risks

- **Production output on a phone.** The real exposure is a coordinator that followed a production shell: names and record numbers can be in its recent turns, and redaction does not mask them. The confirmation says so in those words, and new production output re-keeps the session. He may still click through out of habit.
- **Re-keep churn.** A coordinator that follows production shells all day would fall back to Mac only often. If that is his pattern, Decision 3's alternative is the fix, not a weaker confirmation.
- **Trust in the chip.** If the chip ever says "Devices: read" and the phone is refused (or the reverse), he stops believing it. Criterion 2 and the stale-primary test exist for that.
- **Vocabulary clash.** The phone already says "Sending unlocked" and "Lock" for its Face ID session. Calling this "unlock" would make "Lock" on the phone ambiguous, so the Mac words are Share / Keep on This Mac.
- **Reason honesty.** Kobe's 40 existing marks will mostly read "Marked before Nostromo recorded reasons". Some may come from M11 (record recovery marks every resumed session), which would also explain `mother` and `perri`. The popover cannot tell him which; it must not guess.

## Decisions for the operator

1. **What sharing can override.** *Recommend:* the sensitive mark only (M1–M7, M10, M11, pre-reason marks); protected repositories stay governed by `phi_repos_exempt`, which on Kobe you can set once (`[uplink]` and `[push]`) and restart, given your position that no repo holds PHI. *Alternative:* the chip can also share a protected-repo session, per session, behind a second, stronger confirmation naming the repo; no standing per-repo choice in the app.
2. **Tokyo-hosted sessions.** *Recommend:* out of scope; nothing changes for sessions on Tokyo, and the phone's refusal gives the reason. *Alternative:* a `nostromo session share <tag>` command on Tokyo that works only from an interactive terminal on Tokyo itself (no agent, no SSH-less path), with the same audit.
3. **New remote-shell output after a share.** *Recommend:* it goes back to Mac only automatically, with the new reason, before the output is written; one click shares it again. *Alternative:* once shared, it stays shared until you keep it; new marks are recorded and shown in the popover ("Followed a remote shell again, 11:20") but do not re-keep it.
4. **What the phone sees after sharing.** *Recommend:* the normal view, including recent history (up to 20 turns) captured before the share, with the confirmation stating that production output may be in it. *Alternative:* only turns from the moment of sharing onward; the phone shows "Earlier messages stay on Kobe." above them (that copy already exists).
5. **Read and send.** *Recommend:* one Share action that opens reading; sending stays governed by the existing per-focus "accept messages from devices" switch and device acceptance, and the chip shows which applies. *Alternative:* two actions in the popover, "Share to read" and "Share to read and send", where the second also opens the per-focus switch.
6. **Showing it outside the composer.** *Recommend:* composer chip only for now; the sidebar keeps its presence badge, and the phone list is unchanged until a focus is shared. *Alternative:* a small `lock.laptopcomputer` glyph on Mac sidebar rows kept on the Mac, so you can see at a glance which sessions your phone can reach.
7. **Where the reason shows on the phone.** *Recommend:* the refusal names the closed reason ("it followed a remote shell") and says it can be shared from the Mac. *Alternative:* the phone shows only "Kept on Kobe. You can share it from the Mac." with no reason, so an opaque row discloses nothing more about what the session did.

---

## Addendum, 2026-12-05: share by default

**Direction from the operator (via the coordinator), 2026-12-05:** his top wish is "being able to access all foci/sessions from my phone, which may mean an allow mechanism in the foci on the mac or something". He approved making sharing the **default** rather than a click per session. His position is unchanged: all his devices are approved, start with everything open everywhere, keep a way to opt out. This addendum changes the body where it says so. Everything else in the body stands.

Re-checked against `origin/main` `8e97aa1b`: the only changes since `5582dae3` in the files involved (`peer.rs`, `router.rs`) add new message types (stand-up, mark handled, described-interface report). None of them changes the marking paths, the attach rule or the device gates.

### A1. The setting

- **What it is.** Each host gets one setting: **Share sessions with my devices**. On a Mac it is a config key and also a switch in the Mac app's Settings. With it ON, a session hosted on this Mac is shared with his paired devices **even when it carries a sensitive mark**, as long as that mark is one of the classes the setting opens (A2). Archie names the key.
- **Marks are still recorded.** The mark, its reason code and its time are still recorded, audited and shown. The chip says "Devices: read" or "Devices: send", and its popover adds "Shared by default. Marked: followed a remote shell, today 9:14."
- **The chip becomes the opt-out.** Its action is **Keep on This Mac**, per session, kept across restarts. On a session he has kept, the action reads **Share with My Devices** again. When a session is held for a reason the setting does not open, the chip still shows "Mac only" with the reason, as in the body.
- **Gestures.** Turning the setting ON in Settings takes a click that passes `HumanGesture.permit`, plus a confirmation that lists what it opens. Turning it OFF never asks. No agent, device, peer daemon or app-control input can change it. *This is an exception to `live-daemon-settings.md` D4* ("loosening is never offered in Settings"). See decision B.
- **Hosts where it does nothing.** On a Mac with `egress = "work"`, the switch is shown disabled: "This Mac sends only metadata to Tokyo, so devices can't open its sessions." No routed read is answered there in any case.
- **Shipped default: OFF**, on a fresh install and after an upgrade. A sensitive mark exists to protect mail, Jira text and production output, and a default that silently opens it is wrong for anyone but him. **For him: one time per Mac,** Settings ▸ Devices ▸ "Share sessions with my devices" ▸ confirm. It takes effect within 2 seconds, with no restart. Editing the config key and restarting has the same effect.

**Production output (replaces decision 3 for the default case).** Remote shells go to production AWS. By his own statement, that is the only place PHI lives. Redaction removes secrets, SSNs and dates of birth from terminal output, but not names or MRNs. So "everything open" has one honest exception, and he should choose it explicitly. The setting has one sub-option: **Also share sessions that have shown remote-shell output** (M1–M4, and M5/M10 when they came from one).

- *Recommend: OFF.* A session that has shown production output is held, as in the body: one Share click per session, and new remote-shell output re-keeps it. Everything else is open by default. This holds back only the sessions that actually contain production terminal text. It is also the one case his "no PHI in repos" statement does not cover.
- *Alternative: ON.* Nothing is held for remote-shell output and nothing re-keeps. The chip and the phone still show "followed a remote shell". This matches "everything open everywhere" literally, and puts production names and MRNs from recent turns on the phone.

**What the setting does to decisions 1–7:**

1. Protected repos: not opened by the setting. Still `phi_repos_exempt` (A2). Settled.
2. Tokyo: A3.
3. Replaced by the sub-option above. A per-session Share on a held remote-shell session still re-keeps on new output, as recommended in the body.
4. Settled: the phone sees normal recent history (20 turns). A cut-off makes no sense once sharing is the default.
5. Settled: the setting opens reading. Sending stays on the existing gates (Can act tier, accepted on this Mac, per-focus switch, the phone's Face ID session). On Kobe, all of those are already open.
6. Changed: held sessions are now the exception, so marking them in the sidebar is cheap and useful.
7. Unchanged.

### A2. "All" foci: what each hold needs

| Hold today | Share by default opens it? | If not, what does |
|---|---|---|
| M1–M4 remote shell (output, screen read, staging, selection) | Only with the sub-option ON | Per-session Share (re-keeps on new output), or the sub-option |
| M5 text from a sensitive focus's terminal | Yes, unless the source was remote-shell output (then as M1–M4) | – |
| M6 Teri work-item send (Jira or mail text in the focus) | Yes | – |
| M7 seeded context, or created by a sensitive session | Yes | – |
| M10 resumed from a sensitive conversation | Yes, unless the original's reason is remote shell | – |
| M11 record recovery | Yes | – |
| Held while a remote shell is being followed (in memory) | Only with the sub-option ON | It ends when the follow ends, unless M1–M4 fired |
| Marked before reasons were recorded (Kobe's 40) | See A4 | – |
| M8 picks session, M9 Fred / Teri / Huey (`fred`, `teri`, `huey`, `huey-run`, `teri-picks`, any Fred/Teri/Huey agent) | **No** | Nothing in this PRD. Their transcripts are the mail, calendar, todo and personal-note data that v1 keeps on the Mac ("Mail, calendar and todos stay on your Mac in this version"), and the phone's Fred/Teri tabs are built around that. Opening them is its own PRD (decision E). |
| Protected repos (`admin-portal`, `referral-monitor`) | **No** | His own one-time edit on each Mac: `phi_repos_exempt = ["admin-portal", "referral-monitor"]` in `[uplink]`, then restart. Add the same in `[push]` if he wants notification detail for them too. This exists today. |
| `share_transcripts = false` | **No** | Leave it unset or true. Kobe leaves it unset (on). Sendai has not been checked. |
| Unreadable sensitive list | **No** (fail closed) | Repair or restore the file. The chip and Settings say so. Nothing opens while it is unreadable. |
| `egress = "work"` host | **No** | Not his setup: Kobe is `personal`. Sendai is presumed `personal`. |
| Per-focus "Stop accepting messages from devices" | Not a read hold | It only stops sending. No focus on Kobe has it switched off. |

**After this ships and he flips these four things, every focus on Kobe and Sendai is reachable from his phone,** except for the closed list below.

The four things:
1. Share by default ON on Kobe.
2. Share by default ON on Sendai.
3. `phi_repos_exempt` on Kobe, then restart.
4. `phi_repos_exempt` on Sendai, then restart.

A fifth, optional flip, the remote-shell sub-option, opens sessions that have shown production output.

What stays closed:
- **Fred, Teri, Huey and the picks session.** These are mail, calendar, todos and personal notes, held by design in v1.
- **Sessions that have shown remote-shell output**, unless he turns the sub-option on or shares them one at a time. This is where production PHI can be.
- **Everything, while a Mac's sensitive list is unreadable.** This is fail-closed, by design.
- **Any session he keeps on the Mac himself.**
- **Sessions hosted on Tokyo,** unless he turns on the Tokyo setting (A3).

### A3. Tokyo-hosted sessions

*Recommend:* the same setting as a config key on Tokyo (with the remote-shell sub-option), applied by a hand edit and a restart. Tokyo has no Mac app, and the key is consistent with D4. On Tokyo it governs the session verbs a paired device is refused today (`targets_sensitive_session`), so a device can attach to and send to an opened session there. There is no per-session opt-out on Tokyo in this PRD. The phone shows the reason when a session is held. *Alternative:* also add `nostromo session keep <tag>` / `share <tag>` on Tokyo. Keep would work from any local shell, because it only tightens. Share would work only from an interactive terminal (no agent, no pipe), and both would be audited.

### A4. The 40 sessions already marked on Kobe

They carry no reason. Turning the setting ON should not open a session that showed production output just because its reason was never written down.

- *Recommend:* when the setting is first turned on, the daemon fills in reasons once from Kobe's own terminal audit (`~/.nostromo/audit/terminal.jsonl`). That audit already records deliveries, staging and follows by focus; a sensitive focus is named there by its registered stand-in id, which the sensitive list maps back to the tag. Archie confirms this is reliable.
  - A tag with remote-shell evidence gets the remote-shell reason, and is held unless the sub-option is ON.
  - Every other tag opens, and reads "Marked before Nostromo recorded reasons. Shared by default."
- *Alternative:* all 40 open with "no reason recorded". This is the simplest option, and it opens any that did show production output.
- *Second alternative:* all 40 stay held until he shares each one.

### A5. Acceptance criteria changed by this addendum

These replace or extend the body's criteria with the same numbers. All other criteria stand.

- **2 (amended).** With share by default ON, the chip shows "Mac only" only for a hold the setting does not open (A2 table, including remote-shell output when the sub-option is OFF, and sessions he has kept). For each M-class, a test with the setting ON and the sub-option OFF gets exactly the "opens?" column above.
- **9 / 11 (amended).** The per-session action is Keep on This Mac (tightening: no confirmation) or Share with My Devices (a human gesture plus a confirmation). Every refusal of either from a non-human source is unchanged.
- **12 (amended).** The setting and per-session Share never open M8, M9, protected repos, `share_transcripts = false`, or an unreadable list. The daemon refuses a request that tries to.
- **16 (amended).** With the sub-option OFF, a session shared by default that gets new remote-shell output is held before the output is written, and a device attach to it ends within 2 s. With the sub-option ON, nothing is held, and the new reason and time appear in the popover within 2 s.
- **29 (new).** The setting exists on each host: a config key, and on a Mac a Settings switch. ON needs `HumanGesture.permit` plus a confirmation that lists what it opens. OFF needs neither. Neither direction is reachable by an agent, a paired device, a peer daemon, the primary, or app-control input. Each change is audited (time, value, sub-option, gesture kind).
- **30 (new).** The shipped default is OFF on a fresh install and after an upgrade. An upgrade alone opens no session.
- **31 (new).** Turning the setting ON on a Mac makes every session the setting opens attachable from a paired device within 5 s, with no restart. Turning it OFF ends every attach the setting alone allowed within 2 s. A session he shared one at a time stays shared after OFF.
- **32 (new).** On an `egress = "work"` Mac, the switch is disabled with its reason, and no session becomes attachable.
- **33 (new).** The one-time reason fill-in (A4, if chosen) writes only closed reason codes and never removes a mark. A tag the audit says nothing about (or an audit that cannot be read) gets "no reason recorded" and is treated as decision D says.
- **34 (new, Tokyo, if A3 is chosen).** With the Tokyo key ON, a paired device can attach to and send to an opened Tokyo-hosted session. With it OFF (the default), behaviour is unchanged.
- **25 (amended).** New daemon with an older Mac app: share by default still applies as configured, there is no chip, and per-session Keep is unavailable. The older app's per-focus send switch still works.

### A6. Decisions for the operator (updated)

**Settled by this direction:**
- **#3:** replaced by A below.
- **#4:** full recent history.
- **#5:** one setting for reading, existing gates for sending.
- **#1:** no in-app override for protected repos. You set `phi_repos_exempt` on each Mac. Please confirm.

**Still need your answer:**

- **A. Production remote-shell output under share by default.** *Recommend:* sub-option OFF. Those sessions stay held, one click shares each, and new output re-keeps. *Alternative:* ON. Everything opens, and the reason is shown.
- **B. Turning the setting on from Settings.** *Recommend:* allow ON from the Mac's Settings with a human click plus a confirmation, as a stated exception to `live-daemon-settings.md` D4. *Alternative:* ON only by editing the config key and restarting; Settings can only turn it off (keeps D4 intact).
- **C. Shipped default.** *Recommend:* OFF, and you turn it on once per Mac. *Alternative:* ON for every `personal`-egress Mac.
- **D. Kobe's 40 unreasoned marks.** *Recommend:* fill in reasons once from the terminal audit. Remote-shell ones follow A, and the rest open. *Alternative:* all open with "no reason recorded" (or all stay held until shared one by one).
- **E. Fred, Teri, Huey and picks.** *Recommend:* stay on the Mac, out of this PRD. *Alternative:* a follow-up PRD that opens their transcripts under the same setting, designed together with the phone's Fred/Teri tabs.
- **#2 / Tokyo.** *Recommend:* a config key on Tokyo (hand edit and restart), with no per-session opt-out there yet. *Alternative:* add `nostromo session keep|share <tag>` (share only from an interactive terminal).
- **#6 (changed).** *Recommend:* now yes. Put a small `lock.laptopcomputer` glyph on Mac sidebar rows that are held, since held is the exception. *Alternative:* composer chip only.
- **#7 (unchanged).** *Recommend:* the phone's refusal names the closed reason and says it can be shared from the Mac. *Alternative:* a generic sentence with no reason.

## Operator decision, 2026-12-05 (after the share-by-default addendum)

"We don't need Teri, Fred, Huey, Mother, or Perri sessions on ios. They have dedicated tabs for those, except Huey, and that's fine."

- **Decision E is settled, and widened:** the built-in focuses (Teri, Fred, Huey, Mother, Perri; and the picks session) are not wanted on the phone as sessions at all. They stay on the Mac; no follow-up PRD to open them.
- **New requirement:** the iPhone / iPad Sessions list does not list the built-in focuses of any host, not even as held rows ("This focus stays on Kobe"). Their content reaches the phone only through its dedicated tabs (Teri, Fred, Queue for Mother, Perri), unchanged. Huey has no tab on the phone and that is accepted.
- **Consequence for "what is reachable":** after share by default and `phi_repos_exempt`, every focus on Kobe and Sendai that the phone LISTS is reachable, except sessions that showed production remote-shell output (decision A), sessions he keeps on the Mac himself, and Tokyo-hosted ones (decision on Tokyo). The built-ins are simply absent.
- Still to decide (unchanged): A, B, C, D, Tokyo, the sidebar lock glyph, the reason shown on the phone; and the confirmation that protected repos stay a config line.

## Operator decisions, 2026-12-05: "Agreed on all. Proceed."

Every recommendation in the share-by-default addendum is accepted:

- **A.** Sessions that have shown production remote-shell output stay held with share by default on (the sub-option "Also share sessions that have shown remote-shell output" ships OFF); one click shares each; new remote-shell output re-holds it.
- **B.** The setting can be turned ON in the Mac app's Settings with a human click plus a confirmation (a stated exception to `live-daemon-settings.md` D4).
- **C.** Shipped default OFF, also after an upgrade; he turns it on once per Mac.
- **D.** Kobe's (and any Mac's) marks with no reason recorded: fill in reasons once from `~/.nostromo/audit/terminal.jsonl`; those that showed remote-shell output follow A, the rest open. Archie to confirm the audit maps back to tags reliably; if it does not, say so and fall back to "open with 'no reason recorded'" only with the operator's word.
- **E.** Settled earlier today and widened: built-in focuses (Teri, Fred, Huey, Mother, Perri, picks) are not listed on iOS as sessions at all.
- **Tokyo.** A config key on the primary (hand edit and restart); no per-session opt-out there yet.
- **Sidebar.** A lock glyph on held sidebar rows.
- **Phone.** The refusal names the closed reason and says it can be shared from the Mac.
- **Protected repos** stay a config line (`phi_repos_exempt` under `[uplink]`) that he sets himself per Mac; no in-app override.

Status: READY FOR ARCHIE.

## Operator decisions, 2026-12-06

- **Protected repos on Tokyo:** not enforced on the primary, by decision ("There are none anyway"). The Tokyo sharing key may be turned on.
- **Lost-registry marks (`record_recovery`) stay held** unless `also_share_unreasoned_marks` is set or the session is shared individually: the coordinator's recommendation, accepted ("I trust your rec").
