# Pictures from a paired Act device

A paired iPhone or iPad that holds **Act** may send up to three pictures with a message into a session on one of
the operator's personal Macs (`device_act_send.images`). It is the same path as a text send (phone, primary,
satellite, `SessionManager::send_device_message`), with the pictures checked on both hosts and staged as files the
session reads exactly as it reads a picture pasted on the Mac (`encode_images`, `write_user_frame`).

## The wire

```json
{"type":"device_act_send","host":"kobe","tag":"<focus tag>","text":"(image attached)",
 "images":[{"media_type":"image/jpeg","source":"app_screen","data":"<standard base64, padded>"}],
 "proof":{"action_id":"…","created_at_ms":1733650000000,"sig":"<DER ECDSA P-256/SHA-256, base64url>"}}
```

* `images` is absent for a text-only send, which is byte-identical to one from a phone with no pictures.
* `media_type` is `image/jpeg` or `image/png`; `source` is `app_screen`, `photo` or `pasted`. Anything else is
  refused `malformed`. Nothing else is on the wire (no digest, size or dimensions: each side computes them).
* An image-only message carries the text `(image attached)`. The text rules are unchanged.
* `session_device_gate` gains `images: {max_images, max_image_bytes, max_total_bytes, max_edge_px}` from every
  satellite with this change, whether or not the gate is open. An older satellite omits it: the phone then offers
  no picture controls. The primary lists the Welcome feature `device_act_images_v1` beside `act`; the phone sends
  pictures only when both are present.
* `Turn.image_count` (omitted when 0) is the number of image blocks in the user message a turn answers. A count
  only: image bytes never leave the satellite again.

## What is signed

The signed kind is `send_images` when `images` is non-empty, else `send` (domain separation: a text-only
signature never verifies as a picture send, or the reverse). `ActKind` stays `Send`. The body hashed into
`body_sha256` is

```
nostromo-act-send-images/1\n
{image_count}\n
{media_type}\t{source}\t{byte_len}\t{sha256_b64url}\n      one line per image, in wire order
{text}
```

`byte_len` and the digest (base64url, no padding) are of the **decoded** bytes. The primary and the satellite each
decode and compute them, so a changed byte, a reordered list or a changed source is `bad_proof`. Freshness is the
send's (120 s).

## Limits (`src/ipc/act/images.rs`)

| Constant | Value |
|---|---|
| `MAX_IMAGES` | 3 |
| `MAX_IMAGE_BYTES` | 1,048,576 decoded |
| `MAX_TOTAL_IMAGE_BYTES` | 1,572,864 decoded |
| `MAX_EDGE_PX` | 2048 |
| per device, on the primary and on each satellite | 6 MiB per rolling minute, 48 MiB per rolling hour (`rate_limited`) |

A full send is under 2.2 MiB, under the 4 MiB frame limit; no chunked upload is needed at these caps.

Refusals: `too_many_images`; `image_too_large` (one image, the total, or an edge; the base64 length is checked
before decoding); `image_unreadable` (not base64, not the media type's signature bytes, or a header with no
dimensions). Dimensions come from a small pure header parser (PNG `IHDR`; JPEG first SOF marker). Order on the
primary: `not_act`, host, `not_accepted`, text rules, image shape, shape, `bad_proof`, freshness, then the message
and byte allowances (a refusal spends nothing). The satellite checks the same in its own order (executor steps 2,
4 and 7).

## Staging on the hosting Mac

Each checked picture is written to `~/.nostromo/device-images/<action_id>-<n>.jpg|png` (directory 0700, files
0600, temp then rename; `NOSTROMO_DEVICE_IMAGES_DIR` overrides). They are deleted at once when the message is
dropped for good (a Stop, the session ending, device messages switched off, the Mac removing the entry, or the
send failing before it queued, a held message discarded, or the daemon shutting down). They are kept after
delivery and on take-back (a sign-in resend re-reads them; a take-back hands the paths to the Mac's composer) and
deleted by a sweep once 24 hours old (so at most about 25 hours after staging): at daemon start, each time a
picture is staged, and every hour. The directory is capped at 256 MiB: over it, the oldest delivered files go
first, a file a queued or held message still needs never does, and when only such files remain a new picture send
on that Mac is refused `rate_limited`. Only paths and counts are logged.

A picture send comes only from an iPhone or an iPad: any other kind of device is refused `not_act` on the primary
and on the Mac (a later device kind that can hold Act does not get pictures by that alone).

A frame that does not decode (a wrong-typed `images` or `text`) is logged by its error class, position and byte
length only: never serde's error text, which quotes the value. `tests/frame_decode_log_policy.rs` scans for it.

## Privacy

A picture is inbound content from the operator's own paired device to his own personal Mac and then to the model.
The daemon cannot redact an image: whatever is in it (another session's text, another personal host's content, an
approval card, a notification) reaches the model. It never goes to a work-egress host (Act does not reach one).
The primary decodes it only to verify the signature and limits, forwards it, and keeps nothing; no log, activity
line, audit, push or other device carries it, a frame that fails to decode included. A resend of a known picture
send is forwarded as it is at most twice, each resend spending its bytes from the allowance (past it, the device is
told the recorded state if the Mac has reported one, else `rate_limited`). Device activity lines carry only `image_count` and
`image_bytes`. The hosting Mac writes it to `~/.nostromo/device-images/` (0600) for the session to read, deletes it
when the message is dropped, and deletes anything 24 hours old at the next hourly sweep (a delivered picture stays at most about 25 hours); the Claude CLI keeps its own copy in the
session transcript, as it does for pictures pasted on the Mac. `tests/act_images_privacy.rs` is the proof.
