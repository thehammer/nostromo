# Device kinds: one table

Every decision the daemon makes from a device's kind is read from one place:
`DeviceKind::rules()` in `src/ipc/devices.rs`, which returns a `KindRules` row. No kind is
decided anywhere else. `is_satellite`, `is_device`, `can_hold_act` and `is_phone_or_ipad` are thin
wrappers over it.

Kinds: `iphone`, `ipad`, `watch`, `satellite`, `appletv` (wire word `appletv`), and `unknown` for any
word a newer daemon adds (read as `unknown` and written back unchanged).

## The fields

* `listed`: shown in device lists, revocable, last-seen, shown a tier. iphone, ipad, watch, appletv.
* `may_hold_act`: may be raised to Act. iphone, ipad, watch. Never appletv (its tier is fixed at
  View: a rule, not a missing button), satellite or unknown.
* `transport`: how the kind reaches the daemon. `WebSocket` (iphone, ipad), `WatchHttp` (watch),
  `Uplink` (satellite), `TvHttp` (appletv, `/v1/tv/*`), `None` (unknown). Admission on the
  WebSocket listener, on `/v1/watch/*` and on `/v1/tv/*` reads this.
* `may_mint_watch_pairing`: may mint a watch pairing code, and is a valid companion. iphone, ipad.
* `may_receive_approval_cards`: may be sent approval cards. iphone, ipad, watch.
* `read_only`: refused every state-changing verb whatever its tier (`peer::kind_allows`). appletv,
  unknown. It may subscribe, read the lists and unpair itself.
* `wrist_limits`: the narrower approval limits (`deny_only_for`), no decision answers, no queue
  edits. watch.
* `may_send_messages`: may send messages and pictures to a session and is named as the sender.
  iphone, ipad.
* `may_answer_decisions`: may answer an open decision. iphone, ipad.
* `may_start_sessions`: may ask what a new session can be started with and, with Act, start one on a
  personal Mac that accepted it (`docs/new-session-from-devices.md`). iphone, ipad.
* `may_see_changes`: is sent each Mac's open PRs (`changes_device_state`) and may say it is looking
  (`changes_watch`), at either tier (`docs/authored-prs.md`, "On a phone or iPad"). iphone, ipad.
* `may_report_diagnostics`: may send a numbers-only performance snapshot (`client_diagnostics_report`,
  `docs/client-diagnostics.md`). iphone, ipad.
* `label`: the word the CLI uses: "iPhone", "iPad", "Apple Watch", "Mac", "Apple TV", "Device".

## How to add a kind

Add a variant to `DeviceKind` and a row to `rules()`. The `match` is exhaustive, so the compiler
finds every place that needs the new kind; the table test in `src/ipc/devices.rs` fails until the
row's cells are written down there. Give a new transport its own `KindTransport` variant and read
it where admission reads the others. An `appletv` record is made by exactly one path: a TV
request approved on the primary (see [device-tv.md](device-tv.md)).
