# Every open focus keeps a session

A focus's Claude session used to start only when the operator opened that focus in the Mac app, and after a
daemon restart only the ones the app re-opened came back. With the app closed the daemon knew no focuses, so
most open focuses had no session: the phone showed them with a dashed circle and could not message them, and
Mother, PR, review and subscription notices for them were held (`session_not_running`).

**The rule:** every focus that is not explicitly closed keeps a running session. It is on by default, with a
per-focus opt-out.

## The eligible set

A focus keeps a session when all of these hold:

- the verified Mac app has told the daemon about it (registry schema 2, below), with a folder;
- it is not a built-in focus (Teri, Fred, Huey, Mother, Perri, the picks session);
- its agent exists on this machine, and its folder is an existing absolute directory;
- the operator has not opted it out (`keep_running: false`), and has not closed it.

A focus is **closed** when it is missing from two registry pushes in a row (the rule the daemon already uses
for a focus that is gone). One truncated push cannot empty the set.

## What a start is

The daemon starts the focus's session the way the app does: it resumes the stored session id in the focus's
folder, as the same agent, with the same restrictions and sensitivity marks. It writes **nothing** to the
session, so no model call happens until something is delivered. Mother, the quota gate and what is published
to a phone are unchanged.

## Registry v2 and the persisted copy

The Mac app's registry push carries `schema: 2` and, per focus, `cwd` (the absolute folder the session runs
in: the project folder, or a no-codebase focus's private folder) and `keep_running` (`false` = opted out;
absent or `true` = eligible). Both are **local-only**: they are removed for every network peer, paired device
and the satellite uplink, and for every local process that is not the operator's app.

The daemon keeps its own copy, `~/.nostromo/session-autostart.json` (mode 0600), so it can start sessions
with the app closed. It is written **only** from a schema-2 push by the verified operator app. A push from
any other local process, or without `schema: 2`, changes the in-memory registry exactly as before and never
the file. Every entry is validated when it is written and when the file is loaded: the tag grammar, not a
built-in, a known agent, and an existing, absolute, normalised folder. An invalid entry is skipped, with one
closed-class log line (`autostart entry skipped reason=<bad_tag|built_in|unknown_agent|bad_view|bad_cwd|too_many>`).
The file is capped at 256 KB and 200 entries; an unparsable or oversize file is renamed `.bad` and treated as
empty. Writes are atomic (a unique temp file, `fsync`, rename).

A schema-2 push of built-in focuses only replaces the in-run registry set; every book entry is then
`not_eligible` until the next good push. Nothing is deleted from the file.

Honest limit: the file is as trustworthy as the user account. Another process running as the same user can
edit it; the validation above keeps a hand-edited entry from naming a missing or relative folder or an unknown
agent, but it cannot tell the operator's edit from another process's. The daemon never reads the app's own
focus file.

## The policy

One decision per attempt; the first rule that applies wins.

1. Not in the persisted copy: `not_eligible`.
2. The app has pushed a registry this run and the focus is not in it: `not_eligible`.
3. `keep_running == false`: `opted_out`.
4. It already has a live session: `already_running`.
5. Held as a crash loop: `crash_loop`.
6. The operator stopped it this daemon run: `stopped_by_user` (boot and notice alike).
7. Within the **floor**: `floor`. The floor applies only after a **failed** start (consecutive failures > 0):
   it ends 5 minutes after that start, doubling per consecutive failure: 5, 5, 10, 20, 40, 60 minutes at most.
   A clean previous start sets no floor, so a restart of the daemon (a relaunch, an update) starts every
   focus at once. A focus decided `floor` stays queued and starts when the floor ends.
8. The auto-started sessions alive are at `max` (default 30): `limit`. The focus stays queued (the app is
   shown the wait reason `limit`) and starts, in order, as sessions end.
9. The machine reports memory pressure: `deferred_low_memory` (the start waits; see below).
10. Otherwise: `started`.

