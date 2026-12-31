# Agent visuals: pictures an agent shows on the operator's devices (V-S1)

An agent on a personal Mac calls `nostromo.show_picture` with a picture file and a description. The picture
is re-encoded and held on that Mac for 24 hours. The phone later shows a framed offer; the pixels leave the Mac
only when the operator taps Show. A work Mac's visuals never reach a device.

This document is written in two parts. **The Mac side** (the tool, the path policy, the encoder, the store and
the `[uplink] share_pictures` switch) and **the wire** (the offer note, Show, the relay, the checks on both Macs
and the golden frames in `tests/fixtures/agent_visuals/`) are both in the daemon. The Kit and iOS apps build
against the wire section and the golden frames; until they ship a phone draws the offer as a one-line note and
shows no Show button.

Working defaults, to confirm with the operator: V2 (View tier suffices to Show), V4 (a per-Mac pictures switch,
on by default on a personal Mac), V5 (PNG, JPEG and HEIC only), V6 (full screen, zoom and Share on the phone),
V7 (the phone's offline cache keeps text only), V9 (the caps below), V10 (sessions on the paired machine are
refused with a visible reason in V-S1: the primary applies neither protected repositories nor the transcripts
switch to its own sessions).

## The contract the app plans build against (C1 to C7)

- **C1** `FEATURE_AGENT_VISUALS = "agent_visuals_v1"`, advertised in `Welcome.features`. A satellite records
  whether its primary listed it, per uplink session, in `VisualPolicy.primary_shows_visuals`. The tool refuses
  `primary_not_ready` while it is false (an older primary cannot decode the new note kind).
- **C2** The offer is a `note` block of `note_kind: "visual"` carrying a `visual` object (`visual_id`,
  `visual_kind`, `title`, `description`, `media_type`, `width`, `height`, `bytes`, `expires_at`). Title at most
  120 characters, description 1 to 500, plain text. Never on another channel; never to a device that is not an
  iPhone or iPad.
- **C3** `visual_show`, `visual_data`, `visual_unavailable` (single use per `show_id`, delivered to the one
  requesting connection).
- **C4** Caps, below. **C5** The tool. **C6** What the transcript carries of the call. **C7** Golden frames.

## The tool `nostromo.show_picture`

Input: `path` (required), `description` (required), `title`, `view_id` (your own focus; another is refused
`not_your_focus`, and `[qa] allow_cross_focus_pane_writes` does not change that: the tool is not a pane tool and
is not in `FOCUS_SCOPED_TOOLS`). It is withheld from a session a network peer is steering.

