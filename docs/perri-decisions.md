# Perri's review decisions

Perri reviews a PR in her queue, drafts the review and **proposes a decision**; the decision waits on this Mac
until someone answers it; the daemon then posts exactly the review that answer implies, once. This is the daemon
half (job 1 of the Perri-from-devices plan; PRD `docs/prds/device-chat-and-perri-review.md`, Feature B). Nothing
proposes decisions in production until the headless run (`perri-run`, job 2) exists. No device can see or answer a
decision yet (job 4). The Mac shows them from job 3.

Code: `src/data/perri_decisions/` (record, mapping, store, engine, digest), `src/mcp/tools/perri_decisions.rs`
(the two MCP tools), `src/ipc/server.rs` (`perri_decisions_reply`, the operator-app verbs).

## The record

`<state_root>/perri-decisions.json` (beside `perri-verdicts.json`), mode 0600, written atomically, read leniently: a
record that does not validate is dropped (one warning with the counts, never a record's text), a file that does not
parse starts empty and its bytes are kept as a backup. A dropped record that was `posting` may have a POST behind
it, so it is **quarantined**: kept as read in the file's `quarantined` list, never reconciled, posted or shown,
counted in a warning at start ("check it on GitHub"), and a new proposal for a PR and head it names is refused as
a `duplicate`.

At most 200 records; ended ones are pruned 7 days after they ended, and only ended ones make room at the cap. An
`open`, `posting` or `left` decision is never pruned: at 200 with nothing ended, `perri.propose_decision` answers
`store_full`.

```text
PerriDecision {
  id, nonce,                 // 22 chars base64url each; the nonce is new on every (re)offer
  offered_at_ms,             // when it became answerable (or was re-offered); steady wall clock
  created_at, run_id?,
  kind: single | batch,
  prs: [DecisionPr { repo, number, head_sha, title, author, changed_lines?, ci, protected }],
  recommendation: approve | request_changes | comment | discuss | skip,
  confidence: high | medium | low,
  checks_incomplete, denied_commands, draft_secret, auto_skip?,
  counts { blocking, minor, nit }, reasoning (<= 280, redacted), reasoning_redacted,
  draft? { event: approve | request_changes, body (<= 16 KiB), comments (<= 30) },
  batch_label?: dependency_bumps | trivial_changes | clean_prs,
  state: open | posting | posted | not_posted | left | stale | answered_on_github,
  stale_reason?: head_moved | left_queue,
  answered? { by { kind: mac | device | github | auto, name }, answer, at, grant_id? },
  outcome? { reason?, review_ids, posted_digests, per_pr },
  ended_at?,
}
```

Every PR fact on a card (title, author, size, CI, `protected`) comes from the daemon's own queue snapshot (the
actionable rows on this Mac: Needs you and ready to approve), never from Perri. The draft is stored raw because it
is what will be posted; `draft_secret` says the chat redactor would have changed the body, a comment body or a
path (its output is not stored).

Two additions to the list in the plan, noted in the PR: `ended_at` (the 24-hour list window and the prune count
from it), and `turned_off` / `ci_not_green` as `not_posted` reasons, used only when auto mode had already posted part
of a batch (with nothing posted, the decision goes back to `open` instead). Later: `identity_changed` as a
`not_posted` reason and a batch member's result (the token's login changed under a running daemon), and the file's
`quarantined` list.

## The mapping (decision P2)

| Recommendation | Draft required | Answers offered | Approve posts | Request changes posts |
|---|---|---|---|---|
| `approve` | `event = approve`, body and comments optional | approve, leave | the draft as-is | not offered |
| `comment` | `event = approve` with a non-empty body or ≥ 1 comment | approve, leave | the draft as-is | not offered |
| `request_changes` | `event = request_changes`, non-empty body | request_changes, approve, leave | a **bare approval** (empty body, no comments) | the draft as-is |
| `discuss` | none (refused if given) | leave only (answer at the Mac) | n/a | n/a |
| `skip` | none (refused if given) | none | n/a | n/a |
| batch (`approve` only) | none: every member gets a bare approval | approve, leave | a bare approval per member | not offered |

`answers_offered` and `review_for` implement the table; every surface uses them, and nothing else composes a
review. Leave posts nothing and moves `open` to `left`. A `left` decision stays answerable at the Mac only; `skip`
is recorded as `left` with no answers. Nothing answers any other state.

**Auto mode** (job 7a finishes it): `auto_answer` gives Perri's recommended answer only for an `open` decision with
`confidence = high`, no incomplete checks, no denied commands and no secret-looking draft. It never touches a
`left` decision. The engine's auto trigger also needs live passing checks for an approval, and asks the kill switch
(`AutoGate::still_armed`) immediately before each POST. The only gate in this job is `NeverArmed`: nothing auto-posts.

## Posting

An answer that wins (`DecisionStore::answer` or `answer_auto`, the one first-answer-wins point) writes `posting` to
the file **before** any request. The engine (`Engine::start_posting`, one entry for both triggers) then, for each PR
in order:

0. (once per attempt) reads `GET /user`: the login must be the one the engine first saw since the daemon started.
   A different login refuses the attempt with `identity_changed` (a person's answer is re-offered; an auto answer
   goes back to `open` with `auto_skip = identity_changed`). A reconcile treats it as unreadable.
1. reads `GET /repos/{repo}/pulls/{n}`: open (else `pr_closed`), the decision's head (else `head_moved`), not the
   token's own login (else `own_pr`);
