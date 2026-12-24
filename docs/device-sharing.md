# Sharing a Mac's sessions with its owner's devices

A paired phone or iPad can attach to a session on a personal satellite (Kobe, Sendai) when the daemon says
the session may be shared. This page is the rule, the config, the files and the limits. Code:
`src/ipc/device_sharing.rs` (the pure rule), `src/ipc/peer/sharing.rs` (state), `src/ipc/sharing_hub.rs`
(verbs and the state frame), `src/ipc/uplink.rs` (`Forwarder`), `src/ipc/device_read.rs` (may a device read a
conversation, on either host), `src/ipc/chat_safe.rs` (what it is sent of one).

## The rule

`device_access(tag, agent)` is the one decision. First match wins:

1. The sensitive-tag registry is unreadable: withheld (`sensitive_list_unreadable`).
2. `session-sharing.json` is unreadable, or a `session-sharing.dirty` sentinel is present: withheld
   (`sharing_choices_unreadable`).
3. Built-in focus (Teri, Fred, Huey, Mother, Perri, the picks session), by its tag or by the agent its session runs:
   withheld, not listed to devices at all, and never read (attach, activity, model) on any host.
4. Kept by the operator on this Mac: withheld (`kept_by_you`). Share undoes it.
5. Not marked sensitive (not registered, not held, not sensitive by name): open.
6. A remote shell is being followed now: withheld (`remote_shell_following`), unless
   `also_share_remote_shell_sessions`.
7. Shared by the operator: open (`shared: by_you`).
8. The setting is off: withheld, with each recorded reason as a blocker.
9. The setting is on and any reason is remote-shell class: withheld (`remote_shell`), unless
   `also_share_remote_shell_sessions`. A code this daemon does not know is held whatever that sub-option says.
10. ANY reason that records no evidence (`no_reason_recorded` or `record_recovery`), or no reasons at all: withheld,
    unless `also_share_unreasoned_marks`. One such reason holds the tag however many openable marks sit beside it.
11. Otherwise open (`shared: by_default`).

The principle: **absence of evidence never opens a session.** When in doubt it stays on the Mac.

Protected repos (`phi_repos`), `share_transcripts = false` and `egress = "work"` are `[uplink]` settings of a
satellite, applied outside the rule by its `Forwarder`, and cannot be overridden. The primary applies none of them to
the sessions it hosts itself (see "On Tokyo"). A share or keep applies to one tag only; a conversation resumed into
a new tag starts with its own reasons.

*One read decision.* Whether a device may read a session's conversation (`session_attach`, `activity_snapshot_request`,
`session_model_get`) is one function, `device_read_decision` (`src/ipc/device_read.rs`), called by a satellite's
`Forwarder` (with its protected repos and `share_transcripts`) and by the primary for its own sessions (with neither):
an opaque id is mapped back to its tag and never attached; a built-in is refused with no reason; then the rule above.
*One trimming.* What a device is sent of a conversation (`session_turns`, `session_turn_delta`, `session_turn_origin`,
`session_approval_stall`, `session_question_state`) is `chat_safe::for_device`: the newest 20 turns, secrets replaced
by markers, text capped (16 KiB, 8 KiB, 2 KiB) with a marker naming the host. The satellite runs it on a routed
reply, and the primary's filter for a paired device (`outbound(Paired)`) runs it on every frame, its own sessions' and
a satellite's alike (a frame already trimmed passes unchanged). A local peer (the Mac app) gets the full conversation.

*Remote-shell class:* a `remote_shell` reason, a `propagated` or `resumed_sensitive` reason with
`from_remote_shell`, or a code this daemon does not know (a newer daemon wrote it: fail closed, and not even
`also_share_remote_shell_sessions` opens it).

*Work-egress hosts:* on a host whose `[uplink] egress` is `work` the setting has no effect at all. Its forwarder
reads the raw registry, so nothing about a sensitive focus (not a row, not a count) leaves it; the state frame says
`available: work_egress`, the config keys are ignored, and one `setting_ignored` audit line is written at start when
any key is set.

A work host's one exception is a device's answer to a decision: see [device-decisions.md](device-decisions.md), "Work hosts".