Success is one text item holding compact JSON:
`{"ok":true,"visual_id":"v_…","width":…,"height":…,"bytes":…,"media_type":"image/jpeg","expires_at":"…Z",
"message":"Offered to the operator's devices: 1600 × 1000, 410 KB, until 2:41 pm tomorrow.","title":…,"description":…}`
(`message` in the Mac's local time; `title` and `description` are the normalised text.)

Refusal: `{"ok":false,"error":"<code>","detail":"<words>"}`. A refusal stores nothing, spends no cap, and never
names the file or its path. Codes, in the order they are checked:

| Code | Meaning |
|---|---|
| `unidentified_caller` | the session cannot be placed |
| `not_your_focus` | `view_id` is not the caller's focus |
| `built_in_focus` | Fred, Teri, Huey, Mother, Perri and the like |
| `network_driven` | a network peer is steering the session |
| `not_shown_from_this_mac` | no `[uplink]` url: this is the primary, or a Mac that is not linked |
| `work_mac` | egress `work` |
| `primary_not_ready` | the primary's latest Welcome did not list `agent_visuals_v1`, or the uplink is down. **Update Tokyo first**: until its Welcome lists the feature, every satellite refuses with this code |
| `transcripts_off` | `[uplink] share_transcripts = false` |
| `pictures_off` | `[uplink] share_pictures = false` |
| `focus_kept` | `device_access(...).withheld`, or a focus the registry does not hold (it cannot be classified) |
| `protected_repository` | the focus, or the file, is in a protected (PHI) repository |
| `description_required`, `text_too_long` | the text rules |
| `not_a_path` | a URL, `data:` or `file:` string, an empty or missing path |
| `path_not_allowed` | outside the allowed roots, or in a hidden folder |
| `not_found`, `not_a_file`, `unreadable` | the open or its `fstat` |
| `source_too_large` | over 40 MB |
| `unsupported_type` | not a PNG, JPEG or HEIC by bytes (GIF, WebP, TIFF, PDF, SVG and the rest); also HEIC on a non-macOS host |
| `animated` | an APNG, or a HEIC image sequence |
| `too_many_pixels` | over 100 million pixels by the header |
| `cannot_fit` | does not fit in 1 MiB even at 512 px |
| `decode_failed` | not decodable; includes the encoder's time, memory or output limits, and the whole call's 20 s bound |
| `encoder_missing` | `nostromo-visual-encode` is not beside `nostromd`: reinstall the daemon |
| `turn_limit`, `hour_limit`, `store_full` | the store's counts |

## The path policy (`src/visuals/path_policy.rs`)

The file is opened **once**, and everything is judged on the open descriptor.

1. A string with a URL scheme (`scheme:`), `data:` or `file:` is refused `not_a_path` before the disk is touched.
   A relative path is joined to the session's working directory.
2. `open(O_RDONLY | O_NOCTTY | O_NONBLOCK | O_CLOEXEC)` once; symlinks are followed (escapes are caught in step 4).
   `fstat` on the descriptor: not a regular file is `not_a_file`; over 40 MB is `source_too_large`; empty is `unsupported_type`.
3. The real path of what was opened is read from the descriptor (`fcntl(F_GETPATH)` on macOS,
   `/proc/self/fd/<fd>` on Linux), never from the string.
4. It must lie strictly under one allowed root, component by component: the session's working directory, the
   focus's `project_path`, the daemon user's temp directory, and `/private/tmp` (`/tmp`).
5. No component below the matched root may start with `.` (`.git`, `.claude`, `.ssh`, `.aws`, `.config`), and the
   path may not lie under a dot-directory of the user's home at all, whichever root matched.
6. A file inside a git repository (or worktree) whose name (or whose worktree pointer) is on the resolved PHI
   list is `protected_repository`; so is a focus the PHI scope holds.
7. The open descriptor is the encoder's stdin. The path is never opened again, so replacing the file after the
   `open` changes nothing about the bytes read.

No file name or path is logged, stored on the primary, or put in an error that leaves the Mac. Logs carry the
`visual_id`, the tag, sizes and the refusal code.

## The encoder (`nostromo-visual-encode`, `src/visuals/encode.rs`)

Decoding runs only in a separate, short-lived process found next to the `nostromd` executable.

- The source descriptor is its stdin (it never sees a path); stdout is a pipe; stderr is discarded; the
  environment is empty; its working directory is a fresh 0700 folder the daemon removes on every exit path,
  the kill included. A refusal is its exit code, one byte, nothing else.
- Limits set in the child before it reads: CPU 10 s, address space 1 GiB (Linux; macOS does not enforce
  `RLIMIT_AS`, so there is no address-space limit there: the pixel cap and the decoder's limits bound memory,
  and a huge-pixel source can peak around 1 GB per child, with two at once), file size 64 MiB, 16 descriptors,
  no core files. The daemon runs it in its own process group and kills the whole group (so a `sips` it started dies too) after 15 s, before its folder is removed. At most two run at once; a third call waits within the call's 20 s.
- stdout: `width u32 LE, height u32 LE, media byte (1 PNG, 2 JPEG), bytes`. The daemon reads at most 1 MiB + 9
  bytes and checks the signature and the header dimensions against the header it was given.
- Pipeline: sniff by bytes (never the extension; an `acTL` chunk before `IDAT`, or a HEIC sequence brand, is
  `animated`); read the header dimensions and refuse over 100 million pixels before any decoding; decode with
  `image::Limits` (20,000 px a side, 512 MiB); apply EXIF orientation; re-encode **from the decoded pixels
  only**. PNG sources that fit stay PNG (alpha kept); everything else becomes JPEG (alpha flattened onto white,
  quality 85, 72, 60). The longest edge is at most 2048 (Lanczos3, never upscaled); if the result exceeds
  1 MiB the picture is scaled by 0.75 and retried down to 512 px, then `cannot_fit`.
- The encoders are given nothing but pixels and a quality, so no EXIF, XMP, ICC profile, comment or PNG
  ancillary chunk (`tEXt`, `iTXt`, `zTXt`, `eXIf`, `iCCP`, `gAMA`, `cHRM`, `sRGB`, `tIME`, `pHYs`) is carried over.
  Pixels are treated as sRGB: a source colour profile is dropped, not converted.
- **HEIC** is converted on macOS only, by `/usr/bin/sips` run inside the encoder child (absolute path, empty
  environment, 10 s limit) in the child's private folder. The daemon-side size cap and a pixel check on the
  HEIC's `ispe` boxes come before `sips` sees a byte; its PNG output is decoded and re-encoded by the `image`
  crate like any other PNG, so metadata is dropped by our encoder, not trusted from `sips`. Elsewhere HEIC is
  refused (`HEIC pictures need a Mac`).
- The `image` crate is pinned exactly (`=0.25.6`), `default-features = false`, features `png` and `jpeg` only.
  It is pure Rust.

## The store (`src/visuals/store.rs`)

`~/.nostromo/agent-visuals/` (mode 0700; `NOSTROMO_AGENT_VISUALS_DIR` overrides it for tests). Each picture is
`<visual_id>.png|.jpg` (0600, written under a temporary name and renamed) with one line in `index.jsonl` (0600):
`visual_id, tag, turn_key, created_at, expires_at, media_type, width, height, bytes`. **No title, description,
path or file name is on disk.** The store survives a daemon restart until expiry. It is swept at daemon start,
every hour, and on each offer: expired files, index lines for missing or resized files, and stray files.

`turn_key` is the session's prompt count when the tool is called; a wake turn shares its prompt's key.

## Caps (C4)

| What | Cap |
|---|---|
| Source file | 40 MB, PNG, JPEG or HEIC by bytes |
| Source pixels | 100,000,000, from the header, before decoding |
| Delivered | longest edge 2048 px, 1,048,576 bytes, PNG or JPEG, one frame |
| Per agent turn | 4 pictures |
| Per focus per hour | 20 |
| Store size | 256 MiB (expired files go first; nothing unexpired is evicted) |
| Availability | 24 hours after the offer |
| Title / description | 120 / 500 characters |

The primary re-checks these on the wire (see "The relay"); a primary keeps no per-focus picture state.

## What the transcript carries of the call (C6)

For the three spellings of the tool (`nostromo.show_picture`, `mcp__nostromo__nostromo_show_picture`,
`mcp__nostromo__nostromo.show_picture`): `input_summary` is the title, else `Picture`; `input_full` is the input
without `path` (and without any key the tool does not define); `target` is none. Activity summaries show only
the tool's own name. An `image` item inside another tool's result never becomes anything: the parser keeps
only a result's `text` items.

## Privacy

- The daemon cannot judge what a picture shows. That is why this is limited to personal Macs, why the operator
  can switch it off (`[uplink] share_pictures = false`, default on), and why nothing leaves the Mac until the
  operator taps Show.
- A work Mac sends only metadata; a protected repository, a kept focus, a built-in focus and a session a
  network peer is steering are refused.
- Nothing is kept on the primary: see "What the tests prove" below.
- Operator's manual checks, after the wire has merged and Tokyo, Sendai and Kobe are updated (Tokyo first):
  in a session on Kobe ask the agent to show a PNG from its working tree and see Offered with size and expiry;
  ask it to show `~/.ssh/known_hosts` or a file in another repo and see `path_not_allowed`; set
  `share_pictures = false` in Kobe's `[uplink]`, restart its daemon, and see `pictures_off`.

## The wire (V-S1)

The golden frames under `tests/fixtures/agent_visuals/` are the contract. If this prose and a fixture disagree,
the fixture wins.

### W1. Feature string

`FEATURE_AGENT_VISUALS = "agent_visuals_v1"`. A **primary** (a daemon with a device hub, the same block that adds
`uplink` and `act`) lists it in `Welcome.features`. It means: this primary understands `note_kind: "visual"`,
routes `visual_show` and re-checks every `visual_data` it relays.

- **Phone:** show the Show button only while the connected primary listed it. Otherwise draw the note's `text`
  and offer no Show.
- **Satellite:** the tool works only while its primary's latest Welcome listed it and the uplink is up
  (`VisualPolicy.primary_shows_visuals`, raised and lowered by the uplink session; lowered on every way out of
  a session). Otherwise it refuses `primary_not_ready`. **Tokyo must be updated first**.

### W2. The offer: a `note` block of kind `visual`

```json
{"kind":"note","note_kind":"visual","text":"Picture shown to devices: Icon candidates, sheet 2 of 3",
 "ts":"2026-12-19T20:41:07.120Z",
 "visual":{"visual_id":"v_3q2LxV0dQ6m8f1Zt4bKc9A","visual_kind":"picture",
           "title":"Icon candidates, sheet 2 of 3",
           "description":"Twelve app icon variants on dark and light backgrounds, numbered 1 to 12",
           "media_type":"image/jpeg","width":1600,"height":1000,"bytes":419840,
           "expires_at":"2026-12-20T20:41:07Z"}}
```

| Field | Rule |
|---|---|
| `note_kind` | `"visual"`. Any other or unknown `note_kind` decodes (as `unknown`) and is drawn as a quiet one-line marker of `text` |
| `text` | `"Picture shown to devices: " + (title or "Picture")`: the fallback line for clients without the feature, and the Mac's line |
| `ts` | The offer time (the tool result's time) |
| `visual` | Only on `note_kind: "visual"`; absent from every other note, so existing notes are byte-identical. A `visual` that fails to decode (a missing or ill-typed field) is ignored: the block is a plain note |
| `visual_id` | `"v_"` + 22 base64url characters. Opaque |
| `visual_kind` | `"picture"`. Any other value decodes as unknown: draw "This app cannot show this kind of content. Update Nostromo." and no Show |
| `title` | Optional. Plain text, at most 120 characters, no newlines |
| `description` | Required. Plain text, 1 to 500 characters, may contain `\n`. No markdown is interpreted |
| `media_type` | `"image/png"` or `"image/jpeg"`: what Show will deliver |
| `width`, `height` | Delivered pixels, each 1..=2048 |
| `bytes` | Delivered bytes, 1..=1,048,576 |
| `expires_at` | UTC, whole seconds. After this Show answers `expired`; the phone may say "No longer available on <host>." without asking |

- **Position.** Directly after the picture tool's successful `tool_result` in the same turn, as a top-level block
  (no `parent_tool_use_id`), live (`session_turn_delta` / `block_appended`) and in snapshots (`session_turns`).
  Rebuilding a transcript puts it in the same place: it is derived from the result at ingest (the result must
  not be an error and must be JSON with `ok: true` and every W2 field in range, from one of the tool's three
  spellings) and is never written to the notes ledger or read back from it.
- **Who receives it.** It travels only in `session_turns` and `session_turn_delta` of the conversation, and every
  client receives it whatever topics it subscribed to (it is kept by `without_notes_unless_model`, like
  "Stopped from <device>"). A paired device that is not an iPhone or iPad gets the block removed. No push,
  notification, activity line, watch payload or Live Activity carries it or its title or description.
- **At most 4 per turn in a snapshot** (`chat_safe::turn_safe`, also on `TurnStarted`); further ones are removed.
  A live `block_appended` cannot be counted per turn on the primary (it keeps no per-turn state), so the live
  path is bounded by the Mac's own cap of 4 pictures per turn.
- **The tool call before it** is a `tool_call` whose `tool_name` is one of the three spellings. Its
  `input_summary` is the title or `"Picture"`; its `input_full` is JSON holding only `title`, `description` and
  `view_id`, never a path; the result content is the tool's success JSON. The phone may hide that pair under the
  visual block or draw it as any tool line.

### W3. Show: one request, one answer

Client to primary (paired iPhone or iPad only):
`{"type":"visual_show","host":"kobe","tag":"coordinator","visual_id":"v_…","show_id":"s_…"}`

`host` is the satellite that hosts the session (without it the answer is `not_on_this_mac`); `tag` is the focus
tag as listed to the device; `show_id` is minted per tap, `"s_"` + 22 base64url characters (128 random bits),
single use: a repeat (from any connection, within 15 minutes; the primary remembers at most 1,024) is answered
`not_allowed`.

Primary to that one connection only, exactly one per `show_id`, or nothing after 15 seconds:

```json
{"type":"visual_data","host":"kobe","tag":"coordinator","visual_id":"v_…","show_id":"s_…",
 "media_type":"image/jpeg","width":1600,"height":1000,"data":"<standard base64, padded>"}
{"type":"visual_unavailable","host":"kobe","tag":"coordinator","visual_id":"v_…","show_id":"s_…","reason":"expired"}
```

`data` decodes to 1..=1,048,576 bytes; the primary has checked the signature and the header dimensions, and the
phone checks again. The frame is under 1.5 MB. `host` on `visual_unavailable` is absent when the request named
none.

| `reason` | When | Phone says |
|---|---|---|
| `expired` | Past `expires_at`, or the Mac no longer holds it (or holds it for another focus) | "No longer available on <host>." |
| `pictures_off` | That Mac's `[uplink] share_pictures` is off now | "<host> no longer shares pictures with devices." |
| `kept` | The focus is no longer readable by devices (kept, withheld, protected, built-in, unknown, transcripts off) | The kept card replaces the chat; the block reads "No longer available on <host>." |
| `host_unreachable` | The primary has no live link to that host | "<host> is not reachable. Try again when it is." |
| `rate_limited` | This device's Show allowance is spent | "Too many pictures just now. Try again in a minute." |
| `not_on_this_mac` | A session on the paired Mac itself (V-S1 shows none) | "Pictures from sessions on this Mac aren't shown on devices yet." |
| `not_allowed` | Not an iPhone/iPad, unpaired or revoked, a work host, a repeated `show_id`, a reply that failed the primary's checks | "This picture could not be shown." |
| anything else | A newer daemon's reason | "This picture could not be shown." |

A reason this primary does not know decodes to `unknown` and is relayed as the string `"unknown"` (serde keeps
no string for `other`); a client reads it as "anything else".

**Timing.** The phone shows Loading for at most 15 seconds, then "<host> did not send this picture." The primary
forgets an outstanding `show_id` after 15 seconds and drops any later answer.

### W4. Allowance

Per device, counted on delivered bytes: 6 MiB in any rolling minute and 48 MiB in any rolling hour (the inbound
picture allowance of Act, mirrored, in a separate counter). A request is checked against the offer's worst case
(1,048,576 bytes): one that would exceed either window is answered `rate_limited` and is not routed. Bytes are
spent only when `visual_data` is delivered, with the decoded length.

### W5. Golden frames

`tests/fixtures/agent_visuals/`: `welcome_with_feature`, `session_turns_with_visual`, `turn_delta_visual_note`,
`note_visual_unknown_kind` (`visual_kind: "chart_v9"` and an extra `series`), `note_visual_malformed` (a
`visual` without `visual_id`), `note_kind_future`, `visual_show`, `visual_data_png` and `visual_data_jpeg` (real
2×2 files), `visual_unavailable_<reason>` for each reason, and `visual_unavailable_future`.
`tests/agent_visuals_fixtures.rs` writes them from the real types (`UPDATE_GOLDEN=1`) and pins how Rust decodes
the four foreign ones.

## The relay

### On the primary (`src/ipc/visual_relay.rs`, `src/ipc/router/visual_routing.rs`)

Every `visual_show` is answered on the asking connection's targeted queue with exactly one `visual_unavailable`,
or is routed. In order:

1. **Who is asking.** A `Paired` connection with a device id, the device active in the registry now, its kind an
   iPhone or iPad (`act::images::kind_may_send_pictures`), and the request in shape (`visual_id`, `show_id`, a
   tag of at most 256 bytes). Otherwise `not_allowed`. View, Pending and Act tiers all read conversations
   (working default V2).
2. **No `host`** (the primary's own session): the same conversation gate an attach gets. Refused: `kept`;
   allowed: `not_on_this_mac`. A kept focus is never confirmed.
3. **`host` named.** Not connected: `host_unreachable`. Egress not personal: `not_allowed`. The focus not
   published by that host (or an opaque id): `kept`.
4. **Allowance** (W4): `rate_limited`, nothing routed.
5. **Route.** A repeated `show_id`: `not_allowed`. Over the per-requester or per-host outstanding limit:
   `rate_limited`. Otherwise one request goes down that host's uplink under an opaque id, bound to
   `(device, host, tag, visual_id, show_id)`, valid for 15 seconds (`VISUAL_SHOW_TTL`).

A reply (`Router::accept_visual_reply`, called from the uplink reader; the generic reply path refuses a Show's id)
is used up first, so a duplicate finds nothing. An id that is not an outstanding Show, was issued to another
host, or is past 15 seconds is dropped and nothing is sent (the phone times out). Otherwise: the frame's `host`,
`tag`, `visual_id` and `show_id` must equal the entry's, the record must be personal, the focus published now,
and the device still active and an iPhone or iPad, or the requester is told `not_allowed` (`kept` for an
unpublished focus). For `visual_data`, in this order: `data` at most `4 × ceil(1 MiB / 3)` characters **before**
decoding; standard padded base64; 1 byte to 1 MiB; `media_type` PNG or JPEG; the header dimensions
(`act::images::dimensions`, which also checks the signature) equal to the frame's width and height and 1..=2048.
Any failure: the requester is told `not_allowed` and the drop is counted (`note_drop`, which names the check,
never content). Then the allowance is spent and the original frame goes, unchanged (nothing is re-encoded), to
the one requesting connection. `drop_requester` drops its entries; a reply for it is dropped.

`visual_data` and `visual_unavailable` are `ServerClass::ActCard` (the approval card's class: `may_receive` is
false for every trust), so they are never broadcast, subscribed to, retained, replayed, numbered in a seq, pushed
or audited. Only `targeted_outbound` lets them through, to `Paired` only. A paired device of any other kind is
sent no visual note and no `visual_data`, and of the `visual_unavailable` frames only `not_allowed` (the answer to
its own request, which says nothing about a picture). A `Tcp` peer's `visual_show` is refused by
`network_policy` (`requires_secure_connection`), and a satellite sending one up its uplink is refused
(`satellite_allowed`).

**Logging.** One `info` line when a picture is shown: `visual shown` with the host, tag, `visual_id` and the
byte count (PRD criterion 32's "picture shown, N KB"). There is **no `ActivityLog` entry**: that log lives in
`src/ipc/act/**` and routed reads are not recorded there. This is a deviation to confirm.

### On the satellite (`Forwarder::visual_plan`, `answer_show` in `src/ipc/uplink.rs`)

A routed `visual_show` opens no routed peer, holds no `live` slot, and runs one `spawn_blocking` for the store
read. In order: a work host answers nothing; a focus a device may not read (the attach decision: shareable, not
kept, not PHI, not built-in, transcripts on) is `kept`; `[uplink] share_pictures = false` is `pictures_off`; a
picture the store does not hold for that tag (`VisualStore::get_for`: unexpired, tag equal, size intact) is
`expired`; otherwise `visual_data` with the stored bytes as base64 and the stored meta. Every answer is stamped
with this host and carries the request's `tag`, `visual_id` and `show_id`. `Forwarder::visual_reply` is the only
path that carries a visual frame (the generic `reply` returns `None` for both). A satellite built with no
`Server::set_uplink_visuals` answers every Show `pictures_off` and never raises the flag. The uplink logs
`visual_show answered` with the tag, `visual_id` and a size or a reason.

### A work Mac

`redact_for_uplink_metadata` drops both visual frames; transcripts are already dropped on the work path; the
forwarder never answers on a work host; the router never routes to one; the tool is refused `work_mac`.

## What the tests prove

- `tests/agent_visuals_fixtures.rs`: the golden frames and how Rust decodes the foreign ones.
- `tests/agent_visuals_privacy.rs`: before Show, nothing any device, the Mac app or the primary received or
  wrote (frames, ring, data directory, captured log) holds the image's bytes, its file name or its path; after
  Show the same holds for the primary's storage, logs and the device activity log; no frame to any device
  holds the path canary with no approval card requested; a work satellite's picture reaches nothing; a watch
  and an unknown kind never receive a visual note.
- `tests/agent_visuals_relay.rs`: Show delivers to the requesting connection only; a replayed `show_id`, a reply
  after 15 seconds (paused clock) and every forged reply (wrong `show_id`, `visual_id`, tag or host; base64 over
  length; a decoded length over the cap; a JPEG labelled PNG; dimensions that differ) are dropped; each W3 reason
  is answered; an allowance spent routes nothing; the C1 flag follows a fake primary's Welcome and the uplink.
- Unit tests in `chat_safe`, `stream_json_visual_tests`, `router::visual_routing`, `visual_relay` and the
  forwarder pin the ingest, the redaction and caps, the router's re-checks, the kind gate and the satellite's
  order.

## The approval card shows the path

If Claude Code asks permission for `nostromo.show_picture`, the held card (`ApprovalRequestWire.input`) shows the
call's full input, including `path`, on the Mac, and to an Act device that asked for cards it is sent as
`SessionApprovalCard` on the routed attach only, exactly as the card of `Read`, `Edit` or `Write` is. The card
is never broadcast, published, replayed or sent on the work path. So: **no path leaves the Mac in the
transcript, the activity, a note or a visual frame; a permission card, if the CLI asks for one, shows the call's
full input like any file tool's card, on the Mac and on an Act device that opened cards.** Pre-approving the
tool so no card appears would need an approvals or session-flag change, which is out of scope; it is an operator
question.

## Notes

- A root (working folder or focus `project_path`) that is the home folder or contains it (`/` too) is ignored;
  a no-codebase focus may show files from its own private folder under the spaces root, but not from a hidden
  folder below it or from another focus's folder. A folder named for a protected repository is refused even
  without a `.git`.
- `VisualPolicy::default()` (the safe policy: both switches off, flag down) shares one process-wide store in one
  temporary folder instead of making one per call.
