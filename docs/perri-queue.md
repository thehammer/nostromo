# The Perri queue: groups and rules

The daemon sorts every PR GitHub lists for the operator into **groups**, by
rule, in one place (`src/data/perri_curation/`). Every surface reads that
result; none of them re-derives it. This page covers the automatic part;
manual states (defer, ignore, hold) are a later slice.

## Groups

| Group | Meaning | Where it is published |
|---|---|---|
| `needs_you` | The operator should look at it. | `queue` |
| `bumps_ready` | A dependabot PR with green checks that no rule holds: safe to approve in a sweep. | `queue` |
| `awaiting_author` | The operator reviewed it at its current head and said something; it is the author's turn. | `queue_hidden` |
| `held` | A dependabot PR held on purpose, by rule. | `queue_hidden` |
| `ci_not_ready` | Failing checks (any PR, unless a review is requested of the operator on a human's PR), or unfinished checks on a dependabot PR. | `queue_hidden` |
| `deferred`, `ignored` | Produced only by the manual states. | `queue_hidden` |

A PR the operator approved at its current head (known, see rule 2) is in
**neither** list and in no count. A closed, merged or draft PR, and the operator's own PRs, are absent
too.

`curation` carries the number of rows per group and a `revision` that moves
only when the curated result does. Every row carries `group`, `reason` and
`also_reviewed`; `bucket` is still filled, as before, for older clients.

## Rules, in order

The order is the behaviour; `curate` in `rules.rs` is pure (no I/O, no clock).

1. Closed, merged, draft, or the operator's own: absent.
2. The newest review is an approval and the PR is **known** to be at the head
   that was approved, with nothing re-surfaced: absent. "Known" means the facts
   were read at the PR's current `updated_at`, or the PR's own head is known
   and equals the reviewed one. An approval seen only through the reviews API,
   or facts older than `updated_at` with an unknown head, hide nothing: the PR
   is judged as if unreviewed-at-head and shown when GitHub lists it.
3. A review request of the operator on a **human's** PR is `needs_you`
   (`review_requested` / `review_requested_again`), also over failing checks.
   A dependabot PR keeps step 4 first.
4. Failing checks (any check run, the rolled-up state), or unfinished checks on
   a dependabot PR: `ci_not_ready` (`checks_failing` / `checks_running`).
5. Dependabot (`dependabot` / `dependabot[bot]` only; other bots follow the
   human rules). A **hold** applies only when the rule matched on known facts:
   major (`0.x` minors count), GitHub Actions, a group update, or a commit by
   someone other than dependabot on the branch (`held_rule_major`,
   `held_rule_actions`, `held_rule_unknown_update`, `held_rule_our_commits`).
   A hold survives rebases, pushes and the bot's own comments, also on a PR the
   operator reviewed; only a re-request of the operator (or of a team the rule
   path's membership cache puts them in) or a mention lifts it. A new target
   version is judged again by the rule itself. Known-clean patch and minor bumps
   are `bumps_ready`. Facts that could not be read (an empty or unrecognised
   branch name, a title or versions that do not parse, commit authors that
   cannot be identified, more than 100 commits) are **never held and never
   ready**: the row is `needs_you` with the reason `facts_missing`.
6. A **re-surface event** since the operator's last review forces `needs_you`:
   a new head, the author replied, the operator was mentioned, the review was
   dismissed, the PR went from draft to ready, or a review was requested of
   the operator. The reason, in priority order: `review_requested_again`,
   `review_dismissed`, `mentioned_you`, `ready_again`, `new_commits`,
   `author_replied`.
7. The newest review is a comment or a change request at the current head:
   `awaiting_author` (`waiting_commented` / `waiting_changes_requested`).
   `also_reviewed` says whether another human reviewed, or asked for changes,
   after the operator.
8. GitHub lists the PR for the operator: `needs_you` (`review_requested`,
   `new_pr`, `new_commits`). A change request with no facts read is
   `needs_you` as well (`author_replied`, or `facts_missing`): nothing says
   it is the author's turn.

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
  the coarse "`updated_at` moved after my review" rule, and an approval hides
  only when the PR's own head is known to be the approved one.
- A dependabot PR is offered for approval only on known-clean facts. Commit
  authors are identified by the resolved login, else the commit's dependabot
  no-reply email, else its name, and only a commit GitHub itself signed counts
  as the bot's; a person's login or email makes it foreign (held), a commit
  with nothing to identify its author makes the answer unknown (shown). The
  shape GitHub returns for a bot author (`user` is probably null) has not been
  pinned against a recorded response; the rule works with either.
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

## Revision

`perri-queue-revision.json` under the daemon's state directory (mode `0600`)
holds the revision and the fingerprint (a SHA-256 over the sorted `(repo,
number, group, reason, also_reviewed, ci_state, head_sha)` plus the counts) it
was computed from. The revision goes up by one when the fingerprint changes and
never goes back across restarts.

## Egress

A work satellite's uplink keeps `group`, `reason`, `also_reviewed`,
`my_last_verdict` and the dependabot `update_type`, `ecosystem`,
`batch_ready`, `has_foreign_commits`. Titles, authors, versions, package names
and the reviewed head are stripped; lists are capped and counts bounded.

## Push timing

A hidden row still counts for review pushes, which are keyed by the PR. A
review request on a PR with failing checks used to be dropped, so it pushed
nothing until the checks were green; it is now a hidden `ci_not_ready` row in
the `requested` bucket, so it pushes when it first appears and counts in the
badge while still red.