*What each reason does* (setting on, sub-options off):

| Reason | Session |
|---|---|
| M1-M4 `remote_shell` | stays held |
| M5 `propagated`, from a source with a positive reason and no remote shell | opens |
| M5 `propagated`, source remote-shell class | stays held |
| M6 `work_item` | opens |
| M7 `seeded` | opens |
| M8 `restricted`, M9 `built_in_agent` | never shared |
| M10 `resumed_sensitive`, from a source with a positive reason and no remote shell | opens |
| M10 `resumed_sensitive`, source remote-shell class | stays held |
| M11 `record_recovery` | stays held (lost evidence is absence of evidence; the first design opened it) |
| back-fill `no_reason_recorded` | stays held |
| a code from a newer daemon | stays held |
| any of the held reasons beside an openable one | stays held |

*Derived marks* (resume M10, propagation M5): the new tag carries over the source's reasons. `from_remote_shell` is
true if ANY source reason is remote-shell class. When the source gives no positive reason (none, only
`no_reason_recorded` or `record_recovery`, or not in the registry) the new tag also gets `no_reason_recorded`.

*Built-in focus:* the tag is one of `fred`, `teri`, `huey`, `huey-run`, `teri-picks`, `mother`, `perri`
(case-insensitive), or the bare agent name (after the last `:`) is one of `fred`, `teri`, `huey`, `mother`,
`perri`. The Swift app copies this rule.

## Blockers and marks

Blockers (what the state frame and `session_attach_refused.kept` say): `remote_shell`, `remote_shell_following`,
`propagated`, `work_item`, `seeded`, `resumed_sensitive`, `record_recovery`, `no_reason_recorded`, `kept_by_you`,
`protected_repo`, `host_not_sharing`, `work_egress`, `sensitive_list_unreadable`, `sharing_choices_unreadable`.
Shareable (Share can override): `kept_by_you`, `remote_shell_following`, `remote_shell`, `propagated`, `work_item`,
`seeded`, `resumed_sensitive`, `record_recovery`, `no_reason_recorded`. The rest cannot be overridden.

