# TLS on the device listener

The primary's device listener (`ws_addr`, default `127.0.0.1:47101`) serves paired phones and iPads, the pairing-only
socket, satellite uplinks and the watch's HTTP path. It serves them over **TLS and plaintext on the same port**, so
every connection can be encrypted without a VPN, and nothing that works today stops working until the operator turns
on `require_tls`.

Code: `src/ipc/tls.rs` (identity, pin, acceptor, the stream type), `src/ipc/ws.rs::serve` (the first-byte split and
the 426, the 4002 close), `src/ipc/device_hub.rs` (the rotation checks), `src/ipc/pairing.rs` (codes that secure a
device), `src/ipc/devices.rs` (pending, superseded and secured tokens, `last_transport`). Tests: `tests/tls_listener.rs`,
`tests/tls_identity.rs`, `tests/device_token_rotation.rs`, `tests/tls_wire_golden.rs`.

## The design

* **One pinned key, no CA.** The daemon makes an ECDSA P-256 key once and a self-signed certificate for it. Clients
  do not trust a certificate authority: they **pin** SHA-256 of the key's SubjectPublicKeyInfo. No public CA, no
  DNS, no third party.
* **Same port, first byte.** A connection whose first byte is `0x16` (a TLS handshake record) is a TLS connection;
  anything else is the plaintext path, unchanged. Under TLS the decrypted request is routed exactly as a plaintext
  one is (WebSocket upgrade with or without a token, the watch's `/v1/watch/…`). The TLS handshake runs inside the
  same handshake deadline (10 s) and holds the same unauthenticated slot as a plaintext upgrade. An address over the
  unauthenticated upgrade limit is closed before its handshake, and a handshake that leads to no request (fails,
  times out, or ends without a complete request head) is charged to that limit once.
* **Settings.** **TLS 1.3 only** (the ring provider's suites: AES-GCM or ChaCha20-Poly1305), ALPN `http/1.1`, no
  client certificates, SNI ignored (clients connect by address). iOS 17 and rustls clients speak 1.3. rustls's own
  log lines are held to `error` (`rustls=error`, even with `RUST_LOG=trace`): a handshake warning is noise any peer
  can cause and may carry what it sent.
* `PeerTrust` does not change. A connection only carries `secure: true|false` and the hash of the token it was
  admitted with, used for `last_transport`, `token_secured`, token rotation (TLS only) and `require_tls`.

## The pin and the fingerprint

* **Pin:** `sha256/` + base64url (no padding) of SHA-256 over the DER SubjectPublicKeyInfo. For P-256 the SPKI is
  the 26-byte prefix `3059301306072a8648ce3d020106082a8648ce3d030107034200` followed by the 65-byte uncompressed
  point. Vector: `tests/fixtures/tls/pin-vector.json`.
* **Fingerprint** (what a person compares): the first 64 bits of the same SHA-256 as 16 upper-case hex digits in
  four groups, `4F2A 91C3 7B10 E5D2`: the same format as an Act key's fingerprint.
* A client learns the pin from the **pairing QR** (`fp=` in `nostromo://pair?...`) or from a person comparing the
  fingerprint, **never** from a plaintext frame. `Welcome.features` lists `tls_v1` when the key is loaded, on every
  transport, as a UI hint only: a plaintext `Welcome` can be forged, so it carries no pin.

## Files and permissions

| Path | Mode | What |
|---|---|---|
| `~/.nostromo/tls/` | 0700 | the directory (`NOSTROMO_TLS_DIR` overrides it, for tests) |
| `server-key.pem` | **0600** | the private key, PKCS#8 PEM, written atomically (temp file, then rename) |
| `server-cert.pem` | 0644 | the certificate |
| `reissue-status.json` | 0644 | when the certificate was last reissued and how it went |
| `server-key.pem.retired-<UTC>` | 0600 | a key replaced by `nostromo tls rotate --yes` |
| `~/.nostromo/tls-pin` | 0644 | the pin this server published (`sha256/…`), in the TLS directory's **parent** |

The certificate: X.509 v3, subject `CN=nostromo`, one SAN, DNS `nostromo`, a random serial, **397 days** from
issue, EKU serverAuth. No address and no host name: clients check the pin, never a name, and listing every interface
address would hand the LAN layout to any unauthenticated peer.

* **No key file, and no `tls-pin`:** a key is made at startup and its pin written to `tls-pin`; the log says `TLS
  identity created; fingerprint 4F2A 91C3 7B10 E5D2`.
* **No key file, but `tls-pin` exists** (the key was lost): TLS is **off**, one error: `server-key.pem is missing,
  but this server published key <fingerprint>. Restore the file, or run `nostromo tls rotate --yes` (every device
  and satellite must then be secured again).` A key is generated only if this server never published one.
* **`tls-pin` exists but cannot be read or understood** (garbage, empty, unreadable, a directory): counts as a key
  published. With no key file, or with one, TLS is **off** with the same kind of error, and nothing is written, until
  the key is restored or `nostromo tls rotate --yes` is run.
* **A key file but no `tls-pin`** (an earlier build): the key is loaded and its marker written.
* **A key file for another pin than `tls-pin`:** TLS is off with the same kind of error, naming both fingerprints.
* **A key that cannot be used** (unreadable, not PKCS#8, not P-256, or open to other users): TLS is **off**, one
  error says what to fix (`chmod 600 …`, or `nostromo tls rotate --yes`), plaintext carries on. **A new key is never
  made silently**: that would make every pinned device refuse the daemon.
* **Reissue:** at startup and every 24 h, a certificate with fewer than 30 days left is made again **with the same
  key** (the pin does not change) and swapped into the live acceptor. Established connections are not dropped.

## Pairing

* `nostromo device pair` prints, under the code, `Server key: 4F2A 91C3 7B10 E5D2`, and for `--satellite <host>` the
  two lines to run there, one per case:
  `New satellite: nostromo uplink pair --url wss://<pair_host>:<port> --pin sha256/<…> <code>` and
  `Already enrolled: nostromo uplink secure --pin sha256/<…> <code>`. When a code secures a device the outcome line
  is `Secured <name>.`
* The QR's link gains `&fp=<pin without "sha256/">`; `v` stays `1` (older apps ignore unknown keys).
* `DevicePairing.server_fingerprint` carries the fingerprint for the Mac app.
* The watch pairing answers (`POST /v1/watch/pair`, `device_watch_pairing`) gain `"pin": "sha256/…"`.

## Moving to TLS (migration)

1. **Install the daemon on the primary.** Nothing visible changes: plaintext keeps working. `nostromo tls show`
   prints the pin and fingerprint.
2. **Satellites first** (T2): on the primary `nostromo device pair --satellite <host>`; on the satellite the
   `Already enrolled:` line. Its uplink then uses `wss://` with the pin, and its token is replaced with the code.
3. **Then each phone and iPad** (T3): Settings ▸ Connection ▸ Secure this iPhone, scanning a secured Mac's (or the
   primary's) pairing QR, or Compare server key and type the code (see "The phone and iPad" below). The device
   keeps its name, Act grant and acceptances; only its token changes. The sheet says **Secured "<name>"**.
4. Check `nostromo device list` (the `SECURITY` column says `Secure`), the Mac's Devices list (`iPhone · Secure`), or
   `nostromo tls show` (`Every device and satellite is secure.` or `Not secure yet: iPad, kobe`).
5. When every device is `Secure`, set `[devices] require_tls = true` in `config.toml` and restart nostromd.

## Token rotation (securing a device)

Every device and satellite token so far was minted and sent in cleartext. Rotation exists to make a captured token
worthless, so a token alone can rotate nothing: **rotation is a re-authentication that keeps the record**. It needs
a **fresh pairing code** the operator brings up on a secured Mac or on the primary's own terminal (human-present, out
of band, five minutes, single use) and, on a device that holds an Act grant, a **signature from its Act key**
(Secure Enclave, Face ID). The device keeps its id, name, kind, Act grant and every Mac's acceptance; only the token
changes.

### The request

`device_rotate_token { request_id, code, proof? }` from a paired phone or iPad or a satellite link, for **itself
only** (a watch has no WebSocket and cannot rotate). `code` is never logged, echoed or kept after the check. `proof` is
base64url DER ECDSA P-256/SHA-256 over

```
nostromo-rotate/1\n{device_id}\n{request_id}\n{server_pin}
```

where `server_pin` is the listener's own `sha256/…` pin (fields with control characters are refused). Vector:
`tests/fixtures/tls/rotate-proof-vector.json`.

### The checks, in order (the first failure answers; nothing changes on disk)

The answer is `device_admin_error { request_id, reason }` to that connection only, with exactly one of
(`tests/fixtures/tls/rotate-refusal-reasons.json`):

1. `tls_required`: the connection is not TLS.
2. `token_not_current`: the connection was admitted with a token that is no longer the record's current one.
3. `rate_limited`: more than 5 rotate requests from this device in 60 minutes (each request past checks 1-2 counts).
4. `proof_required` / `bad_proof`: the record holds an Act grant and `proof` is absent / does not verify. Checked
   before the code, so a bad proof never uses a code up. A record without Act ignores `proof`.
5. `code_invalid` / `code_expired`: through the pairing table's own rules (a wrong code counts against every open
   pairing; 5 lock them out). A phone or iPad needs a phone code; a satellite needs a satellite code naming its host.
   Another class, or another host, is `code_invalid` and a wrong try.
6. `issuer_not_secure`: the code was not started by a secure issuer: a local admin connection on the primary, or a
   satellite whose uplink is TLS **and** whose own token is secured at that moment. Satellite codes can only be
   started on the primary. Not used up, no wrong try.
7. `not_permitted`: anything else (record not active, a kind that cannot rotate, a save that failed).

### On success

* The code is used up. Its issuer receives `device_pair_outcome { outcome: "secured", name, kind, replaced: false }`,
  so the Mac sheet says **Secured "Hammer's iPhone"** (`nostromo device pair` says `Secured <name>.`).
* The record gets a **pending** token (hash and issue time), replacing any earlier pending one (which is then
  superseded). The current token keeps working. Saved once.
* `device_token_rotated { request_id, token }` goes to that connection only; never broadcast, retained or logged.

### Promotion, and `token_secured`

* A pending token presented **over TLS** within 24 h becomes current: the old token is superseded, the record is
  `token_secured`, and every live connection of that device still on the old token is closed with **close 4002,
  reason `token replaced`** and **no** `Unauthorized` frame (an app reads 4001 / `Unauthorized` as "unpaired").
* A pending token presented **over plaintext** is never promoted: answered exactly like an unknown token, the pending
  is dropped (it crossed the network in the clear), the old token stays current, and a warning is logged.
* A pending token unused for 24 h is dropped silently; the old one stays current and is not superseded.
* **`token_secured`**: the current token was minted over TLS (a pairing on a TLS socket, a watch pairing over TLS, a
  promotion over TLS) and has never been presented over plaintext. Presented over plaintext, it is no longer
  secured (a warning, and the devices list changes). Records from before this build load as not secured: they were
  all minted in cleartext. **"Secure" means `token_secured`**; `last_transport` (`tls`/`plain`, the last connection)
  is diagnostic only.

### A replaced token turning up: refused, flagged, never auto-revoked

* The record keeps the hashes of the last 4 tokens it replaced. One of them presented is answered **exactly** like an
  unknown token (`Unauthorized { reason: "unknown" }`, close 4001; the HTTP path's unknown answer), so the presenter
  learns nothing. The record gets `old_token_seen_at` (shown on its row) and a warning is logged with the device id,
  the transport and the peer address, never the token.
* It is **not** revoked: auto-revoke would hand anyone holding a dead token a way to lock the real device out. The
  operator decides. `old_token_seen_at` is cleared by the next rotation and by a revoke.

### What this protects, and what remains

* Someone who captured a token in cleartext cannot rotate it: they lack the code (shown only on a secured Mac or the
  primary's terminal, and carried to a Mac only over a TLS uplink), and for an Act device the Face ID key. Once the
  real device secures itself, the captured token is dead, every connection still using it is closed, and any later
  use is refused and shown on the device row.
* **What remains:** (a) until a device is secured, a captured token reads what that device can read, as today; (b)
  someone holding both the old token and a live code (seeing the Mac screen, or malware on a secured Mac or on the
  primary) can secure a View-only device to themselves within the code's 5 minutes; the sheet then says "Secured
  <name>" while the real device fails and later shows unpaired. That holder could equally pair a new rogue device
  with the same code today, so a code was and remains a full-trust secret; (c) Act devices are not exposed to (b)
  (the Face ID key); (d) satellites are secured only with codes printed on the primary's own terminal; (e) a local
  forwarder on the primary (ssh -L, socat, tailscale serve) is loopback and exempt from `require_tls`; (f) someone
  holding a device's **old** token can stop that device securing itself: they can use up its 5 rotations an hour
  with wrong codes, and lock the open code with 5 wrong tries. The remedy is to remove the device and pair it again
  over TLS; (g) an old token is answered a little slower than an unknown one (it costs a write of `devices.json`,
  at most once a minute per device), which tells only someone who held the token that it was replaced; (h) the
  rotation proof is not single-use: it needs the current token and a live code, inside pinned TLS, and is not
  changed here.
* **If a token was captured, or a row shows "old token used" and the device stopped working:** remove the device
  (Mac Devices ▸ Remove, or `nostromo device revoke <name>` on the primary), pair it again over TLS (QR from a secured
  Mac or `nostromo device pair` on the primary), and raise Act again if it had it. A satellite: `nostromo device
  revoke <host>`, then `nostromo device pair --satellite <host>` on the primary and `nostromo uplink pair --url wss://…
  --pin sha256/… <code>` on the satellite.

## The phone and iPad (T3)

Code: `Shared/NostromoKit/Sources/NostromoKit/Transport/` (`ServerPin`, `PinnedSessionDelegate`, `ServerKeyProbe`,
`WebSocketChannel`, `WebSocketClient`, `DeviceSecurer`), `Pairing/PairingFlowModel.swift`, `Pairing/SecurityCopy.swift`;
the app's `AppSession.swift`, `Views/Pairing/`, `Views/DeviceSettingsView.swift`, `Views/UnreachableBanner.swift`.
Tests: `Shared/NostromoKit/Tests/NostromoKitTests/` (`ServerPinTests`, `PinnedSessionDelegateTests`,
`RotationTests`, ...), `tests/ios_policy/test_ios_tls_policy.py`.

* **The pin is the identity.** The device keeps the primary's pin in its Keychain credential (`serverPin`). A
  credential with a pin is only ever used on `wss://` with that pin, by the app, the notification extension and the
  unpairer; a credential without one (paired before TLS) keeps `ws://` until it is secured. `WebSocketChannel` decides
  the scheme and the trust together: a pinned channel cannot be built on `ws://`.
* **Trust is the key, nothing else.** `PinnedSessionDelegate` answers the server-trust challenge by comparing the
  leaf's SPKI pin with the saved one (constant time) and never evaluates names or dates. Anything but EC P-256 is
  refused. App Transport Security lets the app accept a self-signed certificate only where it is not enforced, i.e. the
  `NSAllowsLocalNetworking` forms (IP literals, `.local`, single-label names): **pair and connect by address**. A full
  DNS name can neither be reached nor secured. `Info.plist` keeps `NSAllowsLocalNetworking` only (a policy test).
* **Path:** `URLSessionWebSocketTask` on a session whose delegate answers the server-trust challenge (both the
  session-level and the task-level callbacks are handled; TLS 1.3 minimum). That iOS delivers the challenge for a
  WebSocket task on a real device is the first by-hand check; if it does not, the fallback is an `NWConnection` with
  `NWProtocolWebSocket` + `NWProtocolTLS` doing the same pin check in its verify block (iOS only).
* **New pairings are TLS only.** A QR whose link has `fp` pairs on a socket pinned to it, and the new credential is
  secure from the start. A link without `fp` is refused and nothing is sent. Typed pairing first reads the server's
  key (`ServerKeyProbe`: a TLS handshake that is cancelled as soon as the key is seen; no token, code or request body
  goes out, and the response is never read), shows its fingerprint (**Check the server key**: It matches / It doesn't
  match) and only after "It matches" asks for the code; `PairCheck` then goes out pinned to that key. A primary with
  no TLS identity: "This Nostromo server doesn't offer a secure connection yet."
* **Securing an existing pairing** ("Secure this iPhone", Settings ▸ Connection, or scanning a secured Mac's code
  while paired): the device stops its plaintext connection, opens a one-shot `wss://` socket pinned to the scanned or
  compared key with its current token and sends `device_rotate_token` with the code (and, on an Act device, the Act
  key's signature over this connection's pin: one Face ID prompt, before the socket opens). The code goes out only
  there. The pin is **not** saved at the `Welcome`: it is written only with the rotated token, in one Keychain write
  `{token: new, previousToken: old, serverPin, tokenSecured: false}`, so a refused, failed or cancelled securing leaves
  the credential exactly as it was. The app reconnects with the new token and its first `Welcome` sets `tokenSecured`
  and forgets the old token for good (a small "retired" Keychain marker is written first, so a failed credential
  write cannot bring the old token back; the write is retried on the next connect). Without Act there is no proof:
  an attacker on the path who relays a LIVE code to the real server is the accepted residual risk. If the new token is refused before it ever worked (the pending one was dropped), the app tries the old one
  once, over `wss://`, restores it and says "Securing didn't finish. Scan a new code to try again." Refusals change
  nothing on the phone. There is no automatic rotation.
* **One key rule for every entry** (`ServerKeyRule`: the scanner, a `nostromo://` link from Camera or Safari, a typed
  address, Settings). Decided on the key. When a pin is saved (secured or not) and a code meets another key at the
  saved host, it fails as **server key changed** and nothing is sent (no `PairCheck`, no proof, no code). Only
  Settings ▸ Secure this iPhone / Compare server key, by hand, may replace a saved key there (with the red
  warning); a link can never start it. Another key at **another host** is a different server: one `PairCheck`, no
  proof, and the confirmation shows both facts (the saved address and port, the code's address and port, both
  keys); confirming
  wipes the content, cancelling leaves the credential unchanged. A saved pin with no saved address (a reinstall)
  is the same different-server screen, with the wipe and no proof.
* **Where a pinless phone's token may go.** A phone paired before TLS (no saved pin) sends its token, or the proof
  derived from it, only to its **saved host and port**: Secure this iPhone is offered only when the code's host is
  the saved host (canonical same-host rule) AND its port is the saved port, and the proof goes only there, never
  for a key only a link named. A code for any other host, or for another port on the saved host (another account
  or process on the same machine could listen there), is a different-server pairing: nothing derived from the
  token is sent. The Secure offer and the different-server screen show the port with the address.
* **States.** A key that is not the pinned one is **server key changed** (retried at the longest backoff, Try now
  works); HTTP 426 is **secure connection needed** (no retries until the device is secured). Neither is "can't reach"
  and neither is unpaired: only `Unauthorized` / 4001 is. Close **4002** reconnects at once with the Keychain's
  current token.
* **The notification extension** reads the Keychain item for every push and uses its current token and pin only;
  a mismatch, 426, 4001 or 4002 just leaves the notification's own text.
* **Settings ▸ Connection** shows `Secure · 4F2A 91C3 7B10 E5D2` (pinned and `tokenSecured`), otherwise `Not secure`
  with Scan the code on your Mac / Compare server key. `tls_v1` in the `Welcome` only adds the caption "Your server
  offers a secure connection"; it never pins anything.

## Satellites

A satellite (a Mac running `nostromd` in `mode = "satellite"`) dials the primary's device listener and keeps one
WebSocket open: the uplink. It takes the primary's pin **only from the operator**, as a flag copied from the primary's
own terminal, never from a frame. Code: `src/ipc/tls.rs` (`PinnedVerifier`, `connect_uplink`, `probe`),
`src/ipc/uplink.rs` (`run_session`, the relay), `src/uplink_cli.rs`. Tests: `tests/tls_uplink.rs`.

### `[uplink] url` and `pin`

| `url` | `pin` | The uplink |
|---|---|---|
| `wss://` | `sha256/…` | TLS 1.3, the primary's key checked against the pin (the secured state) |
| `wss://` | none | TLS checked against public certificate authorities (a startup warning; kept for a future public-CA option) |
| `ws://` | `sha256/…` | **refused**: a pinned uplink must use `wss://`; the uplink never starts (the daemon keeps serving its Mac, which shows why) |
| `ws://` | none | plaintext, as before, with a startup warning naming `nostromo uplink secure` |

`NOSTROMD_UPLINK_URL` still overrides `url`; the same rules apply to the result. A pin that is not `sha256/` and 43
base64url characters stops the uplink from starting. A refused url or pin stops **only the uplink**: `nostromd` keeps
running and serving its own Mac, logs `uplink disabled: <reason>` once, and the Mac's Devices screen says "This Mac's
[uplink] settings are refused …" (`config_refused`); `nostromo uplink status` names the reason. Once pinned, the
uplink never falls back to `ws://`.

The pinned client checks SHA-256 of the end-entity certificate's SubjectPublicKeyInfo against the pin (in constant
time), ignores names and dates (the certificate is reissued with the same key), and checks the handshake signature
with that key, so a peer replaying the certificate is refused. The `Authorization` header is built only once the
scheme fits the transport.

* **The key changed:** a pinned handshake that meets another key ends the attempt and the Mac shows **"The primary's
  server key changed (now 7B10 …)"** until a pinned handshake succeeds again. The redial backoff is unchanged (a hostile
  network now, home later). A primary with no TLS key closes a TLS hello silently: that is "unreachable", not a changed
  key.
* **`require_tls` on the primary:** a `ws://` satellite gets the 426; it keeps its token, backs off and shows
  "The primary now needs a secure link …".
* **Close 4002 (`token replaced`):** the satellite redials after 250 ms (never at once, so a peer that keeps sending
  4002 cannot spin it) with the token now on disk. The token is never deleted.

### Commands on the satellite

`uplink pair` and `uplink secure` refuse to run as root or under `sudo` (effective uid 0, or `SUDO_UID` set), before
reading the config, touching the network or writing a file: "Run this as the account that runs nostromd, not with
sudo."

* `nostromo uplink pair --url wss://<host>:<port> --pin sha256/<…> <code>` (the `New satellite:` line of `nostromo
  device pair --satellite <host>`): enrols over pinned TLS, so the token never crosses plaintext and the primary
  records it secured; writes the token, the marker `uplink-token.secured` and `[uplink] url` and `pin`. A `wss://` url
  without `--pin` is refused ("add --pin from `nostromo tls show` on the primary"); a wrong pin writes nothing. A
  `ws://` url enrols as before, with a warning.
* `nostromo uplink secure --pin sha256/<…> <code>` (the `Already enrolled:` line): for a satellite enrolled before
  TLS. It reads `[uplink] url` and the token, dials `wss://` on the same host and port with the existing token, says
  `Hello` and sends `device_rotate_token { request_id, code }`. On `device_token_rotated`, in this order: the old token
  to `uplink-token.previous` (0600), the empty marker `uplink-token.secured` (0600), the new token to `uplink-token`
  (temp file and rename, 0600), then `[uplink] url` (`wss://…`) and `pin`. It prints `Secured: the primary's key 4F2A
  91C3 7B10 E5D2 (…)`, `Token replaced; it becomes the only one when nostromd restarts` and the restart command
  (`launchctl kickstart -k gui/<uid>/dev.nostromo.nostromd`). It opens no second connection: the running daemon still
  holds the old token, and the new one is promoted when the restarted daemon first connects over `wss://`. A refusal
  or a wrong pin changes nothing on disk and says why in words; a mistyped code counts as a wrong try against every
  open code on the primary (5 lock them out); `rate_limited` means try again within the hour (if it keeps happening,
  remove the satellite and enrol it again). Before it dials, it checks that `config.toml` can be rewritten (it
  parses, `[uplink]` is a table and not an inline `uplink = { … }`, and the file, its folder and its lock file are
  writable); if not it says `Nothing was changed: …` and stops, so the token is never replaced under a config that
  would stay `ws://`. The rewrite changes only the `url` line (its trailing comment kept) and adds or replaces `pin`;
  every other byte of the file is kept and the file stays 0600. A satellite whose record on the primary has another
  name than its host name (e.g. `kobe 2`) cannot be secured with a code: remove the record on the primary (`nostromo
  device revoke <name>`) and enrol it again with `uplink pair --url wss://… --pin sha256/… <code>`. Never prints the
  token, the code or the config's content.
* `nostromo uplink status`: `url`, `pinned: yes (4F2A 91C3 7B10 E5D2)` or `pinned: no`, and a TLS probe that sends
  **no token** (a handshake only): `wss · key matches`, `key changed: now 7B10 …`, `unreachable` or `plaintext (ws://)`.
  When the token is secured (the marker exists) but `[uplink] url` is still `ws://`, it says so first: "The token was
  secured but [uplink] url is still ws://: a restart won't help. Run `nostromo uplink secure` again (…)".

### The marker, the restart and the one fallback

* The token file is read at every dial. While `uplink-token.secured` exists the token is **never** sent on `ws://`:
  a daemon still running a `ws://` config does not dial, logs once `the uplink was secured; restart nostromd to use
  wss://`, and its Mac shows "This Mac's link was secured. Restart nostromd to use it." If `config.toml` itself still
  says `ws://` (a stop between the token and the config write, or a manual edit), a restart would not help: the log
  and the Mac say to run `nostromo uplink secure` again instead (`resecure_needed`).
* When `uplink-token.previous` cannot be deleted after the new token worked, the daemon logs
  `uplink.previous_not_deleted` with the error kind only.
* After the restart the first pinned session uses the new token; on its first `Welcome`, `uplink-token.previous` is
  deleted, so the old token is never presented after the new one worked.
* If the primary answers the new token `Unauthorized` before it ever worked (it dropped the pending token after 24 h),
  the daemon tries `uplink-token.previous` **once, over `wss://`**. If that is admitted, it becomes `uplink-token`
  again, the marker is deleted (that token was minted in the clear), the pin stays, and the Mac shows "Securing this
  Mac's link didn't finish. Run `uplink secure` again with a new code from the primary."
* There is no automatic rotation: a token is secured only by `uplink secure <code>` or by enrolling with `uplink pair
  --pin`.

### What the satellite relays to its Mac

* **Pairing links are rebuilt, never filtered.** A code a local Mac asks for comes from the primary with `server_url`
  and `server_fingerprint`. The satellite parses `server_url` strictly: exactly `nostromo://pair?` (no userinfo, no
  other scheme or path, no fragment), every parameter name and value percent-decoded before it is compared, no name
  twice, only `v`, `host`, `port`, `code` (`v` = `1`; a host of letters, digits and `-._:[]`; a port 1–65535; six
  digits equal to the frame's `code`). It then writes a new link: `v`, `host`, `port`, `code` in that order, plus
  `fp=` with **its own pin** when its uplink is pinned (a primary's `fp` is ignored there). On a plaintext or
  public-roots uplink a name that decodes to `fp` (`fp`, `f%70`, `%66p`, …) drops the link, as does anything else
  above: the Mac gets `pairing_link_refused` and shows "Couldn't make a pairing code", the pairing is cancelled on the
  primary, and the daemon logs `uplink.pair_link_refused` (no link text). `server_fingerprint` is this satellite's own
  pin's when pinned and absent otherwise. So a primary with TLS (its links always carry `fp`) gives a Mac whose link
  is not secured no pairing codes at all: secure the satellite first. `device_pair_outcome` (`secured` included) is
  relayed unchanged.
* **The link's state:** `uplink_security_state { host, uplink_security, server_fingerprint?, seen_fingerprint? }` to
  its local `devices` followers only (on subscribe and on change; never a network peer, never the uplink).
  `uplink_security` is one of `pinned`, `public_roots`, `plaintext`, `key_changed`, `secure_link_needed`,
  `restart_needed`, `resecure_needed`, `rotation_incomplete`, `config_refused`
  (`tests/fixtures/tls/local-uplink-security.json`). `server_fingerprint` is
  the satellite's own pin, present only when pinned; `seen_fingerprint` is the key met instead, with `key_changed`.
  The Devices screen's header says `Server key 4F2A 91C3 7B10 E5D2` when pinned, "This Mac's link to the primary is
  not secure. Run `nostromo uplink secure`." on plaintext, and the lines above otherwise. The Pair a Device… sheet
  shows `Server key …` under the code when `server_fingerprint` is present.

Secure every satellite **before** securing phones from a Mac's pairing sheet: a Mac whose link is not secured shows
no pairing code from a primary with TLS (see above), and the primary refuses its codes for securing (`issuer_not_secure`). Do not turn on
`require_tls` until `nostromo tls show` says every device and satellite is secure (watches count in that list).

## `require_tls`

`[devices] require_tls` (default **off**), read at startup. `true` turns it on and `false` (or no key) leaves it off;
**any other value turns it on** (a security switch fails safe), with a startup error naming the key and the value's
TOML type, and `nostromo tls show` says `require_tls: on (the config value is not true or false; fix it)`. Refusing
to start instead would take the local Mac and every satellite down with it, while a 426 only makes an un-secured
device show "can't reach", never unpaired. When on, a **plaintext** connection from a
**non-loopback** peer is answered, before any upgrade or routing and without its token being read:

```
HTTP/1.1 426 Upgrade Required
Content-Type: application/json
Cache-Control: no-store
Connection: close
X-Nostromo-Refused: tls_required
Content-Length: 24

{"error":"tls_required"}
```

for WebSocket upgrades with or without a token, pairing-only sockets and watch HTTP alike. Never an `Unauthorized`
frame or close 4001: an older app treats those as "unpaired" and deletes its pairing, while a 426 is "can't reach".
It is counted against the unauthenticated upgrade limiter. Loopback (`127.0.0.0/8`, `::1`, and IPv4-mapped loopback `::ffff:127.0.0.0/104`) is exempt; private, link-local,
unique-local, CGNAT and unspecified addresses are not. If the key did
not load, the daemon logs an error and still refuses plaintext from the network (fail closed); TLS is then off too.

Startup lines: `require_tls on: plaintext from the network is refused (426)`, or `TLS available on <addr>
(fingerprint …); plaintext still accepted (require_tls off)`.

## Commands

* `nostromo tls show`: pin, fingerprint, certificate expiry, the published key (`tls-pin`) and whether the key file
  matches it, last reissue, `require_tls`, the key file's mode, and `Not secure yet: iPad, kobe` or `Every device and
  satellite is secure.` (read from `devices.json`, read only). Works with the daemon down. Never the key.
* `nostromo device list`: a `BUILD` column for connected phones and iPads (the build each reported in its `Hello`; blank when unknown: see [message-queue.md](message-queue.md), "Which build sent it"), the `SECURITY` column (`Secure` / `Not secure` / `—` never connected), and a line under
  the table for each device whose replaced token was used (worded apart for a device that was secured and one that
  never was).
* `nostromo tls rotate --yes`: retires the key (`server-key.pem.retired-<UTC>`, 0600), makes a new one, prints both
  fingerprints. Every device and satellite must then be secured again; restart nostromd. Without `--yes` it explains
  and changes nothing.

## What is never logged

Key bytes or PEM, a device token or its hash, a rotated token, a pairing code, a rotation proof, frame content, a request head refused with 426
(it may hold a bearer token), and the text of a TLS or decode error (a failed handshake is logged as "the TLS
handshake failed"). `Identity` and `IdentityError` print a fingerprint and a path, never the key.
