# Keep the Mac awake for paired devices

When a Mac running `nostromd` idle-sleeps, a paired phone (or the primary) can no longer reach its sessions.
Keep-awake holds a macOS power assertion so the **system** stays awake while the **displays** sleep and lock as
usual. macOS only: the Linux primary compiles the module and reports `unsupported`.

## The rule

The daemon holds an IOKit assertion of type `PreventUserIdleSystemSleep` (the `caffeinate -i` kind) while ALL of
these are true:

1. **Lid**: the lid is open, or at least one external display is attached. A Mac with no lid counts as open. A lid
   state that could not be read (`lid_unknown`) counts as CLOSED unless an external display is attached.
2. **Power**: on mains (AC or UPS), or on battery at or above 50%. Hysteresis: once on battery below 50% it is
   released and taken again only at 55% or above, or on mains. The latch is updated on every evaluation, even
   while the switch is off.
3. **Paired**: at least one device can reach this Mac through this daemon (below).
4. **Enabled**: the switch is on (default on).

It never takes a display assertion (`PreventUserIdleDisplaySleep` / `NoDisplaySleep`), and never
`PreventSystemSleep`. A sleep the user asks for (Apple menu, power button, lid close with no display) is never
overridden: macOS does not let a `PreventUserIdleSystemSleep` assertion block a user-requested sleep or a
clamshell sleep, and Nostromo adds no other mechanism. Turning the switch off releases at once.

## Paired, per mode

- **Satellite** (`mode = "satellite"`): a satellite cannot see the primary's paired-device list. Paired means
  the uplink to the primary is configured: `[uplink]` exists, `url` is non-empty and the `token_path` file
  exists. A momentarily disconnected uplink still counts (the assertion is what lets it reconnect). So a
  satellite with an uplink but no phone paired on the primary still holds.
- **Primary on a Mac**: the device registry (`~/.nostromo/devices.json`) has at least one record that is not
  revoked (phone, iPad or satellite) AND the WebSocket listener is on (`ws_addr` is not `off`). A new pairing is
  noticed within 30 s; a revoke at once.

## How each fact is read

All FFI is in `src/data/keep_awake/macos.rs`; no crate was added (`core-foundation` was already a macOS dependency).

| Fact | Call |
|---|---|
| Power source | `IOPSCopyPowerSourcesInfo` + `IOPSGetProvidingPowerSourceType`: `AC Power` / `UPS Power` are mains, `Battery Power` is battery |
| Battery % | `IOPSCopyPowerSourcesList`, the `InternalBattery` entry's `Current Capacity` / `Max Capacity` x 100, rounded down. No internal battery (a desktop): no percentage |
| Lid | `IORegistryEntryCreateCFProperty(IOPMrootDomain, "AppleClamshellState")`. Property absent: no lid, treated as open. Any read failure: unknown, treated as closed |
| External displays | `CGGetOnlineDisplayList`, counting non-builtin ids. **Online**, not active: an asleep display is still online, and displays asleep is the state this serves |
| Assertion | `IOPMAssertionCreateWithName("PreventUserIdleSystemSleep", ...)` and `IOPMAssertionRelease` |

Every CF object is released and every pointer null-checked; a failed read becomes `unknown`, never a panic. A release that macOS refuses keeps the assertion id and is retried each tick (reason `assertion_failed`, status still `holding`).

**launchd context.** IOKit power reads, IORegistry reads and IOPM assertions need no privilege and work from a user
launchd agent. `CGGetOnlineDisplayList` needs the user's WindowServer session, which the `RunAtLoad` agent in the
GUI domain has. If it fails anyway (for example a daemon started from a non-GUI context), the display fact is
unknown and treated as "no external display" (so only an open lid qualifies), and it is logged once at `warn`
with the `CGError` code.

## Threads, the stalled-call bound and the supervisor

- The held assertion lives in a guard whose `Drop` releases it, so it is let go on every exit path, including a panic.
- Every platform call (IOPS, IORegistry, `CGGetOnlineDisplayList`, IOPM) runs on ONE dedicated thread, never an async
  worker; the first evaluation happens there too, so daemon startup never waits on it (the state is a closed
  `facts_unavailable` until it lands).
- A call that takes longer than **5 s** is treated as stalled: the daemon releases (fail toward not holding),
  publishes `facts_unavailable`, logs once, and does not queue another call behind it; the next tick tries again.
- If the platform thread panics (a read, a take, a release, or the `paired` check), a supervisor releases the
  assertion, publishes `stopped`, logs once and restarts the service after 1, 2, 4, 8, 16 s (five tries in a row;
  a good evaluation resets the count). After that it stays `stopped` until the daemon restarts, and says so.
