# Fred: "Needs you" and source states

The daemon (`nostromd`) reads the operator's mail and calendar (Microsoft
Graph, plus optional Google accounts) and publishes one `FredState` frame. Besides
the mailbox and calendar snapshots it carries two things the Mac shows as they
are: the **Needs you** list and **one state per source** in a closed vocabulary.
Both are computed by fixed rules in `src/data/fred_needs_you.rs` (pure, no
model). Signing in to Microsoft 365 is covered in
[microsoft-setup.md](microsoft-setup.md). `FredState` is a sensitive frame: it stays on the host whose daemon read
the content and is never sent to a network peer or the satellite uplink. Logs
carry counts, closed-class states and kinds only.

## The list: rules R1 to R5

A row leaves when its source says it is handled.

| Rule | Kind | A row exists while |
|---|---|---|
| R1 | `meeting_soon` | a timed, not cancelled, not declined event has `start - 10 min <= now < start + 10 min` (it carries its join link) |
| R2 | `invite` | an event starting in the next eight days (from local midnight today) that the operator did not organize, has not cancelled and has not answered (`notResponded` / `none`) has not started yet |
| R3 | `unread_mail` / `vip_mail` | a mailbox item is unread (per account in multi-account mode); a VIP sender is `vip_mail` |
| R4 | (count) | the badge number is the rows plus the unread mail beyond the snapshot's 100-item window, so it equals the real unread count |
| R5 | (order) | `meeting_soon` (soonest first), `vip_mail` (newest first), `invite` (soonest first), `unread_mail` (newest first) |

At most 200 rows are sent; `count` is not capped. Row ids are stable:
`mail:<item id>`, `invite:<event id>`, `meeting:<event id>`.

## The states: rule R6

Every source (`mail`, `calendar`) is in exactly one of these states. The Mac
words them the same way for every source.

| State | Means | Shown as |
|---|---|---|
| `live` | pushed updates are working (not produced yet) | Live |
| `checked` | the last read succeeded | Checked `<time>` |
| `catching_up` | nothing read yet, or the Mac just woke | Catching up… |
| `live_off` | pushed updates are off (not produced yet) | Live updates off |
| `stale` | the last read failed; older rows stay, dimmed | Not updated since `<time>` · Retry |
| `rate_limited` | the provider asked us to wait until `retry_at` | Paused by `<source>` until `<time>` |
| `signed_out` | sign-in is needed | Sign in to `<source>` |
| `not_set_up` | the source is not configured | |

The mapping from a snapshot's state is: loading to `catching_up`; fresh and
empty to `checked`; stale and error to `stale`; rate limited, unauthenticated
and not configured to `rate_limited`, `signed_out` and `not_set_up`.
`checked_at` is the last successful read (none at first launch).
`failing_accounts` names configured accounts (labels from config, not content)
that are stale, rate limited or signed out while the others work.

## The summary: rule R7

`summary` is `clear` only when there are no rows **and** every source is
`checked`/`live` with a successful read inside its freshness window (mail: three
mail polls but at least 2 minutes; calendar: 5 minutes). It is `has_items`
when rows exist, otherwise `unknown`. "Nothing needs you" never appears without
a recent successful read, and never at first launch. Rows of a stale or rate
limited source stay and are `dimmed` (in multi-account mode only the failing
accounts' rows). `worst` is the source with the highest severity (`signed_out`
6, `stale` 5, `rate_limited` 4, `live_off` 3, `catching_up` 2, `not_set_up` 1,
`checked`/`live` 0; ties in the order mail, slack, calendar).

## Reading often: polls and refreshes

- The calendar is read every **2 minutes**: one `calendarView` of local midnight
  today up to eight days later, asking for 1000 events a page (Graph's
  documented maximum for `$top`; unverified against the live API: if Graph
  answers 400 to the first page, the source logs it and reads 100 a page for
  the rest of the process), so one page is
  the normal case: about 30 requests an hour per Microsoft account. A read
  follows at most 5 pages (at most 150 requests an hour, only on a calendar of
  more than 1000 expanded instances); past that it stops, logs "calendar read
  hit the page cap", and publishes what it read as `stale` with the reason "the
  list may be incomplete", never `checked` and never `clear`. Today's events
  fill `events`; the invites fill `pending_invites`.
- An all-day invite counts by date in the daemon's local zone: it stays in
  "Needs you" until the end of its last local date, including a multi-day
  invite on its second and later days (the source keeps an all-day event that
  overlaps today or later; its end date is exclusive). A timed invite stays
  until it starts.
- A wake (or a Retry or open request) does not override `rate_limited` while
  its `retry_at` is in the future: the state keeps its time and the read happens
  when the pause ends.
- A read happens at once when Fred is opened, on Retry and on wake.
  `WorkRefresh { fred: true, fred_source, fred_reason }` asks one source
  (`retry` or `opened`); without `fred_source` it asks every source.
- Requests are debounced per source: one within 2 seconds of the last accepted
  request for that source is dropped, and signals that queue up while a source
  is busy are one read.
- The frame is sent when it changes. A source that notifies with nothing new
  sends nothing: a frame byte-identical to the last one sent is skipped.
- Four things send it even when it is identical: the daemon's start, a wake,
  every 30 seconds (`FRED_REBROADCAST`: rows age out, such as a meeting passing
  its 10-minute mark, and freshness windows lapse), and a republish (below).
  `slack_state` follows the same rules, except that the 30-second tick never
  sends it.
- A client that connects is replayed the last frame from the daemon's retained
  cache, so a skipped frame is never missed. When the task that keeps that cache
  falls behind, it clears the cache at once and asks for a republish. The first
  fall-behind asks at once; others within 2 seconds of the last request
  (`REPUBLISH_MIN_GAP`) share one more when the 2 seconds end, so the cache is
  always refilled after the last one. Until then (2 seconds at most) a client
  that connects may be replayed nothing.

## Wake: rule R8

Every 10 seconds the daemon compares the wall clock with the monotonic clock
(which stops while the Mac sleeps). A gap over 30 seconds is a wake: every
source reports `catching_up` until its next completed read, and each is asked
to read at once, past the debounce.

## Ask Fred and archiving

The Ask Fred prompt is a self-contained copy of the message's headers, subject
and body; it carries no message id (`ClientMsg::FredSeed` is only `request_id`
and `text`). Archiving the source message, or undoing that, therefore does not
disrupt the focus, even though Graph gives the message a new id. The limit: the
prompt is capped at `FredDetailPrompts.maxPromptBytes`, so a long body is cut,
and the focus cannot fetch the rest by id, whether or not the message was
archived.

## Wire

All additions are optional on the wire, so an older app decodes a new frame and
a newer one decodes an old frame. Words an older reader does not know decode to
`Unknown`. The frames are pinned by `tests/fixtures/fred/*.json`, produced by
the real serialisers (`tests/fred_wire_golden.rs`).