2. reads the PR's reviews (at most 3 pages; a longer list refuses): any own review on that head submitted since the
   decision was created (a COMMENTED thread reply included) ends it `answered_on_github`. This covers a review posted
   at the Mac by hand and the second half of an interrupted attempt. The answer recorded is the latest own approval
   or change request's, else `unknown` (in a batch, the members' common answer, else `unknown`). "Since" allows 60
   seconds before `created_at` wherever a review is looked for: this Mac's clock and GitHub's may disagree;
3. reads the pull again: the head must still be the decision's (else `head_moved`, nothing posted);
4. posts `POST /repos/{repo}/pulls/{n}/reviews` with exactly `{ commit_id, event, body, comments }` from
   `review_for` (a bare approval sends `"body": ""` and no `comments`), following no redirect. Only the status
   decides: a 422 is `anchor_gone` when the draft has comments (a stale inline anchor is not posted; comments are
   never moved into the body) and `github_refused` otherwise; 401, a 403 that is not a limit, 404 and a redirect are
   `github_refused`; 429 or a 403 limit is `rate_limited` (its `Retry-After` is obeyed); a connection that never
   opened is `github_unreachable`. A transport error after connecting, a timeout or a 5xx may come after GitHub
   created the review, so the engine reads the reviews once: an own review on the head in the posted event's state
   is `posted`; none (and readable) is `github_unreachable`; unreadable keeps the decision `posting` with reason
   `github_unreachable` and the reviews already posted, and it is reconciled (below), never re-offered blindly;
5. after an APPROVE, appends the queue's approval signal (`approvals.jsonl`, `queue.dirty`).

`github_unreachable`, `rate_limited` and `identity_changed` with nothing posted **re-offer** the decision: back to
`open` with a new nonce and a later `offered_at_ms`, so a signature for the earlier offer cannot be replayed. Every
other reason is terminal. In a batch, members already posted stay posted and a failed member is not retried.

An auto approval also needs every check on the head passing, read live before step 2: every check run `completed`
with `success` (all pages, at most 500 runs; more refuses), every commit status `success`, and at least one of
either. Cancelled, skipped, neutral, stale, pending and unrecognised states are not green (`ci_not_green`).

The engine never calls a merge endpoint, GraphQL or any write other than the review POST.

## Never two reviews

- `posting` is on disk before the POST; a second task for the same decision is refused.
- **Reconcile**: at daemon start (before the server takes connections, one read pass bounded as a whole) and when a
  posting task ended without recording, the engine reads step 2 for each PR, counting only an own review in the
  state the posted event gives (APPROVED for an approval, CHANGES_REQUESTED for a change request; a COMMENTED reply
  proves nothing), and records digests only for those. Found on every PR: `posted`. Not found while GitHub is
  readable: `not_posted(outcome_unknown)`, terminal ("check it on GitHub"); it is **never** re-posted. The one
  exception is a decision held after a failed POST with nothing found posted: it is re-offered
  (`github_unreachable`), as the read right after the POST would have done. Unreadable: stays `posting` and is read
  again every 5 minutes, at most 12 times, then `outcome_unknown` (keeping any review ids it already knew).
- The operator's own review on the head closes the decision.

## The local wire

Operator app only (`LocalOnly`), with the feature flag `perri_decisions_v1` advertised to local peers when the
daemon holds the store:

- `perri_decisions_get { request_id }` → `perri_decisions { request_id, decisions }`: open, posting, left and the
  last 24 hours of ended decisions, each with its full draft and `answers`, without `nonce`. The connection then
  follows the list (every change is sent unrequested). Any other local peer is sent an empty list.
- `perri_decision_answer { request_id, decision_id, answer, operator_nonce }` → `perri_decision_answer_result
  { request_id, decision_id, result }`, `result.code` one of `accepted`, `answered_elsewhere { by, answer }`,
  `not_offered`, `stale`, `not_open`, `not_operator_app`, `save_failed`. The connection's operator nonce is required,
  as for `device_approvals_set`. The posting outcome arrives as the decision's new state in `perri_decisions`.

## Staleness

Each queue snapshot that fetched is shown to the store: an `open` or `left` decision whose PR's head moved goes
`stale(head_moved)`; one whose PR left the actionable rows (merged, closed, approved elsewhere, deferred, ignored or
held) goes `stale(left_queue)`; a batch goes stale when any member does. A failed snapshot marks nothing.

## MCP tools

`perri.propose_decision` (only the session `perri-run`) and `perri.list_decisions` (`perri-run` and the Perri focus;
no draft text, no reasoning). See `docs/mcp/tools.md`. Both are withheld from a session a network peer is steering.

## What is logged, and what never leaves the Mac

Log lines carry decision ids, `repo#number`, an 8-digit head, the event, a review id and closed codes; never a
title, author, reasoning, draft text, path or anything GitHub said. One line per posted review (with `auto` when the
trigger was auto), one per refusal.

None of it leaves this Mac: the frames are `LocalOnly`, `redact_for_uplink_metadata` drops them, no network peer may
send the verbs, and the push engine maps none of them. Job 4 adds a separate, capped device projection.

## Threat notes

- The daemon posts under the operator's GitHub identity with the token the queue already reads. Two paths reach the
  engine: the operator app (a person's click; the daemon checks the operator nonce) and, from job 4, a device's
  signature verified on this Mac. The MCP tools can propose and read, never answer.
- `perri-run` is a model reading third-party PR text. It can propose a misleading reasoning or draft; it cannot post.
  The title, author, size and CI on a card come from the daemon's queue, not from her.
- The race left open: an interactive Perri post at the Mac (the `~/.claude` `submit-review` skill, outside this repo)
  and a daemon post in the same few seconds. Step 2 closes it in every other order.
