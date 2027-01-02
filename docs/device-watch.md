# Apple Watch devices

A paired Apple Watch is **its own device**: kind `watch`, its own bearer token, its own row in `nostromo device list`
and in the Mac's Devices window ("Apple Watch"). It is paired **through the iPhone**. On the View tier it shows what
needs the operator; once it **holds Act** (its own Secure Enclave key, granted in the same three steps as a phone's) it
is a full approving device for requests that fit a wrist, and a Deny-and-hand-off device for everything else (see
[Act for a watch](#act-for-a-watch)).

The same listener serves one more HTTP request for a phone or an iPad, the Siri and Shortcuts summary:
`POST /v1/voice/summary` ([device-voice.md](device-voice.md)). Same surface and rules, another path.

## The platform constraint

A watchOS app may use HTTP(S) through `URLSession`; WebSockets and every other low-level connection are blocked
(Apple TN3135). The device listener speaks only WebSocket, so the watch gets an **HTTP path on the same listener and
port** as the phone's `ws://` (`ws_addr`, default `127.0.0.1:47101`). A watch request goes through the paired phone
over Bluetooth, else a known Wi-Fi network, else the watch's own cellular link; the primary is not opened to the
internet for it.

**What stays the same as `ws://`:** no new port, no new bind, no new interface. Whatever can reach the phone's `ws://`
(the home LAN, the VPN) can reach the watch path, and nothing else can.

**HTTPS on the same port.** The listener also serves TLS on that port, chosen by the connection's first byte
([device-tls.md](device-tls.md)): `https://<host>:<port>/v1/watch/…` reaches exactly the same paths, pinned to the
daemon's key. `POST /v1/watch/pair` and the phone's `device_watch_pairing` answer carry `"pin": "sha256/…"` when the
key is loaded (information only: the watch takes its pin from the phone over WatchConnectivity). Plain HTTP keeps
working until `[devices] require_tls = true`; then a plaintext request from the network is answered `426 Upgrade
Required` with `{"error":"tls_required"}` before it is parsed (loopback is exempt).

## The `watch` kind

The full per-kind table (what each kind may do, and how to add a kind) is in [device-kinds.md](device-kinds.md); the predicates below are thin wrappers over it.

`DeviceKind` is `iphone`, `ipad`, `watch`, `appletv`, `satellite`, and `unknown` for any kind a newer daemon adds. The original
word of such a record is kept in `devices.json` and written back unchanged, so an older daemon that rewrites the file
does not erase a newer daemon's kind. Two predicates replace the old "not a satellite" test:

* `is_device()`: the kinds the per-kind table lists (`listed`): iphone, ipad, watch and appletv. Listed, revocable,
  last-seen, read through the sharing rules.
* `can_hold_act()`: iphone, ipad **and watch**. A watch is raised, confirms, is accepted per Mac, withdrawn and revoked
  exactly as a phone (below). A satellite or an unknown kind is refused with "Only a paired phone, iPad or Apple Watch
  can hold Act."
* `is_phone_or_ipad()`: iphone and ipad only. The kinds that hold a WebSocket session, that a WebSocket `Pair` makes,
  and that may mint a watch pairing (`device_act_pair_watch`): a watch never adds another watch.

`unknown` may be listed and revoked and nothing else: it is never admitted as a phone, never sent a card, never
raised, never replaced by a pairing. A pairing replaces a record of the **same kind** only.

## Pairing a watch through the phone

1. On the phone (it must **hold Act**), the user asks to add a watch. The phone signs and sends
   **`device_act_pair_watch { nonce, proof }`** with its Act key: kind word `pair_watch`, empty host and tag, body =
   `nonce` (16 or more random bytes, base64url, chosen by the phone). A stolen phone token alone cannot mint a second,
   durable device: only a phone that holds Act can.
2. The proof is checked like any Act verb: standing (`revoked`), Act (`not_act`), shape (`malformed`, including a
   proof id already used), signature (`bad_proof`), freshness, 60 s (`expired`, `clock_skew`), and a rate of six
   requests a minute per phone (`rate_limited`). A refusal is a `device_act_result` to that connection. A proof id is spent
   once its signature verifies, **before** the rate check, so a request refused for rate stays refused when replayed.
3. The answer, to that connection only, is **`device_watch_pairing { request_id, code, expires_at_ms, addresses, port }`**:
   a fresh code from the pairing table, **locked to a watch**, single use, valid 5 minutes, five wrong attempts. At
   most one is open per phone: a new request cancels the previous one. The phone is the issuer: it hears
   `device_pair_outcome` (kind `watch`) when the watch redeems, or when the code expires or is cancelled.
4. The watch redeems the code over HTTP (`POST /v1/watch/pair`). A code locked to a watch is refused over a WebSocket
   `Pair` (any kind) as "not a valid code". A code minted by a Mac (`DevicePairStart`, not locked) can also be redeemed
   over HTTP as a watch: the fallback of typing the Mac's code on the watch.

`addresses` is what the watch should try, in order: the configured `pair_host`, then, when the listener is bound to an
unspecified address, every non-loopback, non-link-local IP of this host's interfaces (IPv4 first); when it is bound to
a specific address, that address only. The same list is in every `/v1/watch/…` answer so the watch can refresh it.

A watch's token is **not** accepted on the WebSocket listener (`Unauthorized not_paired`, close 4001): a watch has no
live session, only the HTTP endpoints below.

## Through the phone

The watch app makes no network request of its own. It hands the iPhone app the exact request (path, headers, body
bytes) over WatchConnectivity; the phone sends it with its own session, pinned to the primary's key, and hands back
the exact status, body, `Retry-After` and `Content-Type`. The primary sees an ordinary watch request from the phone's
address. **The watch needs its phone for fresh data.**

**What the phone relays.** `POST /v1/watch/pair` (`Content-Type`, `Accept`) and `POST /v1/watch/snapshot` (those and
`Authorization`); request body at most 64 KiB, no CR, LF or NUL in a header value, answer at most 1 MiB. A request
that breaks these is refused on the phone before a byte reaches the primary.

**Size.** WatchConnectivity carries only about 64 KB in a message (not measured on hardware), and the reply holds the
body in base64, about a third larger. The phone passes on at most 60 KiB of encoded reply, so a snapshot of up to
about 45 KiB. The primary keeps a watch's snapshot under that ([cut for the watch](#cut-for-the-watch)). Should a
larger one arrive all the same, the phone does not cut it: it answers `tooLarge` (and puts that word in the application context,
for a queued request), and the watch reads "Too much to show here yet".

**What the phone can and cannot do with the watch's token.** The phone sees the watch's bearer token in flight, in
each snapshot request. That token grants only the watch's reads, a subset of what the phone already reads, and it
cannot act: acting needs the watch's Secure Enclave key, which never leaves the watch. The phone adds nothing to a
request, changes nothing, never signs for the watch, never logs it, and does not keep the token. A request queued
while the phone is away is held, token included, by WatchConnectivity until it is delivered; the watch keeps at most
one queued, and cancels it when the watch is no longer paired.

**What is stored where.** After each successful snapshot the phone puts that response body in the WatchConnectivity
application context. The system stores a copy on both the iPhone and the watch until it is replaced.

* **What it holds:** the session and job lists, host details, what is waiting on you and, while a raise waits for its
  confirm, the Act offer (grant id and challenge). No token.
* **Protection:** the system's default for WatchConnectivity. The app does not control the protection class.
* **Cleared:** on the phone when the primary answers that the watch is revoked or unknown, or when the phone unpairs
  or pairs again. The watch's copy is replaced by the phone's next update, so it lasts until that arrives. A watch
  revoked while it asks for nothing is cleared at its next request.

This is accepted on purpose for now: it is only what the watch would have fetched. The challenge does not need to be
in the stored copy (confirming also takes the watch's Secure Enclave key, and a live snapshot carries the offer);
leaving it out means the phone rewriting the body, which it does not do yet.

**What the watch shows.** A request the phone has not answered within 5 s, or a phone that is not reachable, reads
"iPhone not reachable"; a primary the phone cannot reach reads "Can't reach Nostromo". Either way the last list stays,
marked "as of <time>" once it is over a minute old. With the phone away the watch queues a snapshot request
(`transferUserInfo`, at most one a minute) so the answer is waiting at the next open. Whether a locked phone in a
pocket answers live has not been measured. With the app open and the phone reachable, the screen shows "as of" but
does not refresh on its own: a refresh happens when the app comes to the front, the phone's reachability changes or
the phone [wakes it](#the-iphones-wake).

**The list.** What needs you, grouped by host, red first, then amber, oldest first
(`NeedsYou/WatchNeedsYou.swift`). The number is `push_waiting.badge` and the rows come only from `push_waiting`; the
other frames lend a focus label, a Mother job's reason and the host's kind. Red (a filled mark) is a waiting approval;
amber (an outlined mark) is anything else. A session with a counted problem turns its host and the whole list red,
with no number if nothing waits. An approval row says "Waiting for approval: answer it on your iPhone or <host>" and
has no control. A work host, or a satellite of unknown kind, gets fixed words and "Details stay on <host>.". No
prompt, view name, job title, repository or PR reference is drawn. When the system hides private content, names and
reasons are redacted and counts stay. A satellite the watch has heard of that the primary no longer lists reads "not
heard from" with when it was last seen. With no `push_waiting` frame the count is unknown: no number, and no host
says "nothing waiting". Tapping a notification opens the list at its host.

**More than fits.** When the count is higher than the number of items the snapshot lists, the list ends with "N more on
your iPhone" (N counts items, not rows), and a host with no rows reads "<host>: see your iPhone", never "nothing
waiting". The list is then at least amber, and a host's reviews row reads "At least N reviews waiting".

**A held approval the list can't show.** The primary puts an approval in `push_waiting` only for a watch that may
answer it, but the snapshot's `approval_pending` counts it anyway. A host with a count above zero and no approval row
reads "<host>: approval waiting, see iPhone" and is red, as is the whole list; the count makes no row and adds nothing
to the number, and no tool, label or text comes from it. A host not heard from keeps that line, and stays red.

**For the complication.** After each successful snapshot the watch writes `summary.json`
(`{count, state, as_of_ms}`, `count` left out when unknown, `state` one of `red`, `amber`, `quiet`, `unknown`) to its
app group, beside `roster.json` (the satellites heard of: name, kind, last seen). Both are removed when the watch is no
longer paired. `unknown` means there was no waiting list and nothing else to go on: a reader must **never** show it as
all clear. `NeedsYouRule.state` gives the state from the waiting list and the sessions; a held approval makes it `red`,
and a missing waiting list turns `quiet` into `unknown`.

**The complication** (`iOS/NostromoWatchWidgets`, all four accessory families and the Smart Stack) draws what Kit's
`ComplicationState` makes of that file: a count beside a filled (red), outlined (amber) or dashed (quiet) circle, a
clock once the data is 30 minutes old, and "–" with no file, when unknown, or after an hour. Its timeline already holds
those two instants. The watch app reloads it only when what it shows would change (`ComplicationReloader`) and asks to
be woken about every 15 minutes to fetch a snapshot through the iPhone; watchOS decides when that happens, and with the
phone out of reach nothing is written. Tapping opens the app. It has no buttons or intents and no names.

**Expected reloads.** New data that looks the same as what the face shows asks for no reload. The face was built from
the data it was last reloaded with, so about every 30 minutes the next wake reloads it even when nothing changed: up
to about 48 reloads a day if watchOS grants every wake, plus one for each change of count or state. The clock can show
briefly when that wake is late.

**A locked watch.** The credential can't be read while the watch is locked. A wake then changes nothing: the pairing,
`summary.json`, `roster.json` and the face stay as they were, and the next wake or activation reads again.

## The iPhone's wake

The iPhone can ask the watch app to refresh when something changed, without waiting for the 15-minute refresh.
**This is unmeasured: it has not been tried on a real watch** (the Simulator does not support complication transfers).
Apple does not say whether the fast transfer works with a WidgetKit complication. Until [the check](#checking-it-on-a-watch)
passes, treat it as not working and do not build on it.

**The message** is `{"refresh": true}` and nothing else: no count, name, time or id. The watch then runs the same
snapshot fetch as a background refresh, over the same relay, and schedules nothing. Wakes that arrive while one is
running join it. A locked or unpaired watch does nothing.

**How it is sent.** Only if a watch is paired and has the app. With the complication on the active face and transfers
left, `transferCurrentComplicationUserInfo`, which Apple budgets at 50 a day; otherwise `transferUserInfo`, which the
system delivers when it chooses. An undelivered wake is withdrawn before the next is sent, so at most one waits.
`sendMessage` is not used: it does not wake the watch.

**When** (`NeedsYou/WatchNudge.swift`, `WatchNudger`):

* A live `push_waiting` differs from the live one before it in its items or badge. The first answer after a launch is
  compared with the saved list, and the saved list itself never sends.
* So the iPhone app has to be running and connected to learn of a change. This adds nothing while it is not.
* At most one wake every 5 minutes. A change inside the gap is sent once at its end if the app is still running.
* A wake still waiting for the gap is dropped if the watch has fetched a snapshot since the change.

**Finishing on the watch.** Deliveries (the phone's snapshot in the application context, and the wake) launch the
watch app for a **watch connectivity** background task. The app waits until the session is active and
`hasContentPending` is false (at most 5 seconds), then for any fetch, so `summary.json` is written and the
complication reloaded before the task ends. This also completes the 15-minute refresh when the phone was not reachable
then: the request is queued, and the answer arrives later as the application context.

**The record.** The iPhone keeps the last 20 wakes in `UserDefaults`: when each was sent, which way, the transfers
left after it and how many seconds later the watch asked for a snapshot ("no request" after 15 minutes). Times and
counts only. The watch reports nothing: the phone sees the request it relays. It is cleared when the phone unpairs or
is revoked.

**Settings ▸ Performance ▸ Watch refresh** shows whether the complication is on the active face, the transfers left
today and the recent wakes. "Test in 20 seconds" sends one wake after that delay, whatever the 5-minute gap, asking
for background time so the phone can be locked first.

### Checking it on a watch

1. Install on iPhone and watch. Put the Needs you complication on the active face. Do not open the watch app again.
2. Settings, Performance, Watch refresh: note "on the active face" and the transfers left.
3. Ten times over a day: tap "Test in 20 seconds", lock the phone, lower the wrist. Do at least three with the phone
   in a pocket.
4. Read the list. **Pass:** at least 8 of 10 show a request within 2 minutes, and transfers left goes down.
5. If the count stays at 0, or most say "no request", it failed. Say so before the next job is queued.

A "request" is evidence, not proof: the watch's own 15-minute refresh, opening the watch app, or a request it had
queued earlier can also be the one that arrives after a wake.

## The HTTP surface

HTTP/1.1, one request per connection, `Connection: close`. Responses are JSON with `Cache-Control: no-store`.
`ws::serve` peeks at the request head (never consuming it, within the handshake timeout, 10 s by default): a request
whose target starts with `/v1/watch/` and that has no `Upgrade` header is handled here; **everything else goes to the
WebSocket handshake exactly as before.** The parser is small and strict (ASCII, CRLF, no continuation lines).

| Rule | Answer |
|---|---|
| any `Origin` header (a browser) | 403 `origin` |
| target other than `/v1/watch/pair`, `/v1/watch/snapshot`, `/v1/watch/attach`, `/v1/watch/act` | 404 |
| method other than `POST` | 405 (`Allow: POST`) |
| `Transfer-Encoding` present, or a malformed or repeated `Content-Length` | 400 |
| no `Content-Length` | 411 |
| body over 64 KiB | 413 |
| `Content-Type` other than `application/json` | 415 |
| header block over 8 KiB | 431 |
| the request not complete within the handshake timeout | connection cut |

Authentication is `Authorization: Bearer <token>`, never a query string, checked with the same registry lookup as the
WebSocket path. Unknown or missing token: 401 `{"error":"unknown"}`. Revoked: 401 `{"error":"revoked"}` (the watch shows
"removed"). A valid token of a kind other than `watch`: 403 `{"error":"not_a_watch"}`. Unauthenticated requests (pair,
and a bad token) count against the same per-address upgrade limiter and unauthenticated slots as a WebSocket upgrade;
an authenticated watch has **two budgets**: 30 reads a minute (`/v1/watch/snapshot` and `/v1/watch/attach` together,
`REQUESTS_PER_MINUTE`) and, separately, 30 actions a minute (`/v1/watch/act`, `ACT_REQUESTS_PER_MINUTE`), each 429 with
`Retry-After` past its limit, so polling can never make the watch's own answer a 429. An address already over the
unauthenticated limit is refused (429) **before** the token is looked at, so a guesser at the limit cannot tell a right
token from a wrong one. A refusal fails safe: a 429 dispatches nothing, the request stays held, and the Mac (or a
phone) can still answer it. A reply has a write deadline (the handshake timeout): a client that never reads is cut.

### `POST /v1/watch/pair`

No token. Body `{"code": "…", "name": "…"}`. The kind is **forced to `watch`**: a `kind` in the body is
ignored. The name is the **daemon's**: every watch is named "Apple Watch" (made unique: "Apple Watch 2"), whatever the
client sends in `name`. 200:
`{"device_id", "token", "primary": {"name", "port", "addresses": […]}}`. The token appears in this one response and
nowhere else; it is never logged. Refusals: 400 `{"error":"invalid"}`, 410 `{"error":"expired"}`, 429 from the limiter.
Wrong attempts count against the code as on the WebSocket path.

### `POST /v1/watch/snapshot`

A watch's token; body `{}` (reserved). The daemon runs the device's ordinary paired session in a **snapshot-only
mode**: the same `handle_client` path a WebSocket connection uses, under `PeerTrust::Paired` for that device id, with
the phone's `Hello` and `Subscribe` and the start-up focus and session list requests. It collects everything the
session writes **until its replay is complete** (the session returns, which closes the in-memory stream; no sleep) and
never enters the broadcast loop. It updates the device's `last_seen_at` like a connect. A snapshot that does not
complete within 30 s is abandoned (its session task is aborted) and answered 503 `{"error":"snapshot_unavailable"}`. 200:
`{"v": 1, "as_of_ms", "features", "addresses", "frames": […]}`.

**What the primary itself holds.** The primary's own Mother jobs and held approvals are broadcast live with no host, so
a phone hears them as they change and they are not in the connect replay. A snapshot adds their *current* state: the
job list (`mother_jobs`) and, per focus, the count of approvals held for a human (`approval_pending`). Each is written
through `broadcast_bytes`, the one function every live frame to a device goes through (topic, trust gate, sharing rule,
redaction), so there is no second copy of the filter: a built-in's held approval is only the count a phone gets, and a
withheld session's job is as a phone sees it.

**Disclosure by construction.** Every frame in a snapshot is one the same device would have been sent, over its
WebSocket connect replay or live (same `outbound` filter, same sharing rules): work hosts stay counts and fixed
phrases; withheld sessions stay agent and host only. What the watch never reads is then cut
([cut for the watch](#cut-for-the-watch)). A frame type not on `WATCH_SNAPSHOT_FRAMES` is dropped:

`mother_jobs`, `session_list_resp`, `focus_list_resp`, `focus_registry_updated`, `approval_pending`,
`decision_request` and `decision_resolved` (a satellite's only), `hosts`, and the watch's own `device_act_state` and,
while a raise waits for its confirm, `device_act_offer` (what a phone is told right after `Welcome`; the watch needs
the grant id and challenge to confirm), and `push_waiting` (below). A watch ignores any frame type it does not know.

#### Cut for the watch

The phone can hand the watch only about 60 KiB, and a busy primary's full replay is many times that, so a watch's
snapshot (and only a watch's: phones, iPads, Macs and TVs are sent what they were before) is cut to what
`NeedsYou/WatchNeedsYou.swift` reads (`src/ipc/watch_trim.rs`). Keys are only removed, or a string cut or emptied, so
no frame changes shape and nothing is added:

| Frame | What the watch is sent |
|---|---|
| `mother_jobs` | the jobs waiting on the operator (`awaiting`, or named by a waiting item), each as `id`, `state`, `paused_reason`, `activity`; no title, question or any other text |
| `session_list_resp` | the sessions with a counted problem (they turn the list red) |
| `focus_list_resp`, `focus_registry_updated` | every focus as `tag`, `display_name`, `agent_name`, `is_built_in`, `label` |
| `decision_request` | `host`, `tag`, `request_id`, with an empty `prompt` and no `choices` or `detail` |
| `approval_pending` | the counts above zero |

The other frames are unchanged. A host keeps its frame when its list is empty. Names and labels are cut at 120
characters (a row draws 60 of a label).

**If it is still too big** (56 KiB as the phone would relay it, base64 in JSON): `push_waiting.items` lists as many
items as fit, one for each host that has any (an approval if it has one, else its oldest), then approvals, then the
oldest. `badge` stays the true total, so the watch says how many more there are (see "More than fits" under "Through the phone"). Only the jobs
and focuses of the listed items are then sent, one problem session per host and one approval count per host. The phone's `tooLarge` refusal stays
as the last guard.

**`push_waiting`: "Waiting on you".** The snapshot ends with exactly one `push_waiting {items, badge}` frame
(`badge == items.len()`, unless it was [cut for the watch](#cut-for-the-watch)), appended after the session's frames: the push engine's list for **this watch**. The phone's
app-icon badge (Sessions + Jobs + Reviews tab badges) is the count of its own `push_waiting` list, and a watch has no push
registration, so asking the engine as a device would give the wrong list (no approvals, default switches). Instead the
engine runs the **same single filter** a phone's list goes through, for the watch:

* every sharing and eligibility check uses **the watch's own device id**, so the watch is never told more than the
  watch may see; an item the companion phone may see but the watch may not is absent, and a work host's items keep
  the phone's redaction;
* **approval items are always eligible by capability** (a watch build decodes the `approval` kind);
* the **notification kind switches** are those of the watch's *companion*, the phone whose
  code paired it, when that phone has a push registration. The wrist count then equals that phone's app-icon badge at
  the same moment for every item the watch itself may see. Differences, by design: while a host's uplink is down the
  phone keeps the approvals it already tracked from it, but the watch, which has no such history, is told none from that
  host until it settles; approvals count for the watch only once it holds Act **and** the host's last report accepts it,
  so a read-only watch, or a host that does not accept it, shows fewer approvals than the phone (which always holds
  Act); and an old phone build with approvals switched off counts fewer than the watch (the watch is forced to
  approvals on). Without a companion (a Mac-minted code, a revoked phone, a phone that never registered for push) the
  defaults a fresh phone registration gets apply.

The companion is recorded on the watch's `devices.json` record as `companion` (the phone's device id; absent for a Mac
code and for every phone, iPad and satellite). Revoking the phone does not revoke the watch and does not clear the
field; a revoked or missing companion reads as "use defaults". An older daemon that rewrites `devices.json` drops the
field, and the watch then falls back to the defaults.

Computing the list is read-only for the push engine: it does not enter the engine's live map (which drives live pushes
to open connections) and does not touch the sent log. When push is not running a phone is answered nothing either, so
the frame is omitted and the watch shows "–". Item fields are the phone's: `item_ref`, `kind`, `host` (a host label),
`ref?`, `may_answer?`, `agent_class?`, `since?`, `deadline?`, `request_id?`, `tag?`.

**What the wrist count covers.** The phone's app-icon badge is the count of the primary's `push_waiting` list for
that phone: the Sessions, Jobs and Reviews tab badges together (`TabBadges.sessions`, `.queue` and `.perri`). The
snapshot's `push_waiting.badge` is that count computed for the watch as above, so the wrist count equals the phone's
app-icon badge at the same moment for every item the watch itself may see (see the differences above: a read-only
watch or a host that does not accept it shows fewer approvals, and a host whose uplink is down is not counted). It
**includes** reviews (`review` items): PRs waiting for the operator's review that the list holds. PRs the operator
approved that only drew replies (the Perri queue's Approved, replies group) are in no badge or count. An approval the
list leaves out is not in the count either, though the watch still says it from `approval_pending` (see "The list"
above). No transcripts, pane content, approval cards, Fred, Teri, mail, calendar or PR text. Nothing of a snapshot is
logged: only a count of frames.

### `POST /v1/watch/attach`

A watch's token; body `{"host": "kobe", "tag": "…"}` (both strings of 1 to 255 bytes, else 400 `malformed`). The
primary runs **the routed attach a phone's `session_attach {host, tag, approval_cards: true}` gets**, under the watch's
own device id: the same requester rules, the same router (personal hosts only, a published tag only, the attach rate),
the same satellite (which decides the gate and the cards per device and per kind, `deny_only_for(Watch, …)`), and the
same primary checks on every card (the device holds Act now, the host's last report accepts it, `card_safe`, and the wrist rule again, below). It holds
the attach until the host's **end-of-replay marker** arrives, detaches, and answers 200
`{"v": 1, "as_of_ms", "complete", "frames": […]}` with only `WATCH_ATTACH_FRAMES`:

`session_device_gate`, `session_approval_card`, `session_approval_stall`, `session_question_state`, and the refusals
`session_attach_refused` and `host_unavailable`.

**No transcript turns, no tool output, no pane content.** The marker is an uplink envelope,
`{"uplink": "replay_end", "id"}`, that a satellite sends only for a routed request that asked for it
(`"replay_end": true` on the `request` envelope, absent otherwise, so an older satellite reads the request as before).
It follows the attach's snapshot and its first Act frames on the same uplink, so every reply ahead of it is already in
hand: completion is deterministic, no sleep decides it. It is never a `ServerMsg`, so no device, peer, snapshot or
broadcast can be sent it. A refusal completes the attach too. `ATTACH_LIMIT` (5 s) is a ceiling only: what arrived is
answered with `"complete": false` (an older satellite never sends the marker). Nothing of an attach is logged but a
count of frames.

**Cards only after the marker.** A card is given to the watch only from an attach whose host has sent the marker
(only a daemon that knows the wrist rule sends it). A host that has not sent one by the first read's ceiling is taken,
for the rest of that lease, as one that never will: every later read of the lease answers **at once**, `"complete":
false`, with no cards (it never waits the 5 s again). If such a host sends a marker later after all, the lease is read
as any other from then on.

**The wrist rule again, on the primary.** Before a card is given to a watch, the primary runs the same rule function
the host ran (`card_fits_a_wrist`, the wrist row of `deny_only_for`) on the card's own content. A card the host offered
with Allow that does not fit is given **Deny-only, `wrist_limit`**, every other field as the host sent it (`deny_only`
is outside the digest, so no signed field changes; the watch still shows the text and can Deny). The primary keeps the
`(card id, digest)` of each card it gave the watch with Allow, for as long as that attach's lease is open; it refuses a
watch's `allow_once` for any other card or digest `deny_only` (a closed refusal that already exists), final like every
refusal, **never forwarded** to the host. A Deny is unaffected, and so is every phone.

**The lease.** The attach is not one-shot: it stays open for `ATTACH_LEASE` (120 s) after the watch's last read of
that focus, at most `MAX_LEASES_PER_WATCH` (4) per watch (a fifth focus closes the one read longest ago). A later read
of the same focus reads the open attach and asks the host to look again (`{"uplink": "look", "id"}`, answered by
another marker); it never re-attaches. Meanwhile the Mac shows the watch as present on that session, for up to 2
minutes after its last read, and the primary holds the latest card content of the attach in memory for that time
(never on disk, never logged).

### `POST /v1/watch/act`

A watch's token; the body is **exactly one Act verb**, as the phone sends it, of type `device_act_confirm`,
`device_act_status`, `device_act_approve` or `device_act_answer` (`WATCH_ACT_VERBS`). Any other type (a message, a
Stop, a picture, a watch pairing, anything else) is 400 `{"error":"not_allowed"}`; a body that is not one of them
decoded is 400 `malformed`. The verb goes through **the same `DeviceHub::act_dispatch` a paired WebSocket device's
verbs take**, as the watch's own record (the device id comes from the token, never from the body): the same signature
over the watch's own key, the same expiry, rate limits, first-answer-wins, audit and Device activity, and the same
idempotence (the same signed bytes again are told how the action stands; nothing is applied twice). 200
`{"v": 1, "as_of_ms", "frames": […], "pending"}`, the frames addressed to that action only (`device_act_state` and any
`error` for a confirm; the `device_act_result`s of that action id, or of the ids a status names). An approve or answer
waits for its last word up to `ACT_LIMIT` (8 s), then answers what arrived with `"pending": true`; the watch asks again
with `device_act_status`. Every refusal and result reads as for the phone.

## Act for a watch

The phone's grant, exactly: raise on the Mac ("Allow Apple Watch to act" in Devices, or `nostromo device act`);
confirm on the watch with its passcode entered fresh, within 10 minutes (the watch makes its key in its own Secure
Enclave then; it reads the offer from a snapshot and posts `device_act_confirm` to `/v1/watch/act`); accept on each
Mac. A second, different key confirming cancels the grant. The phone never signs for the watch. Withdraw and revoke
apply at once, also to an answer in flight. The roster sent to satellites carries `kind: "watch"`.

**Which requests.** Exactly those the phone could answer (same focus rules, same "Approvals from devices" switch,
same Deny-only table), narrowed to what fits a wrist: a watch may Allow a request only when the tool is on the watch's
allow-list (today `Bash` only, below), its command is **one line of at most 120 Unicode scalars**, everything the
signature covers that a person reads (the display's text, the working folder and every extra's name and value) is **at
most 280**, and there is **no** `rm` / `rmdir` / `mv` preview. Everything else is Deny-only
`wrist_limit` on the watch (or the phone's own Deny-only reason, which comes first), which the watch shows as "Too long
for your watch" with Deny and "Open on iPhone". The answer is the same signed `device_act_approve`, signed with the
watch's own key; first answer wins; 60 s expiry; a changed or re-issued request cannot be approved; the Mac shows
"Allowed from Apple Watch · <time>". See the Deny-only table in [device-approvals.md](device-approvals.md#deny-only).

**Tools: an allow-list.** A watch may Allow only a tool on `WATCH_ALLOWABLE_TOOLS`, by exact name: today exactly
**`Bash`**, the one tool whose whole act the one-line rule shows (its command). Everything else is Deny-only
`wrist_limit` on a watch, however short: `Write`, `Edit`, `MultiEdit`, `NotebookEdit`, every `mcp__…` tool, any tool
Claude Code adds later, and any other spelling or casing (`write`, `bash`). A phone's rules are unchanged.

**What the one-line rule does not check.** It measures the command (the display reassembled). A Bash request's other
values (`timeout`, `run_in_background`, any extra field, shown as extras), the working folder and the JSON keys are
bounded only by the 280 total, not by the one-line rule. Every limit counts **Unicode scalars**, not drawn width: 120
wide characters or a combining sequence draw wider than 120 Latin letters.

**Who checks presence.** The daemon cannot tell that a watch is on a wrist, or unlocked, and treats its answer exactly
like a phone's. Wrist presence is the watch app's job, in a later slice. Until then the guarantees are the watch's own
key (made in its Secure Enclave when Act was confirmed, signing every answer), the wrist rule (on the host and again on
the primary) and Deny-only for everything else.

## Device activity

A phone that adds a watch writes a line in the **primary's** Device activity log (the log is per Mac, and the primary
is the Mac that mints the device): kind `added_watch`, which phone, when. The Mac shows it as "Added an Apple Watch". A
refused request is a `refused_action` line with the closed reason (`revoked`, `not_act`, `malformed`, `bad_proof`,
`expired`, `clock_skew`, `rate_limited`), at most six lines a minute per phone. An unexpected watch is therefore visible.

## Revoking, and the order to install

A watch keeps working after the phone that added it is revoked: it is its own device with its own token. **Revoke the
watch itself** from Devices (`nostromo device revoke`), also when revoking a lost phone.

Install every host's daemon **before** any watch is paired. An older daemon drops any frame containing the new kind,
and an older primary cannot read `devices.json` once a watch record exists: **do not downgrade the primary after
pairing a watch.**

### Mixed versions

Install order: **the primary first, then every satellite.** Do not accept an Apple Watch on a Mac whose daemon is
older (an older satellite has no wrist rule and applies a phone's limits). Do not raise a watch to Act before the watch
app can show its fingerprint.

The rule when versions are mixed anyway: **the wrist limit is the primary's to keep, whatever a satellite runs.** A
watch is given cards only from a host that sends the end-of-replay marker; every card is held to the wrist again on
the primary before the watch sees it; and the primary forwards a watch's Allow only for a card and digest it itself gave
that watch with Allow. An older satellite therefore yields no cards for a watch (`"complete": false`), and a newer
satellite that applied a phone's limits yields `wrist_limit` cards that the watch can only Deny.

## What a watch never sends

A message, a Stop, a picture or a watch pairing: `/v1/watch/act` refuses every verb but the four above.

## The Apple TV

The Apple TV shares this listener and its HTTP plumbing; its routes, pairing by a code shown on the TV and
its rules are in [device-tv.md](device-tv.md). A TV token is refused on every `/v1/watch/*` route
(`403 not_a_watch`).