- `set_enabled(false)` releases through the guard directly, so the switch works while the service is restarting
  or has given up (it answers `keep_awake_stopped` once it has given up, but the assertion is still released).
- The state is published when the decision or a coarse fact changes, or the battery percentage crosses a 5-point
  step, so a drain does not log or broadcast every percent (steps are debug-level).

## Polling, not notifications

The daemon re-reads the facts every **30 s**, and re-evaluates at once on a switch change and on a device-registry
epoch change (revoke, admin change), and at startup. IOKit run-loop notifications are deliberately not used: they
need a dedicated CFRunLoop thread and nothing here needs sub-30 s reaction, because macOS itself enforces the
safety cases. An unplug or a battery threshold can take up to 30 s to act on.

**Wake.** tokio's timer runs on the monotonic clock, which stops during sleep, so the first tick after a wake comes
within 30 s. The loop also compares wall-clock time each tick and logs a `debug` "woke" line. An assertion held
before a user-requested sleep is still held after the wake, which is correct while the facts still hold.

## The assertion dies with the process

An IOPM assertion belongs to its process: powerd releases it when the process exits (clean exit, crash or
`kill -9`). A restart therefore cannot leak one: the new process starts with none and takes its own if the facts
hold. The daemon also releases explicitly on SIGTERM/SIGINT before it kills sessions.

## Configuration

```toml
[keep_awake]
enabled = true   # default; false = this Mac sleeps as usual
```

The Mac app's **Settings ▸ Daemon** switch ("Keep this Mac awake for paired devices") writes this same key through
the daemon (`keep_awake_set`: the file first, keeping other keys and comments, atomic 0600; then it applies live).
If the file cannot be written nothing is applied and the app is told `keep_awake_save_failed`. A hand edit of the
key still needs a daemon restart, like every other key. The line under the switch shows the daemon's reason.

A value that is not `true` or `false` is warned about and replaced by the default.

## Environment

- `NOSTROMO_KEEP_AWAKE=off` forces keep-awake off (the daemon never asserts and reports `unsupported`). No value
  can force it on. It is logged at startup. The two tests that spawn `nostromd` set it.
- `NOSTROMO_QA_DAEMON=1`: the QA daemon never asserts.

## Seeing it

```
$ pmset -g assertions
   pid 612(nostromd): [0x0000...] 00:12:31 PreventUserIdleSystemSleep named: "Nostromo: keeping this Mac reachable for paired devices (displays still sleep)"
```

There is never a display assertion from Nostromo.

## Diagnostics

`nostromo.get_daemon_diagnostics` includes (key omitted when the daemon runs no service):

```json
"keep_awake": { "enabled": true, "status": "holding", "reason": "holding", "power": "mains", "battery_percent": 82 }
```

`status` is `holding` / `not_holding`. `reason` is one of `holding`, `switched_off`, `unsupported`,
`no_device_paired`, `lid_closed`, `battery_low`, `facts_unavailable` (IOKit could not say mains or battery %, or a platform call stalled), `lid_unknown`, `stopped` (the service
panicked and is restarting, or gave up) and `assertion_failed` (macOS refused a take or a release; retried each tick). `power` is `mains`, `battery` or `unknown`;
`battery_percent` is omitted when there is none.

## Privacy and scope

The state frame (`keep_awake_state`) is closed vocabulary only, goes to local peers only (never a network peer,
never the uplink) and has no topic. `keep_awake_get` / `keep_awake_set` are for the verified Nostromo app only.
`keep_awake_v1` is advertised in `Welcome.features` to local peers. Nothing device-facing changed.

## Operator's by-hand checks

On a Mac, with real hardware (none of these run in tests; no test takes a real assertion):

1. `pmset -g assertions` shows the Nostromo `PreventUserIdleSystemSleep` line while a device is paired, the lid is
   open and you are on power; never a display assertion.
2. Close the lid with no external display: the assertion is released within 30 s (`lid_closed` in Settings ▸ Daemon).
3. On battery drain below 50% it releases; it takes again only at 55% or on power.
4. Turn the Settings switch off: the assertion is gone at once; on: back within a moment.
5. Make `config.toml` unwritable and flip the switch: the switch snaps back and a line says the setting could not be saved.
6. Revoke the last device: released at once (`no_device_paired`).
7. VoiceOver reads the status line as the switch's help and announces a change politely.

## Known, shared-helper behaviour (not changed here)

`write_private_atomic` uses a fixed temp name, forces mode 0600 and replaces a symlinked config with a regular file;
`set_keep_awake_enabled` fails (with a message saying so) when `keep_awake` is written as an inline table.
