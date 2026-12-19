# The Perri queue: groups and rules

The daemon sorts every PR GitHub lists for the operator into **groups**, by
rule, in one place (`src/data/perri_curation/`). Every surface reads that
result; none of them re-derives it. This page covers the automatic rules and
the manual states (defer, ignore, hold; see [Manual states](#manual-states)).

## Groups

| Group | Meaning | Where it is published |
|---|---|---|
| `needs_you` | The operator should look at it. | `queue` |
| `bumps_ready` | A dependabot PR with green checks that no rule holds: safe to approve in a sweep. | `queue` |
| `awaiting_author` | The operator reviewed it at its current head and said something; it is the author's turn. | `queue_hidden` |
| `approved_replies` | The operator approved it at its current head (fresh facts) and the author only replied or commented since. Derived by rule on every poll: not a manual state, `unhide` does nothing to it, and it is in no Needs-you count or badge. Any other cause (new head, mention, re-request, dismissal, ready again) returns it to `needs_you`. | `queue_hidden` |
| `held` | A dependabot PR held on purpose, by rule (a changed target version shows as the reason `new_target_version`), or a PR held by hand. | `queue_hidden` |
| `ci_not_ready` | Failing checks (any PR, unless a review is requested of the operator on a human's PR), or unfinished checks on a dependabot PR. Checks that could not be read are not red: on a bump that would be ready, that is `needs_you` (`facts_missing`); a held bump stays `held`. | `queue_hidden` |
| `deferred`, `ignored` | Produced only by the manual states. | `queue_hidden` |

A row shown in Needs you by hand (`shown_by_hand`) is in `queue`.

A PR the operator approved at its current head (known, see rule 2) is in
**neither** list and in no count. A closed, merged or draft PR, and the operator's own PRs, are absent
too.

`curation` carries the number of rows per group and a `revision` that moves
only when the curated result does. Every row carries `group`, `reason` and
`also_reviewed`; `bucket` is still filled, as before, for older clients.

## Rules, in order

The order is the behaviour; `curate` in `rules.rs` is pure (no I/O, no clock).

1. Closed, merged, draft, or the operator's own: absent.
2. **Approved at the current known head, fresh facts, nothing moved**:
   absent. Fresh means the activity facts were read at the PR's current
   `updated_at` and carry the operator's approval; the head (the PR's own,
   else the one the facts read) equals the approved one; and the facts show no
   re-surface event (step 6). This is the only way a candidate is absent on
   purpose (see "Never absent" in step 8). An approval seen only through the
   reviews API, facts older than `updated_at` (even with the PR's own head
   known and equal: what moved is not known), or an unknown head, hide
   nothing. If the PR's `updated_at` moved after the approval, the row is
   `needs_you` with the reason `facts_missing` before the checks, whether or
   not GitHub lists it (the reason is not `new_commits`: nothing says a push
   happened). If `updated_at` has not moved, the later rules place it (failing
   checks, a hold) and otherwise it is `needs_you` (`facts_missing`) until a
   read succeeds.
3. A review request of the operator on a **human's** PR is `needs_you`
   (`review_requested` / `review_requested_again`), also over failing checks.
   A dependabot PR keeps step 4 first.
4. Failing checks (any check run, the rolled-up state), or unfinished checks on
   a dependabot PR: `ci_not_ready` (`checks_failing` / `checks_running`). Only
   a KNOWN failing or pending state does this. Checks are unknown when the
   read failed, GitHub has created no check yet (a fresh rebase), or every
   check ended `skipped`, `neutral` or `cancelled` (those roll up to unknown,
   not to a pass). A dependabot PR with unknown checks is `needs_you` with
   `facts_missing` when the bump would otherwise be ready or its own facts are
   missing, also when a review is requested or it was never reviewed. A bump
   the rule holds on known facts (step 5) stays `held`: unknown checks say
   nothing against a hold, and on a PR the operator reviewed a re-request or a
   mention still lifts it. A
   human's PR with unknown checks is placed as if it had none.
5. Dependabot (`dependabot` / `dependabot[bot]` only; other bots follow the
   human rules). A **hold** applies only when the rule matched on known facts:
   major (`0.x` minors count), GitHub Actions, a group update, or a commit by
   someone other than dependabot on the branch (`held_rule_major`,
   `held_rule_actions`, `held_rule_unknown_update`, `held_rule_our_commits`).
   A hold survives rebases, pushes and the bot's own comments, also on a PR the
   operator reviewed; only a re-request of the operator (or of a team the rule
   path's membership cache puts them in) or a mention lifts it. The daemon
   records the target version (from the title, else the branch name; a
   dotted numeric version counts, and so does a bare major tag of up to 6
   digits, `4` or `v5`, which is how an Action is retargeted; a pinned SHA,
   even one made only of digits, is longer and unreadable) when a PR is
   first held. If a later poll sees a different one, the rules judge the PR
   again and the row carries the reason `new_target_version`, so the change is
   visible in the Held group (a major to another major stays held, with the
   chip); an unreadable version never counts as a change. The saved version is
   kept while the PR is still listed and the dependabot rule alone (title,
   branch, commits; not the checks, not a lift) still holds it, so a retarget
   that spends a poll in `ci_not_ready` (its new head's checks queued), with
   unknown checks, or lifted by a request, still shows the chip once it is
   held again. It is dropped only when the bump turns ready, or the PR closes
   or leaves the list; a later hold then starts afresh. The chip is kept
   against the version the hold began at, so a second retarget (3.0.0, then
   4.0.0) keeps the same chip: what changes is the row's version and head,
   which moves the revision. Once the operator's newest review is at the
   PR's current head, the saved version becomes the one reviewed, so the chip
   clears (it shows again only on a later retarget). Saved versions live in memory only: a retarget
   while the daemon is down is not noticed. Known-clean patch and minor bumps
   are `bumps_ready`. Facts that could not be read (an empty or unrecognised
   branch name, a title or versions that do not parse, commit authors that
   cannot be identified, more than 100 commits) are **never held and never
   ready**: the row is `needs_you` with the reason `facts_missing`.
6. A **re-surface event** since the operator's last review forces `needs_you`:
   a new head, the author replied, the operator was mentioned, the review was
   dismissed, the PR went from draft to ready, or a review was requested of
   the operator. The reason, in priority order: `review_requested_again`,
   `review_dismissed`, `mentioned_you`, `ready_again`, `new_commits`,
   `author_replied`. An approval at the current head on fresh facts whose only
   cause is `author_replied` goes to `approved_replies` instead (chip kept);
   stale facts or the coarse fallback stay in `needs_you`.
7. The newest review is a comment or a change request at the current head:
   `awaiting_author` (`waiting_commented` / `waiting_changes_requested`).
   `also_reviewed` says whether another human reviewed, or asked for changes,
   after the operator.
8. **Never absent.** A candidate (GitHub lists it for the operator, or its
   `reviewed-by:@me` search returns it) that no step above placed is
   `needs_you`: `review_requested` when a review is requested, `new_pr` when
   the operator never reviewed it, `review_dismissed` when the operator's
   newest review was dismissed, else `facts_missing` (a known new head is
   step 6's `new_commits`; one reaching here is not known, so no push is
   claimed). A change request, a comment or a dismissed review that no facts
   know of (the read failed, the 40-read budget skipped it, or the facts were
   read before the review, for instance while the PR was still listed) is
   `needs_you` as well (`review_dismissed`, else `author_replied` when
   `updated_at` moved more than 30 s after the review, else `facts_missing`):
   nothing says it is the author's turn. A PR GitHub lists for the operator
   is not asked about the operator's review, so with no facts it shows as
   `new_pr` end to end, whatever its review state. A PR that the
   `reviewed-by:@me` search returns while no read has told the daemon the
   operator's verdict (for instance both reads failed on the first poll after
   a restart) is `facts_missing` until a read succeeds.

   The allow-list of candidates that are absent **on purpose** has exactly
   one entry in the rules, step 2's *approved at the current known head, fresh
   facts, nothing moved*, plus one documented, time-limited second absence
   that the rules cannot see: after an approval is recorded, `classify` hides
   that head for `pr_approval_suppress_secs` (900 s, 15 minutes), a bridge over
   search-index lag. It runs after `curate`, so a re-request or a mention
   within those 15 minutes of approving the same head stays hidden until the
   window ends, and then shows with its own reason. A push changes the head
   and ends it at once. The test
   `the_fifteen_minute_approval_suppression_hides_a_reask_until_it_expires`
   pins both sides of the boundary. Every other candidate gets a row (visible,
   or in a hidden group by a rule with a named reason). The test
   `no_candidate_is_ever_absent_except_an_approval_at_the_known_head_on_fresh_facts`
   in `tests/perri_curation_rules.rs` names that entry (`ABSENT_ON_PURPOSE`,
   checked by `absent_on_purpose`) and enumerates every combination of listed,
   reviewed-by, the reviews API's state (each state, an unknown one, none),
   the facts (none, without the operator's verdict, with each verdict; fresh
   or stale; head same, different or unknown), `updated_at` inside the grace
   window or an hour later, the checks, the author, and *something happened
   since the review* (nothing, a pending request, a re-request of the operator
   or their team, a mention, a dismissal flag, ready again, an author reply),
   and fails on any absence outside that entry (which requires that nothing
   happened). `an_approval_at_the_head_on_fresh_facts_comes_back_when_anything_happens`
   names each event and its reason.

Precedence between the hiding groups: `ci_not_ready`, then `held`, then
`awaiting_author`.

## Unknown is shown

- A candidate whose facts have not been read (budget, a failed read, never
  read) is `needs_you` when GitHub lists it. After a daemon restart the facts
  cache is empty, so with more than 40 candidates the first poll shows the
  unread ones as `needs_you`; the revision may rise once or twice while the
  cache fills.
- Facts older than the PR's `updated_at` are kept, but cannot hide a PR the
  author may since have answered: a comment or a change request falls back to
  the coarse "`updated_at` moved after my review" rule (more than 30 s after
  it: the grace window absorbs GitHub stamping `updated_at` for the review
  itself, so a change within 30 s of a review is not counted), and an approval hides
  only on fresh facts at the approved head.
- A dependabot PR is offered for approval only on known-clean facts. Commit
  authors are identified by the resolved login, else the commit's dependabot
  no-reply email (only dependabot's real id, `49699333+dependabot[bot]@users.noreply.github.com`,
  or the bare `dependabot[bot]@users.noreply.github.com`), and only a commit GitHub itself signed counts as the bot's;
  a person's login, email or name makes it foreign (held); the bot's name on
  its own, or nothing at all, makes the answer unknown (shown). The
  shape GitHub returns for a bot author (`user` is probably null) has not been
  pinned against a recorded response; the rule works with either.
- A collaborator can make a GitHub-signed commit through the API with an
  arbitrary no-reply email, including another id with the bot's name. The
  check can fail toward "held", never toward "ready": `ready` also needs every
  commit to be GitHub-signed and its author to be dependabot by login (or, with
  no login, by that real noreply address).
- A PR approved at a known head can flicker into `needs_you` on a rate-limited
  poll, or while its facts are older than its `updated_at` and not yet re-read
  (a failed read, or the 40-read budget; after a restart, every approved PR
  until it is read), because the approval cannot be trusted to hide it. That
  is the accepted cost of showing anything doubtful; it returns to absent on
  the next successful read.
- Every enum decodes an unknown word to `unknown`, which a client shows.

## What is read, and what it costs

- One GraphQL read per candidate (`PR_ACTIVITY_QUERY`): reviews, a few
  timeline event kinds and, for a bot author only, the branch's commit authors
  (login, name and email, reduced to a yes or no and never stored or sent).
  **No comment or review body is ever requested**; the timeline carries
  actors, kinds and times.
- Facts are cached on `(repo, number, updated_at)`. At most **40 reads per
  poll**, never-read first, then longest-unchanged; the rest keep their previous
  facts. A draft or the operator's own PR costs no read.
- A PR whose read fails is skipped for 1, 2, 4, … polls (at most 8) and tried
  again at once when its `updated_at` moves, so one PR that always fails
  cannot take a slot every poll and starve the rest. The clock is a poll
  counter, not the wall clock.
- A targeted (relay) update reads the same facts in the probe it already makes,
  so both paths run the same `curate`.
- The 15-minute approval suppression stays as a bridge for search-index lag.

## Manual states

A person or Perri can park a PR by hand. One PR has at most one manual state,
keyed by `(repo, number)` (the repository compared case-insensitively). A later
write replaces an earlier one.

| State | Group | Comes back when |
|---|---|---|
| `deferred` | `deferred` | `until` passes (default 7 days), a new head (unless `resurface_on_new_head: false`), a re-request, a mention, or unhide. |
| `ignored` | `ignored` | A new head (unless `until_head_changes: false`), `until`, a re-request, a mention, or unhide. |
| `held` | `held` | `until`, a re-request, a mention, unhide, or (dependabot) a different target version. **Not** a new head. |
| `shown_by_hand` | `needs_you` (`shown_by_hand`) | Unhide on a row waiting on its author: the automatic `awaiting_author` is lifted until the head changes. |

They are set by the operator (the Mac app's `PerriQueueAct`, recorded as
`set_by: operator` with this Mac's name; phone and iPad come later), or by
Perri's session over MCP (`perri.defer_pr`, `ignore_pr`, `hold_pr`, `unhide_pr`; recorded as `set_by: perri`
with the focus tag; see `docs/mcp/tools.md`). The dependabot rule's holds carry
`set_by: rule`. Nothing here writes to GitHub.

### Precedence

`ci_not_ready` > `held` > `deferred` > `ignored` > `awaiting_author` = `approved_replies`. A held
PR with red checks shows as checks failing, its hold kept under it. A manual
ignore on a PR the dependabot rule holds shows as held by rule, the ignore
kept. A manual state on an approved PR (absent from the queue) or a draft
stays, and applies again when the PR is back.

Each row with a manual state, or held by rule, carries `hidden`: `state`,
`reason`, `deferred_to`, `set_by` (`kind`, `label`), `set_at`, `until` and
`resurface_on` (`new_head`, `until`, `rerequested`, `target_version`). A rule
hold has `set_by.kind: rule` and `resurface_on: [target_version]`.

### Re-surface rules

Applied before every render, from what the ledger already holds (no extra
read):

| Event | Clears | Audit |
|---|---|---|
| A review requested of the operator (or a team of his) after the state was set, or up to 2 minutes before it (a margin for the daemon's clock running a little ahead of GitHub's) | every manual state | `resurfaced`, cause `rerequested` |
| The operator mentioned by name after the state was set, with the same 2-minute margin (a mention before it does not count) | `deferred`, `ignored`, `held` | `resurfaced`, cause `mentioned_you` |
| A `set_at` or `until` more than 30 days past now (only a clock that ran ahead when the state was set can make one) | every state but `shown_by_hand` | `expired`, cause `clock_ahead` |
| `until` passes | the state (the queue wakes at the soonest `until` to re-render) | `expired`, cause `until` |
| New head | `ignored` (unless `until_head_changes: false`), `deferred` (unless `resurface_on_new_head: false`), `shown_by_hand`. For a defer or ignore, a stored head that was never known (an empty one) counts as old once the PR's head is known. For `shown_by_hand` it does not: the head is stored into the state, silently (no audit), once it can be read, and only a head that differs from a known one clears it. | `resurfaced`, cause `new_head` |
| New head | **not** `held` | |
| A dependabot PR's target version differs from the one held at | `held`, after which the dependabot rule judges it again (a major is held again by rule, audited `set` by `rule`) | `resurfaced`, cause `target_version` |
| The PR closed or merged | the state | `retired`, cause `closed` or `merged` |

A mention is the operator's decision (2026-12-17): someone addressed him by
name, so a defer, an ignore and a hold end. The row then shows where the
automatic rules put it: on a PR he reviewed, the mention since his review reads
`mentioned_you`; on one he never reviewed it reads as the rules say, and the
history line carries the cause `mentioned_you`.

Three events do **not** clear a manual state, on purpose (they are noisy): the
author replying, a dismissal of the operator's review, and "ready for review"
again. They stay in the exhaustive test's hidden-on-purpose list.

A PR with a state that is not open in the ledger is probed once (the existing
one-PR GraphQL read, at most 10 a poll) to learn whether it closed or merged.
Still open (no longer listed for the operator), it keeps its state and is not
probed again until it is back. Reopened, a PR is judged fresh: its state was
retired.

### Doubt shows the row

A fact a manual state depends on that cannot be read never keeps the row out
of sight. While one is missing the state is **kept** (nothing is cleared or
audited) but does not place the row: it shows where the automatic rules alone
put it (usually `needs_you`), still carrying `hidden`, until the fact is known
again. A defer, ignore or hold is in doubt:

- while the PR's head cannot be read, for a defer or ignore that comes back on
  a new head;
- while the timeline read is missing (failed, put off by the read budget, or
  older than the PR's `updated_at`) and the `review-requested:@me` search lists
  the PR: the listing may be a re-request the timeline would have shown;
- while the timeline read is missing and the PR changed after the state was
  set (its `updated_at` is later than `set_at`, with the 2-minute margin) or
  when it changed is unknown, listed or not: GitHub moves `updated_at` on a
  mention or a request, and a mention has no second source;
- while a held dependabot PR's target version cannot be read;
- while a mention of the operator, or a review request of him, is in the
  timeline with a time that cannot be read (or none): it may be after the
  state.

Hidden on purpose, by design (the exhaustive test in
`tests/perri_curation_manual.rs` names the same list):

- no event at all;
- a hold whose head changed or cannot be read (a hold survives rebases);
- a defer or ignore set not to come back on a new head, whatever its head;
- a review request older than the state (beyond the 2-minute margin);
- a failed or stale timeline read on a PR nothing has touched since the state
  was set (its `updated_at` is not later than `set_at`, with the 2-minute
  margin) and that the review-requested search does not list: nothing
  happened that the read could have missed;
- a `set_at` ahead of the clock by no more than 30 days;
- an `until` still ahead, within 30 days;
- a target version, which means nothing to a defer or an ignore;
- a mention of the operator before the state was set (beyond the 2-minute
  margin);
- the author replying, a dismissal and "ready for review" again, which never
  clear a manual state.

A holds file that cannot be read starts empty: every row is shown. A frame
rendered between fetches (an op, an expiry) is published even while the last
fetch failed, still marked `stale` with its `error`, so an unhide or a passed
`until` reaches every screen during a GitHub outage.

### Unhide

"Show in Needs you" clears a manual state (defer, ignore or hold). On a row
the rules put in `awaiting_author`, it also keeps it in `needs_you` for this
head. On a row whose checks are failing or running it still clears a manual
state, and the checks rule then places the row (`group: ci_not_ready`; green
checks later bring it to `needs_you`, not back to `held`); with no manual
state to clear there it has no effect (`no_effect_on_checks`). A rule hold
re-applies: the answer's `group` says `held`.

### Bounds

- `reason`: required for defer, ignore and hold; 1 to 140 Unicode scalars
  after trimming; one line. Every control character (line breaks and tabs
  included), every format character (bidi overrides, zero-width) and the line
  and paragraph separators are refused, by the rule the approvals use for
  `hidden_characters`. A short note about the PR (no patient or customer
  details).
- `deferred_to`: optional; 1 to 39 characters of `[A-Za-z0-9-]`, a leading `@`
  dropped; shown as typed.
- `until`: an RFC 3339 instant, or `YYYY-MM-DD` (00:00 that day in the
  daemon's zone, or the first minute that exists where the clocks skip
  midnight for daylight saving); strictly in the future, at most 30 days
  ahead.
- An argument the verb does not take is refused.

Every refusal is `invalid_args`. The other answers are `not_found` (no such
open PR in the queue), `no_effect_on_checks`, `head_unknown` (defer, ignore
or hold while the PR's head cannot be read: a state set then could never come
back on a new head, so it is refused; try again after the next poll; unhide is
never refused for it), `not_saved` (the state file could not be written: a
defer, ignore or hold is not applied; an unhide holds in memory, the row
shown, until the daemon restarts), `perri_off` (the queue does not
run here) and, from the server, `not_permitted` (not the verified Mac app) and
`requires_secure_connection` (a network peer). `primary_unreachable` and
`not_on_this_mac` are reserved for sharing across Macs. The same op twice
changes nothing and does not move the revision.

### Store

`perri-queue-holds.json` under the daemon's state directory (mode `0600`,
written atomically): the entries, at most 500 (the oldest is retired first,
audited `retired`, cause `capacity`). A file that cannot be read or parsed
starts empty (it is kept as a backup), so every row is shown.

`perri-queue-import.json` beside it (mode `0600`, written atomically) is the
import marker, kept apart so a torn holds file cannot lose it. A holds file
from an earlier build that still carries the marker inside it has the marker
moved to its own file at start, before anything saves the holds file (until
that move lands, the marker is also kept in the holds file).

### Audit

`perri-queue-audit.jsonl` beside it (mode `0600`), appended. Every line has the
same keys, `null` when they do not apply: `ts`, `repo`, `number`, `event`
(`set`, `changed`, `unhidden`, `resurfaced`, `expired`, `retired`, `imported`,
`imported_skipped`), `state`, `reason_code`, `reason`, `deferred_to`,
`set_by`, `head_sha`, `resurface_on`, `cause` and `count`. Entries older than
90 days are pruned at start and daily. `PerriQueueHistory` returns a PR's
entries, newest first, at most 50.

Logs carry closed words and counts only: never a reason, a title or a login.

### The one-time import

Once the first queue fetch lands, and only while there is no import marker
and the holds file was readable at start (re-importing over a store that
could not be read could hide a PR the operator has since unhidden), the
daemon reads Perri's ignore file (`ignore.jsonl` in Perri's state
directory): read-only, a symlink refused, at most 256 KiB and 50 lines. Each
line (`repo`, `number`, `head` or `head_sha`, `reason`, `note`; other keys are
ignored) becomes `ignored`, back on a new head, `set_by: import`, with the
reason `reason · note` (control characters dropped, cut to 140), **only** when
its PR is open and its head is still the line's. Otherwise it is in the audit
alone (`imported_skipped`, cause `closed`, `out_of_date` or `unreadable`; a
PR that already has a state is skipped with cause `existing`).
Lines that do not parse, and lines past the 50th, are counted in one entry
each. The file is never written, renamed or deleted, and never read once the
marker is set; a missing file sets no marker. The marker is saved before
any line is imported: when it cannot be saved, nothing is imported (logged
`marker_not_saved`), so a later start can never import the same lines again
over states the operator has cleared. For 24 hours `curation` carries
`import_notice: {imported, at}`.

### Display in the apps

The Mac app, iPhone and iPad show the group as a collapsed **Approved, replies** block after "Waiting on author".
It is quiet: it adds nothing to any badge count. The header line gains "N approved with replies" only when the
count is above 0. Its rows offer Defer, Ignore, Hold and History; they never offer "Show in Needs you" and never
Approve (the PR is already approved at this head).

**Older builds.** An app that does not know `approved_replies` reads these rows as "In another group" and lists them
in Needs you. They count in that app's phone badge until it is updated.

### Wire

- `ClientMsg::PerriQueueAct {request_id, op: defer|ignore|hold|unhide, repo,
  number, reason?, deferred_to?, until?, resurface_on_new_head?,
  until_head_changes?}` → `ServerMsg::PerriQueueActResult {request_id,
  outcome, revision?, group?}`.
- `ClientMsg::PerriQueueHistory {request_id, repo, number}` →
  `ServerMsg::PerriQueueHistoryResp {request_id, entries, outcome}`.

Both are accepted only from the verified Mac app (`perri_queue_verb_allowed`):
a local process that is not the app gets `not_permitted`, and every network
peer, paired device, satellite and routed read is refused before dispatch.

### From a phone

An accepted Act iPhone or iPad can defer, ignore, hold or unhide a PR with the signed `device_act_perri_queue` verb
(`act_perri_queue_v1`). The primary runs it, through the same store and the same `perri_curation::validate` bounds
as the Mac verb, and records it as set by the operator under the device's name. Face ID is asked for each change; a
change for any host but the primary is refused `host_unreachable`. See
[device-approvals.md](device-approvals.md), "`perri_queue`".

The Approved, replies group appears in the same Perri queue view on iPhone and iPad, after "Waiting on author",
and is collapsed by default.

## Revision

`perri-queue-revision.json` under the daemon's state directory (mode `0600`)
holds the revision and the fingerprint (a SHA-256 over the sorted `(repo,
number, group, reason, also_reviewed, ci_state, head_sha)`, the counts, and
every manual state's `(repo, number, state, set_by, set_at, until, reason
hash)`) it was computed from. An op that changes nothing moves nothing. The revision goes up by one when the fingerprint changes and
never goes back across restarts.

## Several Macs

A hidden state is the operator's, not one Mac's: a PR held on one Mac is held
in every Mac's section, and the phone's badge counts each PR once. Every Mac
that runs Perri lists the same PRs (one org), so the states are shared. The
queue handle has three modes, chosen at daemon start from the uplink
configuration (`StoreMode`, on the wire as `curation.store`: `home`,
`replica`, `off`; `home` is left off the wire):

- **Single writer (`home`).** The primary, or a daemon with no uplink, keeps
  the store, the audit and the import marker, and is the only place a state
  is written. After every change it sends `perri_hidden_sync` (the whole set,
  at most 500 entries, with `store_revision`) to each **personal** satellite's
  uplink, at most once per 500 ms, and once on admission.
- **Replica (`replica`, a personal satellite).** The set is the last one
  received (in memory, never written to disk). A write (`apply`) or a history
  read goes up the uplink as `perri_hidden_write` / `perri_hidden_history`
  with a `request_id` and waits at most 5 s for `perri_hidden_write_result` /
  `perri_hidden_history_resp`. The primary checks every argument again and
  records the actor with `via` set to the satellite's name from its own
  record; its audit is the log. Two writes that race (the primary's pane and a
  satellite's Perri) are applied in the order they reach the primary: the
  later wins on every Mac, and both are in the history. The queue revision
  includes `store_revision`, so every Mac's revision moves when a state
  changes. The one-time import of Perri's ignore file goes through the same
  path: the marker is set only after the primary has given a definitive answer
  for every line it was asked about (accepted, already set, invalid input, a
  closed PR). When it gave none (`primary_unreachable`, `perri_off`,
  `not_saved`, `not_found` because it may not have fetched that PR yet, or a
  code this build does not know) nothing is marked, the file is untouched and
  the next start tries again.
- **Work Macs excluded (`off`, a work satellite).** No manual states: `apply`
  and `history` answer `not_on_this_mac`, the set is empty, the import does
  not run, and rows carry the automatic groups only. A work satellite is never
  sent `perri_hidden_sync`, and a `perri_hidden_write` it sends is refused
  `not_on_this_mac`. The Mac reads `curation.store` to hide the write actions.
- **Unreachable.** A replica with no uplink, or no answer within 5 s, answers
  `primary_unreachable`. Nothing is applied locally, queued or retried for the
  operator. A write that was refused did not happen; a write that times out
  after 5 s has an **unknown result** (the primary may have applied it and the
  answer been lost), and the next `perri_hidden_sync` shows the truth.
  A replica never keeps hiding rows on states that may be out of date. When
  the uplink drops, the last set stays for a **30 s grace period** (so a quick
  redial never flickers a row; `UplinkTimings.mirror_grace`). If the uplink is
  not back by then, the replica drops its copy: no manual state applies, every
  row shows by its automatic group, and the queue is re-rendered. Until the
  primary sends the whole set again (it does on every admission) the curation
  says so with `curation.mirror`: `live` (the default, left off the wire) or
  `stale`; a word a client does not know is read as stale. A replica that has
  not yet received the set at start is also `stale`. The queue `revision`
  moves with the word. The Mac shows nothing for it yet (Q4 words it).
- **Who may write.** Any **personal** satellite may write manual states
  through the primary, whatever its `SatelliteAdmin` level; that level governs
  device actions, not the operator's own queue. A work satellite may not.
- **The result's `revision`.** A write made on a replica answers `changed:
  true` and **no revision** (`Applied.revision` is `None`): the primary's
  queue revision is its own and is not comparable with the replica's
  `curation.revision`, which moves when the primary's set arrives. Compare
  `curation.revision` only against another `curation.revision` from the same
  Mac (Q4: do not wait for the write's revision on a replica).
- **Before the primary has published.** A satellite that connects before the
  primary's queue loop has published once is sent nothing (not an empty set);
  its first `perri_hidden_sync` is the primary's first real set.

`perri_hidden_sync` and the two answers are accepted only from a satellite's
own uplink; a local, TCP, paired or routed peer's copy is ignored, and the
write and history verbs are refused for every network peer.

## Egress

A work satellite's uplink keeps `curation.store` and `curation.mirror` (closed words), `group`, `reason`, `also_reviewed`,
`my_last_verdict` and the dependabot `update_type`, `ecosystem`,
`batch_ready`, `has_foreign_commits`, and of a row's `hidden` only `state` and
`set_by.kind`. Titles, authors, versions, package names, the reviewed head, a
manual state's reason, person, label and times, and the import notice are
stripped; lists are capped and counts bounded.

## Push timing

Review pushes are keyed by the PR and read only the `requested` bucket. A
review request on a human's PR with failing checks is a visible `needs_you`
row in the `requested` bucket (the request beats red checks), so it pushes when
it first appears and counts in the badge. A dependabot PR with failing checks
is a hidden `ci_not_ready` row in the `dependabot` bucket and never pushes.
