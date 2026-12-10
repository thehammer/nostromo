# TLS on the device listener

The primary's device listener (`ws_addr`, default `127.0.0.1:47101`) serves paired phones and iPads, the pairing-only
socket, satellite uplinks and the watch's HTTP path. It serves them over **TLS and plaintext on the same port**, so
every connection can be encrypted without a VPN, and nothing that works today stops working until the operator turns
on `require_tls`.

Code: `src/ipc/tls.rs` (identity, pin, acceptor, the stream type), `src/ipc/ws.rs::serve` (the first-byte split and
the 426), `src/ipc/devices.rs` (token rotation, `last_transport`). Tests: `tests/tls_listener.rs`,
`tests/tls_identity.rs`, `tests/device_token_rotation.rs`, `tests/tls_wire_golden.rs`.

## The design

* **One pinned key, no CA.** The daemon makes an ECDSA P-256 key once and a self-signed certificate for it. Clients
  do not trust a certificate authority: they **pin** SHA-256 of the key's SubjectPublicKeyInfo. No public CA, no
  DNS, no third party.
* **Same port, first byte.** A connection whose first byte is `0x16` (a TLS handshake record) is a TLS connection;
  anything else is the plaintext path, unchanged. Under TLS the decrypted request is routed exactly as a plaintext
  one is (WebSocket upgrade with or without a token, the watch's `/v1/watch/…`). The TLS handshake runs inside the
  same handshake deadline (10 s) and holds the same unauthenticated slot as a plaintext upgrade.
* **Settings.** TLS 1.3 and 1.2 (the ring provider's suites: ECDHE with AES-GCM or ChaCha20-Poly1305), ALPN
  `http/1.1`, no client certificates, SNI ignored (clients connect by address).
* `PeerTrust` does not change. A connection only carries `secure: true|false`, used for `last_transport`, for token
  rotation (TLS only) and for `require_tls`.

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

The certificate: X.509 v3, `CN=nostromo <pair_host>`, SANs `pair_host`, the bound address (or this host's addresses
for a wildcard bind) and `nostromo`, a random serial, **397 days** from issue, EKU serverAuth.

* **No key file:** one is made at startup; the log says `TLS identity created; fingerprint 4F2A 91C3 7B10 E5D2`.
* **A key that cannot be used** (unreadable, not PKCS#8, not P-256, or open to other users): TLS is **off**, one
  error says what to fix (`chmod 600 …`, or `nostromo tls rotate --yes`), plaintext carries on. **A new key is never
  made silently**: that would make every pinned device refuse the daemon.
* **Reissue:** at startup and every 24 h, a certificate with fewer than 30 days left is made again **with the same
  key** (the pin does not change) and swapped into the live acceptor. Established connections are not dropped.

## Pairing

* `nostromo device pair` prints, under the code, `Server key: 4F2A 91C3 7B10 E5D2`, and for `--satellite <host>` the
  line to run there: `nostromo uplink pair --url wss://<pair_host>:<port> --pin sha256/<…> <code>`.
* The QR's link gains `&fp=<pin without "sha256/">`; `v` stays `1` (older apps ignore unknown keys).
* `DevicePairing.server_fingerprint` carries the fingerprint for the Mac app.
* The watch pairing answers (`POST /v1/watch/pair`, `device_watch_pairing`) gain `"pin": "sha256/…"`.

## Moving to TLS (migration)

1. **Install the daemon on the primary.** Nothing visible changes: plaintext keeps working. `nostromo tls show`
   prints the pin and fingerprint.
2. **Secure each device:** a phone or iPad paired again (or secured from Settings ▸ Connection, T3) pins the key from
   the QR and connects with `wss://`. A satellite: `nostromo uplink secure --pin sha256/…` (T2).
3. Each device then rotates its token once over TLS (below), so a token that once crossed the network in the clear
   stops working.
4. Check `nostromo device list`: the `CONNECTION` column says `Secure` for each device (the Mac's Devices list says
   "Secure" / "Not secure").
5. When every device is `Secure`, set `[devices] require_tls = true` in `config.toml` and restart nostromd.

## Token rotation

`device_rotate_token { request_id }` from a paired phone or iPad or a satellite, for **itself only**, accepted **only
over TLS** (`device_admin_error { reason: "tls_required" }` otherwise). The answer `device_token_rotated { request_id,
token }` goes to that connection only. Two phases:

* the record keeps its token and gains one **pending** token (hash and issue time, in `devices.json`);
* the old token keeps working until the pending one is **first used**; from then on the old one is `unknown` (never
  `revoked`, which would make an app delete its pairing);
* a pending token unused for 24 h is dropped (the old one keeps working); a second rotation replaces the pending one;
  a revoke clears both. A watch has no WebSocket and cannot rotate.

## `require_tls`

`[devices] require_tls` (default **off**), read at startup. When on, a **plaintext** connection from a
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
It is counted against the unauthenticated upgrade limiter. Loopback (`127.0.0.0/8`, `::1`) is exempt. If the key did
not load, the daemon logs an error and still refuses plaintext from the network (fail closed); TLS is then off too.

Startup lines: `require_tls on: plaintext from the network is refused (426)`, or `TLS available on <addr>
(fingerprint …); plaintext still accepted (require_tls off)`.

## Commands

* `nostromo tls show`: pin, fingerprint, certificate expiry, last reissue, `require_tls`, the key file's mode. Reads
  the files; works with the daemon down. Never the key.
* `nostromo tls rotate --yes`: retires the key (`server-key.pem.retired-<UTC>`, 0600), makes a new one, prints both
  fingerprints. Every device and satellite must then be secured again; restart nostromd. Without `--yes` it explains
  and changes nothing.

## What is never logged

Key bytes or PEM, a device token, a rotated token, a pairing code, frame content, a request head refused with 426
(it may hold a bearer token), and the text of a TLS or decode error (a failed handshake is logged as "the TLS
handshake failed"). `Identity` and `IdentityError` print a fingerprint and a path, never the key.
