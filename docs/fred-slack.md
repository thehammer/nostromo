# Fred and Slack: the read-only client

This is the foundation under Fred's Slack source (slice S1): a Slack Web API client that can only read
and mark read, a place for the tokens, and a fake Slack for tests. The source that uses it is described
further down ("the source"); the daemon does not start it and there is no wire message yet. Nothing here
calls the real Slack in a test.

Code: `src/data/slack/` (`client.rs`, `limiter.rs`, `error.rs`, `credentials.rs`, `keychain.rs`).
Fake: `tests/support/fake_slack.rs`. Tests: `tests/slack_client.rs` and, for the log guard,
`tests/slack_log_guard.rs` (its own binary with a process-wide subscriber, so a parallel test can never
hide a log line from it).

## Where the client can connect

`SlackOptions` has no public base URL. Production is pinned to `https://slack.com/api/`; the only other
base is a loopback one from `SlackOptions::for_tests` (the `test-support` feature), which refuses any
other host, a query, a fragment, credentials or a path. The HTTP client follows no redirects and is
`https`-only (the loopback test base is the one documented exception). The token goes in the
`Authorization` header and nowhere else; the fake Slack refuses a token in the URL or form body and the
wrong HTTP verb for a method. A response is read in chunks and stops at 16 MiB (`SlackError::TooLarge`).

## Methods the client can call

`SlackMethod` is an enum, not a string. Adding a method means adding a variant in a reviewed change;
a test reads every file in `src/data/slack/` and fails on any method-looking string that is not below,
and on `chat.`, `reactions.`, `files.`, `search.`, `dnd.`, `users.profile.set`, `users.setPresence` or a
`conversations.` join / leave / archive / rename / kick / invite / setTopic / setPurpose / create /
open / close anywhere in them (comments included).

| Variant | Method | Verb | Token | Tier |
|---|---|---|---|---|
| `AuthTest` | `auth.test` | GET | user | special; budgeted as Tier 3 |
| `AuthRevoke` | `auth.revoke` | POST | user | Tier 3 |
| `UsersConversations` | `users.conversations` | GET | user | Tier 3 |
| `ConversationsInfo` | `conversations.info` | GET | user | Tier 3 |
| `ConversationsHistory` | `conversations.history` | GET | user | Tier 3 |
| `ConversationsReplies` | `conversations.replies` | GET | user | Tier 3 |
| `ConversationsMark` | `conversations.mark` | POST | user | Tier 3 |
| `UsersInfo` | `users.info` | GET | user | Tier 4 |
| `UsergroupsList` | `usergroups.list` | GET | user | Tier 2 |
| `TeamInfo` | `team.info` | GET | user | Tier 3 |
| `EmojiList` | `emoji.list` | GET | user | Tier 2 |
| `AppsConnectionsOpen` | `apps.connections.open` | POST | app (`xapp-`) | Tier 1 |

The write scopes Mark read needs (`channels:write` and friends) also permit archiving, renaming and
inviting. The client's allow-list is what confines it.

`ConversationsMark` stays in the allow-list, but the real Slack app may have a read-only manifest, so
the write scopes are optional (see Scopes). **The caller must check `ScopeCheck::mark_read_available`
before it offers or calls Mark read** (S1b and S1d must).

## Rate limits

Per method, a sliding one-minute window at a budget below Slack's floor: Tier 1 → 1, Tier 2 → 18,
Tier 3 → 45, Tier 4 → 90. A call over budget waits; if the wait would be longer than 60 seconds it
returns `SlackError::Budget` instead. On a 429 or an HTTP 200 with `"error": "ratelimited"` the method
is blocked until `now + Retry-After` (missing or unreadable header: 30 s; never more than 15 minutes);
calls during the block return `SlackError::RateLimited { until, retry_in }` without sending anything. One call never waits more than the 60 seconds in total.
`Limiter::blocked_until()` feeds the source's "Paused by Slack until" state.

## Scopes

`auth.test`'s `X-OAuth-Scopes` header is checked by `check_s1_scopes`:

- read (required): `channels:history channels:read groups:history groups:read im:history im:read
  mpim:history mpim:read users:read usergroups:read team:read emoji:read`
- write (optional, Mark read only): `channels:write groups:write im:write mpim:write`
- implicit (accepted, never required): `identify`. Slack adds this read-only scope to a user token on its own;
  the app's configured scopes never list it, so it cannot be removed.

`ScopeCheck.missing` lists only read scopes. `mark_read_available` is true only when all four write
scopes are granted: a read-only sign-in is accepted with it false. Any scope outside those seventeen
(`chat:write`, and also legacy scopes that grant writes without the word, such as `client`, `post` or
`admin`) is listed in `unexpected`; S1 refuses such a sign-in.

## Where the tokens live

Tokens live only in a `SlackCredentialStore`.

