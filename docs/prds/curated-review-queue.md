---
node_id: curated-review-queue
title: "A curated review queue with one definition of \"actionable\" for the pane and Perri's tools"
grain: goal
status: done
parent_id: null
plan_docs: [".claude/plans/curated-review-queue-index.md", ".claude/plans/curated-review-queue-q1-fixup.md", ".claude/plans/curated-review-queue-q2a-fixup.md", ".claude/plans/curated-review-queue-q2a-fixup2.md", ".claude/plans/curated-review-queue-q2a-fixup3.md", ".claude/plans/curated-review-queue-q2a-fixup4.md", ".claude/plans/curated-review-queue-q2m-fixup.md", ".claude/plans/curated-review-queue-q2m-fixup2.md", ".claude/plans/curated-review-queue-q2m-mention-resurface.md"]
created: 2026-12-15
updated: 2026-12-15
---
# PRD: A curated review queue with one definition of "actionable" for the pane and Perri's tools

**Author:** Ada
**Status:** Draft for the operator. Answer "Decisions for the operator" before Archie picks it up.
**Source:** feature request `.claude/features/backlog/2026-12-15-curated-review-queue-one-actionable-list.md` (proposed by the Perri session; the operator confirmed he wants it on 2026-12-15).
**Reference:** `docs/authored-prs.md` (Perri's verdict store and the Merge verb), `docs/mcp/` (the `perri.*` tools), the Perri queue as it ships today (buckets `requested`, `needs_review`, `changes_req`, `dependabot`).

## Problem

On the evening of 2026-12-15 the Perri queue listed **13 PRs and 2 of them needed the operator**. The other 11 were noise he had already dealt with:

- 5 human PRs where Perri had already commented or requested changes and the author had not responded since (same head commit as her review). They stay under "Review requested" or "Needs review" because GitHub still counts them as needing an approval.
- 5 dependabot PRs he is holding on purpose (major bumps, GitHub Actions bumps, and one PR that carries a commit of ours, which must never be approved from our own account).
- 1 dependabot PR whose checks fail on a real incompatibility.

There is no way to say "ignore this", "someone else has this" or "hold this" anywhere the pane can see. Holds live in a file Perri edits by hand (one line per PR: repo, number, head commit, a reason and a note, dropped once the head moves) plus a memory note, so the pane, the phone and Perri's own `perri.list_pr_queue` disagree about what is in the queue. A PR whose checks fail in GitHub Actions does the opposite: it disappears without any trace, so a held-and-broken bump and a fixed one look the same.

One field adds more noise: `new_activity` turns on when the only new activity is Perri's own review, or another reviewer's. It is meant to say "the author responded", and today it says "the PR changed".

When a list mixes 2 real items with 11 dealt-with ones, the operator stops trusting it, and Perri reports numbers that don't match what he sees ("I reviewed 4" while the pane shows 13).

## Audience

- **The operator, at his Mac, reviewing in batches.** A few times a day, usually in the evening, he opens the Perri pane, works whatever needs him, approves the green patch and minor dependabot bumps as one batch, and leaves. He wants the top of the pane to be exactly his to-do list and nothing else. Silence is the goal.
- **The operator on his phone or iPad**, glancing at the Perri tab badge between meetings. The badge must mean one thing: "this many PRs need you", the same number the Mac shows.
- **Perri's session** (the review agent, a focus on his Mac), which reads the queue over MCP, reviews, records verdicts, and parks PRs it has dealt with. It must see the same list, with the same counts, as the operator.

## The experience

### What the operator sees

The Perri pane opens on one expanded list, **Needs you**, then collapsed groups with counts. The header sums it up in one line, the same words on every device:

> **2 need you · 3 bumps ready · 5 waiting on author · 5 held · 1 checks failing**

1. **Needs you** (expanded). Each row has a reason chip:
   - "Review requested": he (or a team he is in) was asked, or asked again.
   - "New PR": open, needs an approval, never reviewed from his account.
   - "Author replied" / "New commits": Perri commented or requested changes, and the author has since pushed or replied.
   - "Your review was dismissed".
   - "Mentioned you": someone other than him mentioned him after his last review.
2. **Bumps ready to approve together** (collapsed, count). Dependabot patch and minor bumps, not GitHub Actions, checks green, carrying no commit of ours, not reviewed from his account at this head, not held. Each row shows the package, the from and to versions, and the ecosystem ("npm", "Composer"). This group only **shows** readiness. The approval happens where it happens today (Perri's session, through the existing confirmed submit flow), never in one click from this group.
3. **Waiting on author** (collapsed, count). Perri commented or requested changes at the current head and nothing the author did since. The chip says what Perri said and when ("Changes requested 2 days ago"). If another reviewer has since reviewed, the chip adds "also reviewed by someone else".
4. **Held** (collapsed, count). Parked on purpose, by the operator, by Perri, or by the dependabot rule. The chip shows the reason, who set it and when ("Major bump · held by rule", "Waiting on the vendor fix · Perri, Mon").
5. **Deferred / ignored** (collapsed, count). Someone else is handling it, or not his to review. The chip shows the reason, the person it was handed to, who set it, and when it comes back.
6. **Checks failing or pending** (collapsed, count). Checks are red (any PR), or a dependabot PR's checks are still running. The chip says "Checks failing" or "Checks running".

Empty groups are not drawn. When Needs you is empty, its section says "Nothing needs you" and the header reads "0 need you · …". The refresh button keeps its meaning (fetch now).

### What happens on its own

Nobody has to tidy the queue. A PR moves between groups by itself:

- When Perri submits a **comment** or **changes requested** review, the PR moves to Waiting on author at the next refresh, and Perri does nothing more.
- When Perri **approves**, the PR leaves every list for that head commit (as today, but it no longer comes back 15 minutes later while GitHub still wants another reviewer).
- When the author pushes, replies, marks the PR ready again, or someone dismisses Perri's review or asks him again, the PR comes back to Needs you with a chip saying why.
- A dependabot PR whose checks turn green moves from "Checks running" or "Checks failing" to "Bumps ready" (or to Held if a rule holds it).
- A PR that is closed or merged leaves every group. Anything set on it is retired, and the audit log keeps it.

### What the operator (or Perri) can do

On any row, through row buttons on hover, a context menu, and the same actions in the phone and iPad Perri tab (swipe and long-press):

- **Defer…**: "someone else has this" or "later". Optional person, reason, and return date.
- **Ignore…**: not his to review. Reason. By default it comes back when the head changes.
- **Hold…**: parked on purpose. Reason. Survives rebases.
- **Show in Needs you** (unhide): on any hidden row, cancels a defer, ignore or hold, or brings back an automatic waiting-on-author row for this head.
- **Show all hidden**: expands every group. The list says what each hidden row is waiting for and who put it there.

Perri does the same over MCP, and her action shows up in the pane within a couple of seconds, with her name on the chip.

### What Perri sees over MCP

- `perri.list_pr_queue()` returns **only the Needs you rows** by default, the same rows in the same order as the pane's expanded list.
- `perri.list_pr_queue({ include_hidden: true })` returns every row, each with `group` and, for hidden rows, `reason_code` (`awaiting_author`, `held`, `deferred`, `ignored`, `ci_not_ready`) plus the reason text, who set it, when, and what brings it back.
- Every row carries `my_last_verdict` (approved, changes requested, comment, or none: the newest review from the operator's account), `my_last_reviewed_head`, `author_responded`, `others_reviewed`, and for dependabot rows `update_type` (patch, minor, major), `ecosystem` (npm, actions, composer, other), `ci_state`, and `batch_ready`.
- `perri.get_state()` adds `queue_revision` and `counts` (`needs_you`, `bumps_ready`, `awaiting_author`, `held`, `deferred`, `ignored`, `ci_not_ready`). Perri can report "Revision 412: 2 need you, 5 waiting, 5 held". The pane shows the same figures and, on hover or to VoiceOver on the header, the same revision.

## The definition (settled here; recommendations to agree)

### D1. What "actionable" means

A PR is in **Needs you** when all of these hold:

1. It is open, not a draft, and not authored by the operator's own account. Drafts and his own PRs are not shown at all, as today; his own PRs live in the Mother overview.
2. GitHub lists it for him: review requested of him or one of his teams, needs an approval, or the existing rule path says a team approval he could give is missing.
3. It has none of the hidden states below, **or** a re-surface event has cleared that state.

Dependabot PRs that would be actionable go to **Bumps ready** when they are batch-ready (see D5). Any other dependabot PR (major, or with our commit) goes to Held under the dependabot rule.

"Me" means **the operator's GitHub account**. Perri posts from that account, so GitHub cannot tell Perri from the operator, and the queue does not try: any review or comment from that account counts as "mine".

### D2. Hidden states and the exact rules

Every hidden state is **keyed** to `(repo, number)` and records the `head_sha` it was set at. Automatic states also record the `review_id` that caused them. One PR has at most one state. Precedence when several apply: `ci_not_ready` > `held` > `deferred` > `ignored` > `awaiting_author` (the most "not yet" wins, so a held PR with red checks shows as checks failing, with the hold kept under it).

| State | Set by | Set when | Comes back (re-surfaces) when |
|---|---|---|---|
| `awaiting_author` | automatic | The newest review from my account is COMMENTED or CHANGES_REQUESTED at the current head. | Any **re-surface event** (below). |
| `held` | operator, Perri, or the dependabot rule | Manual, or by rule for dependabot majors, Actions bumps, and PRs carrying a commit not authored by dependabot. | `until` passes; unhold; a review is requested of him again; for dependabot, the bump's target version changes. **Not** on a rebase. |
| `deferred` | operator or Perri | Manual. | `until` passes (default **7 days**); a new head (default on, can be turned off); review requested again; unhide. |
| `ignored` | operator or Perri | Manual. | A new head (default, matching today's file); review requested again; unhide. With `until_head_changes: false`, only on a re-request, `until`, or unhide. |
| `ci_not_ready` | automatic | Checks failing (any PR), or checks pending or not reported (dependabot only). | Checks go green (pending only for humans). Not a manual state. |

**Re-surface events**, the ones that bring back `awaiting_author` (and, where the table says so, the manual states):

- a new head commit (any push, including a force-push);
- a comment, review reply or review **by the PR author** (a human, or the bot that authored it) after my last review;
- a comment or review by **anyone else that mentions me**;
- my review **dismissed**;
- the PR marked **ready for review** after being a draft;
- a review **requested of me again** (always wins: it clears any hidden state, manual ones too, and the audit log records that).

**Edge cases, decided:**

- **Force-push that keeps the same tree:** re-surfaces ("New commits"). The rule is "the head moved". It matches the Merge button and Perri's verdicts, which are keyed by head commit. An extra row now and then is cheaper than missing a real change.
- **Review dismissed:** re-surfaces, chip "Your review was dismissed".
- **Draft and back:** a draft leaves the queue entirely (not anyone's to review). Marked ready again, it re-surfaces even at the same head, chip "Ready for review again". Manual states set before it went to draft stay in force.
- **Closed or merged while hidden:** it leaves every group. Its manual state is retired (audit entry "retired: closed" or "retired: merged"). If it is reopened, it is judged fresh, with no state carried over.
- **Bot reply vs human reply:** a comment by a bot that is not the PR's author (CI, coverage, linters) never re-surfaces. A comment by the PR's own author re-surfaces, bot or human. In practice dependabot's own comments ("superseded", "rebasing") rarely matter, because they arrive with a new head or a close.
- **The operator himself commenting** (from GitHub or anywhere else, his account): never re-surfaces. It is "mine", like Perri's. To bring a row back by hand he uses Show in Needs you.
- **Dependabot rebase:** a new head. `awaiting_author` and `ignored` come back. `held` does **not**, unless the bump's target version changed (dependabot re-targeting a newer release counts as a new question). `ci_not_ready` is checked again on the new head.
- **CI red then green:** a human PR with red checks shows under "Checks failing" (no longer invisible), and on green it returns to wherever it belongs (Needs you, or Waiting on author if Perri's review still stands at that head). A dependabot PR goes to Bumps ready or Held.
- **Review requested again:** re-surfaces from every state, chip "Review requested again".
- **A second reviewer requests changes** after Perri commented: it stays in Waiting on author, `others_reviewed` turns true, and the chip adds "also changes requested by someone else". It does **not** re-surface, because the PR is now even more clearly waiting on its author. Exception: if that reviewer mentions him, it re-surfaces ("Mentioned you").
- **Perri approved, GitHub still wants another approval:** not shown in any group for that head. A new head, a dismissal or a re-request brings it back. `include_hidden` does not list it (it is done, not hidden). `my_last_verdict` tells Perri why it is absent if she asks about it by number through `perri.load_pr`.

### D3. The `new_activity` bug, corrected

- `author_responded`: true when the PR author pushed, commented, or replied in a review thread after my last review. False when I have never reviewed.
- `others_reviewed`: true when anyone other than me and the author submitted a review after my last review.
- My own reviews and comments, and comments from bots that are not the author, set neither.
- `new_activity` stays on the wire for older clients, now defined as `author_responded` (so its meaning is what the field's name always promised). It is marked deprecated in the tool docs.
- The pane never shows "new activity". It shows the chips "Author replied" or "New commits" (from `author_responded`) and "Also reviewed by someone else" (from `others_reviewed`).

### D4. One computation, everywhere

- The daemon computes the groups once per change. The Mac pane, the phone and iPad Perri tab, `perri.list_pr_queue`, `perri.get_state` and the badges all read that one result. No client filters or re-groups rows by itself (today the Mac and iOS views each group by bucket string; that ends).
- **Queue revision:** a number that goes up whenever any row is added, removed or changes group, chip or count. It is the same number on every surface at a given moment. The counts are per group and are the same numbers the header shows.
- **The Merge button stays as it is.** The button is on the operator's **own** PRs (the Mother overview). It stays enabled only when a human approved, the checks are green, and Perri approved the **current** head. Nothing in this PRD reads or writes that rule. `my_last_verdict` in the queue and Perri's record for the Merge button must never disagree about the same head. Where both exist, the queue shows the record from the verdict store and GitHub's review state side by side, never one hiding the other.
- **Two clients at once:** each action is about one PR and replaces that PR's manual state. If two actions arrive together, the later one wins and both appear in the audit log. The client whose action was overtaken sees the row change within a couple of seconds, with a chip naming who changed it ("Unhidden by you on iPhone just now"). The same action twice changes nothing and bumps nothing (deferring an already deferred PR with the same values is not a new revision). Actions do not need a revision number to succeed. Perri reports figures using the revision she read.
- **More than one Mac:** the phone already merges the Perri queues of every Mac in scope. A hidden state is the **operator's**, not one Mac's: a PR held on one Mac is held in every Mac's section, and the badge counts each PR once (**ambitious bet**, see Risks).

### D5. Dependabot rows

Each dependabot row carries `update_type` (patch, minor, major, or unknown when the title cannot be read), `ecosystem` (npm, actions, composer, other), `ci_state`, and `batch_ready`.

- **Batch-ready** = patch or minor, ecosystem not Actions, checks green, every commit authored by dependabot, not reviewed from my account at this head, no manual state. These go to **Bumps ready**.
- **Held by rule:** major, or Actions, or carrying a commit not authored by dependabot. The last one gets the chip "Has our commits: needs someone else's approval". Never approving our own edited dependabot PR is a hard rule. The queue never marks such a PR batch-ready, and its row says why. An unknown `update_type` counts as major, so the rule holds it rather than offering it for batch.
- **Checks failing** and **Checks running** go under `ci_not_ready`.
- **No approval from the pane in one click, ever, for this feature.** Bumps ready is a display of readiness. The phone's existing per-PR Approve (with its confirmation sheet) stays as it is. Nothing here adds a batch-approve button. Batch approval remains Perri's, in her session, through the existing confirmed submit flow.

### D6. Interface

**Mac pane**

- Header line: "2 need you · 3 bumps ready · 5 waiting on author · 5 held · 1 checks failing". Zero groups are left out, except "0 need you", which always shows.
- One expanded list (Needs you), then the collapsed groups in the order of the experience section, each with a count. The open or closed state of each group is remembered per Mac.
- Rows: number, title, author, reason chip, check state, size. Hidden rows add who set the state, when, and "comes back when …" ("comes back on a new commit", "comes back 22 Dec").
- On hover, row buttons: **Defer**, **Ignore**, **Hold** (on Needs you rows) and **Show in Needs you** (on hidden rows). The context menu has the same items, plus Open on GitHub and Copy link. Defer, Ignore and Hold open a small sheet: a reason field (one line, counter shown), an optional person for Defer, an optional "until" date, and for Ignore a "come back when the code changes" switch, on by default.
- Wording rules: no raw enum words on screen. "Waiting on author", not `awaiting_author`. "Checks failing", not `ci_not_ready`. "Patch", "Minor", "Major", "npm", "GitHub Actions", "Composer".

**Phone and iPad (the Perri tab).** In the app the PR list is the **Perri** tab. The **Queue** tab lists jobs, approvals and decisions, so this PRD changes the Perri tab and leaves the Queue tab alone.

- The same header line, wrapped on the phone. Needs you is expanded, the other groups are disclosure sections with counts.
- Swipe on a row: Defer, Ignore, Hold (or Show in Needs you on a hidden row). Long-press gives the same menu. The existing Approve swipe and its confirmation stay, on Needs you rows only.
- These actions are offered only when the device may change the Mac's state (the same condition as today's Approve).
- iPad: the same list in the sidebar column, and the same row actions with pointer hover.

**Badges.** Today the phone's Perri badge counts the "requested" and "needs review" buckets, so it counts PRs Perri already reviewed. The new rule:

- The **Perri badge = the Needs you count**, the first number of the header, the same on every device. It does not count bumps ready, waiting, held or anything else.
- The **Queue badge** keeps its meaning (jobs, approvals and decisions that need him) and its label "Needs you" inside the Queue tab.
- To stop the two numbers being confused, each badge's VoiceOver label and the long-press tab hint name what they count: "Perri: 2 pull requests need your review" and "Queue: 1 job or approval needs you".

**VoiceOver.**

- Group headers read "Waiting on author, 5 pull requests, collapsed".
- A row reads its title, the repository, the reason chip in words, and for hidden rows "held by Perri on Monday, comes back when the bump's version changes".
- Every action is available as a named custom action.
- The header line reads as one sentence.

### D7. Privacy and trust

- **Nothing moves anywhere new.** The rows already carry titles, authors and numbers to the Mac and to paired devices. This adds the group, the chips, and the short reasons typed by a person or Perri. No PR body, diff or comment text enters the queue, the audit log, or any push notification.
- **Reasons are bounded:**
  - one line, at most **140 characters**, control characters and line breaks refused;
  - the "deferred to" name is at most 39 characters (a GitHub login length) and is shown as typed;
  - the reasons never go to GitHub;
  - the tool description and the sheet's placeholder say "A short note about the PR (no patient or customer details)". By policy they never contain PHI, and the size bound keeps it to a note, not a paste.
  - An unknown argument is refused, as with `perri.record_verdict`.
- **Who may set a state:**
  - the operator, in the Mac pane or on an accepted phone or iPad that may change the Mac's state;
  - Perri's session over MCP.
  - Any other session (Cody, Mother's workers, other focuses) gets `not_permitted`, and a session a network peer is steering does not get the tools at all.
  - The caller is identified the way `perri.record_verdict` identifies one: a registered focus. The audit says who (`perri:<tag>`). This records who, it does not prove who, as with the verdict store.
  - The automatic states and the dependabot rule are set by the daemon itself (`set_by: rule`).
- **Audit:** every set, change, unhide, re-surface, retirement and the one-time import is logged with `repo`, `number`, `state`, `reason_code`, the reason text, `set_by` (operator plus device name, `perri:<tag>`, or rule), `set_at`, the head at the time, `resurface_on`, and for a re-surface the event that caused it. The operator can read the log per PR (context menu → "History") and through `perri.list_hidden`. It is kept for 90 days.
- **Everything hidden is visible:** Show all hidden on every device and `perri.list_hidden` over MCP list each hidden PR with its reason, who and when, and what brings it back. Nothing is hidden without a reason the operator can read.

### D8. The manual tools

All of these are refused (`not_permitted`) for any caller other than Perri's session. The same actions are in the pane for the operator.

| Tool | Parameters | Notes |
|---|---|---|
| `perri.defer_pr` | `repo`, `number`, `reason` (required), `deferred_to?`, `until?` (date, at most 30 days ahead, default 7 days), `resurface_on_new_head?` (default true) | Returns the row as it now stands and the new revision. |
| `perri.ignore_pr` | `repo`, `number`, `reason` (required), `until_head_changes?` (default true), `until?` | Default matches today's ignore file. |
| `perri.hold_pr` | `repo`, `number`, `reason` (required), `until?` | Survives rebases; for dependabot it lifts on a new target version. |
| `perri.unhide_pr` | `repo`, `number` | Clears a manual state, or cancels `awaiting_author` for this head. Has no effect on `ci_not_ready` (it says so). |
| `perri.list_hidden` | none | `[{repo, number, title, state, reason_code, reason, deferred_to, set_by, set_at, head_sha, resurface_on}]`, the same set and order as the pane's hidden groups. |

**The one-time import of the existing ignore file.**

- When the feature first runs, each line of the file becomes `ignored` with `until_head_changes: true`, its head, its reason, and `set_by: import`.
- A line whose PR is closed or merged, or whose head has already moved, is **not** made live: it goes only into the audit log ("imported, already closed" or "imported, already out of date").
- Lines that do not parse are skipped and counted in the audit entry.
- The file is never modified or deleted, and it is never read again after the import. The pane shows once "Imported 5 holds from Perri's notes".
- Perri's skill stops writing that file and uses the tools. That change is made in her skill, outside this repo.

## Acceptance criteria

All of these can be checked against a recorded copy of the 2026-12-15 queue: 13 open PRs, as described in Problem. Call them A and B (new human PRs, never reviewed), W1–W5 (human PRs, Perri's newest review COMMENTED or CHANGES_REQUESTED at the current head, no later author activity), H1–H5 (dependabot: two majors, two Actions bumps, one carrying a commit of ours), and R1 (dependabot patch bump, checks failing). H1–H5 are also lines in the ignore file.

1. With that data, the Needs you list on the Mac shows exactly A and B, and nothing else.
2. With that data, the header reads "2 need you · 5 waiting on author · 5 held · 1 checks failing". The phone and iPad Perri tab show the same line. The Perri badge on the phone reads 2.
3. `perri.list_pr_queue()` returns exactly A and B. `perri.get_state()` returns `counts` `{needs_you: 2, bumps_ready: 0, awaiting_author: 5, held: 5, deferred: 0, ignored: 0, ci_not_ready: 1}` and a `queue_revision` equal to the one the pane reports.
4. `perri.list_pr_queue({include_hidden: true})` returns all 13. W1–W5 have `reason_code: awaiting_author`, H1–H5 `held`, R1 `ci_not_ready`. Every hidden row has a non-empty reason, `set_by` and `set_at`.
5. Each of the 11 hidden PRs appears in exactly one collapsed group on every surface, with a readable reason chip and no raw enum word.
6. After Perri approves A and B (through the existing flow), Needs you is empty, the header reads "0 need you · 5 waiting on author · 5 held · 1 checks failing", and the badge reads 0. A and B do not come back after 15 minutes or after any refresh while their head is unchanged.
7. When a new commit is pushed to W1, W1 is in Needs you with "New commits" at the next update, and no one touched the queue.
8. When W2's author comments on W2, W2 is in Needs you with "Author replied", and no one touched the queue.
9. When a third person requests changes on W3 without mentioning the operator, W3 stays in Waiting on author, `others_reviewed` is true, and the chip adds "also changes requested by someone else".
10. When the operator's own account comments on W4, W4 stays in Waiting on author.
11. When a CI bot that is not W5's author comments on W5, W5 stays in Waiting on author.
12. When W5's author converts it to draft, it leaves every group. Marked ready again at the same head, it is in Needs you with "Ready for review again".
13. When Perri's review on W1 is dismissed, W1 is in Needs you with "Your review was dismissed".
14. When the operator is asked to review W2 again, W2 is in Needs you with "Review requested again", even if W2 had been ignored with `until_head_changes: false`. The audit shows the ignore cleared by the re-request.
15. When dependabot rebases H1 (a major) without changing the target version, H1 stays held. When dependabot retargets H1 to a newer version, H1 leaves Held (and the dependabot rule holds it again as a major, with a new audit entry).
16. When R1's checks go green, R1 is in Bumps ready with "Patch · npm" (or its real ecosystem), the header gains "1 bump ready", and the Perri badge does not change.
17. H5 (carries our commit) is never batch-ready whatever its checks or update type, and its chip says it needs someone else's approval.
18. `perri.list_pr_queue()` and the Mac pane both show `new_activity`/"Author replied" as false for a PR where the only activity after Perri's review is Perri's own later comment.
19. When Perri ignores A over MCP with a reason, A moves to Deferred / ignored on the Mac and on the phone within 5 seconds. The chip names Perri and the reason, and `perri.list_hidden` lists it with `set_by` naming her focus.
20. When the operator clicks Show in Needs you on A on the Mac while Perri ignores A over MCP, the final state is whichever arrived second, both appear in A's history, and every surface agrees.
21. A reason of 141 characters, or one with a line break, is refused with `invalid_args` over MCP, and the sheet will not accept it.
22. A session that is not Perri's (for example a Cody focus) calling `perri.hold_pr` gets `not_permitted`, and nothing changes.
23. After the import, H1–H5 show as ignored (or held by rule, whichever applies), with the imported reason visible. The ignore file is byte-identical to before. An entry for a PR closed before the import appears only in the audit log.
24. When a hidden PR is merged, it leaves every group within one update, and its manual state shows as retired in the history.
25. The Merge button on the operator's own PRs behaves exactly as before for every case in `docs/authored-prs.md`. A PR with a human approval, green checks and a Perri approval of an older head stays disabled ("Perri approved an older version").
26. Nothing in this feature writes to GitHub. With the network observed, deferring, ignoring, holding, unhiding and the import make zero GitHub write calls.

## In scope

- The group computation, hidden states and re-surface rules above, in the daemon, for every surface.
- The corrected `new_activity`, plus `author_responded` and `others_reviewed`.
- The five manual MCP tools, and the same actions in the Mac pane and the phone and iPad Perri tab.
- `queue_revision` and per-group counts in `perri.get_state`. `include_hidden`, `my_last_verdict` and `my_last_reviewed_head` in `perri.list_pr_queue`.
- Dependabot fields and the dependabot hold rule.
- The audit log and the per-PR history view.
- The one-time import of the ignore file.
- The new badge meaning and its labels.

## Out of scope

- **No automatic approval, no automatic merge, no GitHub writes from the queue.** Hiding a PR never comments on, labels, or dismisses anything on GitHub.
- **No batch-approve button** in the pane or on the phone. Batch approval stays in Perri's session through the existing confirmed flow.
- Any change to the Merge button rule or Perri's verdict store, other than reading them.
- The operator's own PRs and `nostromo.mark_pr_handled` (an acknowledgement for his own PRs in the Mother overview). It does not fit reviewing other people's PRs and is not reused.
- Push notifications when a PR re-surfaces. The badge changes; nothing buzzes. This can be a later PRD if he misses them.
- Sessions other than Perri's setting or clearing states.
- Editing the ignore file, or keeping it in sync after the import.
- Re-surfacing on a change in the PR's tree rather than its head (see D2).

## Product risks

- **Hiding something that mattered.** A rule that hides too eagerly (for example "another reviewer requested changes" in D2) could bury a PR the operator should see. Mitigations: re-requests and mentions always win, every hidden row shows what brings it back, and Show all hidden is one click. If he misses something once, he will stop trusting the list, so the acceptance cases above are the contract.
- **Noise from re-surfacing.** Dependabot rebases often. If holds came back on every rebase the queue would be noisy again, which is why holds key on the target version and not the head. Human PRs re-surface on any push, including a pure rebase, so expect an occasional row that turns out to need nothing.
- **Perri parks things the operator would not have.** Perri can defer, ignore and hold. Her name is on every chip she sets, the audit is readable, and the operator can undo with one action. If this goes wrong in practice, the fallback is that Perri may only defer and ignore, and holds are his alone.
- **Two numbers, two meanings.** If the Perri badge and the Queue tab's "Needs you" still confuse him after the new labels, the next step is to rename the Perri tab's group, not to merge the counts.
- **Several Macs.** Making a hidden state the operator's and not one Mac's (D4) is an **ambitious bet**. The phone already shows several Macs' queues, and a PR held on one and showing on another is exactly the inconsistency this PRD exists to remove. If Archie shows this is too costly now, the fallback is per-Mac state, with the phone showing the hidden state from whichever Mac set it. It must not be per-Mac state with mismatched counts.
- **Self-declared identity.** A local process can claim Perri's focus, as with the verdict store. The blast radius is hiding a PR, which is fully visible and undoable, and never an approval.

## Decisions for the operator

Each has a recommendation. "Agreed" accepts it.

1. **Actionable = Needs you only.** `perri.list_pr_queue()` returns only Needs you by default, and the badge counts only Needs you. *Agreed?*
2. **Another reviewer's review does not bring a PR back** from Waiting on author. Only author activity, a mention of you, a dismissal or a re-request do. (The Perri session proposed that any other reviewer brings it back. This PRD recommends against, for less noise.) *Agreed?*
3. **Any new head brings a waiting PR back**, even a force-push or rebase with no change to the files. *Agreed?*
4. **Holds survive rebases** and lift when a dependabot bump's target version changes. *Agreed?*
5. **Dependabot majors, Actions bumps and PRs carrying our commits are held automatically by rule**, with "held by rule" on the chip. *Agreed?*
6. **Green patch and minor bumps get their own group, "Bumps ready"**, outside Needs you and outside the badge. There is no batch-approve button: Perri approves them in her session. *Agreed?*
7. **Defer defaults to 7 days** (30 at most), and ignore defaults to "until the code changes", matching today's file. *Agreed?*
8. **Perri may defer, ignore, hold and unhide. No other session may.** You can do all of them from the Mac, the phone and the iPad. *Agreed?*
9. **Approved PRs stay gone for that head** (no 15-minute return), and they are not listed as hidden. *Agreed?*
10. **A hidden state is yours, across all your Macs**, not per Mac. *Agreed?*

## Open questions

1. Should a PR **re-surfacing** while you are away send a quiet push notification, or only change the badge? (Recommendation: badge only for now. Revisit after a week of use.)

## Suggested slice order and rough sizing

Recent jobs here cost about 3 to 55 USD each.

1. **Fix `new_activity`** (daemon only): `author_responded`, `others_reviewed`, and `new_activity` redefined. Small and independently useful. **~3–8 USD.**
2. **Daemon curation:**
   - hidden states, re-surface rules, the dependabot fields and rule;
   - the durable approved-at-head rule;
   - groups, counts, revision, the audit log;
   - the one-time import.
   The largest slice. Needs Redd's cases from the acceptance list (1–18, 23–26) as daemon-level tests. **~35–55 USD.**
3. **MCP tools:** `list_pr_queue` defaults and `include_hidden`, `get_state` counts and revision, the five manual tools with caller checks and bounds (criteria 3, 4, 19–22). **~10–20 USD.**
4. **Mac pane:** header line, groups, chips, row buttons, sheets, context menu, history, VoiceOver, wording (criteria 1, 2, 5, 19, 20). **~20–35 USD.**
5. **Phone and iPad Perri tab:** same groups and actions, badge meaning and labels, VoiceOver (criteria 2, 5, 16). **~15–30 USD.**
6. **Perri's skill** (outside this repo): use the tools, stop writing the ignore file, report with the revision. Small; done in the skill, not by a Mother job here.

Slices 4 and 5 can run in parallel once 3 has merged. Slice 1 can ship first, on its own.
