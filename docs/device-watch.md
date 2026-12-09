# Apple Watch devices

A paired Apple Watch is **its own device**: kind `watch`, its own bearer token, its own row in `nostromo device list`
and in the Mac's Devices window ("Apple Watch"). It is paired **through the iPhone** and, in this version, it is
**read-only**: it shows what needs the operator and sends no action. (Act for a watch, with its own Secure Enclave key
granted the same three steps as a phone's, is a later slice.)

## The platform constraint

A watchOS app may use HTTP(S) through `URLSession`; WebSockets and every other low-level connection are blocked
(Apple TN3135). The device listener speaks only WebSocket, so the watch gets an **HTTP path on the same listener and
port** as the phone's `ws://` (`ws_addr`, default `127.0.0.1:47101`). A watch request goes through the paired phone
over Bluetooth, else a known Wi-Fi network, else the watch's own cellular link; the primary is not opened to the
internet for it.

**What stays the same as `ws://`:** no new port, no new bind, no new interface. Whatever can reach the phone's `ws://`
(the home LAN, the VPN) can reach the watch path, and nothing else can. Plain HTTP with a bearer token is the same
exposure the operator already accepted for `ws://` (decision D8): the token crosses the network in the clear, so the
same advice holds (bind to a WireGuard address and set `pair_host` to it).

## The `watch` kind

`DeviceKind` is `iphone`, `ipad`, `watch`, `satellite`, and `unknown` for any kind a newer daemon adds. The original
word of such a record is kept in `devices.json` and written back unchanged, so an older daemon that rewrites the file
does not erase a newer daemon's kind. Two predicates replace the old "not a satellite" test:

* `is_device()`: iphone, ipad or watch. Listed, revocable, last-seen, read through the sharing rules.
* `can_hold_act()`: **iphone and ipad only**. A watch cannot be raised to Act (the operator app's `DeviceSetTier` and
  `nostromo device act` are refused with "Only a paired phone or iPad can hold Act."); it stays on View.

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
live session, only the HTTP snapshot.

## The HTTP surface

HTTP/1.1, one request per connection, `Connection: close`. Responses are JSON with `Cache-Control: no-store`.
`ws::serve` peeks at the request head (never consuming it, within the handshake timeout, 10 s by default): a request
whose target starts with `/v1/watch/` and that has no `Upgrade` header is handled here; **everything else goes to the
WebSocket handshake exactly as before.** The parser is small and strict (ASCII, CRLF, no continuation lines).

| Rule | Answer |
|---|---|
| any `Origin` header (a browser) | 403 `origin` |
| target other than `/v1/watch/pair`, `/v1/watch/snapshot` | 404 |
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
an authenticated watch may make 30 requests a minute (429 with `Retry-After`). An address already over the
unauthenticated limit is refused (429) **before** the token is looked at, so a guesser at the limit cannot tell a right
token from a wrong one. A reply has a write deadline (the handshake timeout): a client that never reads is cut.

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
phrases; withheld sessions stay agent and host only. A frame type not on `WATCH_SNAPSHOT_FRAMES` is dropped:

`mother_jobs`, `session_list_resp`, `focus_list_resp`, `focus_registry_updated`, `approval_pending`,
`decision_request` and `decision_resolved` (a satellite's only), and `hosts`.

**What the wrist count covers.** The phone's Queue "Needs you" count (`TabBadges.queue`) is built from jobs, approvals
and held decisions, across the primary and its satellites; that is what a snapshot carries, so the wrist count equals
the phone's Queue count. It does **not** cover Perri: PRs waiting for the operator's review are the phone's separate
Perri badge (`TabBadges.perri`), built from `perri_state`, which a snapshot does not carry. A watch that shows
"0 needs you" says nothing about reviews waiting. No transcripts, pane content, approval cards, Fred, Teri, mail,
calendar or PR text. Nothing of a snapshot is logged: only a count of frames.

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

## This slice sends no action

A watch sends nothing that changes anything: no raise, no confirm, no card, no answer. `deny_only_for` and Act for a
watch are later slices.