- macOS: one generic-password item in the login Keychain, service `dev.nostromo.fred.slack`, account
  `default`, value `{"v":1,"user_token":…,"app_token":…|null,"team_id":…,"user_id":…}`. `nostromd`
  reads and writes it itself.
- Elsewhere: `StoreError::Unsupported`. Slack is not offered on the Linux primary.

The item uses the login keychain's default accessibility (readable while that keychain is unlocked,
not synced). Token strings, the stored struct and the Keychain bytes are zeroed on drop.

`StoreError` is `Denied`, `Unsupported`, `Corrupt` or `Other(code)`. A missing item is `Ok(None)`, not
an error. The item is never deleted because a read was denied; only an explicit sign-out deletes it.

### The macOS prompt

`nostromd` runs as a launchd user agent in the login session. The first time it reads the item after
the item was created by a previous build of `nostromd`, macOS shows:

> nostromd wants to use your confidential information stored in "dev.nostromo.fred.slack" in your
> keychain.

with **Always Allow**, **Deny** and **Allow**. `make install` signs `nostromd` ad hoc by default, so the item's
access list matches only the exact build that created it or was last allowed. The dialog can come back
after each daemon update. A stable signing identity stops that (README, "Keep Keychain trust across rebuilds"). **Always Allow** (it asks for the login password) answers it until the next
update.

**Deny** (or Cancel, or no UI available) gives `StoreError::Denied`. Slack then shows that it can't
read the Slack sign-in from the Keychain, with a Try again. Try again reads the item again, which asks
again. The item is untouched. Keychain calls block, so callers use `credentials::run_blocking`
(`spawn_blocking`, 120 s); an unanswered prompt counts as `Denied`.

A stable signing identity for `nostromd` would end the repeat prompts. That is an open decision, not
part of this change.

### The Graph token is still a file

Microsoft Graph's token stays in `~/.cache/nostromo/graph-token.json` exactly as before. Nothing in
the Slack code reads or moves it.

## What is never logged

Errors are a closed set of classes (`SlackError`). Their text is plain English and carries no token,
no parameter value and no response body. An unknown Slack `error` string becomes `Other` and the
string is dropped; a decode failure's text is dropped. `SlackSecret` prints as
`SlackSecret(<redacted>)`, has no `Display` and no `Serialize`. A TRACE-level log capture in
`tests/slack_client.rs` checks that a planted token, team name, channel name, message text, parameter
value and error string appear nowhere.

## The fake Slack

`FakeSlack` (wiremock, shared state) models a workspace: team, users, user groups, `im` / `mpim` /
public / private conversations (with `is_ext_shared`), membership, messages with threads, edits,
subtypes and files, and a per-conversation `last_read`. `unread_count_display` appears on `im` only;
`last_read` appears on channels only while `channels_expose_last_read` is true, so a test can run
under either answer. Controls: `deliver`, `edit`, `delete`, `mark_read_elsewhere`, `revoke`,
`rate_limit` (429 plus `Retry-After`, once), `rate_limit_all` / `clear_rate_limit` (every method, until
cleared), `go_down` / `come_back` (every method answers 503 until cleared), `ratelimited_body`, `fail_with`, `stall`, `requests`, `marks`,
`revoked_at_slack`. Socket Mode is added to the same file by S1c.

# Fred and Slack: the source (S1b)

The source keeps an in-memory model of his conversations, decides what is unread and what needs him,
marks things read, and keeps itself current inside a request budget. **The daemon does not start it
yet**: `nostromd` wires it (with the frames, the IPC verbs and the MCP tools) in S1d. Everything here is
exercised by tests against the fake Slack.

Code: `src/data/slack/{model,rules,render,emoji,source,local_state,facts}.rs`, `src/data/power_source.rs`,
the Slack input of `src/data/fred_needs_you.rs`, and the Slack refresh hook of `src/data/fred_refresh.rs`.
Tests: unit tests in each module, `tests/slack_source.rs`, `tests/slack_pacing.rs` and `tests/slack_source_log_guard.rs`.

## The model (memory only)

Conversations (`Im`, `Mpim`, `Public`, `Private`) with their `last_read`, a Nostromo-local mark, the newest
message seen, unread and mention counts and at most 200 recent messages; tracked threads (at most 300);
his groups; a user-name cache (at most 5,000, `users.info` at most 30 a minute); the team; custom emoji
names (refreshed every 6 h). It is never written to disk. A revoked sign-in drops all of it at once.

## Rules (pure functions in `rules.rs`)

* **Unread.** A DM or group DM uses Slack's `unread_count_display` when given (never less than the messages
  the model holds). A channel counts messages newer than its cursor except his own, thread replies that were
  not also sent to the channel, and the subtypes `channel_join channel_leave group_join group_leave
  channel_topic channel_purpose bot_add bot_remove`.
* **Cursor.** Slack's `last_read` when Slack exposes it for the conversation (`channels_last_read = yes` in
  step 0, the case for this workspace); otherwise a Nostromo-local marker, set by Mark read and by the first
  sight of the channel (so a new sign-in does not flood Needs you with history). Unread is always the
  messages after `max(Slack's last_read, local mark)`: a local mark never hides a message newer than it.