Marks (why a tag was registered, persisted in `sensitive-tags.json` under `reasons`): `remote_shell` (M1 a
delivery, M2 a screen read, M3 staging, M4 a selection; with the target's `env`), `propagated` (M5),
`work_item` (M6), `seeded` (M7), `restricted` (M8), `built_in_agent` (M9), `resumed_sensitive` (M10),
`record_recovery` (M11), `no_reason_recorded` (back-fill). A reason is a code and a time (and `env`): never text.
A mark is always made BEFORE the text it is about is written into the session (delivery, screen read, staging, a
selection, propagation), so an attached device is cut off before the text exists.
The registry is written when a code is new or its latest entry is over 60 s old; 16 reasons per tag at most.

## Config

```toml
[device_sharing]
share_sessions_with_devices = false        # "Share sessions with my devices"
also_share_remote_shell_sessions = false   # sub-option
also_share_unreasoned_marks = false        # old marks with no audit evidence (config only)
```

Every key ships `false`; a non-boolean value is warned about and read as `false`. All three are logged at start.
The Mac app changes the first two at run time through the daemon (verified operator app only; turning one on needs
a click, key or VoiceOver gesture the app checks), which rewrites `config.toml` keeping other keys and comments.
A hand edit takes effect at restart; a change that arrived through the file is audited at the next start as
`setting_changed { via: "config" }`.

## Files

* `~/.nostromo/sensitive-tags.json`: the registry, now with `reasons` (older daemons ignore the field).
* `~/.nostromo/session-sharing.json` (0600): `{ version, shared: {tag: at}, kept: {tag: at}, last_setting,
  backfill }`. A write that fails leaves `session-sharing.dirty`. A Share whose write fails is not applied
  (`not_saved`); a Keep whose write fails is applied and leaves the sentinel. An unreadable file or a present
  sentinel at start withholds every session until the file or sentinel is dealt with (remove the sentinel, or
  fix or remove the file, and restart).
* `~/.nostromo/audit/sharing.jsonl` (0600): `setting_changed` (all three keys), `setting_ignored`, `session_shared`, `session_kept`, `auto_rekept`,
  `share_refused`, `reasons_backfilled`, `sharing_choices_unreadable`. Tags are audit ids (the opaque id for a
  registered tag). No text, label or title.

## Back-fill and its limits

Registrations from before reasons were recorded are back-filled once from `~/.nostromo/audit/terminal.jsonl` and
its rotated `terminal-*.jsonl` files: a tag with a `delivery` or `screen_read` on a remote (`ecs`) terminal, mapped
through the registry, gets `remote_shell`. Every other old tag gets `no_reason_recorded` and stays held. Lines that
are not valid UTF-8 are read lossily; lines that do not parse are counted (`skipped_lines` in the audit line). The scan
holds no registry lock, and "done" is recorded only after the registry was written (a failed write runs it again at
the next start). If any file cannot be read in full, no evidence is applied: every old mark is
`no_reason_recorded`, and the record and the audit line say `incomplete`. The audit proves only positive
evidence: it starts 2026-10-27, does not attribute staging (M3) or selection (M4), and has lost at least one
session's id (an opaque id that changed). On Kobe (2026-12-05): 5,240 events, 89 remote terminals, 16 of 41
registered tags with evidence. Absence of evidence never opens a session.

## Refusals and retained frames

A held session is published under an opaque id, and a device attaches with that id. The satellite maps an id it
issued back to the tag to build the refusal: `session_attach_refused { tag: <the id sent>, kept: { reason, shareable } }`,
the closed reason and the flag only. An id it never issued is an unknown tag and gets no `kept`.

Built-in focuses are not listed or attachable on any host, but the dedicated tabs' data (Perri's state, Teri, Fred,
the Mother queue, a built-in's `approval_pending`) flows exactly as before sharing: for those per-focus frames of a
built-in tag the raw registry decides. No tab reads a built-in's conversation. The picks session (`teri-picks`)
holds Teri's data and stays withheld.

On a Keep or a re-hold the satellite republishes its focus list with the tag under an opaque id; the primary treats a
satellite's focus list as the retraction of the per-focus frames it retained for tags no longer listed
(`session_state`, `session_bridge`, `approval_pending`, `tracker_summary`, `perri_state`). There is no separate
retraction frame.

## The Mother queue's size cap

The primary drops any frame a satellite publishes that is over 256 KiB (`UplinkLimits::max_publish_bytes`), and
a Mother queue only grows until its finished jobs are archived. So the satellite's uplink bounds the `mother_jobs` frame
it sends up, live and on the reconnect replay alike (`src/ipc/uplink_jobs_cap.rs`). PHI-scoped and sensitive jobs go
first, exactly as before. Each remaining job is slimmed to the keys the clients decode, plus `paused_at` and
`plan_path`, which the primary's push engine reads. If the list is still over 192 KiB, finished jobs (`succeeded`,
`cancelled`) that finished more than 24 hours ago are left out, oldest first. Running, ready, queued, awaiting,
paused, blocked and failed jobs are never left out, nor is anything finished in the last day. If that is not enough,
titles and questions are cut. As a last resort the surplus jobs (finished work first, jobs waiting on the operator
last) keep only their row (id, state, title, repo, pull request, plan path, origin, times) and the short fields push
decides by (pause reason, activity, open decision, attention flags). The same queue always gives the same frame, so the
hourly replay does not flap. The satellite's own Mac app still gets the full list. A trim is logged on the satellite as
a warning (jobs in and out, bytes, budget; never job content), once per change of the jobs in or of the last resorts
reached. A frame still over the cap after all that is logged as
an error. On the primary, a dropped oversize frame is in the log as `a satellite sent a frame the primary does not
accept`, with its size and the cap, once per host and frame type per hour.

## The Perri queue's manual states

The primary keeps the operator's hidden PRs (defer, ignore, hold) and sends the whole set to each **personal**
satellite on its uplink (`perri_hidden_sync`), which forwards its own writes up. A **work** satellite is never sent the
set and has no manual states; nothing about them leaves a work host. See `docs/perri-queue.md`, "Several Macs".

## What the operator flips

1. On each Mac: `[device_sharing] share_sessions_with_devices = true` in `config.toml` and restart, or the app's
   switch once it ships.
