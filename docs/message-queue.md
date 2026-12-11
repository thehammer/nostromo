# Message queue wire (`session_queue_v1`)

Slice S1 of the message queue. The daemon gives every user message a stable id, lets a client watch a session's
queue live, and lets the verified Mac app take a queued message back or remove it. It ships no UI (slice S2 builds
the chips and the Up-arrow take-back on this wire). Slice S3 (see "Merging" below) merges typed messages waiting
in the queue into one turn; everything else is written one frame per message, byte for byte as before.

Code: `src/ipc/session_manager/queue.rs`; frames in `src/ipc/protocol.rs`; handlers in `src/ipc/server.rs`;
golden frames in `tests/fixtures/session_queue/` (the Swift decoder tests read the same files).

## What a queued message is

When the user sends a message to a session whose agent is busy, the daemon holds it in a per-session FIFO and
writes it to the `claude` CLI after the running turn ends. Every message sent to a session now has an id from send
time, whether it is written at once or queued. An id is opaque, unique in one daemon run, and carries the daemon
epoch (`q<epoch8>-<n>`).

| Kind | Who made it | In the view | Can be taken back |
|---|---|---|---|
| `typed` | a person typed it into a client (`session_send`) | yes, with the sender's `client_ref` | yes |
| `app` | the app composed it | yes, with an `app_label` | no (`not_allowed`) |
| `device` | an Act phone or iPad sent it (Device Act, see below) | yes, with its `device_name` | yes, at the Mac |
| injected | the daemon (terminal output, Mother notices) | never | no |