* **Mentions.** Unread messages containing `<@ME>` or `<!subteam^G>` for one of his groups (with or without a
  `|label`). `@here`, `@channel` and `@everyone` never count.
* **Needs-you rows.** `slack_dm`: one per DM or group DM with unread (title: the newest unread message,
  first 140 characters without markup; `from`: its sender; `at`: its ts; id `slack:<conv>`).
  `slack_mention`: one per unread mentioning channel message (`slack:<conv>:<ts>`). `slack_thread`: one per
  tracked thread with a reply, not his, newer than its local marker (`slack:<conv>:<thread_ts>:thread`).
  Never his own messages, never channel activity without a mention. Rows leave when the cursor passes them.
* **Order** (R5 in `fred_needs_you`): `meeting_soon`, `vip_mail`, then `slack_mention` and `slack_dm`
  together (newest first), then `slack_thread`, then `invite`, then `unread_mail`. Mail and calendar rules
  are untouched; `needs_you_with_slack` takes the Slack input, `needs_you` is `needs_you_with_slack(.., None, ..)`.
  Rows of a `stale` or `rate_limited` Slack are dimmed.
* **Text** (`render.rs`): Slack `mrkdwn` to `Text | Mention | Group | Channel | Link | Emoji | Code | Pre |
  Bold | Italic | Strike`. Only `http`, `https` and `mailto` links survive. Unknown users show as "someone".
  Standard emoji short codes become Unicode from a built-in table; other names stay `:name:`.

## What Slack does not tell us

* **Muted conversations are not known.** A mention in a channel he muted in Slack still appears.
* **Sidebar sections and "threads I follow" are not known.** "Followed threads" are threads he started or
  replied in (found through the `reply_users` of a parent, his own messages, or live events) and threads
  where he is mentioned. A thread that has been quiet for more than 24 hours is looked at again only at
  catch-up (and by live events once S1c exists); a mention inside a thread he never replied in is found
  only through live events or because the parent itself mentions him.
* **Thread read state is Nostromo-local.** Mark read on a thread moves a local marker; Slack's own thread
  state is not changed (the UI says so).
* **Read markers are not pushed** outside the closed RTM API, so reading elsewhere is found by polling.
  Unread DMs and group DMs are checked within 60 s on power and 120 s on battery when 10 or fewer are
  unread; channels are checked in a round robin (see "Modes and request budget"), so with many unread
  channels a channel read elsewhere clears after about `unread channels / 10` ticks, at most
  `unread channels / 5` when 5 or more DMs are unread too (60 unread channels: 6 to 12 minutes on power,
  12 to 24 on battery; 300: 30 to 60 minutes on power, 60 to 120 on battery).
* **In polling mode, edits and deletes of messages already held are never seen.** A deleted unread
  mention stays a row, and an edit that adds a mention is missed, until live events (S1c) or a catch-up.

## Modes and request budget

| Mode | What runs |
|---|---|
| Catching up (start, wake, Retry, sign-in) | While the conversation queue is not empty no polling tick runs (the first tick is one interval after the queue empties), so no conversation is read twice. `auth.test` (scopes), `team.info`, `usergroups.list`, `users.conversations`; then per conversation `info` and `history`. DMs first, then the 20 most recently active channels (state `catching_up` until those are read, target ≤ 30 s), then `checked` while the rest complete within the Tier 3 budget (100 conversations ≈ 4-5 minutes). |
| Polling (branch P always; branch L while Socket Mode is down, `live_off`) | A tick every 60 s on power, 120 s on battery. Hot set H (at most 30, newest first): DMs with a message in 7 days, every conversation unread now, channels he posted in or was mentioned in during 24 h, tracked threads active in 24 h. Each tick: `history` (threads: `replies`) for H, `info` for at most 10 unread conversations (below), a cold sweep of the next 10 channels outside H (round robin, so every channel is seen about every 10 minutes on power). |
| Reconcile (branch L while Live; S1c switches it in) | Every 5 minutes `users.conversations`, `history` for the 5 most active of H and a sweep of 5; plus `info` for each unread conversation every 60 s on power / 120 s on battery. Live events feed `SlackSource::apply_event`. |
| Heartbeat | When no user-token call succeeded in 60 s, one `auth.test`, so a revoked credential is seen within about 60 s. On battery the tick (every 120 s) is itself the heartbeat: the heartbeat waits as long as a tick, so a revoked sign-in is seen within one tick (120 s). Without that, the heartbeat would add 30 requests an hour and push a busy battery hour to 1,530. Its deadline moves when it is *attempted* (see "Pacing rules"), and it backs off while it fails. |

