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
| `ci_not_ready` | Failing checks (any PR), or unfinished checks on a dependabot PR. | `queue_hidden` |
| `deferred`, `ignored` | Produced only by the manual states. | `queue_hidden` |

A PR the operator approved at its current head is in **neither** list and in
no count. A closed, merged or draft PR, and the operator's own PRs, are absent
too.

`curation` carries the number of rows per group and a `revision` that moves
only when the curated result does. Every row carries `group`, `reason` and
`also_reviewed`; `bucket` is still filled, as before, for older clients.

## Rules, in order

The order is the behaviour; `curate` in `rules.rs` is pure (no I/O, no clock).

1. Closed, merged, draft, or the operator's own: absent.
2. A **re-surface event** since the operator's last review forces `needs_you`:
   a new head, the author replied, the operator was mentioned, the review was
   dismissed, the PR went from draft to ready, or a review was requested of
   the operator (or of a team the rule path's membership cache puts them in).
   The reason, in priority order: `review_requested_again`, `review_dismissed`,
   `mentioned_you`, `ready_again`, `new_commits`, `author_replied`.
3. The newest review is an approval at the current head and nothing
   re-surfaced: absent.
4. Failing checks, or unfinished checks on a dependabot PR: `ci_not_ready`
   (`checks_failing` / `checks_running`). This also overrides step 2.
5. Dependabot (`dependabot` / `dependabot[bot]` only): **held by rule** when
   the update is major (`0.x` minors count), its type cannot be read (a group
   update, a pinned SHA), the ecosystem is GitHub Actions, or a commit by
   someone other than dependabot is on the branch (`held_rule_major`,
   `held_rule_unknown_update`, `held_rule_actions`, `held_rule_our_commits`);
   otherwise `bumps_ready`. Other bots follow the human rules.
6. The newest review is a comment or a change request at the current head:
   `awaiting_author` (`waiting_commented` / `waiting_changes_requested`).
   `also_reviewed` says whether another human reviewed, or asked for changes,
   after the operator.
7. GitHub lists the PR for the operator: `needs_you` (`review_requested`,
   `new_pr`).

Precedence between the hiding groups: `ci_not_ready`, then `held`, then
`awaiting_author`.

## Unknown is shown

- A candidate whose facts have not been read (budget, a failed read, never
  read) is `needs_you` when GitHub lists it.
- Facts older than the PR's `updated_at` are kept, but cannot hide a PR the
  author may since have answered: they fall back to the coarse "`updated_at`
  moved after my review" rule.
- A dependabot PR is offered for approval only on known-clean facts: an update
  type that cannot be read, a branch with more than 100 commits, or one whose
  commits are not all dependabot's (authored by the dependabot account **and**
  signed by GitHub) is held. Author names and emails are never trusted.
- Every enum decodes an unknown word to `unknown`, which a client shows.

## What is read, and what it costs

- One GraphQL read per candidate (`PR_ACTIVITY_QUERY`): reviews, a few
  timeline event kinds, review requests, and, for a bot author only, the
  branch's commit authors. **No comment or review body is ever requested**; the
  timeline carries actors, kinds and times.
- Facts are cached on `(repo, number, updated_at)`. At most **40 reads per
  poll**, never-read first, then longest-unchanged; the rest keep their previous
  facts. A draft or the operator's own PR costs no read.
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
