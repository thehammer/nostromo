# Agent visuals: pictures an agent shows on the operator's devices (V-S1)

An agent on a personal Mac calls `nostromo.show_picture` with a picture file and a description. The picture
is re-encoded and held on that Mac for 24 hours. The phone later shows a framed offer; the pixels leave the Mac
only when the operator taps Show. A work Mac's visuals never reach a device.

This document is written in two parts. **The Mac side** (the tool, the path policy, the encoder, the store and
the `[uplink] share_pictures` switch) is in the daemon today. **The wire** (the offer note, Show, the relay and
the golden frames) is the next job and extends this file. Until it lands nothing sets the C1 flag, so on a real
Mac every call is refused `primary_not_ready` and nothing reaches a device.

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
| `primary_not_ready` | the primary's last Welcome did not list `agent_visuals_v1` (or the uplink is down) |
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

The primary re-checks these on the wire (the next job); a primary keeps no per-focus picture state.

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
- Nothing is kept on the primary (the next job pins this with a privacy test).
- Operator's manual checks, after the wire has merged and Tokyo, Sendai and Kobe are updated (Tokyo first):
  in a session on Kobe ask the agent to show a PNG from its working tree and see Offered with size and expiry;
  ask it to show `~/.ssh/known_hosts` or a file in another repo and see `path_not_allowed`; set
  `share_pictures = false` in Kobe's `[uplink]`, restart its daemon, and see `pictures_off`.

## Notes for D2

- If Claude Code asks permission for `nostromo.show_picture`, the approval card shows the full tool input,
  including the `path`.
- A root (working folder or focus `project_path`) that is the home folder or contains it (`/` too) is ignored;
  a no-codebase focus may show files from its own private folder under the spaces root, but not from a hidden
  folder below it or from another focus's folder. A folder named for a protected repository is refused even without a `.git`.