**`info` is bounded.** A read-only app cannot clear Slack's own unread state, so dozens of unread channels
at first sign-in is normal, and the `info` calls must not grow with them. The arithmetic: 3,000 requests/h
at one tick a minute is 50 per tick; H takes at most 30 `history`/`replies` calls and the sweep 10, which
leaves `INFO_PER_TICK = 50 - 30 - 10 = 10` `info` calls per tick (per unread check in Reconcile). Unread DMs
and group DMs go first (half the slots, more when channels leave some free), then a round-robin slice of
unread channels with a persistent in-memory cursor, so every unread channel is reached within
`ceil(unread channels / free slots)` ticks (free slots: 5 to 10) and none starves. The hourly total is therefore under the cap, and
under 45 per method per minute, for any number of unread conversations. Assumptions: a tick every 60 s on
power or 120 s on battery, H of at most 30, a sweep of 10 and no failures.

| Mode | Idle (nothing unread, nothing changing) | Busy (10 or more unread conversations, H = 30) | Hard cap |
|---|---|---|---|
| Polling, on power | ≤ 1,100 requests/h | ≤ 3,000/h | 45 per method per minute (S1a limiter) |
| Polling, on battery | ≤ 550/h | ≤ 1,500/h | same |
| Reconcile (Live), on power | ≤ 200/h | ≤ 800/h | same |
| Catching up | ≤ 2 × conversations, spread over ≤ 5 min | | same |

`tests/slack_source.rs` asserts these with the fake's request counters over simulated hours (a manual
clock; no wall-clock hour). Power comes from `pmset -g ps` (5 s timeout, re-read every 60 s; any failure, or
a non-macOS host, counts as power).

## Pacing rules

`run_loop` is `step()`, then sleep `loop_wait()` (commands and wakes are `select!`ed beside the sleep). These
rules keep a deadline that does not move from turning into a busy loop and a flood of frames:

- **The loop floor is 50 ms** (`MIN_LOOP_WAIT`). It only paces turns the engine's own timers ask for; a command
  or a wake never waits for it. Back-to-back catch-up chunks cost at most about 0.6 s extra for 100
  conversations; a stuck deadline is capped at 20 turns a second instead of 1000.
- **Every deadline is advanced on attempt.** A scheduled call moves its own deadline before it runs, never only
  when it succeeds, or a network that is down keeps it due forever. The heartbeat is due at
  `max(last_user_ok + interval, next_heartbeat)` (one helper, `heartbeat_due`, read by both `next_due` and
  `run_due`); an attempt sets `next_heartbeat = now + interval`, a failure `now + min(interval × 2^failures, 10 min)`
  (60, 120, 240, 480, 600 s on power), and any successful call resets the backoff. A refused sign-in still
  signs out at once. Ticks (`next_tick`) and reconcile passes already move at the start of the pass.
- **No client, no deadlines.** `next_due` waits 60 s (`NO_CLIENT_RECHECK`) when there is no client: not set
  up, signed out, or `Active` without a client (unreachable today, pinned by the in-module test in `source.rs`).
- **Publish only on change.** `publish()` is `send_if_modified`: a step that leaves the view as it was wakes
  nobody (`SlackView` derives `PartialEq`; its privacy-safe `Debug` is unchanged). A pass legitimately moves
  `checked_at`, so an idle hour still publishes about once a pass. The broadcaster's 30 s keep-alive
  (`FRED_REBROADCAST`) re-sends `fred_state` from the current view on its own tick and does not depend on it.
  `SlackSource::publishes()` counts the views actually sent.
- **The socket backoff resets only after a stable connection.** See "Backoff" under Socket Mode:
  `stable_after` (30 s).

## Pacing harness

`tests/slack_pacing.rs` drives the engine exactly as `run_loop` does, for ten simulated minutes per mode:
`step()`, then `SlackSource::loop_wait()`, then advance the manual clock by that wait. `loop_wait()` is
`next_due().max(MIN_LOOP_WAIT)` and is the only place the loop's wait is computed (`run_loop` calls it too),
so the harness and the loop cannot drift apart. It bounds three counters per case: loop turns, published
views and API requests. This is the check that would have caught the Live busy loop of 2026-12-17: the older
rig advances its clock by a fixed cadence, so it never asks the engine when it next wants to run.

- **The invariant**, checked after every step: `next_due() > 0`, except in a run of zero-wait turns that
  began in `catching_up` (the engine reads the rest of the queue in chunks of 8 back to back, about 13 chunks
  for 100 conversations) or after a step that moved the clock itself (the limiter waited, so deadlines passed
  inside the step). No such run may be longer than the case's `max_zero_wait_run`.
- **The floor.** After every step the driver also checks the engine's own wait: never zero and never below
  its floor (`Paced::floor`, `MIN_LOOP_WAIT` for Slack). `the_loop_floor_is_fifty_milliseconds` pins the value.
- **Fail fast.** The driver stops at the first violation, before it would run turn `max_turns + 1`, so a
  spinning engine costs milliseconds, not hundreds of thousands of fake HTTP calls. The failure names the
  mode, the counter and the simulated second. The `driver_*` cases prove the driver itself bites (a toy engine
  that publishes 50 times a step, a zero wait, a wait below the floor).