A **failure** is a spawn error, an exit within 60 seconds of an auto-start, or the crash-loop guard tripping.
Three failures in a row hold the focus as `crash_loop` (kept across a daemon restart). A session alive after
60 seconds resets the run. The operator opening the focus (the app's `SessionSpawn`) clears the hold, the
failure count and the floor. The app reconnecting re-opens its sessions the same way (`SessionSpawn`,
`StartOrigin::Client`), so a reconnect also clears a crash-loop hold and the failure count of those focuses.

## Pacing

- **Boot.** Once the daemon's MCP bridge is configured, every eligible focus is queued in the file's order.
  Before that a start is `deferred_not_ready`: tried again after 3 seconds and counted against nothing.
- **Stagger.** One start every `stagger_secs` (default 3).
- **Memory.** Before each start the daemon reads the machine's memory pressure. While it is elevated, queued
  starts wait and are published as `waiting { count, low_memory }`; it is read again every 15 seconds and
  starts resume after 30 seconds continuously normal.
  - macOS: `kern.memorystatus_vm_pressure_level` (1 normal, 2 warning, 4 critical); 2 or more is elevated.
  - Linux: `/proc/pressure/memory` (`some avg10 >= 10.0` is elevated), else `/proc/meminfo`
    (`MemAvailable` under 10% of `MemTotal`).
  - Anything else, or unreadable: unknown, treated as normal (one log line per daemon run).
- **Nothing waits unseen.** Every queued focus is published with its own reason in the state frame (`waiting`
  on its entry: `low_memory`, `limit`, `staggering`, `not_ready`), including one never attempted (the memory
  hold and the stagger record no outcome). The aggregate `waiting.count` is the same queue. A focus queued
  behind a failed start's floor is told by its `floor` outcome instead.
- **Sweep.** Every 30 seconds after boot the daemon queues each eligible focus in the registry that has no
  session, is not queued, is not held or stopped by the operator, and has had no attempt for 60 seconds
  (trigger `sweep`). It goes through the same queue and policy, so it is still one start per stagger, still
  held by memory and the limit, and still obeys the floor. It exists so a missed trigger (a session that
  ended with no notice, a focus opted back in, an entry decided `already_running` that later exited) can
  never strand a focus. A focus opted back in is also queued at once.
- **Wake on notice.** A held Mother, PR, review or subscription notice that would wake an agent, for a focus
  whose session is down, queues that focus. The policy above still applies, so a storm of notices for an
  exited focus is at most one start per floor, and an opted-out, closed, stopped or crash-held focus is not
  started (its notice stays held). Once the session is up the held notice is delivered exactly once, with no
  user turn. A `Quiet` notice never starts a session.

Optional `config.toml` (read only; the daemon never writes or logs it):

```toml
[session_autostart]
max = 30          # 1-100
stagger_secs = 3  # 1-30
```

Values out of range are clamped, with one log line.

## The log line

Exactly one line per attempt: `session autostart` with `tag`, `trigger` (`boot`, `notice` or `sweep`) and `outcome`
(`started`, `already_running`, `deferred_not_ready`, `deferred_low_memory`, `floor`, `limit`, `crash_loop`,
`failed`, `not_eligible`, `opted_out`, `stopped_by_user`). Nothing else: no name, folder or error text.

## What the apps show

The daemon sends `session_autostart_state` to the verified Mac app only, after the welcome and on change (at
most once a second): `max`, `stagger_secs`, `waiting { count, reason }` (`low_memory`, `limit`, `staggering`,
`not_ready`), and per focus `eligible`, the last attempt, start, trigger and outcome, `held`, `failures`,
`next_attempt_after` and `waiting` (why this focus is queued and has not started; absent when it is not
queued). The Mac row's quiet line says it ("Waiting for memory", "Waiting to start: limit of 30 reached");
a daemon that predates `waiting` only gave the aggregate count, so a row could not name which focuses waited. It is never sent to a network peer, the uplink or a paired device. The phone sees only
what it always did: a session that is up, or not. It advertises `session_autostart_v1` in `welcome.features`.

`SendMessage` from one session to another is not mediated by the daemon. Auto-start helps only by keeping the
target's session up; the daemon cannot change that tool's error when a session is down.

Terminal-follow output for a session that is down is still dropped, and wakes nothing.

## Mixed versions

| App | Daemon | Result |
|---|---|---|
| old | new | The push has no `schema`, `cwd` or `keep_running`: the daemon keeps what its copy already has, adds nothing, and starts nothing new. |
| new | old | The old daemon ignores the new fields and never sends `session_autostart_state`; the app sees no `session_autostart_v1` and shows nothing. |
| new | new | As described. |
