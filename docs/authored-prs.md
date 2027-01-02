# Authored PRs: the daemon's list of my open pull requests

`nostromd` keeps every open PR the GitHub token's user wrote, across every repo
the token can read, works out which focus owns each one, and publishes it to the
Mac on a local-only, opt-in wire topic. Slice 1 of 3 (the Mac tab is slice 2).
Paired iPhones and iPads are sent a redacted, read-only copy (see
[On a phone or iPad](#on-a-phone-or-ipad)).
Code: `src/data/authored_prs/`.

Off switch: `authored_prs = false` in `config.toml` (no feature advertised, no
task, no relay interest).

Exclusion: `authored_prs_exclude_orgs = ["some-org"]` in `config.toml` leaves
whole GitHub owners out of the list (default `[]`, which changes nothing). It is
for a machine that must not show another employer's PRs. See
[Excluding organisations](#excluding-organisations).

## Sources

- **Carefeed (the relay's org):** live from the github relay. `pr.closed` and
  `pr.merged` of a known PR cost nothing. Other PR events for a known PR (or a
  `pr.opened` whose author hint is me) cost one GraphQL read, coalesced over 2 s.
  A `ci.completed` whose `repo` and `head_sha` match a known PR's in-memory head
  costs one read. The relay never triggers a search or a full reconcile. After a
  reconnect (`Reconnected`) one full reconcile runs; `relay` is `catching_up`
  until it succeeds, then `live`. The relay sends no comment, draft or
  thread-resolution events, so those are only seen by the poll.
- **Everything else:** polled. Discovery is
  `GET /search/issues?q=is:pr+is:open+author:@me+archived:false&sort=updated&order=desc&per_page=100`
  with an ETag (a 304 reuses the list). Detail is one GraphQL request per 20 PRs
  (`AuthoredPrDetail`). The query never asks for a `body`, `bodyText`, `bodyHTML`
  or a check's `output`, `summary` or `text`: the daemon never holds comment or
  check text.
- `GET /user` once per token (charged 1). `X-GitHub-SSO: partial-results` org ids
  are named with `GET /organizations/{id}` (at most 5 a day, once each) and
  published as `hidden_orgs`.

## Demand, postures and cadences

Who is looking comes from the Mac: `authored_prs_demand {level: visible|hidden|idle}`,
honoured only from the verified operator app (refused for TCP peers), and from a
paired device's lease (see [On a phone or iPad](#on-a-phone-or-ipad)), which counts
as `visible`. The demand is the highest level over live operator connections and
device leases; **with none it is idle and the feature makes no request**. An older Mac never sends the verb. Leaving idle
costs exactly one full reconcile. `authored_prs_refresh {}` asks for one now; it is
refused (and the snapshot says `refresh_blocked`) while one runs or while paused.

| Posture | Search | Pending-CI refresh | Full reconcile | Polling cap (charged/h) | Relay-read cap |
|---|---|---|---|---|---|
| visible | 60 s | 60 s | 10 min, and on entry | 120 | 60 |
| hidden | 5 min | 5 min | 30 min, and on entry | 20 | 20 |
| idle | none | none | none | 0 | 0 |
| paused | none until `resumes_at` | none | one on resume | 0 | 0 |

- Pending-CI refresh covers non-relay PRs with pending checks (and relay-org PRs
  while the relay is down or catching up). With `authored_prs_auto_tell` on it also
  covers more PRs, see "Telling the owner a PR is ready".
- Caps are rolling one-hour token buckets of **charged** requests: a 304 is not
  charged; every GraphQL call is. Search has its own limit of one per 60 s in every
  posture. When a bucket is empty the work waits, and `checked_at` ages.
- GitHub's headers lower the posture: under 20% remaining on `core`, `search` or
  `graphql`, visible acts as hidden (`poll: rate_limited`); under 5%, or on a
  `Retry-After` (capped at 1 h) or secondary limit, `paused` until the reset.
- Errors: 5xx, timeout and transport errors back off 2, 4, 8 ... 30 min (`retry_at`).
  A 401 sets `token: rejected` and stops for 30 min; a change of demand retries
  sooner, but at most once per 5 min (each retry is an uncharged 401).
  No token: `token: missing`, no requests; while someone watches it is looked for
  again at most every 5 min, so a token that appears later needs no restart.
  The token is found in this order: `GITHUB_TOKEN`, `GH_TOKEN`, `oauth_token` in
  `~/.config/gh/hosts.yml`, then `gh auth token --hostname github.com` (modern
  `gh` keeps the token in the macOS keychain, so `hosts.yml` has none). `gh` is
  found by absolute path only, never `PATH`: `$NOSTROMO_GH_CLI`, then
  `/opt/homebrew/bin/gh`, `/usr/local/bin/gh`, `/usr/bin/gh`. It runs with a fixed
  argv, no stdin, stderr discarded, a cleared environment (`HOME`, `USER`,
  `GH_CONFIG_DIR`, `XDG_CONFIG_HOME` only), a 5 s timeout and a capped stdout; its
  answer must be one printable-ASCII word. `gh` runs in its own process group, killed
  when the run ends. A token from `gh` is cached 5 min, a failure 30 s and a timeout
  5 min. Neither is logged. Trust: `gh` is trusted like `NOSTROMO_AWS_CLI`, the override
  variable as much as the launchd plist, and `/opt/homebrew/bin` is admin-group
  writable, so anyone who could swap `gh` already runs as the user.
- A secondary limit is `paused` too: a 403 or 429 without `Retry-After` and with
  `remaining` above 0 pauses for a minute, as does a GraphQL 200 whose
  `errors[].type` is `RATE_LIMITED`. A pause from a header's reset time is capped at
  1 h from now. Wall time is the real clock, so it stays true across Mac sleep.
- Usage counters (`usage` in the snapshot, and an **info** log line, first about a
  minute after start and then hourly:
  `authored-prs usage: charged=N not_modified=N search=N graphql_points=N relay=N posture=...`;
  counts only)
  count this feature's own requests only. Every request carries
  `User-Agent: nostromd authored-prs`.

## Ownership

A PR's owner is, in order: a Mother job whose PR is this one and whose origin is a
focus the daemon vouches for (`mother_job`); a link the user made from the picker (`linked`), or a claim a session made with `nostromo.claim_pr` (also kind
`linked`, with `via: "claimed"`, shown as "Claimed by <focus>"); an open focus whose working copy is on the PR's repo and head branch
(`on_branch`). Two plausible owners are `ambiguous`; a vanished owner is `closed`;
no evidence is `unknown`. Unverified, You and Unknown origins are never owners.

A focus's working copy is read from files, never with git (no hook, no fsmonitor,
no process): the last `cwd` in the last 64 KiB of its Claude transcript
(`~/.claude/projects/*/<session-id>.jsonl`), falling back to the spawn cwd and the
registry's project path; then `.git` (a directory, or a `gitdir:` file with
`commondir` for a linked worktree) for `HEAD` and `[remote "origin"] url`.
At most every 30 s per focus, 64 focuses, and only while an open PR lacks a Mother owner.

Limits: a session that works in another checkout with `git -C` or absolute paths
without `cd` is not seen; two focuses on one checkout and branch are ambiguous; the
result is always labelled `on_branch`, never stated as fact. A PR from a fork never
matches `on_branch` (its head branch is in another repo). Every `.git` file is read
bounded (256 KiB), regular files only, a final symlink not followed, on a blocking
thread. Ambiguous candidates say which of them is `closed`.

### A session's claim (`nostromo.claim_pr`)

A session that opened a PR by hand from a side worktree has no evidence of its own, so it can call
`nostromo.claim_pr { repo, pr, claim? }`. The claimant is the calling focus (registered and tellable). Only a PR the
list holds open can be claimed; the tool makes no GitHub call. A claim ranks with a user link but, unlike one, is
never final:

| Evidence besides the claim of focus A | Result |
|---|---|
| none, A open | `linked`, A, via `claimed` |
| none, A closed | `closed`, A, via `claimed` |
| Mother job of A | `mother_job` |
| Mother job of B | `ambiguous` [A, B] |
| A on the branch | `linked`, via `claimed` |
| B on the branch | `ambiguous` [A, B] |

The tool itself refuses to claim a PR that already has an owner (`already_owned` with `owner_via`, never who), an
`ambiguous` one, or one the user took back (`released_by_user`). A claim held by a closed focus may be replaced by an
open focus's claim. **The user wins:** a user link replaces a claim, and Unlink on a claimed row removes it and
records `withdrawn`, after which sessions cannot claim that PR until it ends or the user links it. A claim ends with
the PR like a link does.

## Telling a focus about a PR (`authored_prs_notify_v1`)

One explicit click opens a preview of a message the **daemon** composes from structured facts only
(`notice.rs`): the repo, number and rebuilt URL, failing check names (one sanitised line each, at most 10, then
`and N more`), change-requesting logins (validated), the new-comment and unresolved-thread counts and fixed
sentences. The facts type has no title, body, comment or check-output field, so none can be sent. The Mac shows
the text verbatim and echoes its SHA-256 digest; the daemon recomposes at send time and answers `changed` when
the facts moved (the Mac previews again, never sends stale text).

Send writes the text as the operator's own message through the session manager's normal send: it queues behind
a running turn and never interrupts it. A dead session is restarted first (`ensure_session`); a failure answers
`not_running` and records nothing. Start a session creates a focus **without an instruction** (the create path
would wrap one in its own framing) and sends the text through the same send, so the first message is
byte-identical to the preview; the PR is then linked to the new focus.

All four verbs (`authored_pr_preview_request`, `authored_pr_notify`, `authored_pr_start_session`,
`authored_pr_link`) are honoured only from the verified operator app; a plain local client gets
`not_operator_app`, a TCP peer `requires_secure_connection`, and the refusal is logged as verb + code only. The
Mac passes each through `HumanGesture.permit` first.

Persisted: `<state_root>/authored-pr-links.json` (0600; `owner/name#number` → `link {tag, at}`, `claim {tag, at}`, `withdrawn {tag, at}`, `told {tag, at,
attention_key, source?}`, `ready_told {tag, head, at}`, `acked {at, by, tag?, head?}`; at most 500, dropped when the PR ends or after 30 days unseen) and `focus-memory.json`
(`tag → {agent_name, project_path, name, last_seen}`, at most 200, 90 days) so a closed owner's agent can be
offered again. No title, branch, check or comment data is stored or logged. The snapshot gains `told` and `pill`;
`pill` is true when a needs-you, non-draft PR has a known open owner that has not been told its current
`attention_key` (a hash of the failing checks, change requesters, newest new-comment time and unresolved count).

## Acknowledging comments and threads (`authored_prs_ack_v1`)

An unresolved review thread used to hold a PR in **Needs you** whatever the operator did in Nostromo, and a Tell
only moved the new-comment cutoff. A PR approved, green, with one inline comment of praise stayed there for good.
Now each PR has **one acknowledgement**: a time plus who made it (`operator`, or a focus by tag). Its time is **what
the daemon had read**: the moment the request behind the PR's last successful detail read was sent, never later (and
for a focus, never later than its last tell, below). A review submitted after that read but before the click or the
tool call is therefore not swallowed: it brings the PR back on the next read. No GitHub request is added. Code:
`classify.rs` (`new_comments_since`, `threads_acknowledged`), `links.rs` (`acked`), `actions.rs` (`mark_handled`).

**The rule.**

- *New comments* count after `max(last commit, acknowledgement time)`.
- *Unresolved threads hold Needs you unless acknowledged.* They stop holding it when an acknowledgement exists and
  no human other than the PR author has submitted a review carrying comments (`reviews(last: 50)` nodes with
  `comments.totalCount > 0`) after the acknowledgement time. On GitHub a reply in a thread, and a new thread, each
  arrive as such a review, so this reads "no thread activity since". The comparison ignores the last-commit time: a
  reply after the acknowledgement but before a later push still brings the threads back, and **a commit never
  acknowledges anything**. Resolving a thread on GitHub lowers `unresolved_threads` as before.
- *Failing checks and changes requested* are checked first and put a PR in Needs you whatever was acknowledged.
  Merge conflicts are not a Needs-you reason (they keep the PR in its group with a badge).
- Outdated threads count like any other. The thread count on the wire stays the raw count; the row's
  `acknowledged` field says what an acknowledgement is hiding and by whom (see Wire below). It is present whenever a
  current acknowledgement hides something (comments newer than the last push, or unresolved threads), including a
  PR with comments and no threads, and always while the latest acknowledgement was by a focus and is still in
  force; it is absent when a review with comments has come since or a push made the hidden comments old.

**Three gestures write the acknowledgement, and nothing else does:**

1. The operator's **Tell** click (preview-and-send to an open focus, and "Start a session…"): the told record
   (`source: click`) and the acknowledgement (`by: operator`) are written in one persist.
2. The operator's **Mark as handled** (`authored_pr_mark_handled`, below).
3. An agent's **`nostromo.mark_pr_handled`** for a PR its own focus owns **and was told about** (below).

**Auto-tell never acknowledges** (`source: auto`): the operator has seen nothing, so a PR auto-told about a new
comment and a thread stays in Needs you with its comment count. This deliberately changes the old behaviour, where
auto-tell moved the new-comment cutoff.

**No extra GitHub request and no GitHub write.** The engine keeps the comment facts it already reads
(`Classified.comment_events`, `last_push`) and applies the acknowledgement when it builds a row, so Mark as handled
and the agent tool read nothing and `on_acked` only republishes. The detail query is unchanged and still names no
`body`, `bodyText` or `bodyHTML`; no comment text is read, stored or logged. A Tell click still re-reads the PR
(`on_told`) as before.

**The verb.** `ClientMsg::AuthoredPrMarkHandled { request_id, repo, number, seen_new_comments,
seen_unresolved_threads }` (wire `authored_pr_mark_handled`) answers `AuthoredPrMarkHandledResult { request_id,
result }` (`ok` carries `{}`, an error only `{code}`). Order: an excluded owner's repo is `unknown_pr` before
anything else (no write, no echo); a PR not in the open list is `unknown_pr`; counts that differ from the row now
answer `changed` and write nothing; a record that cannot be saved answers `not_saved` and changes nothing. Verified operator app only: a plain local client gets `not_operator_app`, a TCP
peer `requires_secure_connection`, logged as verb (`mark_handled`) and code only. It touches no told record, tells no
focus and raises or clears no pill by itself.

**The agent tool.** `nostromo.mark_pr_handled({ repo, pr })`, modelled on `nostromo.claim_pr`: the caller (from its
`pty_id`) must be a registered, tellable focus (`unidentified_caller`, `not_eligible`) and must own the PR: the row's
owner tag equals the caller and its kind is `mother_job`, `linked` (a claim is `linked` via `claimed`) or
`on_branch`; another focus, an ambiguous or unknown owner is `not_your_pr`.
**A focus may acknowledge only activity up to the last time THAT focus was told about the PR** (an operator Tell
click or an auto-tell delivered to its tag; the told record names one focus, so a later tell to another focus ends
this one's). Its acknowledgement is dated at the earlier of that tell and the daemon's last read. A focus never told
about the PR (a claim alone is no tell) is refused `not_told`, with nothing written. Activity newer than the last
tell stays in Needs you until a new tell or the operator; calling again then **succeeds with `handled: false`** and
changes nothing (it is not an error; `handled: true` means the acknowledgement advanced). A failed save of the
record answers `not_saved` and leaves the row as it was. An unknown or excluded PR is `pr_unknown`
(the IPC verb says `unknown_pr`; the two surfaces differ on purpose). It is withheld from sessions a network peer is
steering. The Tell text for a PR with something left to handle (new comments, or unresolved threads no acknowledgement covers) ends with the line "When you have replied to or dealt
with every comment and review thread, call nostromo.mark_pr_handled for this PR; not before."; the MCP
instructions are unchanged and the tool description carries the rule (its row-effect wording promises only that the PR leaves Needs you until new
review activity and that the operator sees which focus marked it and when). *Trust:* the caller is self-declared until MCP
caller identity is verified (plan `mcp-caller-identity.md`); the worst outcome of a false claim is a row leaving
Needs you while it still shows its threads, and Changes requested is never overridden.

**The pill follows the group.** A PR that leaves Needs you because it was acknowledged also drops its pill (and a
Mother-job focus's "needs attention" item): the pill formula is unchanged and is fed by the new group. The attention
key is untouched: it still hashes the raw unresolved count and the newest comment time.

**The store.** `told {tag, at, attention_key, source?}` (`source` is `click` or `auto`; absent on a record from before
this feature) and `acked {at, by, tag?, head?}` (`tag` only for `focus`, `head` the engine's full head SHA when
known): who acknowledged which PR, when, and at which head; never text. An acknowledgement never moves backwards: a
later or equal existing one stays whole (its `by`, `tag` and `head` too), so the record always describes one
acknowledgement. A value a newer daemon wrote that this one does not know (`source`, `by`) loads as `unknown`
(treated as an auto-tell, and as no acknowledgement) instead of failing the file. A failed write of an
acknowledgement rolls the in-memory record back.
Acknowledgements of an owner excluded later are dropped on the next start with the rest of its entries.

**Upgrade.** On load, a told record without `source` counts as an acknowledgement by the operator at its time, once
(its source cannot be known), in memory until the next write; re-running changes nothing. The attention key is
untouched, so no pill is raised and nobody is auto-told who would not have been before.

**Wire.** Feature `authored_prs_ack_v1` (advertised with the hand-off verbs). Row field `acknowledged
{by: operator|focus, name?, at, hides_comments, hides_threads}` (replaces the earlier `threads_acknowledged`, which
never shipped): `hides_comments` is how many comments newer than the last push the acknowledgement is hiding,
`hides_threads` how many unresolved threads (the raw count, or 0). Present whenever a current acknowledgement hides
something, and always while the latest one was by a focus and is still in force (no review with comments since, no
push since); absent otherwise, so an older client ignores it. `name` is the focus's name, as `told` resolves it.

**The Mac button and row text.** With `authored_prs_ack_v1` advertised and hand-off on, an open, non-draft row in
Needs you whose reasons include new comments, or unresolved threads nobody acknowledged, gets **Mark as handled**
immediately left of Tell (`AuthoredPrsPresentation.markHandledButton`; code in `AuthoredPrsViews.swift` and
`AuthoredPrHandoff.markHandled`). It goes through `HumanGesture.permit` like Tell and Merge, sends one
`authored_pr_mark_handled` carrying the row's net `new_comments` and raw `unresolved_threads`, and has no
confirmation or undo (any new reply brings the PR back). A row held only by failing checks or Changes requested,
or whose threads are already acknowledged, shows no button; neither do Ready, Waiting, Draft, merged or closed rows.
`changed` shows "This PR changed; look again" on the row, other codes a short code-based line (an unknown code a
generic one); the daemon's text is never shown. The review line then says what an acknowledgement hides and by
whom: `1 unresolved (seen)`, `3 comments (seen)`, or `1 unresolved (handled by Cody)` (the focus name's first
word, cleaned of control and bidi characters, cut in the middle if long); a focus acknowledgement that hides
nothing shows a quiet `handled by Cody`. The tooltip and VoiceOver label carry how long ago. A daemon without
`authored_prs_ack_v1` shows no button and no extra text; rows decode and render as before.

*Device caveat.* A paired Act device's message to a focus is not a network-steered session, so that focus's agent
could call the tool (as it can call `claim_pr`); closing that needs turn-origin tracking and is out of scope.

## Telling the owner without a click (`authored_prs_auto_tell`)

Off by default. With `authored_prs_auto_tell = true` in `config.toml`, the daemon does what "Tell <focus>"
does on a click, whenever a row raises a pill and the PR has **one known owner**: the focus that queued the
Mother job that opened it (`mother_job`), the focus the user linked it to or a session claimed it for (`linked`), or the one focus on its
branch (`on_branch`). Code: `auto_tell.rs`.

- **What triggers it** is the pill: needs you (or the PR conflicts with its base, see "Merge conflicts"), not a
  draft, open, a known open owner that may be told, and not told about the current `attention_key`. Each state of a PR is handed over once.
- **What is sent** depends on how the PR is owned. Either way the notice engine sends it, so it is attributed
  to the daemon, never to the operator, and it obeys the focus's notify switch, the 30 s batch window, a cap
  of six turns an hour and the loop guard.
  - *Through a Mother job:* one more change to the job,
    `<nostromo-mother-job … state="pr_needs_attention" reason="…"/>` (see `docs/mother-focus.md`).
  - *Opened by the focus itself* (`linked` including a claim, `on_branch`): a PR notice,
    `<nostromo-pr-notice repo="owner/name" number="7" url="…" reason="…" />`, then one advisory line. Several
    PRs in one window are one message. It is a message of its own kind: never combined with a job notice,
    terminal output or the user's text, with an hourly cap of its own, and drawn in the transcript as a marker
    (`ⓘ PR owner/name#7 needs attention`), not as a user bubble. Code: `mother/notices/pr_notice.rs`.
- **The reason** is one line of at most 160 characters built from the same structured facts as the click's
  message (`notice::attention_reason`): failing check names (sanitised, quoted, at most 10), validated logins
  that requested changes, and the comment and thread counts, and, first, a conflict with the base branch (the
  base's name cleaned and defanged). No title, body, comment or check output.
- **The told record** is written (`source: auto`) when the engine has actually told the focus, with the
  `attention_key` the notice was made from. The pill then goes and "Tell <focus>" does not repeat it. Auto-tell
  **acknowledges nothing**: a told PR with a new comment or an unresolved thread stays in Needs you with its
  comment count until the operator Tells, marks it handled, or the focus calls `nostromo.mark_pr_handled` (see
  "Acknowledging comments and threads"). If the engine drops the
  notice (the focus is off or closed, or it expired after a day) nothing is recorded: the pill stays and the
  click still works. The same state is not handed over twice either way.
- **Only a fresh PR.** A PR last updated more than 24 hours ago is not handed over, so turning the flag on
  (or reading the list for the first time in a while) does not tell focuses about every old pill at once. The
  pill stays for the click, and the same state is told if the PR is touched again. GitHub does not always
  move a PR's `updated_at` when a check finishes, so a check re-run on a PR nobody touched for a day is also
  left to the click. A conflict is the exception: the age runs from the later of `updated_at` and when the
  conflict was found.
- **The loop guard for a PR notice.** A push to the PR made in the turn the notice began counts as work the
  notice caused. Three such turns in a row (told, fixed, failed again) and the next notice waits for the
  user's own turn.
- **What it leaves to the click:** ambiguous and closed owners, and starting a session for a PR.

### Claims and per-event updates (same flag)

With the flag on, a focus that owns an open PR it opened itself (`linked` including a claim, `on_branch`) also **claims** the PR
on the event plane, from every authored-PR snapshot (the list need not be on screen, and the claim does not
depend on the pill or on `FRESH_MS`). Mother-job, ambiguous, closed and unknown owners claim nothing: a job's
focus already hears its PR through the job. The relay's reviews, pushes and finished checks on a claimed PR
are then told in the PR lane as they happen, without waiting for the list to read the PR, as one more
attribute on the same element:

```text
<nostromo-pr-notice repo="Acme/App" number="7" url="https://github.com/Acme/App/pull/7" update="changes requested by bob; check failed: &quot;build&quot;" />
```

- **Who is woken.** Requested changes, a comment review and a failed check wake the focus (30 s window, the
  lane's hourly cap). An approval, a passed check and a push ride along with the next message and wake nobody.
  A pending check, a review request, a merge and a close are not told. A check result arrives on a commit, so it
  is mapped to the claimed PR whose head (first 8 hex digits) it matches; a result for an older head is stale.
- **The focus's own actions do not come back.** A push while the focus is in a turn, or less than 120 s after
  a turn that ran (completed, or its session exited), is not told, and neither is a review by the PR's own
  author. A discarded turn did not run and opens no 120 s window. Only a push *during* a notice turn counts
  toward the loop guard: a push in the 120 s after the turn is not told and does not count.
- **No double telling.** Relay events carry the relay's delivery id (`<X-GitHub-Delivery>-<kind>`), and the
  event plane drops a repeat of one id before observers and routing: a redelivery of one webhook is told once
  and shown to observers once. Two reviews by one reviewer in one state at one head have different ids and
  are both told (in one window: `commented by bob (2 reviews)`). A merge or a close carries no id (the relay
  sends no closing time, so no id could match the poll's; each claim hears its end once from its stage), and
  neither does an event whose id is missing or starts with `-`. The plane remembers a first report whether or
  not anyone claimed the PR, so a redelivery after the claim is made is not told: it is the same webhook, the
  first report was shown to the list that made the claim, and the summary tells the owner what still needs
  attention (failing checks, change requesters, comments, threads). What a late claimer misses is an
  approval, a passed check or a push first reported before the claim.
  A ledger in memory also notes what was told, from either path, and stays the only guard for events without
  an id, for ids the plane forgot (it keeps the last 4096) and for different webhooks about one fact. Its
  rules are unchanged: a failing or passed check is keyed by head and name (a re-run that fails again is not
  told again), a commit by head, change requesters by login and head. A repeated review without an id is
  not told again. A summary for a claimed PR leaves out failing checks and change requesters a relay event already
  told, and is not sent at all (the pill clears) when nothing is left. A relay event a summary already covered
  is not told. When both fall in one window they are one element carrying `reason` and `update`.
  A summary's `reason` is drawn only in a message that is, or replaces, the unwritten summary: an update
  after the summary's message was written does not repeat it. A check result for a head other than the last
  one told (summary, push or check result) reads `check failed: "build" (new commit bbbb2222)`; when the push
  was told, or nothing was told before, there is no suffix.
- **Only facts, never content.** The update is composed from the relay's facts (reviewer, review state,
  check name and state, head), each cleaned and escaped. The PR title is never in the message and routing
  ignores it. The relay carries no review text, so there is none to show.
- **When a claim ends.** The list shows a Mother job or several candidates as the owner, another focus owns
  the PR, or the PR is no longer open; the PR is merged or closed (relay or poll); the focus departs or the
  hub learns it is closed; or no snapshot has re-asserted it for 14 days. A row whose owner is `unknown` or
  `closed` neither claims nor releases: after a daemon start the focus registry is empty until the app pushes
  one, and the list then resolves a link to `closed` and a branch to `unknown`. Reading that as "released"
  would drop every stored claim at the first snapshot. A focus that really closed is released by its
  departure, and every claim by the 14-day expiry. A PR missing from a snapshot keeps its claim (the list
  can be partial). Every release takes back what still waits for the old owner about that PR. Claims are
  stored in `mother-notices.json` under `pr_claims`, so a restart routes a relay event before any snapshot.
  A snapshot read before a relay push does not move the claim's head back.
- **Drafts are claimed.** The summary path skips draft PRs, but a claim does not look at drafts: a failing
  check on a draft wakes its owner.
- **The loop guard** counts a push during a notice turn for every claimed PR, job-opened ones included.

Limits: only PRs in repositories the relay covers get per-event updates; elsewhere only the summary arrives.
A PR opened while the list is idle (the operator away, or no app connected) is claimed only when demand
returns. The ledger is lost on a restart.

Known gaps in the told ledger:

- If the list reads a PR while its update still waits, the summary finds it covered and the pill clears; if
  the waiting update is dropped afterwards, the pill is already cleared. Only "dropped, then the list reads"
  is repaired (a drop forgets the PR's ledger, so the next summary says it).
- The relay's check-run names can differ from the list's failing names (the list prefers a check's `name`,
  else its `context`), so a failing check may be told twice, once per path, and is never swallowed. The relay's
  `check_suite` pseudo-check is ignored.
- A relay-missed revert of a PR to a head a push already superseded waits for the next relay event.
- A summary queued behind a user turn, then an update: the update waits for the lane's 30 s window, and the
  session writes the queued summary when its turn ends. If that comes first, the update is a second message
  (summary with `reason`, then the update with `update` only, naming the new commit). If the window closes
  while the summary still waits, one message replaces it with `reason` and `update`. Always one message
  would need a Jonesy hand-over rule or a zero PR-lane window.

Limits: the list only learns a PR's state when the engine reads it. Carefeed's PRs are read on relay events;
everything else is polled only while someone is looking at the list, so a PR elsewhere is not noticed while
the tab is closed. For a PR owned through a Mother job, a focus that pushes a fix that fails again is told
again, up to the hourly cap; only PR notices count that as a loop. Which PRs were told directly is kept in
memory, so a daemon restart forgets a loop in progress (a PR notice still waiting is kept and delivered).

## Telling the owner a PR is ready (same flag)

With `authored_prs_auto_tell` on, a PR that becomes mergeable is told to its owner once per head commit, through
the same delivery path, so an agent session need not poll GitHub. It informs only: no auto-merge, no change to the
Merge button's gate, no GitHub write. There is no setting of its own (`authored_prs_notify_v1` is the click-to-tell
wire feature, not this switch). Code: `readiness.rs`, `auto_tell.rs`, and `mother/notices/state/ready.rs` for a
notice that waits.

**What is read.** The poll's detail read and the conflict check also ask for `mergeable`, `mergeStateStatus` and,
of the base branch, its tip, `refUpdateRule`, `branchProtectionRule` (which protections are on) and its `rules` (the
names of required checks, and whether conversations must be resolved; no body or output), and `reviewDecision`. With the flag off both queries are unchanged. No extra request per PR: the fields
ride on existing reads, and the polling caps do not change. By GitHub's published formula the one new nested
connection (`rules`) should add at most about one GraphQL point per 20-PR read. That is an estimate; the hourly
`authored-prs usage` log line shows the real `graphql_points`.

**The predicate**, first match wins:

1. Not open, a draft, in a merge queue, or no full 40-hex head: not ready.
2. `mergeable` is `CONFLICTING`, or the state is `DIRTY`, `BEHIND` or `DRAFT`: not ready.
3. `mergeable` is not `MERGEABLE`, or the state is `UNKNOWN`, empty or unrecognised: unsettled. Never announced.
4. The **required set** is the union of the classic protection's contexts (when it requires status checks), the
   `refUpdateRule` contexts and every `REQUIRED_STATUS_CHECKS` rule. It is **unreadable** when `refUpdateRule` is
   there but `branchProtectionRule` is null, when there are more rules than were returned, or when GitHub reported
   an error on these fields.
5. `CLEAN`, `UNSTABLE` or `HAS_HOOKS` with a non-empty required set: ready (GitHub says the required checks are
   satisfied, so other failures do not matter).
6. The same states with an empty or unreadable set: the **no-required rule**. An unreadable set is never
   described as "no required checks".
7. `BLOCKED`: not ready when the set is unreadable. A required name that is absent from the rollup or still
   running is unsettled (a required check can be missing from the rollup altogether, so `isRequired` is not the
   signal); any other result but `success`, `skipped` or `neutral` is not ready. Otherwise ready, saying a review
   is still required, only if a missing review is the one thing left that can block it. All of these must hold:
   - a review rule is there (`requiresApprovingReviews`, or a `PULL_REQUEST` rule) and `reviewDecision` is
     `REVIEW_REQUIRED` or `CHANGES_REQUESTED`;
   - every rule is `PULL_REQUEST`, `REQUIRED_STATUS_CHECKS`, `MERGE_QUEUE`, `REQUIRED_LINEAR_HISTORY`,
     `NON_FAST_FORWARD`, `DELETION` or `CREATION`;
   - signed commits, deployments, a locked branch and push restrictions were all read and are all off;
   - conversations need not be resolved, or every review thread was read and is resolved.

   Anything else, or anything not returned, is not ready: GitHub does not say why a PR is `BLOCKED`, so a cause that
   was not established is never named and the PR is not announced.

**No-required rule:** ready when no check is pending or failing and the newest commit is at least 5 minutes old
(until then unsettled: more checks may still report). Review state and Perri's verdict are never inputs, except that a review
rule may explain a `BLOCKED`.

**Re-reads.** On the pending tick, besides the pending PRs, the engine reads again a PR with any pending check
(on a repo the relay does not cover), and an unsettled one (whatever the relay says) while its newest commit is
under 6 hours old; at most 20 extra PRs a tick, and none whose head was already told. It also reads again a PR that
is ready but not told yet, so that a waiting notice stays backed by a recent read, and the PR of a Mother job that
just ended, 2 seconds after its end.

**Only from a fresh read.** A ready notice is handed over, and goes on waiting, only on a read of the PR that

- is at most **6 minutes** old (`READY_READ_MAX_AGE_MS`; the slowest poll is every 5), and
- was sent after the job ended, and after the last push, failed check, merge or close the relay reported.

A push, a failed check, a failed read or the last app disconnecting makes the PR not ready until the next read. When
the read is too old, nothing is sent; the next one decides.

**Decisions.**

- **The key is the full head oid**, in its own `ready_told` record, separate from `told` and `attention_key`.
- The same head ready again is **not** announced again (a conflict or failure in between has its own notice), and
  a change of owner does not re-announce it.
- **A Mother job that is not finished: wait** until it is `succeeded`, `failed` or `cancelled` (the receiver must
  not merge earlier). For `failed` and `cancelled`, also until the job's own notice is no longer held, so its
  failure reason is not replaced. Waiting usually puts `succeeded` and ready in one message
  (`state="pr_ready" since="succeeded"`).
- **What needs attention always goes first.** Attention never waits for a ready notice. Anything that asks the focus
  to act (a needs-attention notice, a requested change, a comment review, a failed check), about any of its PRs,
  takes back the ready notices waiting for that focus, and none is accepted until it is told. Both may be true (a
  failing advisory check): then they are two messages, attention first. One message never says both about a PR.
- **A waiting ready notice is taken back** when it stops being true: the next read finds a failed check, a conflict,
  a new head, a draft or a closed PR; the relay reports a push, a failed check, a merge or a close; or its read gets
  too old. What else its item said (the job's `succeeded`, an approval) stays. If the PR is ready again, also at the
  same head, it is handed over again, since it was never told.
- **A cap of its own.** A turn that only says PRs are ready does not count toward the focus's hourly cap; at most 6
  such turns an hour start, counted apart and in memory. Past that, ready notices wait.
- **A restart** forgets the ready notices that were waiting; the rest of their items is kept. The next read decides.
- **Freshness** as for attention: a PR not updated for 24 hours is not announced.
- A notice dropped because notices are off for the focus, or because it closed, writes no record and is not retried
  for that head until a restart; then it is.

**The text** is fixed words, the 8-digit head and a count; no title, check name or check output:

| Case | Text |
|---|---|
| Required checks passed | `required checks passed (head 1a2b3c4d)` |
| None required | `no required checks, and none pending or failing (head 1a2b3c4d)` |
| A review rule still blocks | the above, then `; GitHub still requires a review` |
| The PR is linked to a Lambert plan | the above, then `; joins: not checked`, `; joins: clean`, `; joins: 1 warning` or `; joins: N warnings` |
| The job failed or was cancelled | the above, then `; the job failed` or `; the job was cancelled` |

The joins phrase is for the head in the notice and comes from memory: the notice goes out at the same moment with or
without it. A PR outside any plan, or a host that does not serve the tree, has none. See
[lambert.md](lambert.md#in-the-ready-notice).

```text
<nostromo-mother-job id="…" state="pr_ready" title="…" pr="…" cost_usd="…" since="succeeded" reason="required checks passed (head 1a2b3c4d)" />
<nostromo-pr-notice repo="owner/name" number="12" url="…" update="ready to merge: required checks passed (head 1a2b3c4d)" />
```

In the PR lane, only the newest ready entry is drawn, first in `update`, and not at all once a push follows it.

**Loop guard.** A push made in a notice turn that only says PRs are ready (no attention, requested change,
comment review, failed check or failed job among its items) does not
count as work the notice caused. Such a turn leaves the chain as it is, unless the agent queues a job in it: then it
counts like any other, toward the hourly cap too.

**Limits.**

- The engine reads GitHub only while a Nostromo app is connected. With none, no ready notice is sent.
- A repo the relay does not cover is read about every 60 s while the PR list is visible and every 5 min while it
  is not, within the hourly caps. Expect that much delay.
- Readiness is as of the last read, up to 6 minutes old. The receiver should still check the PR when it merges.
- An unsettled PR (GitHub still working out `mergeable`, a required check that never reported) is read again on its
  own only while its newest commit is under 6 hours old. After that it takes a change of the PR or a relay event.
- A message already written to the session cannot be taken back, so a change in the seconds before its turn starts is
  not reflected in it.
- A job queued in a turn that only says PRs are ready is not counted by the loop guard while the lane holds
  something for the focus's next turn (a Quiet notice). The cap of 6 such turns an hour still applies.
- Taking a ready notice back out of a queued message sends the rest of that message again, under the lane's limits:
  at the hourly cap, a job's `succeeded` can then wait for the cap.
- On the first start after the upgrade, each PR that is already ready and was updated in the last 24 hours is
  told once.
- `mother-notices.json` may then hold `pr_ready`. An older daemon cannot parse it: it keeps a `.bak` and starts
  with an empty record, announcing nothing old. This applies if the change is reverted.

## Perri's verdict and the Merge verb (`authored_prs_perri_v1`, `authored_prs_merge_v1`)

The user's rule: a PR may be merged only when a human reviewer approved it on GitHub, the required checks are
green **and** Perri (the local review agent) approved the PR's **current head commit**. Perri's verdict used to
live only in the conversation; it is now a record. (Perri's review **decisions**, the reviews she drafts for the
operator to answer and the daemon then posts, are a separate store: see [perri-decisions.md](perri-decisions.md).)

**The verdict store** (`verdicts.rs`). `<state_root>/perri-verdicts.json`, mode 0600, written atomically
(temp file + rename). One record per `repo + number + head_sha` (the full 40-hex head): `verdict`
(`approved` | `changes_requested` | `comment`), `at`, `by` (the recording agent and focus, at most 80 chars) and
an optional plain-text `note` (at most 200 chars; control and invisible/format characters (Unicode `Cf`: bidi
overrides and isolates, zero-width characters, marks) are dropped from `by` and `note` before the cut; never markup,
never on the board row, never logged). The newest verdict for a head wins; when it replaces a *different* verdict
for the same head, that one's verdict, `by` and `at` are kept one level deep as `replaced` (so the Mac can later say
"approved by X, previously changes requested by Y"; not on the wire yet, the row shows only the newest). The newest
500 records are kept. The file is read
leniently: unknown fields are ignored, a record that does not validate (bad repo, number, SHA or verdict) is
dropped, and a file that does not parse starts the store empty (its bytes are kept as a backup) and is not fatal.

**Recording** is the MCP tool `perri.record_verdict` (see `docs/mcp/tools.md`). It only records. Any session of
a **registered** focus may call it (a tag that matches no focus is `unidentified_caller`); a session a network peer
is steering is refused (the tool is withheld, like the Teri/Fred/Mother/Huey tools). An `approved` is only taken
for the PR's **live** head: the daemon reads the PR from GitHub once, at the time of the call (the same one-shot
read the Merge verb makes, with the same rate-limit pause), and never decides from its list, whose poller sleeps
while no Overview is showing and so can hold a head several pushes old. A head that differs is refused
`head_not_current`, a PR GitHub does not have `pr_unknown`, and an approval that could not be verified (the read
failed, GitHub is rate-limiting, no token) `unreachable` or `rate_limited`, with nothing recorded: an approval that
was not checked is never taken. A PR the daemon has never listed is checked the same way. A `changes_requested` or
`comment` can only block, so it is taken for any head without a read. The result says
`for_current_head: true | false` (for an approval, from that live read; for the others, best-effort from the
daemon's list, which is repaired when the Overview opens and the poller wakes). After recording, the engine is
told so the row shows the verdict when the poller is active.

*Trust model.* The caller's tag is self-declared: the record shows **who** (`by`, `<agent>:<tag>`), it does not prove
who. A local process on the user's account can still claim a registered tag. The real gates of a merge are the
user's own click, GitHub's `CLEAN` state and branch protection; the record is one more input, not a credential.

**Row fields** (additive, absent when empty, so an older Mac decodes the frame unchanged): `head_sha_short` (the
first 8 hex digits of the engine's in-memory head; the full SHA never leaves the daemon) and
`perri { verdict, at, by?, for_current_head }`. A verdict for the current head sets `for_current_head: true`;
when only an older head has a verdict it is reported with `for_current_head: false` (the app says "approved an
older version"): a push makes the old verdict stale, never approved. The note is not on the row.

**The Merge verb** (`authored_pr_merge {request_id, repo, number, expected_head_sha_short}` answered by
`authored_pr_merge_result`, the verified operator app only, like the hand-off verbs; a plain local client gets
`not_permitted`, a TCP peer `requires_secure_connection`, each logged as verb + code only). The Mac sends it
after a human gesture; the daemon cannot see that, so it enforces every rule itself, in this order, and each
failure has its own code:

1. The PR is in the daemon's list (`not_found`), and the engine is not paused on a rate limit (`rate_limited`).
2. The PR is **read from GitHub now** (one GraphQL read, never the cached row): `not_open`, `draft`,
   `still_checking` (`mergeable` is `UNKNOWN`, see below), `not_mergeable` (`mergeable` is otherwise not
   `MERGEABLE`), `not_approved` (the review state is not approved, or no
   *human* approved: a bot's approval does not count), `checks_not_green` (not passing or none), and then GitHub's
   own `mergeStateStatus` has the last word: `CLEAN` or `HAS_HOOKS` pass; `BEHIND` is `behind`, `BLOCKED` is
   `blocked`, `UNSTABLE` is `checks_not_green`, `DIRTY` is `not_mergeable`, `UNKNOWN` is `still_checking`.
   GitHub computes mergeability lazily: after anything merges into the base branch, every other open PR answers
   `UNKNOWN` until someone asks, and this read is often the first to ask. So while an open, non-draft PR answers
   `UNKNOWN` in either field the daemon reads it again after 1 s, 2 s and 3 s; one that is still `UNKNOWN` then
   is `still_checking` and nothing is sent (the app says "try again in a moment", not "conflicts").
3. The live head's first 8 hex digits must equal `expected_head_sha_short` (`head_changed`), and a stored Perri
   verdict `approved` must exist for the **full** live head: `perri_not_approved` when there is none, or it is a
   changes-requested or comment verdict; `perri_stale` when verdicts exist only for other heads.
4. `PUT /repos/{repo}/pulls/{number}/merge` with exactly `{"merge_method":"squash","sha":"<full live head>"}`,
   with the engine's own GitHub client and token. `sha` makes GitHub itself refuse if the head moved after the
   checks above. There is never an admin or bypass parameter: branch protection always applies (an admin merge
   is a separate, later feature). 405 is `blocked`, 409 `head_changed`, 403 `token_cannot_merge` (a 403 that
   carries a rate-limit signal is `rate_limited`), 404 `not_found`, 422 `not_mergeable`, 429 `rate_limited`, a
   network failure or any other status `unreachable`.

Nothing GitHub says (a message, a title) is forwarded to the client or logged: the answer is `ok` or a code.
One `request_id` gets one answer for the PR it named (a repeat returns the first, whatever it was, so a transient
`rate_limited` or `unreachable` is remembered too and a new press needs a new id; the same id naming another PR is
a new request), and a request for a PR whose merge is still running is refused `busy`, including a repeat of the
running request's own id (`busy` is not remembered, so retrying after it finishes returns the first answer). On success the daemon logs one line (repo,
number, short head, who asked; no token, title or body), a refused attempt logs one too (the same plus the code), and it asks the engine to read that PR again, so the row
turns merged without waiting for the next poll. The codes: `ok`, `not_found`, `not_open`, `draft`,
`not_approved`, `checks_not_green`, `not_mergeable`, `still_checking`, `blocked`, `behind`, `head_changed`, `perri_not_approved`,
`perri_stale`, `token_cannot_merge`, `rate_limited`, `unreachable`, `busy`, `not_permitted`, and for the queue `queued`, `already_queued`, `queue_refused`, `queue_unknown`, `via_changed`.

Not verified by tests, because it needs the real thing: a merge on a real PR, and whether a real token's scope
allows merging.

**In the Mac app** (slice C). Rows show Perri's verdict and, in the READY group, a Merge button. Nothing appears
without the matching feature: the badge needs `authored_prs_perri_v1`, the button needs that and
`authored_prs_merge_v1` (an older daemon gets no half-working control).

- **Badge** on every open row that has a worth-showing verdict: `Perri ✓` (approved, for the current head),
  `Perri ✓ older` (approved an earlier head: muted, and a new push needs a new review), `Perri ✗` (changes
  requested), `Perri comments`. No verdict, an unknown one, or a non-approval of an older head: no badge. The
  tooltip says when, by whom and the head; VoiceOver says "Perri approved this version" and so on. Any registered
  focus can record a verdict, so when the recorder (the agent part of `by`, `<agent>:<tag>`) is not `perri` the
  badge reads `Perri ✓ (by cody)`, VoiceOver says "Approval of this version recorded by cody, not by Perri", and
  an absent or unparseable `by` (or one the decoder had to clean) reads `(recorder unknown)`. The agent name must
  be ASCII `[A-Za-z0-9._-]`, at most 40 characters, so a hidden character inside "perri" cannot pass as Perri.
- **Button** on open READY rows. Enabled only when `mergeReadiness` is `.ready`: a human approved, checks are
  green (or there are none) and Perri approved the head the row shows. Otherwise it is shown off with the first
  reason (`Draft`, `Checks not green`, `Waiting for human approval`, `Needs Perri's review`, `Perri approved an
  older version`, `Perri requested changes`) in its tooltip, its VoiceOver label and at the end of the row's
  review line.
- **Press** is a human gesture (`HumanGesture.permit`, like the hand-off buttons): a synthesised or Accessibility
  press opens nothing and sends nothing, and the row says `Merge was refused: use the button` (VoiceOver can leave
  a stale event behind the Merge action; the gate is not weakened). A refusal never overwrites the daemon's reason
  for the last failure at that head, and a person's press clears the note. A person's press opens a one-step
  confirmation: `Squash and merge #458 <title> into <base>? Head 0123abcd. Perri approved. Human approval: yes.
  Checks: green.` (title cleaned and capped at 80 characters). When the approval was recorded by anyone but Perri
  the sentence says `Approval recorded by cody:focus-x, not by Perri.` (or `Approval recorder unknown, not
  confirmed as Perri.`). Cancel is the default button (Return cancels), Merge has no key equivalent and is
  gesture-checked again, Escape cancels. The confirmation is cancelled when a snapshot changes that row's head,
  base or the approval sentence, or makes it not ready. The merger is shared by every Overview (one per Mother
  window): only the Overview that opened the confirmation may cancel it for a row it no longer shows (another
  filter, "Show more", a window just opened say nothing about it); if that Overview is gone, any window may.
- **Confirm** sends one `authored_pr_merge` carrying the head short sha **of the row the person pressed on**,
  never a newer snapshot's. The row says `Merging…` (a second press opens nothing), then `Merged` or a notice in
  place of its owner line with a dismiss button. The row never regroups on the strength of our own request; only
  the next snapshot moves it. A notice is the words of the daemon's code (an unknown code is a generic `The merge
  failed`, never success) and stays until dismissed, the row's head changes (not for `head_changed`, which is
  about exactly that), a new attempt starts or the PR is no longer open.
- No new key equivalents; the context menu has no Merge item; Return on a row never merges. VoiceOver gets a
  `Merge` custom action only while the button is enabled, and `Dismiss merge message` while a notice shows.
- There is no admin merge and no hidden path to one: the transport has the one verb and the one request shape.

## The merge queue (`authored_prs_merge_queue_v1`)

`Carefeed/admin-portal` requires a merge queue on its base branch, and GitHub refuses a direct merge there (405,
`blocked`). The Merge button therefore enqueues where GitHub says a queue exists, and merges directly where it does
not (`Carefeed/referral-monitor`). The daemon never reads this from a repo list: it comes from GitHub, on every
read.

**Detection.** Whether a queue exists is a property of the PR's **base branch**, so the daemon reads that.
The poll's detail query and the merge's own live read both ask `PullRequest { id isInMergeQueue mergeQueue { id }
mergeQueueEntry { state position } repository { defaultBranchRef { name } mergeQueue { id } } }`, and, for an open
PR whose base is not the default branch, one more request per batch: `repository { mergeQueue(branch: <base>) { id } }`
(the branch goes in as a GraphQL variable, never into the query text). Field names are checked against GitHub's GraphQL
schema; the user's `gh` token can read them. Two reads are kept apart:

- the **base branch's queue** (the authority): `repository.mergeQueue` (the default branch) when the base is the
  default branch, `mergeQueue(branch: <base>)` otherwise;
- the **PR's own `mergeQueue` field**, which is NOT the base branch's queue. Read on `Carefeed/admin-portal` on
  2026-11-21: #6423 (base `merge/f2c-family-session-facility`) and #6420 (base `merge/f2b-family-route-middleware`)
  both answer that field with `main`'s queue, while `mergeQueue(branch:)` for those branches is `null` and
  `GET /rules/branches/<branch>` is `[]` (`main` lists `merge_queue`). A `feature/` base (#6414) is `null` on both.

Each read has three states: a queue, no queue (`null`), and **unreadable** (the key missing from the answer, or
`null` beside a GraphQL error for it, or the second request failing). What each combination does:

| base branch's queue | PR's own field | row `merge_via` | the Merge verb |
|---|---|---|---|
| queue | queue | `queue` | enqueues |
| none | none | `direct` | merges directly |
| none | queue | `direct` | merges directly, never enqueues (a stacked PR on `merge/*`: GitHub's field is `main`'s queue) |
| queue | none | omitted | refuses `queue_unknown`, sends nothing |
| unreadable | any | omitted | refuses `queue_unknown`, sends nothing |
| any | unreadable | omitted | refuses `queue_unknown`, sends nothing |

Unknown is never guessed, and never falls back to a direct merge or to an enqueue. The merge also compares the live
base branch with the row's `base_ref` (the displayed form: absent for the default branch, cut at 100 characters);
if they differ the verb answers `via_changed` and sends nothing. A retarget the displayed form cannot tell apart
(for example `main` to a default branch that is not `main`, with the row showing neither) is not caught by that
comparison; the live queue read and `expected_via` still decide queue versus direct from fresh data.

Known limits: a rate limit on the second (base-branch) request is not passed to the poll's budget (the PR then has
no `merge_via` and the verb says `queue_unknown`), and a GraphQL error with no `path` is not tied to a queue read.
Both fail closed (nothing is enqueued).

**Enqueue.** After every gate of the direct path (human approval, not draft, `mergeable`, checks, GitHub's
`mergeStateStatus` clean, the head the app showed, Perri approved the **full** live head) the daemon sends
`enqueuePullRequest(input: { pullRequestId, expectedHeadOid })` (variables `pr` and `head`) and nothing else. There
is no `jump` (that would skip the queue: a bypass) and no admin input; the REST merge is never called on this path
and the enqueue is never called on the direct path. `expectedHeadOid` keeps the head pin the REST `sha` gave.

**`mergeStateStatus` on a queue repo.** Read on `Carefeed/admin-portal` on 2026-11-21: approved PRs with passing
checks report `CLEAN` (5 of 60 open PRs; 8 more `CLEAN` with no review decision), others `BLOCKED`, `DIRTY` or a
transient `UNKNOWN` (which the verb reads again, then refuses `still_checking`). `HAS_HOOKS` was not seen;
it stays accepted. No PR was in the queue at the time, so a queued PR's own `mergeStateStatus` is unobserved: a
PR already in the queue answers `already_queued` before that gate.

**The way in must match what the person was told.** The request may carry `expected_via` (`direct` or `queue`;
absent means `direct`, which is what an app that does not know queues says). If GitHub says another way now the
daemon sends nothing and answers `via_changed`. So an older Mac pressing Merge on a queue repo gets `via_changed`,
never a surprise enqueue.

**Answers.** Success `queued` is `{"status":"ok","value":{"code":"queued"}}` (merged now stays `{}`; any other success code is not understood by the app, which shows "Unexpected answer: check GitHub", never "Merged"). New refusal
codes: `already_queued` (the PR is in the queue; nothing sent), `queue_refused` (GitHub declined: not ready,
conflicts), `queue_unknown`, `via_changed`. `head_changed` (an `expectedHeadOid` mismatch), `token_cannot_merge`,
`rate_limited`, `unreachable`, `busy` and `not_permitted` are unchanged. GitHub's text is never forwarded or logged;
a refused enqueue is told apart from a moved head by GraphQL's structured error name first (`type`, or
`extensions.code`: `STALE_HEAD`, `HEAD_OID_MISMATCH`, `EXPECTED_HEAD_OID_MISMATCH`, `HEAD_CHANGED` are head moves).
GitHub's real names for this are unverified, so the one remaining text read is a bounded look for "head ...
modified/expected" as a last resort; anything unrecognised is `queue_refused`, which sends nothing more. Idempotency per `request_id` and the `busy` rule
are the direct path's. The audit lines (`authored-pr queued`, `authored-pr merged`, `authored-pr merge refused`)
carry `via=queue|direct`.

**Wire (additive).** Rows: `merge_via` (`direct`|`queue`, omitted when unknown) and, while queued,
`queue: {state, position?}` (`state` one of `queued`, `awaiting_checks`, `mergeable`, `unmergeable`, `locked`,
`unknown`; position 1..9999). The Welcome advertises `authored_prs_merge_queue_v1` exactly where
`authored_prs_merge_v1` is. Goldens: `frame-authored-prs-merge-queue.json`, `frame-authored-pr-merge-queue.json`,
`frame-authored-pr-merge-result-queued.json`.

**In the Mac app.** A row that says `queue` while the daemon did not advertise the feature is shown off: "Update
Nostromo to merge into a merge queue". With the feature, a row with no `merge_via` is off too ("Waiting for GitHub to
say how this merges"): the sentence could not be worded. Queue rows say `Add #458 <title> to the merge queue for
<base>? Head 0123abcd. Perri approved. Human approval: yes. Checks: green.` (the recorder wording is unchanged), the
button says "Add to merge queue", the confirmation is also cancelled by a changed `merge_via`. After `queued` (or
`already_queued`) the row says "In merge queue" (with the position once a snapshot has it) and never regroups; a
queued PR that was seen in the queue and later is not, while still open, shows the notice "Dropped from the merge
queue" and the button is available again. One button width for every state, so rows do not shift.

Not verified by tests, because it needs the real thing: a real enqueue on a real admin-portal PR, that the token may
enqueue, the real queue states and positions (and a queued PR's `mergeStateStatus`), VoiceOver.

## Merge conflicts (`authored_prs_conflicts_v1`)

A PR that conflicts with its base looks merge-ready until someone presses Merge, and the Merge verb then
refuses (`not_mergeable`). The daemon finds such conflicts ahead of time, shows them on the row and tells the
focus that owns the PR, so it can fix them without the operator. Code: `engine.rs` (the set, the triggers and the
checks), `github.rs` (`mergeability_query`), `notice.rs` and `auto_tell.rs` (the notice).

**The merge-ready set.** A PR the engine holds that is open, not a draft, has been read, has checks `Passing` or
`None`, and has a Perri verdict `approved` recorded for its **current full head**. Human approval is not
required. Only a PR in the set is ever sent a check; a PR outside it costs nothing.

**When a check runs**

- When a PR enters the set at a head it has not been checked at: one read, at once.
- Whenever **any** PR merges into the same repo and base branch, every set PR on that repo and base is checked
  again after a 5 second settle delay (`MERGE_SETTLE`; GitHub recomputes `mergeable` lazily, and a read at once
  mostly says `UNKNOWN`). Three things say "a PR merged": the relay's `pr.merged` event (its `base_ref`; one
  without a base re-checks the set PRs of that repo on any base, and the merged PR need not be one the list
  holds. The base reaches the engine along the daemon's real path: the relay client keeps it only if it is a
  plausible branch name, the event plane carries it as a local fact (`relay_base_ref`, cleaned again before it
  enters the plane), and the engine reads it back through `relay_event_of`. The plane does not log or persist
  event facts; a claim covering the PR may hold them in a pending item, and what it holds is that cleaned,
  bounded name. It is never logged), the poll finding a held PR merged (a search departure included), and a successful **direct** Merge verb
  (an enqueue is not a merge; the queue's later merge arrives by relay or poll). A later merge restarts the wait, but a repo and base is re-checked **at most once per 2 minutes**
  (`CHECK_COALESCE`): merges inside the window move the one pending check instead of adding checks, and the
  pending check is never pushed later than 2 minutes after the first merge that scheduled it, however steady
  the stream (a merge every 3 seconds still gets a read every 2 minutes). So a merge reaches the fact within about 2 minutes
  (plus the settle delay), however steady the stream. Ten merges 30 seconds apart cost three or four reads, not ten.
- A moved head takes the PR out of the set anyway (Perri's verdict is for the old head): the fact is cleared and
  nothing else is needed.

**How.** A GraphQL read named `AuthoredPrMergeability`: the poll's detail fields plus `mergeable`,
`mergeStateStatus` and the base branch's tip (`baseRef { target { oid } }`), batched up to 20 PRs a request, on
the **poll** bucket, inside its hourly cap and the rate-limit pause. The answer is applied as an ordinary detail
read first (head, checks and verdict state are fresh in the same request) and only then used. GitHub answers
`UNKNOWN` until it has computed: the check asks again after 1, 2 and 3 seconds (`MERGEABILITY_WAITS`), so a PR is
read at most 1 + 3 times per trigger. A PR whose answer stays `UNKNOWN` shows nothing, never "conflicts". The
poll's own query asks for `mergeable` only with `authored_prs_auto_tell` on (see "Telling the owner a PR is
ready"); that answer never feeds this fact. The Merge verb's query is unchanged.

**Cost.** One batched read per trigger per 20 set PRs, at most 1 + 3 re-reads while `UNKNOWN`, on the poll
bucket; zero for PRs outside the set. Checks share the poll bucket with discovery and detail reads, so they are
held to **half of the posture's hourly poll cap** (60 visible, 10 hidden): once that share is used up, pending
checks wait, are not dropped, and go out as the hour's earlier reads age out. The other half stays for discovery
and detail reads, which a burst of merges therefore cannot delay. A failed check keeps its place and goes out again once the engine's usual back-off
for a failed request has passed (and in any case not within a minute); it does not use up a re-read, and a rate limit
pauses it with everything else. A read that succeeds but has no answer for a PR (GitHub gave none) asks again for that
PR after a minute, counted like `UNKNOWN`, so it too stops after 1 + 3 reads.

**The fact.** Row fields `conflicts: true` and `conflicts_checked_at`, absent otherwise. Cleared when the PR
leaves the set, when its head moves, when a later check says `MERGEABLE`, and when a re-check ends `UNKNOWN`. The
old fact stays until the new answer arrives (no flicker on every merge). It is for display and the notice only:
**the Merge verb keeps reading GitHub live and never reads it**. The row's `group` does not change (a READY row
stays READY).

**The notice.** When a PR turns conflicting its linked focus is told through the auto-tell path above (opt-in
`authored_prs_auto_tell`, one known owner, dedupe, the freshness rule, excluded organisations, no repeat after a
restart). The conflict is folded into the PR's `attention_key` and pill: the pill is now
`(needs you or conflicts) && …`. The key adds the full head only, so a conflict is told once
per head: a restart re-checks the set, finds the same head and the told record, and says nothing. A further merge
that moves the base while the PR still conflicts at that head is not told again, and neither is a PR that stops
conflicting and later conflicts again at the same head; a new head that conflicts is a new occurrence and is told.
A PR with no conflict hashes exactly as before, so existing told records raise no new pills. (Records told before
this rule hold a key that included the base's tip: a PR that is conflicting right now may be told once more under
its new key after an upgrade.) The
reason starts `conflicts with its base branch "<base>": update the branch and resolve the conflicts`, then any
other facts; the base name is one cleaned line, defanged like a check name, capped. The message's line says the
same. Freshness runs from the later of `updated_at` and `conflicts_checked_at`: GitHub does not move `updated_at`
when someone else's merge makes a PR conflict. For a conflicting PR the notice's freshness therefore runs from the
conflict check time, and the message carries the row's other current facts, so an older unresolved thread can ride
along with a fresh conflict notice.

**Not covered, on purpose**

- Direct pushes to a base branch. The worst case is a stale row and a Merge that refuses, as before.
- Merges by other people in repos the relay does not cover: only the poll sees those repos, and it only sees the
  operator's own PRs.
- Anything while the feature is idle (no operator app connected), like every other request of this feature. Checks
  that are due then are sent once the app is back.

**On the Mac** an open row with `conflicts` shows a `Conflicts` badge (warning colour, on the review line beside
Perri's, so the row height does not change). Its tooltip reads `GitHub reports merge conflicts with <base>
(checked 11:59 am). Update the branch to resolve them.` (` (checked …)` only when `conflicts_checked_at` is known;
`the base branch` when the base is not); VoiceOver says `Has merge conflicts`. Merged and closed rows show none.
Merge is disabled with exactly `Has merge conflicts: update the branch` (button tooltip, VoiceOver label and the end
of the review line); this reason ranks right after `Draft` and before checks, human approval and Perri, because it
is the most actionable one. A conflicting open, non-draft row also offers Tell: a READY one shows it beside the disabled Merge
(left of it, 8 pt apart; the row keeps its height and right edge), and any other one shows it at the right edge. A row that is
ready to merge, with no conflict, keeps Merge alone. There is no feature gate: only a daemon with the feature sends the field, so a row without it, as
from an older daemon, looks and behaves exactly as before, and a malformed value reads as "no conflicts" without
dropping the row. This is display only: the Merge verb still reads GitHub live and refuses by itself. An older Mac
ignores the new fields.

## On a phone or iPad

**Any paired iPhone or iPad, View tier included, sees the repository names and titles of unprotected PRs from your
personal Macs and from the primary. There is no separate switch.** Turning the list off (`authored_prs = false`),
protecting a repository (`phi_repos`) or excluding its owner keeps it off the phone. Nothing here can merge, tell,
mark handled or otherwise change a PR. Code: `src/ipc/changes_device.rs`, the only place a phone's row is built.

### The Changes tab

The third tab on iPhone and iPad (Sessions, Jobs, Changes, Reviews, Tasks), with no badge and no buttons. Code:
`Shared/NostromoKit/Sources/NostromoKit/Changes/`, which reuses the Mac overview's groups, words, badges and merge
reasons, and `iOS/Nostromo/Views/ChangesView.swift`.

- **One row per PR** across Macs, by repository (any case) and number. A connected Mac's row wins over an away
  one's, then the newest check, then the Mac's name. Another Mac adds only Perri's verdict on the same head, and an
  owner when the winning row has none.
- A PR that only away Macs list is marked **Last known**. It is dropped once a connected Mac's newer, complete list
  names another PR in that repository and not this one.
- A row opens the PR on GitHub. Its owner opens that session's chat on its own Mac.
- Below the checked time: one line per Mac for what is not shown (`PRs on <Mac> stay there`, `<n> more on <Mac>`).
- **No open PRs** is said only when every connected Mac that takes part has checked and none withheld any.
- It sends `changes_watch` while the tab is on screen and the app is active, and nothing otherwise. The list is
  held in memory only.

### The frame

`changes_device_state`, one per host (the primary and each connected personal satellite): `host`, `gate`
(`open`, `stays_on_host`, `off`), `rows`, `withheld_count`, `truncated`, `checked_at`, `poll {state, until}`
(`ok`, `rate_limited`, `failing`, `never_checked`), `token` (`ok`, `missing`) and `updated_at`. The primary lists
`changes_device_v1` in `Welcome.features`. **A connected personal host that publishes no frame needs updating.**

- Sent to paired iPhones and iPads only: never to a Watch, an Apple TV, a TCP peer, a satellite or a local client
  (the Mac app keeps `authored_prs`, unchanged).
- **Topic: the app must subscribe to `authored_prs`**, either by name or with the empty "everything" list (what the
  shipped app sends). A connection that names other topics only, such as the notification extension (`terminal`),
  is sent no frame: it reads at most 16 KiB a message and 128 KiB in all before its `push_detail` reply. Naming
  `authored_prs` from a paired device never brings the Mac's own `authored_prs` frame.
- Published on change, at most once a second, and again every 5 minutes. With no device looking, a new
  `checked_at` alone is not a change. It stays at least 1 KiB under the
  256 KiB the primary accepts (room for the host name a satellite adds) by dropping rows from the end
  (`truncated`).
- Retained per host on the primary. An away Mac's last frame is replayed with its original times; a revoked or
  removed Mac's is dropped.
- **A work Mac** sends `host` and `gate: stays_on_host` and nothing else, checked where it is built, again on its
  uplink and again by the primary. A primary is treated as a work Mac only if its `config.toml` has an `[uplink]`
  table whose `egress` is `work` (the default when the key is absent).
- `gate: off`: `authored_prs = false`, or a satellite whose `[uplink] publish_topics` leaves out `authored_prs`.

### What a row holds

An allow-list, with the same keys as the Mac's row: repo, number, URL (rebuilt from those two), title (secrets
redacted, control and invisible characters removed, 300 characters), draft, times, group, lifecycle, check state and
counts, review state and logins, comment and thread counts, who marked it handled, owner, short head, Perri's
verdict, how it merges, queue state and conflicts. Left out: whether a session was told, failing check names, the
base branch, job ids, paths, the evidence for a branch's owner, and everything the snapshot says about the token,
relay, hidden or excluded organisations and usage.

- A PR in a **protected repository** (after that Mac's exemptions) only adds one to `withheld_count`. If protection
  cannot be decided it counts as protected. An **excluded organisation's** PR is neither listed nor counted.
- **Sessions** (owner, candidates, who marked it handled, Perri's recorder) are named only when a device could read
  that session (`docs/device-sharing.md`) and its project is not protected. Otherwise the owner is `owned`, with no
  tag or name. A session that has closed is no longer in the registry, so it is not named.

### What a looking phone can cause

A device says `changes_watch {visible, refresh?}` (iPhone or iPad, View or Act). It is a lease: repeated every 60 s,
it lapses after 90 s, or at once on `visible: false`, disconnect, unpairing or revocation. At most 10 at once per
device, then one every 2 s; `visible: false` is never limited. The primary passes it to personal satellites that have
published an open frame, never to a work one; a satellite keeps its own 90 s lease and drops it when the uplink
drops.

While a lease is held the daemon behaves as it does while the Mac's tab is visible:

- GitHub search, detail, mergeability and organisation-name reads, `GET /user`, and looking for a token again
  (which may run `gh auth token`);
- reading working copies to decide owners, and pruning the saved link records;
- new `authored_prs` snapshots to a Mac app that is subscribed (a hidden Mac app sees visible-rate updates);
- **only if `authored_prs_auto_tell = true`**: the automatic notices already turned on, which can make the owning
  session take a turn.

Nothing new is started that a visible Mac tab would not start. The Mac app's own demand is unchanged.

**A look.** When a lease begins, or the device asks with `refresh: true`, and the list was checked more than 15 s
ago, one full check may run 15 s after the last search instead of 60 s. At most 20 looks an hour per daemon, inside
the hourly cap of 120 charged requests. While GitHub is limiting no look is made. In either case the frame says
`rate_limited` and until when; past the 20 looks the ordinary 60 s checks go on.

## Excluding organisations

`authored_prs_exclude_orgs = ["carefeed"]` is a list of GitHub owner logins,
compared case-insensitively with the owner part of `owner/name`. An entry is
trimmed and an empty one dropped; one that contains `/` or a character outside
`[A-Za-z0-9-]` (or is over 39 characters) is ignored, and a value that is not
an array is ignored as a whole, each with one startup warning that names the key
and never a value. The list is fixed for the daemon's life (restart to change).

An excluded owner's PRs are kept out at every way in, so none of them is read,
held, published or counted:

- **Discovery search:** the query gains one `+-org:<login>` per owner (after
  `archived:false`), so an excluded org neither costs quota nor fills the
  100-result page. The path is built once with the client, so the ETag always
  belongs to the query in force. With an empty list the query is byte for byte
  the one under Sources. Any result of an excluded owner that still arrives is
  dropped and left out of `total_open`.
- **Relay events:** an event whose repo is an excluded owner's is dropped before
  anything else, so it costs no read and changes nothing.
- **Detail reads:** a PR whose repo resolves to an excluded owner (a transferred
  repo) is dropped. Pending-CI polls, ownership and working-copy checks only
  look at PRs already held, so nothing else adds one.
- **Saved state:** the engine starts with no PRs, so nothing held can outlive a
  restart. On start the link/told entries (`authored-pr-links.json`) and Perri
  verdicts (`perri-verdicts.json`) of excluded owners are forgotten in memory
  (and the files are rewritten at once, so their names do not stay on disk). If
  that write fails, the entries are gone from memory but stay on disk until the
  next successful write or start (one warning, no names). `focus-memory.json`
  keeps no repo (a focus's tag, agent, folder and name), so it cannot be
  filtered by owner; it is only ever shown through a PR that is listed.
- **Verbs:** every verb that takes a repo resolves it through the list, so an
  excluded repo is refused (`unknown_pr`, `not_found`). `perri.record_verdict`
  with valid arguments for an excluded repo gets `pr_unknown` with no read, no
  write and no echo. Unlike an unknown repo, a `changes_requested` or `comment`
  for it is not recorded (that would write the name to disk), so a local caller
  can tell the two apart; that is accepted.
- **The relay's org:** `relay.org` (the organisation the relay sends events for,
  shown beside its status) is published empty when it is an excluded owner.
- **SSO-hidden orgs:** an id is still looked up once by `GET /organizations/{id}`
  (the id has no other way to a name, and the lookup budget is unchanged), but
  an id whose name is an excluded owner is never published, and while any owner
  is excluded an id not yet looked up is withheld too. A failed lookup keeps the
  generic label.

Mark as handled and `nostromo.mark_pr_handled` on an excluded owner's repo answer `unknown_pr` / `pr_unknown`
before anything else: nothing is written, nothing is logged, and acknowledgements stored for an owner excluded
later are gone after the next start.

Logs count what was excluded and never name an owner or a repo. There is no
include list; one could follow.

## What is logged

Counts, durations, error classes and posture changes only. Never a title, branch,
check name, login, repo, PR number, URL or token. The relay client's event line is
`github-relay: event {type}`. The head branch and the full SHA stay in memory. The one exception is the audit line
of a merge attempt, `authored-pr merged` or `authored-pr merge refused` (with its code), which names the repo, the number, the first 8 hex of the head and who
asked (no token, title or body). A refusal also carries GitHub's `mergeable` and `mergeStateStatus` as last read,
each one of GitHub's own enum words or `other`, so a refusal can be explained afterwards. Nothing logs a Perri note, or a verdict's repo, number or SHA. A refused Mark as handled logs only
`authored-pr verb refused` with `verb = mark_handled` and the code. An acknowledgement by a focus logs one audit
line, `authored-pr acknowledged` (`outcome` `acknowledged` or `unchanged`) or `authored-pr acknowledge refused`
(with its `code`): the focus tag, the repo, the number and the first 8 hex of the head, no title and no text (a PR
that is not listed logs the tag and the code only; an excluded owner's logs nothing). The operator's gestures log
nothing.
A conflict check logs one `debug!` with counts only (`checked`, `conflicting`, `unknown`); the base branch, the PR and
the answer are never logged.

## Wire

- Feature `authored_prs_v1` in `Welcome.features` (only when enabled).
- `Topic::AuthoredPrs` (`"authored_prs"`): delivered only to the verified Nostromo
  app, and only if it names the topic (the empty list does not include it), and
  replayed (latest snapshot) on subscribe. Another local client naming it receives
  nothing, as it cannot send the verbs; agents do not read this list.
- `ServerMsg::AuthoredPrs { snapshot }`: `ServerClass::LocalOnly`; a TCP peer gets nothing.
- `ClientMsg::AuthoredPrsDemand`, `ClientMsg::AuthoredPrsRefresh`: refused for network peers.
- `ServerMsg::ChangesDeviceState` (filtered by `authored_prs`, which the empty list includes for this frame) and
  `ClientMsg::ChangesWatch`: see [On a phone or iPad](#on-a-phone-or-ipad).
- Published on change only, debounced 250 ms.
- Feature `authored_prs_notify_v1`: the four hand-off verbs and their answers (`authored_pr_preview`,
  `authored_pr_notify_result`, `authored_pr_start_session_result`, `authored_pr_link_result`; each
  `{request_id, result: {status: ok|err, value}}`, `LocalOnly`), and the additive `told` / `pill` row fields.
  The Mac shows buttons, pickers and pills only when it is advertised.
- Feature `authored_prs_ack_v1` (advertised with the hand-off verbs): `authored_pr_mark_handled` and
  `authored_pr_mark_handled_result` (`{request_id, result: {status: ok|err, value}}`, `LocalOnly`; `ok` carries `{}`
  and an error only `{code}`), and the additive row field `acknowledged` (see "Acknowledging comments and
  threads").
- Feature `authored_prs_perri_v1` (advertised whenever the list is): the additive `head_sha_short` and `perri`
  row fields.
- Feature `authored_prs_merge_v1` (advertised with the hand-off verbs): `authored_pr_merge` and
  `authored_pr_merge_result` (`{request_id, result: {status: ok|err, value}}`, `LocalOnly`; `ok` carries `{}` and
  an error only `{code}`).
- Feature `authored_prs_merge_queue_v1` (advertised with `authored_prs_merge_v1`): row fields `merge_via` and
  `queue`, the request's `expected_via`, the answers `queued` / `already_queued` and the other queue codes (see
  "The merge queue").
- Feature `authored_prs_conflicts_v1` (advertised whenever the list is): the additive row fields `conflicts`
  (`true`, omitted otherwise) and `conflicts_checked_at` (see "Merge conflicts"). A row from an older daemon has
  neither; a client keys off the field alone.
- Golden frames: `tests/fixtures/authored_prs/frame-authored-pr*.json` (the conflicts row:
  `frame-authored-prs-conflicts.json`; the acknowledged rows: `frame-authored-prs-acknowledged.json`; the verb and
  its answers: `frame-authored-pr-mark-handled*.json`).