`app_label` is one of `mother_overview` (Tell notify), `work_item` (a work-item send, Fred's seed) or `agent_seed`
(a seeded first message of a new focus). The Mac maps them to words.

`session_send` gains an optional `client_ref`: opaque, at most 64 printable ASCII characters, echoed on the typed
entry so a client can recognise its own message. Anything else is ignored, never refused. A `session_send` without it
still works.

## Opting in

`welcome.features` contains `session_queue_v1`. A client that sends `session_queue_watch { tag }` gets the current
`session_queue` snapshot at once and one on every change, on that connection only. A connection that never watches
receives no `session_queue*` frame of any kind (the result and returned frames go only to the connection that asked
or pressed Stop). If the connection is not attached to `tag`, the watch attaches it first.

The watch survives a restart or crash recovery of the session exactly as attachment does: the daemon keeps the
watchers per tag and the restarted session's forwarder uses them. A client does not send the watch again. A client
that detaches or disconnects stops watching.

## Frames

All three frames are `LocalOnly`: never sent to a network peer.

### `session_queue` (daemon to client, REPLACE semantics)

```json
{"type":"session_queue","tag":"cody-1","daemon_epoch":"…","rev":7,"entries":[…],"held":{…},"change":{…}}
```

* `entries`: the queued typed and app messages, oldest first. Each is
  `{id, kind: "typed"|"app"|"device", text, image_count, command, app_label?, client_ref?, device_name?,
  can_take_back}`. `text` is exactly what will be written. `command` is true for a typed slash command (the same rule
  the writer uses). `can_take_back` is true for `typed` and `device`. `device_name` is present only on a `device`
  entry.
* `held`: present when a typed message of the session is held for a Claude sign-in: `{id, hold_id, can_take_back}`.
  It carries no text: the sign-in card owns it. It is not in `entries`.
* `rev`: strictly increasing for a session within one `daemon_epoch`. A client ignores a snapshot whose `rev` is not
  above the last it applied for the same epoch; a new epoch (the daemon restarted) replaces everything.
* `change`: why this snapshot was sent, `{reason, ids}`. Reasons: `queued`, `delivered`, `taken_back`, `removed`,
  `stopped` (Stop dropped the queue), `session_stopped` (the user stopped the session or started a new one; the queue
  is gone). A restart carries the queue and sends a snapshot with no `change`. A burst may be seen as several
  snapshots, and the last one always equals the queue. A message `step` takes off the queue to write is `delivered`
  from that moment; one that could not be written goes back to the front (`queued`).
* A change to injected entries alone changes nothing visible and sends no snapshot.

After a gap in the stream (the daemon's per-client buffer overflowed) the daemon sends the current snapshot again.

### Take back and remove

`session_queue_take_back { tag, id, request_id, operator_nonce }` and
`session_queue_remove { tag, id, request_id, operator_nonce }` are answered with

```json
{"type":"session_queue_result","tag":"cody-1","request_id":"r","id":"…","code":"taken_back","text":"…","images":["…"]}
```

| `code` | Meaning |
|---|---|
| `taken_back` | The entry was queued and is gone. `text` and `images` (absolute paths) are its exact text and images. Never delivered. |
| `removed` | The entry was queued and is gone. No text. Never delivered. |
| `already_delivered` | It was written to the CLI (it is in a ring of the last 512 delivered ids), or its write was still in flight after the wait limit. |
| `not_found` | Anything else: a repeat of a request already answered, an id removed by someone else, one dropped by Stop, one from an earlier daemon run, an injected id, an unknown tag. |
| `not_allowed` | An `app` entry (it stays queued), or the caller may not (below). |

`text` and `images` are present only on `taken_back`. The daemon is the single judge: it waits (bounded by the same
5 s `WRITE_WAIT_LIMIT` Stop uses, with the session lock released) for a write `step` has in flight, then decides
under the session's locks. A message is therefore either queued, or written, or gone, never in between: exactly one
of delivered, taken back, removed or dropped by Stop. If the wait limit elapses with the write still in flight, only
the id being written answers `already_delivered`: that message was off the queue and its write path decides the rest.
Any other id that is not queued keeps its own answer (`not_found`, or `already_delivered` if it was delivered).

A message that leaves by take-back, remove or Stop never runs its delivered hook (a Tell notify never shows "Told")
and stops being the conversation's first-prompt candidate: candidacy passes to the oldest message still queued, or is
cleared, and the next delivered message becomes the candidate.

The held message: take-back returns the original typed text and images (never a `<nostromo-note>` or restart note)
and turns the hold into a pause with nothing to resend (`claude_login_state` shows `paused_no_hold`); nothing is ever
written to the CLI for it. Remove discards it like `claude_login_action: discard`. Messages queued behind a hold are
ordinary entries and can be taken back.

### Stop

`session_interrupt` still ends the turn and empties the queue. The dropped messages' ids and texts go back, in a
`session_queue_returned { tag, reason: "stopped", entries: [{id, text, images?}] }`, to the connection that pressed
Stop, and only if it is the verified Mac app and it watches that tag. The entries are the typed ones, the held message
first, then the queue in order. Every watcher also gets a `session_queue` with `change.reason = stopped`. App entries
are dropped like before and are not returned.

### Session stopped

When the user stops a session (`session_control: stop`) or starts a new one, the queue is discarded with the session,
and every watcher gets a final `session_queue` with `change.reason = session_stopped`, empty `entries`, no `held`, and
the typed ids lost in `change.ids`. A restart or crash recovery does not do this: it carries the queue (and a held
message) to the new process with the same ids in the same order.

### Device entries (Device Act, slice 2)

A message an Act device sends to a focus on a personal satellite (`device_act_send`, checked by the primary and
again by the satellite, see `src/ipc/act/`) is queued exactly like a typed one: written at once to an idle session,
otherwise queued behind the running turn in the same FIFO as Mac-typed messages, in the order messages reached the
host. A concurrent Mac draft is untouched.

* **Kind and label.** The entry's kind is `device` and it carries `device_name`, taken from the satellite's own
  acceptance record of the device, never from the message. The turn that answers it carries
  `sent_from: {device_name, device_kind}` (set from the queue entry the daemon wrote when its echo binds, never read
  from text), and the notes ledger records a `sent_from_device` note so a transcript rebuilt from the CLI's JSONL
  labels that turn again (it is never shown as a block).
* **What the agent is told.** The frame written for a device's message carries one line first in its
  `<nostromo-note>` block (before the model-switch note and the tracker's changes):

  ```
  Sent from iPhone "Hammer's iPhone" (a paired device). It has a small screen and no Mac-only controls.
  ```

  `iPhone` / `iPad` is the kind pairing recorded (a kind with no label is left out: `Sent from "<name>" (a paired
  device).`); with no name the line is `Sent from iPhone (a paired device).` / `Sent from a paired device.`, each
  followed by the second sentence. The name is the one the host knows the device by, with control, bidi and invisible
  characters removed or shown as `⟨U+202E⟩`, `<nostromo-note` neutralised, angle brackets, backticks and double
  quotes turned into apostrophes, and at most 64 characters (`…` when cut). The line is built from the queue entry's
  own kind when the message is written, so it travels with a queued message, is in the held frame a sign-in resend
  writes again (once), and marks a card answer sent as a message. Messages typed at the Mac, injected notices and
  the tracker and model-switch notes carry no such line: no line means "not from a device". Because a device entry
  never merges, no merged frame carries one. The line is information only: no permission, gate or tool decision
  reads it, the stored transcript and every client strip the whole note block, and text inside a message that looks
  like the block or the sentence stays message text. It does not say which device answered a permission prompt.
  When the message carries pictures the line has a third sentence, built only from the entry's closed list of
  sources (`app_screen`, `photo`, `pasted`), in wire order, never from a string the phone supplied:

  ```
  Sent from iPhone "Hammer's iPhone" (a paired device). It has a small screen and no Mac-only controls. It attached 1 picture: a capture of the Nostromo app's own screen on that iPhone.
  ```

  `It attached 3 pictures: <phrase>, <phrase>, <phrase>.` for several. The phrases: `app_screen` is `a capture of
  the Nostromo app's own screen on that <iPhone|iPad|device>`, `photo` is `a picture from its photos`, `pasted` is
  `a pasted picture`. A text-only device line is unchanged. See [device-act-images.md](device-act-images.md).
* **Which build sent it.** When the phone reported its build the first sentence names it:

  ```
  Sent from iPhone "Hammer's iPhone" (a paired device), app build 81f40b076db1 (2026-12-10). It has a small screen and no Mac-only controls.
  ```

  `<commit12>+local` instead of `<commit12>` means the app was built from a tree with uncommitted edits. The clause is
  left out when the phone reported nothing (an older app) or reported anything that is not exactly a lowercase hex
  commit of 7 to 40 characters and a `YYYY-MM-DD` date (`unknown` counts as nothing). The build is **untrusted,
  unsigned, information only**: the app sends it in `Hello.client_build` (`{commit, date, dirty}`, optional); the
  daemon validates it and otherwise drops it to none (never rejecting the Hello, never logging it); the primary keeps
  it in memory per connected device (not in `devices.json`) and sets it itself on the `act` frame it forwards to the
  hosting Mac (`client_build`, optional). It is never taken from the device's signed payload, so nothing signed
  changed. An older satellite ignores the field; an older primary sends none; so no clause appears with either.
  Only hex, a date and `+local` ever reach the note: no free text, no version name. `nostromo device list` shows it
  for connected devices in a `BUILD` column.

  A message typed in the Mac app carries no per-message note. Instead an agent can ask: `nostromo.get_self` returns
  `daemon_build` (`{commit, date}`) and, while the operator app is connected and reported one, `app_build`
  (`{commit, date, dirty}`, else `null`); `nostromo.get_daemon_diagnostics` carries both. The Swift apps get the
  build from `scripts/build-identity.sh`, an Xcode Run Script phase that writes it into the app's Info.plist from git
  (`unknown` without git, never a failed build); Settings shows it (`Build 81f40b076db1 · 2026-12-10`).
* **Take back.** The Mac may take a device entry back or remove it, like a typed one; the device is told
  `taken_back`. App-composed entries still cannot be.
* **Never merged.** Merging needs `typed` entries only, so a device entry is always its own frame and its own turn.
* **Outcomes.** The device hears each step: `queued`, then `delivered` when written; `taken_back`; `refused` with
  `stopped_on_host` when a Stop drops it; `refused` with `session_ended` when the session ends with it queued.
  The satellite keeps a message that has no last word yet (queued behind a long turn) for as long as it has none,
  not only 10 minutes, so its fate still reaches the device and the Device activity log. A `lost` result (the
  daemon stopped after recording the action and before saying how it ended: the text may have gone in) carries
  `reason: "may_have_reached"`; the phone says "It may have reached <host>. Check there before sending again."
* **What is refused before it reaches the session.** Text that starts with `/` after anything the CLI's
  `text.trim()` strips, or after any invisible character (`slash_command`, "Slash commands stay on <host>"), and
  text with an `@` mention the CLI would expand into a file, directory or resource read (`file_mention`, "File
  mentions stay on <host>": the CLI expands `@path` in stream-json input with no permission prompt, so it stays at
  the Mac, where approvals are decided).
* **Stop from a device.** `device_act_stop` does what Stop at the Mac does: interrupts the running turn (only the
  turn it names when it carries `turn_id`, else `not_running`), drops the queue (device entries end
  `stopped_on_host`; Mac-typed entries go back to every verified operator-app connection that watches the tag as
  `session_queue_returned` with `reason: "stopped_from_device"`; when no operator app watches the tag they are held,
  in memory like the queue, and handed to the first operator app that next watches it), and adds a note "Stopped from <device>" to the
  stopped turn (`note_kind: stopped_from_device`, ledgered, shown to every client).

## Who may call what

| Verb | Allowed |
|---|---|
| `session_send` (with `client_ref`) | local peers (unchanged); refused for network peers |
| `session_queue_watch` | any local peer that may attach to the tag; refused for network peers |
| `session_queue_take_back`, `session_queue_remove` | the verified Mac app (`PeerTrust::OperatorApp`) with this connection's `operator_nonce`, re-checked at answer time like `claude_login_action`. Anyone else (another local process, no nonce, a stale nonce) gets `not_allowed` with no content and changes nothing. A network peer is refused at the door (`requires_secure_connection`). |
| `session_queue_returned` text | the operator connection that pressed Stop and watches the tag |

## Logging

New log lines about the queue carry counts, ids, codes and durations only: never message text, image paths or a
`client_ref`. A refusal logs the code, the connection key, the trust class and the pid.

## What survives what

| Event | The queue |
|---|---|
| Session restart, crash recovery | carried: same ids, same order; watchers keep hearing it |
| Stop (interrupt) | dropped; typed entries handed back as above |
| User stop / new session | discarded; watchers told (`session_stopped`) |
| Daemon restart | lost. The queue lives in memory only and is not persisted. The delivered ring and every id are gone too, and the `daemon_epoch` changes, so a client holding an old id gets `not_found`. S2 shows a notice when it sees the epoch change with entries it was showing. |

## Limits

- **Snapshot size.** Every `session_queue` snapshot carries the full text of every queued typed entry, and
  `write_outbound` (`src/ipc/server.rs`) silently drops a frame over 4 MiB. Two queued pastes of about 2.5 MB each
  therefore make later snapshots, and the Stop `session_queue_returned` frame, vanish. This is a known limit; S2 or a
  later slice should use per-entry previews and one frame per returned entry.
- **Lock hold.** Take-back and remove wait up to `WRITE_WAIT_LIMIT` (5 s) for an in-flight write while holding the
  global `SessionManager` mutex on a tokio worker thread. `interrupt` does the same today.
- **User stop discards the queue.** Before this slice, Stop then Restart delivered the queued messages; now a user
  stop discards them, and nothing lets the user recall that text until S2 ships.

## Merging

Slice S3. When a turn ends and the front of the queue holds two or more consecutive mergeable messages, the daemon
writes them to the CLI as ONE user frame, so the agent answers them in one turn.

**Rule.** A message is mergeable when a person typed it in any client (kind `typed`, images allowed) and it is not a
slash command. A slash command, an `app` message, an injected item (terminal output, Mother notices, pane
selections) and the message held for a sign-in are boundaries: each is its own frame and ends the run. A run of one,
and any message sent to an idle session, is written exactly as before (the frame bytes are pinned by
`tests/session_queue_bytes.rs`).

**Where.** Batches form only in `step`, at delivery, under the same locks as the single pop. `pending` keeps
individual messages (ids, chips, take-back, remove). `merge::plan_batches` is the one function that groups them; the
queue view (`merge_group`) and `step` both call it, so the prediction and the delivery agree.

**Caps.** At most 20 messages (`MERGE_MAX_MESSAGES`), 256 KiB of message text (`MERGE_MAX_TEXT_BYTES`) and 20 images
(`MERGE_MAX_IMAGES`) per batch. A run ends before the message that would break a cap; that message starts the next
batch, written on the next turn. A single message over a cap goes alone.

**Frame.** A fresh 32-hex boundary `B` per batch (drawn again if a message contains it). The first line is the only
added prose:

```
<nostromo-batch count="N" boundary="B">The user sent these N messages while you were working: separate messages, in the order sent, each verbatim between its own markers.</nostromo-batch>

<<<MESSAGE-B-1>>>
{text 1}
<<<END-MESSAGE-B-1>>>

<<<MESSAGE-B-2>>>
…
```

Without images the frame is one plain string. With any image it is an array: text block k holds section k (the
header goes in front of section 1) and is followed by message k's image blocks. An unreadable-image note for message
k goes right after section k's END marker, outside the section. The `<nostromo-note>` block (model note, then the
tracker note), when there is one, goes in front of the header, once: one note and one tracker commit per frame,
when the frame binds to its turn. `merge::parse` reads a frame back strictly (header first, count right, markers in
order and carrying `B`, `B` nowhere inside a section, nothing but the unreadable-image note between sections) and
accepts the array form joined with newlines and trimmed.

**Restart note.** The approvals restart note rides only on a message written at once to an idle session; a queued
message never carries it, and a merged frame is always built from the queue, so it carries it zero times (never
once per message). This slice keeps that rule.

**Atomic.** A batch is one `PendingMessage` that carries its original parts. If the write fails, `settle` puts the
parts back at the front, in order, with their ids, as individual entries (chips again); the next `step` re-forms the
batch with a fresh boundary. A successful write records every part id in the delivered ring, so a take-back racing an
in-flight batch answers `already_delivered`. Only app entries carry delivered hooks, and app entries never merge (a
typed entry with a hook is not merged either).

**Held batch.** If the merged frame's turn fails to authenticate, the hold keeps the frame and resends it exactly,
with the same boundary. In the view the hold is ONE held entry whose id is the first part's. Take-back returns every
text joined by a blank line with all the images in order and leaves nothing to resend; remove discards the whole
batch; Stop returns the parts as separate entries (held first). The ring gets every part id when the resend succeeds.

**What the transcript shows.** `Turn.user_parts` (additive; absent or empty for a normal turn) holds the messages as
typed; two or more mean a merged turn, and `user_input` is them joined by a blank line (so a client that ignores the
field shows one readable bubble with no framing). A merged turn never gets an `origin`. The split is never read from
text alone:

* live, the reader calls `SessionTranscript::adopt_batch` when the frame the login cell bound to the turn is a
  batch (what the daemon wrote);
* on a rebuild from the CLI's JSONL (resume), `apply_batch_ledger` splits a turn only when `merge::parse` succeeds
  AND the batch ledger holds its boundary with the same count. A lone typed message that imitates an envelope shows
  verbatim.

The batch ledger is `<dir>/session-batches/<session id>.jsonl`, beside the notes ledger (`src/model/batches.rs`,
swept with it). Each line is `{boundary, count, ts}` and never carries message text. `step` appends it after
releasing the locks and before the write; a failure only costs the split on a later rebuild (the error class is
logged, delivery never waits). A failed write leaves an orphan line that matches nothing.

**Titles.** A conversation backfilled from a JSONL whose first prompt is a merged frame gets its first part as its
title (`conversations::transcript::scan`; no ledger check, a title is not a bubble). The send-time first-prompt
candidate is the first message's own text and survives a batch delivery.

**Gate (`merged_turns_v1`).** Older Macs and every iOS build echo what they send, which would draw a merged turn
twice. `welcome.features` names `merged_turns_v1`; a client that renders merged turns says so in
`hello.capabilities`. Merging is allowed for a session only while EVERY attached connection that can send a user message declared it (a
session with no client attached merges; a local connection that sent no Hello capability, a test client included,
counts as legacy). Network peers (the legacy TCP listener and paired WebSocket devices) never count, declared or not:
they are refused `session_send`, so they cannot send a message to echo, and a phone that renders turns must not hold
back the Mac app's merging. While the gate is closed delivery is one frame per message, as before. The gate is a count of legacy
attached connections kept per tag, recounted on attach, detach and connection drop (a client that disconnects
without detaching reopens it), and every change rebroadcasts the queue snapshot because `merge_group` follows it.

**`merge_group`.** `QueueEntryWire.merge_group` is present, and equal, on entries `plan_batches` puts in one group of
two or more; absent on singletons, commands, app entries and the held message. Entries queued behind a held message
may be grouped. The Mac shows `· sent together` in the queue header exactly when any entry has one.

**Old clients.** A Mac older than S3 or any iOS build before this slice never declares the capability, so while one is
attached nothing merges for that session. A client that does declare it but ignores `user_parts` shows one bubble
of the joined text.

## Not in this slice

Steering and interrupting mid-turn (S6), a setting to turn merging off, reordering, and persistence of the queue.
