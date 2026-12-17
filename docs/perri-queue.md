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
| `held` | A dependabot PR held on purpose, by rule (a changed target version shows as the reason `new_target_version`). | `queue_hidden` |
| `ci_not_ready` | Failing checks (any PR, unless a review is requested of the operator on a human's PR), or unfinished checks on a dependabot PR. Checks that could not be read are not red: on a bump that would be ready, that is `needs_you` (`facts_missing`); a held bump stays `held`. | `queue_hidden` |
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
   `author_replied`.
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

Review pushes are keyed by the PR and read only the `requested` bucket. A
review request on a human's PR with failing checks is a visible `needs_you`
row in the `requested` bucket (the request beats red checks), so it pushes when
it first appears and counts in the badge. A dependabot PR with failing checks
is a hidden `ci_not_ready` row in the `dependabot` bucket and never pushes.