- **Bounds.** Requests are the hourly budgets above scaled to ten minutes and rounded up; turns and
  publishes are about twice the measured value (always far below one turn per simulated second). Each bound
  has the measured value beside it in a comment.
- **Pieces.** `tests/support/spin_guard.rs` is generic (a `Paced` trait, `PacingBudget`, `PacingReport`, `drive`,
  `assert_within`; no Slack types) so another engine can use it. `Rig::pace` in `tests/support/slack_source_rig.rs`
  is the Slack adapter: publishes through the engine's own `publishes()` counter (a watcher's `has_changed`
  sees at most one per step), requests through the fake's counters. `Paced::advance` is `async` so an engine
  on tokio's paused time can plug in.
- **Manual clock only.** Never `#[tokio::test(start_paused = true)]`: a paused tokio clock fires the client's
  request timeout against the HTTP fake.

To add a mode: seed a fake, bring the rig to the state (`settled(...)`, then the command or fake switch),
call `pace(label, &mut rig, &caps(turns, publishes, requests))`, run it with `--nocapture` to read the measured
values, and set the bounds as above. **Every deadline in `next_due` is advanced on attempt and has a pacing
case**, including the case where its call fails (`go_down()`, `rate_limit_all(secs)`): a deadline that
`run_due` does not advance is exactly the bug this guards against. Covered failure modes: network down and
rate-limited (Polling and Reconcile, each with a recovery check), not set up, signed out, and a Retry from not
set up back through `Starting`.

## States

`not_set_up` (no credential), `signed_out` (reason `sign_in_ended` when Slack refuses the token: all
content is dropped at once, the engine stops calling Slack until a new credential is saved; `keychain_denied`
when the Keychain refuses, Retry reads the store again; `scopes_refused`), `catching_up`, `checked`
(`live` while reconciling, `live_off` while polling because the live channel is down), `rate_limited` (with
`retry_at`; the blocked method waits, other work continues), `stale` (a tick could not reach Slack; data
kept, `checked_at` is the last good tick). Every loop runs under the Fred supervisor with a 60 s iteration
deadline, so a stuck call never parks the source.

## Mark read

`mark_read(conv, thread, up_to)` refuses `up_to` newer than the newest message the model holds.
A conversation: `conversations.mark(channel, up_to)` when the sign-in has the four `*:write` scopes
(`mark_read_available`), then the cursor moves. **Without them Slack is never asked**: the call returns
`MarkError::Unavailable`, a Nostromo-local mark is kept (so the row leaves) and the Mac hides or disables the
control with a plain reason. A thread: a local marker only, never a Slack call. Opening a conversation
(`Messages`) never marks. Only code inside the daemon can call it (S1d gates the IPC verb).

**Fred never moves Slack's read mark backwards.** Slack moves its mark to whatever ts it is given, so an older one would
make newer messages unread again. A conversation mark older than the current one (Slack's `last_read` when Fred
knows it, else the local mark) is refused with `MarkError::Older` (`mark_read_older` on the wire): Slack is not called and the
local mark is unchanged. A mark equal to the current one is a success with no Slack call. A read-only app still
answers `Unavailable`, and `BeyondNewest` is checked first.

## What is stored locally

`~/.nostromo/fred/slack-local.json` (0600; the directory is 0700 when Nostromo creates it, an existing `~/.nostromo/fred` keeps its mode because the shared token store never changes a directory it did not create; written atomically with a unique temp name): local
marks per conversation and the tracked threads' ids, flags and markers. Ids and timestamps only; never a name,
a channel name or any text (a test plants names and text and greps the file). Message content is never written
to disk and never logged: log lines carry counts and closed words only (a TRACE capture test plants strings and
looks for them).

An **explicit sign-out** (`slack_sign_out`: the person asked for it all to go) deletes this file too, best effort:
the sign-out never fails because the file could not be removed, and the marks and tracked threads are forgotten in
memory so nothing writes them back. A change of credentials (a new sign-in, or the Keychain item replaced) is
not a sign-out and keeps the file. A revoked or ended sign-in (the source says `sign_in_ended`) also keeps it.

## The internal fact stream

`SlackSource` publishes a closed fact per new message it handles on a small bounded `broadcast` channel:
`{ conversation_ref, kind (dm | mention | thread_reply | channel_message), ts }`. No text, name, channel name,
user id or file. The reference is an opaque hash with a per-process key. The type is not `Serialize`, its
`Debug` prints neither the reference nor the timestamp, a lagging receiver drops (never blocks the source),
and with no receiver it costs one `receiver_count` check. Nothing consumes it yet: the push engine, the device
hub, the wire, logs and MCP tools do not touch it (a policy test greps for that). A consumer arrives with S2.

# Fred and Slack: the wire and the boundaries (S1d)

