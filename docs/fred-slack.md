# Fred and Slack: the read-only client

This is the foundation under Fred's Slack source (slice S1): a Slack Web API client that can only read
and mark read, a place for the tokens, and a fake Slack for tests. There is no source loop and no wire
message yet. Nothing here calls the real Slack in a test.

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

`ScopeCheck.missing` lists only read scopes. `mark_read_available` is true only when all four write
scopes are granted: a read-only sign-in is accepted with it false. Any scope outside those sixteen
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

with **Always Allow**, **Deny** and **Allow**. `make install` signs `nostromd` ad hoc, so the item's
access list matches only the exact build that created it or was last allowed. The dialog can come back
after each daemon update. **Always Allow** (it asks for the login password) answers it until the next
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
`rate_limit` (429 plus `Retry-After`), `ratelimited_body`, `fail_with`, `stall`, `requests`, `marks`,
`revoked_at_slack`. Socket Mode is added to the same file by S1c.
