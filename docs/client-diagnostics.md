# Client diagnostics: performance snapshot, schema v1

A phone app measures its own performance (main-thread stalls, composer latency, view render counts) and can
report it to the Mac daemon as a `client_diagnostics_report` frame. Numbers and closed values only: no free
text, no names, no content. Swift types: `ClientDiagSnapshot` and `ClientDiagnosticsReport` in NostromoKit.
Golden fixtures (the daemon's decoder, CD1, reads the same files): `tests/fixtures/client_diag/`.

Measuring is off until the operator turns it on. The Apple TV never measures or reports (the whole
`Diagnostics/` folder and the report frame are compiled out for tvOS).

## Frame

```json
{"type":"client_diagnostics_report","seq":7,"snapshot":{ ... }}
```

`seq` is a `UInt32` the sender counts up. `snapshot` is the object below.

## Schema v1 (S1-S9)

### S1: encoding rules

- Compact JSON, keys sorted, snake_case, integers and booleans only (no floats), so Swift and Rust agree byte for byte.
- A snapshot is at most 16 KiB encoded (`ClientDiagSnapshot.maxEncodedBytes`).
- Time is a duration, never a clock reading: the snapshot says how long, not when.
- Decoding ignores keys it does not know, at every level, and re-encoding drops them.

### S2: top level

| Key | Type | Meaning |
| --- | --- | --- |
| `schema` | int | `1` |
| `reason` | `periodic` \| `manual` | Why it was taken. |
| `window_s` | uint | Seconds the window has been measuring, at most 300. |
| `bucket_s` | uint | Seconds per `series` bucket: `5`. |
| `metrickit` | object \| `null` | S9. |

### S3: `app`, `os`, `device`

`app`:

| Key | Type | Rule |
| --- | --- | --- |
| `version` | string | `^[0-9]{1,4}(\.[0-9]{1,4}){0,3}$`, else `unknown`. |
| `build` | string | `^[0-9]{1,6}(\.[0-9]{1,4}){0,2}$`, else `unknown`. |
| `commit` | string | 7-40 lowercase hex characters (`BuildIdentity.isValidCommit`), else `unknown`. |
| `dirty` | bool | Uncommitted edits at build time; `false` when the commit is `unknown`. |

`os`:

| Key | Type | Rule |
| --- | --- | --- |
| `family` | `ios` \| `ipados` \| `unknown` | Other values read as `unknown`. |
| `version` | string | Same pattern as `app.version`, else `unknown`. |

`device`:

| Key | Type | Rule |
| --- | --- | --- |
| `model` | string | `^(iPhone\|iPad)[0-9]{1,3},[0-9]{1,2}$`, `simulator`, or `unknown`. Never the device's name. |

Decoding validates these again, so a snapshot that arrives from anywhere holds only closed values or `unknown`.
The fields are `public private(set)`: app code cannot change them after validation.

**Commit exception.** The commit check is hex only, so a 10-digit number (such as a phone number) passes as a
commit. This is deliberate and pinned by `DiagPrivacyTests`: the commit is written by the build script
(`scripts/build-identity.sh`), never typed by a person or read from the phone, and a real short git hash can be
all digits, so the validator is not tightened to require a letter.

### S4: `state`

| Key | Type | Meaning |
| --- | --- | --- |
| `thermal` | `nominal` \| `fair` \| `serious` \| `critical` \| `unknown` | Thermal state at snapshot time. |
| `low_power` | bool | Low Power Mode. |
| `memory_footprint_mb` | uint | The app's memory footprint. |
| `memory_available_mb` | uint | Memory the app may still use. |
| `foreground_s` | uint | Seconds in the foreground while measuring, in the window. |

### S5: `main_thread`

A watchdog stamps the main queue and records how long it took to run.

| Key | Meaning |
| --- | --- |
| `probes` | Stamps recorded. |
| `hangs_100ms`, `hangs_250ms` | Stamps that took more than 100 ms, more than 250 ms. |
| `max_ms` | Exact maximum. |
| `p50_ms`, `p95_ms` | Percentiles (see Decisions). |

### S6: `composer`

| Key | Meaning |
| --- | --- |
| `keystrokes` | Keystrokes measured. |
| `frame_p50_ms`, `frame_p95_ms`, `frame_max_ms` | Keystroke to next frame. |
| `update_p95_ms`, `update_max_ms` | Time spent in the update for a keystroke. |

### S7: `renders`

An array of at most 11 rows today (the recorder sends one per `DiagView`; 16 is the daemon-side upper bound for new views), one per view that rendered at least once, in a fixed order. Empty when nothing rendered.

| Key | Meaning |
| --- | --- |
| `view` | `chat_content`, `transcript_rows`, `composer`, `waiting_list`, `queue_list`, `focus_list`, `root_tabs`, `turn_card`, `chat_turns_changed`, `chat_deltas` or `other`. An unknown value decodes as `other` (the daemon reads the last three as `other` until it learns them). |
| `count` | Body runs in the window. |
| `peak_per_s` | Most runs of this view in any one second. |
| `mean_per_s_x10` | Runs per foreground second, times ten. |

### S8: `series`

Five equal-length arrays (60 values in v1), one value per `bucket_s` seconds, oldest first: `hangs_100ms`,
`main_max_ms`, `keystrokes`, `key_frame_max_ms`, `renders` (all views summed).

### S9: `metrickit`

The numbers MetricKit delivers (about daily), or `null` if none has arrived. When present it always writes every
key; a missing value is `null`: `period_h`, `hang_count`, `hang_max_ms`, `hang_total_ms`, `cpu_time_s`,
`launch_p50_ms`, `resume_p50_ms`, `scroll_hitch_ms_per_s`.

## On the iPhone

The app measures itself and shows the numbers; nothing leaves the phone unless the operator copies it.
Code: `iOS/Nostromo/Diagnostics/` (`DiagProbe`, `DiagController`, `MainThreadWatchdog`, `PhoneStateSampler`,
`MetricKitReceiver`) and `iOS/Nostromo/Views/PerformanceSettingsView.swift`.

**The switch.** Settings ▸ This iPhone ▸ Performance ▸ "Measure performance on this iPhone". Off by default,
kept in `UserDefaults`. Off: no timer, no display link and no MetricKit subscriber exists, and each probe costs
one locked boolean read. On: MetricKit is subscribed. On and the app in the foreground (scene active): the
watchdog and the phone-state sampler run too. Going to the background stops them and stops `foreground_s`;
coming back restarts them. Turning it off and on again starts a fresh window.

**What each number means** (the live summary shows the first four):

- *Composer p95 (frame)*: for a keystroke, the time from the text binding being set to the next display-link
  callback. This only approximates "the letter is on screen" (it is the time to the next frame callback, not to
  the frame being presented), but a slow composer shows up as a large number. `update_*` is the time the
  assignment itself took.
- *Main-thread hangs over 100 ms / 250 ms*: a timer asks the main queue to run a block every 100 ms (never more
  than one outstanding) and records how long it waited.
- *Redraws*: body runs per view, with the busiest second (`peak_per_s`). One line at the top of each view's
  `body` (`let _ = DiagProbe.render(.composer)`), for the views in S7. `transcript_rows` counts each row
  inside the chat's `ForEach`, so it is a row count, not a chat count: when any row changes it counts every
  row in the list. The rows are compared before they are drawn, so `turn_card` is the one that shows how
  many rows were actually rebuilt. `turn_card` counts `TurnCard` bodies that actually ran (both
  transcripts). `chat_turns_changed` is not a view: it counts each time the hosted chat published its turns,
  which happens at most once per 100 ms however many deltas arrive. `chat_deltas` is not a view either: it
  counts each turn delta the hosted chat applied, so beside `chat_turns_changed` it shows how many deltas
  each publish carried, and `turn_card` beside both shows how many cards one publish redrew.
- *Thermal state, Low Power Mode, memory*: sampled once a second.
- *MetricKit*: the numbers the system delivers about once a day (launch and resume medians, hang counts, CPU time,
  scroll hitch ms per s). Only numbers are read; call stacks are never read.

**Copy snapshot** puts the snapshot (pretty, sorted keys) on the pasteboard for 10 minutes, not marked
local-only, so Universal Clipboard pastes it on the Mac. "Show what is copied" shows the same text, not a
rebuilt preview. **Reset** clears the window.

**Signposts.** `OSSignposter(subsystem: "dev.nostromo.ios", category: "perf")`, always on and free unless
Instruments is recording: an interval `keystroke` (binding set to next frame) and an event `main-probe`
(main-thread delay of 100 ms or more). In Instruments, use the `os_signpost` instrument and filter to
`dev.nostromo.ios` / `perf`.

**Xcode Organizer.** TestFlight and App Store builds already send hang and CPU reports to Xcode Organizer
(Window ▸ Organizer ▸ Hangs); this switch is separate and needs none of that.

## Sharing with the Mac

Settings ▸ Performance has a second switch, **Share performance diagnostics with this Mac** (off by default).
Turning it on turns "Measure performance" on; turning "Measure" off turns sharing off. While it is on, the app
sends a `client_diagnostics_report {seq, snapshot}` frame (the snapshot above, `reason` `periodic`) every 5
minutes while it is in the foreground and connected, and at once when you tap **Send snapshot now** (`reason`
`manual`, at most once per 20 s).

- **Only to a primary that says so.** The app sends nothing unless `Welcome.features` lists
  `client_diagnostics_v1`. With an older primary the switch is disabled and the line reads "This Mac's Nostromo is
  too old to receive diagnostics".
- **Shown equals sent.** "Show what is sent" shows the frame's exact bytes (compact, sorted keys).
- **The answer.** The daemon replies `client_diagnostics_result {seq, outcome}`. The status line follows the reply
  whose `seq` matches the last report: "Delivered <time>" for `stored`; "The Mac is busy; trying again shortly" for
  `rate_limited` (the next periodic send then waits 60 s). With no reply in 10 s it reads "Sent, no answer yet";
  it never says "Delivered" without a reply.
- **The wire.** `client_diagnostics_report` is a paired-device verb (`OutboundPolicy.pairedDeviceTypes`), not a
  network verb. The scheduler is `DiagSender` in Kit; the iOS `DiagController` wires it to the 1 Hz phone-state
  beat, the scene phase and the store.
- **Out of scope.** Background sending, MetricKit stacks, and the Mac, Watch and Apple TV apps.

## Decisions worth knowing

- **Series values are `UInt16` and saturate per 5 s bucket.** `UInt16` halves the size (five series of 60 values is about
  3.3 KB at `UInt32`, so this is headroom, not a fit), and a 5-second bucket never nears 65535 of anything measured here. A
  saturated bucket reads as 65535, not as a wrapped small number.
- **A percentile is the top of a log-spaced bin.** Bins end at 0, 1, 2, 4, ... 4096 ms plus an overflow bin, and a
  percentile is the upper bound of the bin holding the nearest-rank sample, capped at the exact max. So `p50` and
  `p95` can read up to about 2x high (a 90 ms sample reports as 128). `max_*` is exact. The answer is
  deterministic for a given set of samples.
- **`mean_per_s_x10` counts renders made in the background but divides only by foreground seconds.** A view that
  keeps rendering while the app is backgrounded raises the mean; it is `0` when there were no foreground seconds.
- **`metrickit` always writes every key, `null` for a missing value,** so the shape never varies.
- **Unknown enum values.** `DiagReason` throws on an unknown value; the other enums fall back (`DiagThermal` and
  `DiagOSFamily` to `unknown`, `DiagView` to `other`). The daemon (CD1) will treat an unknown `reason` as `invalid`.
- **A clock that steps back** reads as an empty elapsed window (`window_s` 0), never a crash.

## On the Mac

The primary daemon (the one with a device hub) takes the report, keeps it briefly and serves it to local readers.

### The verbs

| Verb | From | Answer |
| --- | --- | --- |
| `client_diagnostics_report { seq, snapshot }` | A paired, active iPhone or iPad | `client_diagnostics_result { seq, outcome }` to that connection only. |
| `client_diagnostics_get { request_id, device?, history }` | A local peer (the Mac app, the CLI) | `client_diagnostics_resp { request_id, report }`, the value the MCP tool returns. |

`outcome` is one of `stored`, `rate_limited`, `oversize`, `invalid`, `unsupported_schema`, `not_allowed`. A primary
lists `client_diagnostics_v1` in `Welcome.features`; a phone offers "Send snapshot now" only while it does.

### The gate

- The report has no device field. The device id is the connection's, so a frame cannot name another device.
- Only `(Paired, Some(device_id))` of kind iPhone or iPad (`KindRules.may_report_diagnostics`) with an Active standing
  is stored. A Watch, Apple TV, unknown kind, revoked device or satellite is not. A report from a local process
  answers `not_allowed`.
- `network_policy` refuses both verbs for a network peer, `satellite_allowed` does not list them and `kind_allows`
  default-denies them for read-only kinds. Both reply frames are `LocalOnly`.
- Rate limit per device: a burst of 3, then one more every 20 s.
- Decoding is lenient (unknown keys are discarded), then validation: `schema` must be 1 (`unsupported_schema`); an
  unknown `reason`, `window_s` over 300, series of unequal length or over 300 entries, or more than 16 render rows is
  `invalid`; a re-serialized snapshot over 32 KiB is `oversize`. Identifiers that fail their S3 pattern become
  `unknown`.

### Retention

In memory only: the newest 12 snapshots per device and at most 8 devices (the device that reported least recently is
evicted first). Each is stamped with the Mac's receive time. A daemon restart empties it. Nothing is written to disk and
nothing is uplinked to a satellite or sent anywhere else. Logs carry only the device id, the outcome and the byte length.

### Reading it

- MCP: `nostromo.get_client_diagnostics { device?, history? }` (see `docs/mcp/tools.md`). Never includes the device's
  name, which is the operator's own text.
- CLI: `nostromo diag client [--device <id>] [--history] [--json]` prints one line per device, then the verdict
  lines; `--json` prints the tool's value. On a satellite it prints `Client diagnostics are kept on the primary.` and
  exits 1.

### Verdict thresholds

- **composer**: `insufficient` with fewer than 10 keystrokes (it says nothing about typing). Otherwise by
  `composer.frame_p95_ms`: `ok` at 50 or less, `sluggish` at 120 or less, `slow` above.
- **main_thread**: hangs per minute is `hangs_100ms` x 60 / max(`foreground_s`, 1), rounded. `ok` at 0, `hitching` below
  3, `hanging` at 3 or more, or whenever `hangs_250ms` is 1 per minute or more.
- **phone_constrained**: thermal `serious` or `critical`, Low Power Mode on, or `memory_available_mb` below 200.
- **likely**, the first rule that matches: `inconclusive` (composer `insufficient` and main thread `ok`);
  `app_rerender` (composer `sluggish` or `slow`, and the `chat_content` or `transcript_rows` peak per second is above 0
  and at least the largest `series.keystrokes` bucket); `phone_constrained` (the phone is constrained and composer or main thread is not `ok`);
  `app_main_thread` (main thread not `ok`); `app_unexplained` (composer not `ok`); otherwise `healthy`.

`age_s` says how old a snapshot is. To get a fresh one, send it from the phone: Settings > Performance > Send snapshot now.

## Privacy

No string in a snapshot is free text: each is a closed enum value or one of the four validated identifiers in S3
(`version`, `build`, `commit`, `model`). `DiagRecorder`'s public API takes numbers and enums only. The privacy
tests plant marker text in each identity slot, and in decoded input, and check it never comes out.