`nostromd` starts the Slack source on a Mac and puts it on the local wire. His Slack content stays on
the one Mac that holds the sign-in: not to the primary, a device, another Mac, a push payload or a log.

## Where Slack runs

The source starts in `start_fred`, on macOS only, and only when this host is the Slack host:

```toml
[agents.fred]
slack_host = "kobe"   # optional; a host name (^[a-z][a-z0-9-]{0,15}$)
```

* **Absent**: this Mac may hold Slack (any Mac offers sign-in).
* **Present and equal to this host's own name** (the name the daemon already uses for itself): the source runs.
* **Present and another name**: no source. `slack_state` says `not_set_up` with reason `elsewhere` and
  `elsewhere_host` = that configured name ("Slack is on kobe"). The name comes **only** from this host's own
  config. Nothing is learned from another host, so nothing about Slack crosses the uplink.
* **Linux**: `not_set_up`, reason `unsupported` (no Keychain). Sign-in is refused with `unsupported_host`.
* On a host that does not hold Slack (another `slack_host`, or Linux), **sign-out is refused with
  `unsupported_host` too**: the source is not running to ask. A Keychain item left on this Mac from before
  `slack_host` was set can then be removed only by hand (Keychain Access, service `dev.nostromo.fred.slack`, or
  `security delete-generic-password -s dev.nostromo.fred.slack`), or by clearing `slack_host` and signing out.

## The wire

Server to client, all `ServerClass::Sensitive`, topic `fred`:

* `slack_state { status, workspace?, me?, elsewhere_host?, mark_read_available, conversations[<=500] }`:
  broadcast on change (an identical one is sent again only on a wake and on a republish; see "Reading often" in
  `docs/fred.md`) and retained under `fred:slack` (replaced, never appended). `status` is a
  `FredSourceStatus` (source `slack`) whose `reason` is one of `sign_in_ended | keychain_denied |
  socket_mode_off | app_token_invalid | elsewhere | unsupported` (`Unknown` on decode).
  `mark_read_available` is false on a read-only app: Mark read is then refused with
  `mark_read_unavailable` (a local mark is still kept where S1b says so). `mark_read_older`: see "never backwards".
* `slack_conversation { request_id, conversation, thread_ts?, messages[], has_more, newest_shown_ts? }`:
  the targeted reply to a request; never broadcast, never retained. A message is
  `{ ts, user_name, at, segments[{ "t": text|mention|group|channel|link|emoji|code|pre|bold|italic|strike, ... }],
  edited, thread_ts?, reply_count, files[{ name, filetype }], mentions_me }`.
* `slack_result { request_id, op: mark_read|sign_in|sign_out|conversation, ok, reason?, scopes[] }`. `reason` is
  closed: `not_operator_app | not_signed_in | bad_token_format | auth_failed | missing_scopes |
  unexpected_write_scopes | keychain_denied | keychain_unavailable | unsupported_host | rate_limited |
  beyond_newest | not_found | network | mark_read_unavailable | mark_read_older | other`. `scopes` names the scopes of the two
  scope refusals (scope names are not secret).
* `fred_state.needs_you` and `.sources` include Slack (`slack_dm`, `slack_mention`, `slack_thread`; a `slack`
  source entry). A host that does not run Slack still lists a `slack` source (`not_set_up` and its reason) and
  never any row. **Slack rows carry message text and sender names, so only the verified Mac app is sent them:**
  every other peer's `fred_state` is sent without its Slack rows (live, at connect and on a late subscribe;
  `without_slack_rows` in `outbound`). The `count` and the `slack` source entry (a state, no text) stay. Mail rows
  are not covered by this: another local process subscribed to `fred` still receives them, as before.

Client to server, **accepted only from the installed, pinned Mac app** (`PeerTrust::OperatorApp`) **and only with
this connection's `operator_nonce`** (the `Welcome`'s, echoed in each verb, re-checked against the live peer at
answer time, exactly as `claude_login_action` and the other operator-only verbs do; `docs/operator-app-trust.md`
steps 3-4): every other local peer, and the app's own connection when the nonce is missing, wrong or another
connection's, is answered `slack_result { ok: false, reason: not_operator_app }` with no side effect; a network
peer is refused by the default-deny with no Slack call. All four verbs carry `operator_nonce?` (additive).

* `slack_conversation_request { request_id, conversation, thread_ts?, before?, limit<=50, operator_nonce }`
* `slack_mark_read { request_id, conversation, thread_ts?, up_to_ts, operator_nonce }`
* `slack_sign_in { request_id, user_token, app_token?, operator_nonce }`: the daemon checks the prefixes (`xoxp-`, `xapp-`), calls
  `auth.test` (and `apps.connections.open` once for an app token), checks the scopes (S1a), saves to the Keychain
  and tells the source. A read-only sign-in is accepted; write scopes are never required, and a sign-in with scopes
  beyond the read set and Mark read's four write scopes is refused. The tokens are moved into a secret type at
  decode; the frame's `Debug` prints `<redacted>`; nothing logs, echoes or retains them.
