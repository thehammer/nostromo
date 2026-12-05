# Sharing a Mac's sessions with its owner's devices

A paired phone or iPad can attach to a session on a personal satellite (Kobe, Sendai) when the daemon says
the session may be shared. This page is the rule, the config, the files and the limits. Code:
`src/ipc/device_sharing.rs` (the pure rule), `src/ipc/peer/sharing.rs` (state), `src/ipc/sharing_hub.rs`
(verbs and the state frame), `src/ipc/uplink.rs` (`Forwarder`).

## The rule

`device_access(tag, agent)` is the one decision. First match wins:

1. The sensitive-tag registry is unreadable: withheld (`sensitive_list_unreadable`).
2. `session-sharing.json` is unreadable, or a `session-sharing.dirty` sentinel is present: withheld
   (`sharing_choices_unreadable`).
3. Built-in focus (Teri, Fred, Huey, Mother, Perri, the picks session): withheld, and not listed to devices at all.
4. Kept by the operator on this Mac: withheld (`kept_by_you`). Share undoes it.
5. Not marked sensitive (not registered, not held, not sensitive by name): open.
6. A remote shell is being followed now: withheld (`remote_shell_following`), unless
   `also_share_remote_shell_sessions`.
7. Shared by the operator: open (`shared: by_you`).
8. The setting is off: withheld, with each recorded reason as a blocker.
9. The setting is on and any reason is remote-shell class: withheld (`remote_shell`), unless
   `also_share_remote_shell_sessions`.
10. Only `no_reason_recorded` (or no reasons): withheld, unless `also_share_unreasoned_marks`.
11. Otherwise open (`shared: by_default`).

Protected repos (`phi_repos`), `share_transcripts = false` and `egress = "work"` are applied outside the rule, by
the `Forwarder`, and cannot be overridden. A share or keep applies to one tag only; a conversation resumed into
a new tag starts with its own reasons.

*Remote-shell class:* a `remote_shell` reason, a `propagated` or `resumed_sensitive` reason with
`from_remote_shell`, or a code this daemon does not know (a newer daemon wrote it: fail closed).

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
* `~/.nostromo/audit/sharing.jsonl` (0600): `setting_changed`, `session_shared`, `session_kept`, `auto_rekept`,
  `share_refused`, `reasons_backfilled`, `sharing_choices_unreadable`. Tags are audit ids (the opaque id for a
  registered tag). No text, label or title.

## Back-fill and its limits

Registrations from before reasons were recorded are back-filled once from `~/.nostromo/audit/terminal.jsonl`: a
tag with a `delivery` or `screen_read` on a remote (`ecs`) terminal, mapped through the registry, gets
`remote_shell`. Every other old tag gets `no_reason_recorded` and stays held. The audit proves only positive
evidence: it starts 2026-10-27, does not attribute staging (M3) or selection (M4), and has lost at least one
session's id (an opaque id that changed). On Kobe (2026-12-05): 5,240 events, 89 remote terminals, 16 of 41
registered tags with evidence. Absence of evidence never opens a session.

## What the operator flips

1. On each Mac: `[device_sharing] share_sessions_with_devices = true` in `config.toml` and restart, or the app's
   switch once it ships.
2. Remote-shell sessions: `also_share_remote_shell_sessions = true` (off by default).
3. Old marks with no evidence: `also_share_unreasoned_marks = true`, or Share one at a time from the Mac.
4. Protected repos: `phi_repos_exempt = ["admin-portal", "referral-monitor"]` under `[uplink]` on each Mac, then
   restart.
