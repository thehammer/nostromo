# Session progress counters (`session_progress_v1`)

So a phone that is usually NOT connected while replies arrive can mark the
sessions that have new content. The daemon only says how far each session has
progressed; read state (what the device last showed for a `(host, tag)`) is the
reader's own.

## The wire

Three optional fields on `SessionInfo`, on every frame that carries it (the
session list a daemon sends for itself, and a satellite's list relayed through
the primary to devices). Omitted when unknown and by older daemons.

| field            | type   | meaning |
|------------------|--------|---------|
| `progress_epoch` | string | opaque, 16 lowercase hex, random. Chosen when the daemon starts tracking the session's counters; kept while they are continuous. A different epoch means "the counters restarted: do not compare numbers across epochs". |
| `reply_seq`      | u64    | completed assistant replies since the epoch began. |
| `activity_seq`   | u64    | coarse transcript-visible activity since the epoch began. `activity_seq >= reply_seq` is NOT guaranteed. |

`Welcome.features` carries `session_progress_v1`. Draw markers only when the
daemon you are connected to announces it AND the row carries the fields (a
satellite on an older daemon sends none; the primary relays what it gets and
never invents them).

### Counting rule (`reply_seq`)

`reply_seq` moves by one when a turn the daemon saw start runs to its end, was
not stopped by the operator, and wrote at least one main-thread assistant text
message (`ActivityTally`, `src/ipc/focus_activity.rs`: the same stream the Mac's
markers come from). It does not move for: a stopped turn (with or without
output), an injected notice turn with no reply, a tool-only turn, a background
subagent's steps or text, a local slash command, an API-error-only turn, or a
transcript replayed on resume. A merged turn is one turn: one reply.

### Activity rule (`activity_seq`)

Moves on a turn starting, a main-thread tool step, a reply, and an approval
being asked. **Coalescing:** at most one increment per second per session,
measured on an injectable clock; events inside the window are dropped (not
deferred), so a busy session moves it at most 60 times a minute.

### Epoch and restarts

Counters are **not persisted**: a new tracker (a daemon restart, clean or a
crash, which are identical because nothing is written) gets a new random epoch
with both counters at 0. The epoch also changes when the session's Claude
session id changes. This was chosen over persisting because a crash would lose
up to the write interval anyway, and a new epoch is the honest signal. Counters
never make everything look unread after a restart because a reader never
compares across epochs.

## Reader semantics

Same epoch and `reply_seq` greater than the value last seen: unread reply.
Same epoch, equal `reply_seq`, greater `activity_seq`: activity. Different
epoch: "unknown since restart". Whether to mark a session never seen in this
epoch with `reply_seq > 0` is the reader's choice; the daemon states only the
facts above.

## Sharing and cost

* Sequence numbers and an opaque epoch only: no text, no turn id, no wall-clock
  time. They ride on the session list row and obey exactly its rules: a session
  withheld from devices (work repo, sharing off, built-in) has no row, so no
  counters.
* A `work`-profile satellite publishes session rows as metadata (state, alive,
  pseudonymous tag), so counters ride along on the rows it does publish; its
  uplink check drops the three fields if the epoch is not 16 lowercase hex.
* The session list is sent only when asked for, never pushed on a counter
  change, so counters add **no frames**; a connected reader re-requests the list.
* An older primary re-encodes a satellite's rows through its own struct and
  drops the unknown fields; an older phone ignores them.