2. Remote-shell sessions: `also_share_remote_shell_sessions = true` (off by default).
3. Old marks with no evidence: `also_share_unreasoned_marks = true`, or Share one at a time from the Mac.
4. Protected repos: `phi_repos_exempt = ["admin-portal", "referral-monitor"]` under `[uplink]` on each Mac, then
   restart.

## On Tokyo

Tokyo (the Linux primary) has no Mac app, and its own sessions are served to paired devices by its own server rather
than through an uplink. It reads the same `[device_sharing]` table, with a hand edit of `config.toml` and a restart.

- **The key.** `share_sessions_with_devices = true` opens Tokyo-hosted sessions marked for an opened class (a work
  item, a propagated mark) to the owner's **paired** devices. The setting is logged at start.
- **What a device reads.** The same as from a satellite: the conversation through `chat_safe::for_device` (the newest
  20 turns, secrets replaced by `[redacted: ...]` markers, text capped at 16 KiB, user input at 8 KiB, origins at
  2 KiB, each cut marked "the rest is on tokyo"). Attach, activity and model reads are judged by the same
  `device_read_decision` a satellite uses.
- **The Welcome says so.** A daemon that does all of the above (every conversation frame for a session it hosts
  itself passes `chat_safe`, built-in sessions' conversations are refused, a withheld session answers
  `session_attach_refused`) lists `device_read_safe_v1` in `Welcome.features`, to every peer, including local ones; only a paired device keys on it. It is a property of
  the code, not a setting. A phone offers expandable tool rows and copyable replies on a paired machine's focus only
  when it is present (Kit: `DaemonStore.pairedMachineReadsAreSafe`), and treats it as false while disconnected
  (including the quiet-reconnect window), since the transport keeps the last Welcome's features after a drop. A satellite's routed chats were redacted before
  it and are not what it is about.
- **Protected repos and `share_transcripts` are not enforced on Tokyo.** They are `[uplink]` settings of a satellite.
  By the operator's decision of 2026-12-06 ("No need to enforce protected repos on Tokyo. There are none anyway.") a
  Tokyo-hosted session in a repo on a protected list is read by a device whenever the sharing rule opens it.
- **Reading only.** A paired device can attach to such a session and read it (and the other read verbs a never-marked
  Tokyo session allows). Sending to a Tokyo-hosted session is not offered to a device at all, marked or not: the
  primary refuses `session_send` to every network peer, and this key does not change that. No approval cards or Act
  either (`docs/device-approvals.md`); a session's stall frames go through the same trimming.
- **No per-session keep.** There is no Keep or Share on Tokyo; the setting is all or nothing per class. The
  `device_sharing_*` verbs answer `no_uplink` there, `kept_by_you` cannot occur, and a refusal's `shareable` is
  always false.