* `slack_sign_out { request_id, operator_nonce }`: `auth.revoke` (best effort), delete the Keychain item, forget
  everything, delete the local marks file (see "What is stored locally"). The
  app-level token cannot be revoked by the API: the Mac tells him where to revoke it.
* `work_refresh { fred: true, fred_source: slack }` asks the source to read now (debounced).

## Egress

* `classify_server_msg`: the three frames are `Sensitive`: withheld from every Tcp, Paired and Satellite peer.
  `slack_state` and `slack_conversation` also go to the Mac app alone among local peers.
* `uplink_redact`: all three are `None`: a satellite never publishes them (`tests/uplink_egress.rs` plants markers).
* The push engine and the device hub never see them (Sensitive; the device policy withholds `fred`).
  `Engine::ingest` takes a fixed list of frames and none of `slack_state`, `slack_conversation` or `fred_state` is
  on it (`the_push_engine_never_ingests_slack_or_fred_frames`).
* `NeedsYouRow`'s `Debug` prints its source and kind only (a row carries a subject or message text and a sender).
* Logs: no line carries a token, name, channel name, text, file name, workspace name or domain: counts, states
  and closed reasons only (`tests/slack_privacy.rs` captures TRACE output).

## The Fred agent's read tools

`fred.list_slack` and `fred.read_slack_conversation { conversation, thread_ts?, limit<=50 }` answer **only to the
Fred session** (the caller's own tag, never a `view_id`); any other tag gets "Slack is only available to Fred".
No tool marks read, signs in or out, or calls any other Slack method. One message is cut to 4000 characters (with
an ellipsis), which with the 50-message cap bounds the tool's output.

The tag gate trusts the `pty_id` the MCP bridge sends in its hello: the same model as the picks and huey-run
gates. Any local process can claim `fred`, so the tools are no defence against a hostile local process (the
wire's `slack_state` and Slack rows are, via the Mac-app-only egress above). (The older `fred.*` mail and calendar tools
are not tag-gated: any local session can call them. That is unchanged.)

## Live updates over Socket Mode (S1c)

`src/data/slack/socket.rs`. Slack's Socket Mode is an **outbound** WebSocket (no public endpoint): the
app-level token (`xapp-…`, `connections:write`) calls `apps.connections.open` (Tier 1) for a single-use
`wss://` URL. The operator's probe confirmed that user-scope events (`message.channels`, `.groups`, `.im`,
`.mpim`) arrive over it. Read-marker events did **not** (VERDICT C: none), so "read elsewhere" is still found by
the reconcile mode's `info` poll (60 s on power / 120 s on battery); `channel_marked` and friends are acked and
ignored. `start_live(handle, client, creds, wake, clock)` starts the channel under the Fred supervisor when the
credential has an app token (`None` otherwise: the source keeps polling). It returns a `LiveChannel` guard:
**dropping it stops the supervisor and the loop under it** (no reconnect, no open connection); the caller must
keep it for as long as the channel should run. The channel also ends for good when the engine goes away (its view
sender or command receiver closes), with no reconnect and no busy loop. **The app token is fixed when the
channel starts** (it comes from the `SlackClient` given to `start_live`): after a credential change (a new sign-in,
a new app token) the owner drops the `LiveChannel` and starts a new one with the new client (see "Wiring" below).

**Wiring (the daemon).** `SlackService` owns the channel next to the source handle, so dropping either stops it
and the channel never outlives the source (it is dropped first). It runs only where the source runs: a host that is
not the Slack host (`slack_host` names another Mac) and Linux start none. In plain words:

* **Start**: at daemon start, when the Keychain holds a sign-in with an app token, the channel starts. A sign-in
  without an app token starts none: the source keeps polling.
* **Restart**: a successful sign-in (`CredentialsChanged`) drops any running channel and starts a new one from what
  the Keychain now holds, so a new app token is the one used for `apps.connections.open`. A refused sign-in changes
  nothing and leaves the running channel alone.