- **A refusal is typed.** An attach Tokyo refuses is answered `session_attach_refused { tag: <the tag or id sent>,
  reason: stays_on_host, kept }` with no `host` (the primary's own), by the real tag or by the opaque id a device
  saw; a refused activity or model read gets `requires_secure_connection`, as from a satellite. A session that
  becomes held while a device is attached (the key turned off, a remote follow started, the registry unreadable)
  ends within 2 s: the device is detached and sent the same refusal, and no conversation frame follows it.
- **Remote-shell sessions** (and a session held while a remote follow runs) stay refused unless
  `also_share_remote_shell_sessions = true`. A follow started on an open session cuts a device off at the next frame.
- **Built-ins never.** All seven built-in tags (Teri, Fred, Huey, `huey-run`, `teri-picks`, Mother, Perri), and a
  session running a built-in agent under any tag, are refused for attach, activity and model reads whatever the key
  says. Their tabs' frames (`perri_state`, `mother_jobs`, `mother_statusline`, `mother_peek`, `approval_pending`)
  still reach a device, judged by the raw registry exactly as before.
- **Panes are unchanged.** A Tokyo-hosted focus's pane frames reach a paired device as before this page's rules
  (a routed read drops pane content; Tokyo's own does not). What a device gets of panes is being decided separately.
- **Everyone else is unchanged.** An unauthenticated TCP peer, a routed read, a satellite uplink and the primary's
  own ingest of a satellite's frames keep the raw registry: they are refused what the key opens for a paired device.
  A paired device's replay after a reconnect is trimmed with the same view as its live frames.

## On the Mac

The Mac app shows the daemon's `device_sharing_state` and changes it with a person's click. Without the
`device_sharing_v1` feature (an older daemon) it shows nothing and nothing errors.

- **Chip.** Each session pane with a state entry shows a chip left of the model chip: `Mac only` (lock, secondary
  colour), `Devices: read` or `Devices: send` (accent tint). Its slot is as wide as the widest text, so a state
  change never moves the composer. In a narrow bar it gives way after the mode chip: the text goes first (priority
  660, the glyph stays), then the chip (690), both before the model chip (700). VoiceOver reads "Device access"
  with the state as its value.
- **Popover.** The chip opens a popover: why the session is held (every blocker, with the local time), what is
  shared and the marks, why devices cannot send, which device is open here, and whether the Mac is connected to
  Tokyo. It follows pushed state while open.
  - **Keep on This Mac** is a tightening: a plain button, no gesture, no confirmation.
  - **Share with My Devices…** is a loosening. The button and the confirmation's **Share** are `PersonPressButton`s
    through `PersonGate` (`HumanGesture.permit`): synthetic input, app-control-marked events and an Accessibility
    press with VoiceOver off send nothing. The gesture sent is `click`, `key` or `voiceover`. The confirmation
    adds a production-shell warning when a blocker or mark is remote-shell class (`remote_shell`,
    `remote_shell_following`, or `from_remote_shell`).
- **Settings ▸ Devices.** "Share sessions with my devices" and the indented "Also share sessions that have shown
  remote-shell output". Turning either on goes through the gate and an inline confirmation (the checkbox stays off
  until the daemon's state says on); turning one off sends at once, in every state except "no feature" and "not
  connected". Each confirmation's button acts only for a single click after the confirmation has been on screen for
  0.6 s (a double-click on the checkbox cannot confirm it). Turn On always sends the remote-shell option off, and
  turning the main setting off sends it off too; the option is turned on only by its own checkbox and confirmation.
  The checkboxes always show the daemon's state.
  `also_share_unreasoned_marks` stays config-only and is shown read-only.
- **Sidebar.** Rows whose session is `mac_only` show a small `lock.laptopcomputer` ("Kept on this Mac" for
  VoiceOver). Built-ins have no entry, so no chip and no lock.

## On the phone

When a phone opens a focus a Mac keeps (a satellite's in the hosted chat, the primary's own in the focus's transcript),
the held view says why, from the `kept` object on `session_attach_refused`, and drops any turns it held:

- Each of the eleven reasons has one sentence after "Kept on <host>: " (remote shell, propagated text, Teri work
  item, seeded context, resumed from a kept conversation, record recovery, no reason recorded, kept by you, host not
  sharing, sensitive list unreadable, sharing choices unreadable). When `shareable` is true a second line says "You can
  share it from this session on <host>."; the phone never offers a share or change action.
- **Older daemon, or an unknown code:** no `kept` (or an unrecognised reason) gives the plain "This focus stays on
  <host>." with no share line. An older primary refuses with `requires_secure_connection` instead: right after an
  attach the phone reads that as the same plain held view, never a blank screen.
- **The primary has no Share**, so its held view never has the share line.
- **Built-ins are not listed as sessions on any host, nor read.** Teri, Fred, Huey, Mother, Perri and their run/picks
  tags are filtered from every Sessions list (the primary's and each satellite's), by the daemon's `is_builtin_focus`
  rule, and every host refuses a device's attach to one. Their dedicated tabs (Perri, Mother queue) keep their data,
  and `DaemonStore.focuses` still has them for name lookups.
- A built-in's pending approval still appears in Queue under its plain name ("Teri", "Perri", ...) on the primary or a
  personal host, with no tap target; its footnote says where to answer. A work host's row stays metadata-only.

See also [Apple Watch devices](device-watch.md): a watch is read through the same sharing rules (a read-only HTTP snapshot of what the phone's connect replay carries).