* **Stop**: a sign-out closes the channel first (nothing of Slack's arrives once he asked), then signs out. If the
  sign-out fails he is still signed in, so the channel is started again from the Keychain.

The state reaches the Mac app through the existing `slack_state` frame: `live`, or `live_off` with reason
`socket_mode_off` or `app_token_invalid` when Slack said why; "reconnecting" is `live_off` without a reason. No
wire field was added. Neither the ticket URL, the tokens nor Slack content is logged on this path.

**The socket URL is checked, not trusted.** `apps.connections.open` answers a URL that carries a ticket; it is
parsed (never matched by prefix) and used only when its scheme is `wss`, it has no userinfo and no port, and its
host is a domain name under `slack.com` on a dot boundary (`*.slack.com`: `evilslack.com`,
`slack.com.evil.example`, a trailing-dot host and an IDN lookalike are refused). A plain `ws://127.0.0.1` URL is
accepted only in test builds (`cfg(test)` or the `test-support` feature, through `SocketTiming::allow_loopback_ws`;
the field does not exist in a release build). A refused URL counts as a failed attempt. Frames are capped at
1 MiB (`MAX_SOCKET_BYTES`): a larger one closes the link, which reconnects.

**Lifecycle.** open, `hello` within 10 s, then `GoLive` to the engine: it switches to reconcile mode and runs a
reconcile pass at once; the state says `live` only once that pass succeeded (until then it stays `live_off`). A
read deadline of 60 s with no frame (pings included) means the socket is dead (a silent drop). Pings are
answered. `disconnect` `warning` / `refresh_requested` (and any unknown reason) opens a new connection first,
then closes the old one. `link_disabled` is `live_off` with reason `socket_mode_off` ("Live updates off ·
Socket Mode is off in the Slack app's settings · checking every minute"), waiting for Retry or a wake. A
revoked app token (`apps.connections.open` answers an auth error) is `live_off` with reason `app_token_invalid`
("Live updates off · the Slack app token was revoked · Sign in again"); polling goes on with the user token. A
revoked **user** token is the source's `signed_out`: the socket closes and stays closed.

**Backoff.** After a drop of a healthy session (its last frame came at least `stable_after`, 30 s, after its
`hello`) the first reconnect waits 2 s; each failed attempt then waits 4, 8, 16 and 32 s (± 20 % jitter);
after five failures in a row one try every 5 minutes (no jitter) until Retry or a wake, which reset the count
(so do a Retry while connected and a sign-out). A connection that drops sooner, or was silent since its
`hello` (given up only after the 60 s read deadline), is a failure, so a server that greets and drops at once
reaches the slow retry instead of reconnecting (and sending `GoLive`) every few seconds; the uplink has the
same rule (`STABLE_AFTER`). A wake drops the socket and reconnects at once and is not a failure. Every open is
also subject to the Tier 1 budget (1 per minute), so reconnects are in practice at least 60 s apart. While the
channel is down the engine polls (`live_off`).

**Envelopes.** Every envelope with an `envelope_id` is acked before it is processed; the ack is exactly
`{"envelope_id":"<id>"}` (a test pins it). `events_api` payloads are applied only when
`authorizations[0].user_id` and `.team_id` are the signed-in user and workspace (`SlackView::me_user_id` and
`team`); another install's deliveries (another user, another team, no `authorizations`) are acked and dropped, so
nothing of theirs reaches the model. `authorizations[0].is_bot == true` ones are ignored too. `message` (no subtype, `thread_broadcast`, `file_share`,
`me_message`) becomes `SlackEvent::Message`, `message_changed` and `message_deleted` become
`MessageChanged` / `MessageDeleted`; a message in a conversation the model does not list yet first adds it
(`SlackEvent::Opened`, kind from `channel_type`). Everything else is dropped with one content-free `debug!` line (there is
no counter). Duplicates (Slack resends unacked envelopes) are dropped for 10 minutes by envelope id, by the
payload's `event_id` (a retried delivery may carry a new envelope id; we could not confirm offline whether Slack
keeps the same one) and by message `ts`; the maps are pruned when they outgrow a size threshold, not on every
event. A gap means a reconcile: a wake, Retry or sign-in catches up at once; a socket that reconnects after a
drop asks for a reconcile pass at most once per 2 minutes (`SlackTiming::golive_min_gap`, so a socket that says
`hello` and drops cannot buy one pass per connection; until that pass Live is not shown, and polling resumes
if the socket goes down again); an event that could not be queued (a flood) owes one `Resync` (a catch-up), sent
at most every 5 minutes (`SocketTiming::resync_gap`).

**Handover.** On `warning`/`refresh_requested` the new connection is dialled **beside** the old one: the old one
keeps being read, answered and acked (and wake, retry and sign-out are seen) until the new one has said `hello`
(at most 25 s), then it closes. A sign-out during a handover closes both.

**Request budget while Live.** The reconcile row above (≤ 200 requests/h idle on power) plus one
`apps.connections.open` per (re)connect. Exactly one connection is held.

**Logging.** The socket URL carries a ticket and is never logged by this code. `tungstenite` and
`tokio-tungstenite` would log the request line and frames at TRACE, so the daemon keeps them at `error`
(`quiet_wire_libraries` in `src/ipc/tls.rs`); **any other binary that starts the channel must install the same
filter** (the guarantee about the URL and frames depends on it). `tests/slack_socket_log_guard.rs` checks a TRACE
capture under that filter, which holds this crate's own lines at TRACE too, for tokens, the URL, names and
text (including another user's envelope, an oversize frame and a refused URL).

Tests: `tests/slack_socket.rs` runs the channel against the fake Slack plus the fake Socket Mode server in
`tests/support/fake_slack.rs`, on a manual clock shared by client, engine and channel.
