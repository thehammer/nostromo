---
node_id: plans-repository
title: Plans Repository
grain: goal
status: abandoned
parent_id: null
superseded_by: lambert
created: 2026-12-21
updated: 2026-12-21
plan_docs: []
mother_jobs: []
prs: []
tags: [mother, archie, perri, teri, mcp, planning]
---

# PRD: Know what is planned, what is moving, and what waits on the operator, from one place

> **Superseded 2026-12-21 by `docs/prds/lambert.md`.** The flat repository of
> PRD records is replaced by Lambert's plan tree, where a PRD is a root node.
> Lambert keeps this PRD's tool style, host gate, worker read-only rule, derived
> linking, `attention`, backfill and Teri CLI. Do not plan from this document.
> Archie's P1–P8 plans for it (`.claude/plans/plans-repository*.md`) were never
> enqueued and are superseded with it.

**Author:** Ada
**Status:** Superseded 2026-12-21 by `lambert.md`. Previously: Draft, 2026-12-21. The shape was approved by the operator as a sketch (front matter, four `plans_*` tools, Archie/Perri/briefing hooks, markdown as source of truth). This PRD finalises it. Two decisions open (see "Decisions for the operator"); both block Archie. The product calls I made where the sketch was silent or did not fit the files as they are are listed under "Product calls in this PRD", for the operator to overturn.
**Source:** the operator, 2026-12-21, via the active session: a central repository for PRDs and plans that Nostromo and Mother both understand, seeded from the PRDs that already exist.
**Builds on:** `docs/mcp/tools.md` (`mother.enqueue_job`, `mother.get_job`, notice shapes and error style), `docs/mother-focus.md` (job origin), `docs/authored-prs.md` and `docs/perri-queue.md` (Perri's merge path), the Teri agent's morning briefing.
**Surface:** a new `plans.*` MCP tool family on the daemon (seen by clients as `mcp__nostromo__plans_*`); the front matter at the top of every PRD file; Archie's, Perri's and Teri's behaviour at three named moments. No Mac, phone or TV screen in this PRD.

> In one paragraph: every PRD carries a short block of front matter that says
> what it is, where it stands, and whether it waits on the operator. Agents
> read and update that block through `plans.*` tools; the operator can still
> edit it by hand and the tools see the edit at once. Mother jobs and PRs are
> tied back to the PRD they serve, mostly without anyone having to remember to
> do it. The morning briefing opens with a live board of what is in flight and
> what is blocked on him. The 62 PRDs that exist today become the first records
> through a reviewed, reversible backfill.

---

## Problem

The operator has 62 PRDs and well over a thousand plan files, and no way to ask a question across them. "What is in flight?", "Which PRDs are stuck waiting on me?", "Which Mother jobs are building Apple Watch?", "Did anything ship for CarPlay?" each need a person or an agent to open files one by one and read prose.

Each PRD records where it stands in a free-text **Status:** line: "Draft, decisions open", "Decisions settled 2026-12-19", "ready-for-archie", "Superseded 2026-12-12", "Stub". No two say it the same way. Nothing reads them but a human. When Archie writes a plan and Mother runs it, the link back to the PRD lives only in the plan's prose ("PRD: `docs/prds/apple-watch.md`") and in people's heads. When a PR merges, nothing records which PRD it moved forward.

The cost shows up in three places. Mornings start with no picture of work in progress, only a job list without context. PRDs that wait on an operator decision stall silently, because nothing surfaces "these four are blocked on you". And agents re-derive the state of a PRD by reading 40 KB of prose, which is slow, costly, and sometimes wrong.

## Audience

One operator, and the agents that work for him.

- **The operator at the start of the day**, coffee, Teri's briefing open. He wants one glance that says: these are moving, these are stuck on me, this one has gone quiet. He reads ten rows, not sixty.
- **The operator mid-conversation with Claudia or Ada**, asking "what's the state of the watch work?" and expecting a straight answer with job and PR numbers, not a paraphrase of a status line written two weeks ago.
- **Archie**, about to plan: he needs to know whether the PRD's blocking decisions are settled, and afterwards to tie his plan and the jobs he enqueued back to it.
- **Perri**, merging a PR: one call to record that this PR shipped part of that PRD.
- **Ada**, writing or revising a PRD: she sets its initial record and flips `decisions_open` when the operator answers.
- **Teri**, assembling the morning briefing: one call for the board.

He writes PRDs on this Mac, in the nostromo checkout. Most PRD files are **not under version control**: 19 of the 27 in `docs/prds/` are untracked, and all 35 in `.claude/prds/` are gitignored. Anything that writes to them writes to files with no history behind them.

## Today (read from `main` at `b6ebe2c8`, 2026-12-21)

- **PRDs:** 27 in `docs/prds/` and 35 in `.claude/prds/`. None begins with front matter; every one begins with a `#` heading. Most carry `**Author:**`, `**Status:**`, `**Source:**` lines in the house style; some older ones (in `.claude/prds/`) have none.
- **Plans:** 13 in `docs/plans/`, about 1,066 in `.claude/plans/`. One PRD has many plans: an index (`apple-watch-index.md`, and a second one, `watch-index.md`, for the same PRD), slice plans, and review fixups. A plan's header names its PRD in prose.
- **Mother:** `mother.enqueue_job` takes an absolute `plan_path`, and Mother's job record keeps it. A job's record also carries its PR once opened, and states including `pr_merged`. So "which plan file did this job run, and what PR did it open" is already known to Mother.
- **Perri** merges PRs through its own verbs; a PR opened by hand is claimed with `nostromo.claim_pr`. Nothing on the merge path knows about PRDs.
- **The morning briefing** is Teri's. It has no planning section.
- **Tool naming:** daemon tools are dotted (`mother.enqueue_job`); clients see them as `mcp__nostromo__mother_enqueue_job`. This PRD names the new tools `plans.list` and so on, seen as `mcp__nostromo__plans_list`.

---

## The experience

### A record is a PRD with front matter

A PRD becomes a record the moment its file starts with a valid front-matter block. Nothing else is needed: no registration call, no restart. The file remains the source of truth. The operator can open it in any editor, change `priority: low` to `priority: high`, save, and the very next `plans.list` shows the change.

A **record is one PRD**, not one plan. The sketch called the key `plan_id`; it stays `plan_id` (approved, and it reads well in a job description), but it names the PRD. Archie's plan files hang off the record as `plan_docs`, because one PRD routinely has an index, several slice plans, and their fixups.

### The front matter (final)

```yaml
---
plan_id: apple-watch            # required. kebab-case; equals the file name without .md
title: Nostromo on Apple Watch  # required. one line, shown on boards
status: in-progress             # required. draft | planned | in-progress | shipped | abandoned | superseded
priority: high                  # optional. high | medium | low | someday. absent = unprioritised
created: 2026-12-03             # required. YYYY-MM-DD
updated: 2026-12-07             # required. YYYY-MM-DD. the tools set it on every write
decisions_open: false           # required. true = a decision that BLOCKS planning is unanswered
superseded_by: null             # required when status is superseded, else absent or null. a plan_id
plan_docs: []                   # optional. plan files (repo-relative or absolute paths) written for this PRD
mother_jobs: []                 # optional. Mother job ids linked explicitly
prs: []                         # optional. PR URLs linked explicitly
tags: [ios, devices, approvals] # optional. lowercase kebab-case
---
```

Rules a reader can check:

- **`plan_id` equals the file name.** `docs/prds/apple-watch.md` has `plan_id: apple-watch`. A mismatch is a problem on the record (see "Problems are visible, never silent"), not a rejection.
- **`plan_id` is unique** across every directory the repository covers. Two files claiming one id both appear, both carrying a `duplicate_plan_id` problem, and neither can be written to by the tools until one is renamed.
- **Status meanings:**
  - `draft`: being written or revised; not ready for Archie.
  - `planned`: Archie has at least one plan for it; no work running yet.
  - `in-progress`: at least one Mother job or PR has been linked and the PRD is not done.
  - `shipped`: everything the PRD asks for is merged. Partial slices are still `in-progress`.
  - `abandoned`: will not be built.
  - `superseded`: replaced by another PRD, named in `superseded_by` (as `push-relay` is today).
- **`decisions_open` means blocking decisions only.** PRDs routinely say "decisions 1–5 block Archie; 6–8 do not". The flag is `true` only while at least one blocking decision is unanswered.
- **Unknown keys are kept.** A key the repository does not know is preserved on every write and ignored on read.
- **The body is never touched by the tools.** The prose `**Status:**` line stays as the PRD's narrative history. The front matter is what machines read; when the two disagree, the front matter is the status.

### Problems are visible, never silent

A file in a covered directory that has no front matter, or front matter that does not parse, or a missing required field, or an unknown status value, is **never dropped**. `plans.list` returns it under `unregistered` with the reason. A record with a soft problem (name mismatch, a `plan_docs` path that no longer exists, a linked job Mother no longer knows) is listed normally and carries the problem. The operator should never have to wonder whether a PRD is missing from the board because it was filtered or because it broke.

### Links: what ties a job or a PR to a PRD

Three ways, all ending in the same record:

1. **Explicit** (written to the file): `plans.link` adds a plan doc, a Mother job or a PR to the front matter. This is Archie's and Perri's path.
2. **Through the plan doc** (derived, not written): a Mother job whose plan file is listed in a record's `plan_docs` is linked to that record, without anyone calling anything. This catches every job Archie enqueued but forgot to link, and every fixup job queued from a plan the record already lists.
3. **Through the job** (derived, not written): a PR opened by a linked Mother job is linked to the record.

Derived links appear in `plans.get` exactly like explicit ones, marked `linked_via: "plan_doc"` or `"mother_job"` instead of `"front_matter"`. They are **not written** to the file: enqueueing a job must not dirty a PRD file in the working tree. A link that is both explicit and derived appears once, as `front_matter`.

### The tools

All tools are on the daemon, dotted, in the house style of `docs/mcp/tools.md`. Errors are `{ "error": "<code>", "detail": "..." }`. Every write changes only the front-matter block, sets `updated` to today (operator's local date, Central), and returns the full record as `plans.get` would.

#### `plans.list`

For triage and the morning board.

**Input** (all optional):
```json
{
  "status": ["in-progress", "planned"],
  "tag": "devices",
  "priority": ["high", "medium"],
  "has_open_decisions": true,
  "include_closed": false
}
```

- `status` takes one value or a list. Absent: every status except `shipped`, `abandoned` and `superseded`, unless `include_closed` is `true`.
- Filters combine with AND.

**Output:**
```json
{
  "as_of": "2026-12-21T09:14:03-06:00",
  "plans": [
    {
      "plan_id": "apple-watch",
      "title": "Nostromo on Apple Watch",
      "status": "in-progress",
      "priority": "high",
      "decisions_open": false,
      "tags": ["ios", "devices", "approvals"],
      "updated": "2026-12-07",
      "path": "/Users/hammer/Code/nostromo/docs/prds/apple-watch.md",
      "activity": {
        "jobs_active": 1,
        "jobs_awaiting": 0,
        "jobs_failed": 1,
        "prs_open": 2,
        "prs_merged": 9,
        "last_activity_at": "2026-12-20T16:02:11-06:00"
      },
      "attention": ["job_failed"],
      "problems": []
    }
  ],
  "unregistered": [
    { "path": "/Users/hammer/Code/nostromo/.claude/prds/github-relay.md", "reason": "no_front_matter" }
  ]
}
```

- **Order:** `decisions_open: true` first, then by priority (high, medium, low, someday, unprioritised), then most recent `last_activity_at` (falling back to `updated`).
- **`activity`** counts across explicit and derived links. `jobs_active` is queued, ready or running; `jobs_awaiting` is Mother's `awaiting` state.
- **`attention`** is the reason a human should look, any of:
  - `decisions_open`: blocked on the operator.
  - `job_failed`: a linked job's latest state is `failed`.
  - `job_awaiting`: a linked job waits on input.
  - `stale`: `in-progress` with no job or PR activity for 14 days.
  - `status_drift`: the status contradicts the links: `draft` or `planned` with an active job or open PR; `shipped`, `abandoned` or `superseded` with an active job.
  - `ready_to_ship`: `in-progress`, at least one merged PR, no active job, no open PR.

#### `plans.get`

Full record with everything linked.

**Input:** `{ "plan_id": "apple-watch" }`

**Output:** every field of a `plans.list` row, plus:
```json
{
  "superseded_by": null,
  "created": "2026-12-03",
  "plan_docs": [
    { "path": "/Users/hammer/Code/nostromo/.claude/plans/apple-watch-index.md", "exists": true, "linked_via": "front_matter" }
  ],
  "mother_jobs": [
    {
      "id": "20261218T140512Z-3be1c0aa",
      "title": "Watch B1: pairing through the phone",
      "state": "pr_merged",
      "plan_path": "/Users/hammer/Code/nostromo/.claude/plans/watch-b1.md",
      "pr": "https://github.com/<owner>/nostromo/pull/790",
      "updated_at": "2026-12-18T19:40:02-06:00",
      "linked_via": "plan_doc"
    }
  ],
  "prs": [
    {
      "url": "https://github.com/<owner>/nostromo/pull/790",
      "number": 790,
      "repo": "nostromo",
      "title": "feat(watch): pair the watch through the phone",
      "state": "merged",
      "merged_at": "2026-12-18T19:38:55-06:00",
      "linked_via": "mother_job"
    }
  ],
  "history": [
    { "at": "2026-12-18T19:41:00-06:00", "by": "perri", "change": "linked pr #790" }
  ]
}
```

- `history` lists the last 20 changes made **through the tools** (who, when, what). Hand edits are not in it.
- A job or PR whose live state cannot be fetched still appears, with `state: "unknown"` and the last state the repository saw.

Errors: `not_found` (no record with that id; `detail` names the closest `plan_id` if one is within a small edit distance), `invalid_args`.

#### `plans.register`

For Ada (or anyone) who just wrote or edited a PRD and wants confirmation now, with precise errors, rather than discovering it in `unregistered` later. Registration is not required; a valid file is a record whether or not anyone calls this.

**Input:** `{ "path": "/Users/hammer/Code/nostromo/docs/prds/plans-repository.md" }`

**Output:** the record as `plans.get` returns it, or `front_matter_invalid` with **every** problem listed by field: `{ "error": "front_matter_invalid", "problems": [ { "field": "status", "detail": "\"wip\" is not one of draft, planned, ..." } ] }`.

Errors: `not_covered` (the path is outside the directories the repository covers), `not_found` (no file), `duplicate_plan_id`, `front_matter_invalid`.

#### `plans.link` and `plans.unlink`

For Archie after writing a plan and after enqueueing; for Perri after a merge; for correcting mistakes.

**Input:** `plan_id` plus at least one of:
```json
{
  "plan_id": "apple-watch",
  "plan_doc": "/Users/hammer/Code/nostromo/.claude/plans/watch-b2.md",
  "mother_job": "20261220T150000Z-9f00aa11",
  "pr": "https://github.com/<owner>/nostromo/pull/815"
}
```

- `pr` accepts a full GitHub PR URL or `owner/repo#N`; it is stored as the full URL.
- `mother_job` must be a job Mother knows (`job_not_found` otherwise). `plan_doc` must exist (`plan_doc_not_found`).
- Idempotent: linking what is already linked changes nothing and returns `"changed": false`.
- **Automatic status step:** linking a `mother_job` or a `pr` to a `draft` or `planned` record moves it to `in-progress`; linking a `plan_doc` to a `draft` record with `decisions_open: false` moves it to `planned`. The result says so: `"status_changed": { "from": "planned", "to": "in-progress" }`. Nothing ever moves a record to `shipped`, `abandoned` or `superseded` automatically.
- **Warnings, not refusals:** linking a `plan_doc` while `decisions_open` is `true` succeeds but returns `"warnings": ["decisions_open"]`. The result includes `"suggest_status": "shipped"` when the record would now carry `ready_to_ship`.

`plans.unlink` takes the same arguments and removes explicit links only. Unlinking a derived link returns `derived_link` with a `detail` naming the plan doc it comes through.

Errors: `not_found`, `invalid_args`, `job_not_found`, `plan_doc_not_found`, `duplicate_plan_id`, `write_conflict` (see "Writes never lose a hand edit"), `not_permitted`.

#### `plans.set_status`

Lifecycle transitions.

**Input:** `{ "plan_id": "apple-watch", "status": "shipped", "superseded_by": null, "reason": "slice C merged in #840" }`

- Any status may move to any other; going backwards (`shipped` to `in-progress` when a PRD grows a new slice) is legitimate.
- `superseded` requires `superseded_by` naming an existing record (`invalid_args` otherwise). Leaving `superseded` clears it.
- `shipped` with an active linked job is refused with `jobs_active`, listing the job ids. Pass `"force": true` to override; the history records that it was forced.
- `reason` is optional, kept in `history`.

Errors: `not_found`, `invalid_args`, `jobs_active`, `duplicate_plan_id`, `write_conflict`, `not_permitted`.

#### `plans.update`

Everything in the front matter that is neither a status nor a link: `title`, `priority` (or `null` to clear it), `decisions_open`, `tags` (replaces the list).

**Input:** `{ "plan_id": "apple-watch", "decisions_open": false, "priority": "high" }`

Errors: `not_found`, `invalid_args`, `duplicate_plan_id`, `write_conflict`, `not_permitted`.

#### `plans.backfill`

See "Backfill" below.

### Writes never lose a hand edit

The operator will have PRDs open in an editor while agents link jobs to them.

- A tool write changes only the front-matter block. The body after the closing `---` is byte-identical before and after.
- Key order, comments and unknown keys in the front matter survive a tool write.
- If the file changed on disk between the moment the tool read it and the moment it would write, the write does not happen and the caller gets `write_conflict`. Retrying re-reads and succeeds. A tool never overwrites an edit it did not see.

### Who may write

Every session that has the `nostromo` MCP server may read. Writes (`register` excluded, which never writes) are open to interactive focuses, Archie, Ada, Perri and Teri. **A Mother job's own session (Cody, Redd, Marty working a plan) may not write**: its calls get `not_permitted`. A worker that flips its own PRD to `shipped` is exactly the error this repository exists to prevent; workers are linked by derivation, which needs nothing from them. (Decision 2.)

### Integration contracts

These are behaviours of the named agents, at named moments, observable in the repository afterwards.

**Ada (writing or revising a PRD).**
- Every new PRD starts with the front matter above, `status: draft`, `decisions_open` true if any blocking decision is listed.
- After writing, Ada calls `plans.register` and fixes anything it reports before handing off.
- When the operator answers the blocking decisions, Ada (or the session that recorded the answers) calls `plans.update` with `decisions_open: false`.

**Archie (planning and enqueueing).**
- Before planning, Archie calls `plans.get`. If `decisions_open` is `true`, Archie does not write a plan for the blocked part; he says which PRD is blocked and on what. (The repository warns; Archie is the one who stops.)
- After writing a plan file, Archie calls `plans.link` with `plan_doc`. One call per plan file, the index included.
- Every job description Archie writes carries one line, `Plan: <plan_id>`, near the top, and asks that the PR body carry the same line.
- After `mother.enqueue_job` returns, Archie calls `plans.link` with `mother_job`. If he forgets, the plan-doc derivation links it anyway; the explicit call is what makes the link durable if the plan file is later moved.

**Perri (merging).**
- After a merge, if the PR body or the linked Mother job's plan carries `Plan: <plan_id>`, Perri calls `plans.link` with `pr`. PRs opened by Mother jobs are already linked by derivation; this call matters for hand-opened PRs.
- If the result carries `suggest_status: "shipped"`, Perri asks the operator, in one line, whether to mark the PRD shipped. Perri never sets `shipped` unasked.

**Teri (morning briefing).**
- The briefing opens with a **Plans** section built from `plans.list()` (the default: open records). It shows, in this order:
  1. **Blocked on you:** records with `decisions_open`, one line each: title, priority, and how many days since `updated`.
  2. **Needs a look:** records with `job_failed`, `job_awaiting`, `stale`, `status_drift` or `ready_to_ship`, each with its reason in words ("job failed overnight", "quiet for 16 days", "says planned, but a job is running", "everything merged: mark shipped?").
  3. **In flight:** remaining `in-progress` records, one line each: title, active jobs, open PRs, last activity ("2 jobs running, 1 PR open, 3 h ago").
- At most 10 lines across the three groups, most urgent first, then "and 6 more in flight".
- If there are unregistered files, one closing line: "3 PRDs have no valid front matter".
- When the repository cannot be reached, the section says so in one line and the rest of the briefing continues.

### Backfill: the 62 existing PRDs become the first records

The operator wants the existing PRDs as seed data. They span `docs/prds/` and `.claude/prds/`; both are covered (see "Product calls"). Visions are not.

**Shape of the operation.** `plans.backfill` runs in two steps.

1. **Propose** (`{ "apply": false }`, the default). Writes nothing. Returns, for every covered file without front matter, the front matter it would add **and the evidence for each inferred value**:
   ```json
   {
     "proposals": [
       {
         "path": "/Users/hammer/Code/nostromo/docs/prds/push-relay.md",
         "front_matter": { "plan_id": "push-relay", "title": "Tell the operator what needs them, without telling anyone else", "status": "superseded", "superseded_by": null, "created": "2026-11-21", "updated": "2026-12-12", "decisions_open": false, "tags": [] },
         "evidence": {
           "status": "Status line: \"Superseded 2026-12-12: the relay was never deployed\"",
           "created": "earliest date in the header lines",
           "superseded_by": "not inferable: needs the operator"
         },
         "confidence": "needs_review"
       }
     ],
     "skipped": [ { "path": "...", "reason": "already_has_front_matter" } ]
   }
   ```
2. **Apply** (`{ "apply": true, "overrides": { "push-relay": { "superseded_by": "push-direct-apns" } } }`). Writes front matter to every proposed file, with the caller's overrides. Returns what was written and a `backfill_id`.

**How values are inferred.** Inference uses only what is observable in the files and in Mother:

| Field | Source, in order |
|---|---|
| `plan_id` | file name |
| `title` | the `#` heading, with a leading "PRD:" removed |
| `status` | `superseded` or `abandoned` if the Status line says so; else `shipped` if every linked job is merged and none is active; else `in-progress` if any job is linked; else `planned` if a plan file names this PRD; else `draft` |
| `decisions_open` | `true` if the Status line says decisions are open or the PRD is "not ready for Archie", and no later "Operator decisions" or "Decided" section settles them; else `false` |
| `created` | the earliest date in the header lines; else the file's modification date |
| `updated` | the latest date in the header lines; else the file's modification date |
| `priority` | **never inferred**. Left out; the record is unprioritised |
| `tags` | **never inferred**. Left empty |
| `plan_docs` | plan files in `docs/plans/` and `.claude/plans/` whose header names this PRD's path |
| `mother_jobs`, `prs` | not written; Mother history reaches the record through the derived links of the `plan_docs` found above |

Every proposal whose status or `decisions_open` came from anything weaker than an explicit phrase is marked `confidence: "needs_review"`.

**Safety.** Most of these files have no version history.

- Apply writes only the new front-matter block. Every body is byte-identical.
- `plans.backfill { "undo": "<backfill_id>" }` restores every file the apply touched to its exact prior bytes, unless the file changed since (that file is reported and left alone).
- Running backfill again proposes nothing for files that already have front matter. It is safe to rerun after a new PRD is written without front matter.

**What the operator does.** He asks his session to backfill. The session runs the proposal and shows a table: plan_id, inferred status, decisions_open, number of plan docs found, and the `needs_review` rows highlighted with their evidence. He corrects what is wrong, adds priorities for the handful he cares about now, says "apply". Within the same session, `plans.list` shows the board.

---

## Acceptance criteria

### Records and front matter

1. A file in a covered directory whose first line is `---` and whose front matter has every required field with valid values appears in the next `plans.list` (when its status passes the filter), with no call to `plans.register`.
2. Editing a record's front matter by hand (for example `priority: low` to `high`) and saving is reflected in the very next `plans.list` or `plans.get` call.
3. A covered file with no front matter appears in `plans.list`'s `unregistered` with reason `no_front_matter`. A file with unparseable front matter, a missing required field, or a status outside the six values appears there with a reason naming the fault. No covered file is ever absent from both `plans` and `unregistered`.
4. A record whose `plan_id` differs from its file name is listed with problem `plan_id_mismatch`.
5. Two covered files with the same `plan_id` are both listed, both with problem `duplicate_plan_id`; every write tool called for that id returns `duplicate_plan_id` and changes neither file.
6. A record with `status: superseded` and no `superseded_by` is listed under `unregistered` with a reason naming `superseded_by`.
7. A record without `priority` is listed with `priority: null` and sorts after `someday`.

### `plans.list`

8. With no arguments, `plans.list` returns every record except those `shipped`, `abandoned` or `superseded`; with `include_closed: true` it returns all of them.
9. `status`, `tag`, `priority` and `has_open_decisions` each filter as described, and combine with AND. `status` accepts a single value or a list.
10. Rows are ordered: `decisions_open: true` first, then priority high, medium, low, someday, unprioritised, then most recent `last_activity_at` (else `updated`).
11. Each row's `activity` counts linked jobs and PRs across explicit and derived links, with each job and PR counted once.
12. `attention` contains exactly the applicable reasons from the six defined: `decisions_open`, `job_failed`, `job_awaiting`, `stale` (in-progress, no job or PR activity for 14 days), `status_drift`, `ready_to_ship`.
13. `plans.list` over the seeded repository (62 records and their links) returns within 1 second.

### `plans.get` and derived links

14. `plans.get` returns every field of the list row plus `created`, `superseded_by`, `plan_docs`, `mother_jobs`, `prs` and `history`, each link carrying `linked_via`.
15. A Mother job enqueued with a `plan_path` equal to a path in a record's `plan_docs` appears in that record's `plans.get` with `linked_via: "plan_doc"`, with no `plans.link` call, and the PRD file is not modified.
16. A PR opened by a linked Mother job appears in the record's `prs` with `linked_via: "mother_job"`, with its live state (`open`, `merged`, `closed`) and the PRD file is not modified.
17. A job or PR linked both explicitly and by derivation appears once, with `linked_via: "front_matter"`.
18. A linked job Mother no longer returns appears with `state: "unknown"` and the record carries problem `job_missing`; a `plan_docs` path that no longer exists appears with `exists: false` and problem `plan_doc_missing`.
19. `plans.get` for an unknown id returns `not_found`; when a record's id is within an edit distance of 2, `detail` names it.
20. `history` lists the last 20 tool writes with time, caller and change, newest first.

### Writes

21. After any write tool succeeds, the file's bytes after the closing `---` are identical to before, and front-matter key order, comments and unknown keys are preserved.
22. Every successful write sets `updated` to the current date in America/Chicago.
23. If the file changes on disk after a write tool has read it and before it writes, the tool returns `write_conflict` and the file keeps the other change.
24. `plans.link` with an already-linked item returns `changed: false` and leaves the file byte-identical.
25. `plans.link` with `mother_job` or `pr` on a `draft` or `planned` record sets it `in-progress` and reports `status_changed`. `plans.link` with `plan_doc` on a `draft` record with `decisions_open: false` sets it `planned`. No link ever sets `shipped`, `abandoned` or `superseded`.
26. `plans.link` with `plan_doc` while `decisions_open` is `true` succeeds and returns `warnings: ["decisions_open"]`.
27. `plans.link` returns `suggest_status: "shipped"` exactly when, after the link, the record would carry `ready_to_ship`.
28. `plans.link` with an unknown Mother job returns `job_not_found`; with a missing plan file, `plan_doc_not_found`; with no item to link, `invalid_args`. `pr` given as `owner/repo#N` is stored as the full URL.
29. `plans.unlink` removes an explicit link; on a derived-only link it returns `derived_link` naming the plan doc.
30. `plans.set_status` to `shipped` with an active linked job returns `jobs_active` listing the ids and changes nothing; with `force: true` it succeeds and `history` records it as forced.
31. `plans.set_status` to `superseded` without an existing `superseded_by` record returns `invalid_args`; moving away from `superseded` removes `superseded_by`.
32. `plans.update` changes only the fields given; `priority: null` removes the key; `tags` replaces the list.
33. A write tool called from a Mother job's own session returns `not_permitted` and changes nothing; the same call from an interactive focus succeeds.
34. `plans.register` on a valid file returns the record; on an invalid file it returns `front_matter_invalid` listing every faulty field, not only the first; on a path outside the covered directories, `not_covered`.

### Backfill

35. `plans.backfill` with no arguments writes nothing and returns one proposal for each covered file without front matter, and lists files that already have it under `skipped`.
36. Every proposal carries `evidence` for `status`, `decisions_open`, `created` and `updated`, and `confidence: "needs_review"` whenever status or `decisions_open` was not taken from an explicit phrase.
37. On the current files: `push-relay` is proposed `superseded`; `apple-watch` is proposed with both `apple-watch-index.md` and `watch-index.md` in `plan_docs`; `mac-native-shell` (a stub) is proposed `draft`; no proposal contains `priority` or a non-empty `tags`.
38. Apply writes exactly the proposed front matter plus the caller's overrides; every body is byte-identical to before.
39. Undo with the apply's `backfill_id` restores every touched file to its exact prior bytes; a file changed since the apply is reported and left as it is.
40. Rerunning the proposal after an apply proposes nothing for the files it wrote.
41. **Ambitious bet:** immediately after the apply, without any `plans.link` call, every PRD whose plans have ever been run by Mother shows its historical jobs and their PRs through derived links, so the first board is true on day one, not after weeks of agents remembering to link. This is the difference between a repository that starts empty and one that starts useful.

### Integration

42. A plan Archie writes for a registered PRD is listed in that record's `plan_docs` after his turn ends, and each job he enqueues from it appears in `plans.get` (explicitly or by derivation).
43. A job description Archie writes contains the line `Plan: <plan_id>`.
44. Asked to plan a PRD whose `decisions_open` is `true`, Archie writes no plan for the blocked part and names the record and that it is blocked.
45. After Perri merges a hand-opened PR whose body carries `Plan: <plan_id>`, the PR is in that record's `prs` with state `merged`.
46. The morning briefing contains a Plans section with the three groups in order, at most 10 lines, words for each attention reason, and an "and N more" line when truncated; with no open records it says "Nothing in flight".
47. With the repository unreachable, the briefing's Plans section is one line saying so and the rest of the briefing is unaffected.

## In scope

- The front-matter schema above, and the PRDs in `docs/prds/` and `.claude/prds/` of the nostromo checkout as the covered set.
- The `plans.*` tools: `list`, `get`, `register`, `link`, `unlink`, `set_status`, `update`, `backfill`.
- Derived links from plan docs to Mother jobs, and from jobs to their PRs.
- Archie's, Ada's, Perri's and Teri's behaviour at the moments named above.
- The backfill of the 62 existing PRDs, reviewable and undoable.

## Out of scope

- **A screen.** No Mac pane, sidebar badge, phone tab or TV tile for plans in this PRD. The board lives in the briefing and in agent answers first; a pane is a later PRD once the data has proven itself.
- **Visions** (`docs/visions/`). They are not work items and have no lifecycle of jobs and PRs.
- **Plans as records.** Archie's plan files are linked, never records of their own, and never get front matter from this work.
- **PRDs in other repositories.** Carefeed and other repos' PRDs are not covered. A Mother job against another repo still links to a nostromo PRD if its plan doc is listed there.
- **Gating Mother.** `mother.enqueue_job` is not refused because a PRD has open decisions. Archie stops; the queue does not.
- **Editing PRD bodies.** No tool rewrites the prose `**Status:**` line, the decision sections, or anything after the front matter.
- **Committing files.** The repository never runs git. Whether untracked PRDs should be committed is the operator's choice, unchanged by this work.
- **Jira or GitHub Projects sync.** Nothing is mirrored outward.
- **Automatic `shipped`.** Only a person, or an agent the operator told to, sets it.

## Product risks

- **Two statuses drift apart.** The prose Status line and the front matter will disagree as soon as someone updates one. Mitigated by declaring the front matter authoritative and by Ada's habit of updating both, not by any tool. Watch for briefings that contradict what a PRD's opening paragraph says.
- **Agents forget the contract.** Linking by hand decays. The derived links (criteria 15, 16, 41) exist so that the board stays true even when Archie forgets a call; the explicit calls are a backup, not the foundation.
- **A wrong backfill becomes truth.** 54 of the 62 files have no version history, and the operator will skim a 62-row table. Mitigated by never inferring priority or tags, by `needs_review` with evidence on weak inferences, and by an exact undo.
- **Noise in the briefing.** Fourteen-day staleness on a personal project may fire on PRDs he parked on purpose. The remedy he has is `priority: someday`, which still shows as stale; if that proves noisy, `someday` records should be exempt. I chose to show it at first: a quiet `in-progress` record is usually a lie worth correcting.
- **Lock-in to the house style.** Inference reads the "Status:" and "Decisions" conventions of Ada's recent PRDs. The older `.claude/prds/` files without them will mostly come back `draft` with `needs_review`. That is the honest answer, not a defect.

## Product calls in this PRD

Places where I finalised the operator's sketch. Each can be overturned; none blocks Archie.

1. **A record is a PRD; plans hang off it as `plan_docs`.** The sketch keyed on `plan_id` as if one PRD had one plan. In practice Apple Watch has two indexes and a dozen slice and fixup plans. The key name `plan_id` stays.
2. **Two statuses added, one field made optional:** `superseded` (with `superseded_by`), because `push-relay` is superseded, not abandoned; `priority` optional, because guessing priority for 62 PRDs would put fiction on the board.
3. **`decisions_open` counts blocking decisions only**, matching how the PRDs already split "blocks Archie" from "does not".
4. **Derived links are never written to files.** Enqueueing a job must not leave a modified PRD in the working tree.
5. **Two tools added to the four:** `plans.update` (priority, title, tags and `decisions_open` need a writer that is not a status change) and `plans.unlink` (mistakes happen). `plans.register` and `plans.backfill` are the validation and seed paths the brief implied.
6. **Seed from both `docs/prds/` (27) and `.claude/prds/` (35).** The brief said about 20 in `docs/prds/`. Leaving out the 35 in `.claude/prds/` would make the board silently incomplete, including PRDs with live plans (`agent-tracker-pane`, `fred-swipe-archive`).
7. **The briefing is Teri's.** The brief said Fred; Fred owns mail and calendar, and the morning briefing is Teri's.

## Decisions for the operator

Both block Archie.

1. **(Blocks Archie) Which host the repository lives on.** The PRDs exist only in this Mac's nostromo checkout (most are untracked, so no other host has them). **Recommend: this Mac only.** A session on another host calling `plans.*` gets `not_on_this_host`, naming the host that has them. Serving them from the primary would mean moving untracked files between machines, which is a bigger change than this PRD.
2. **(Blocks Archie) Mother workers cannot write.** **Recommend: a Mother job's own session may read but not write** (criterion 33). Workers are linked by derivation without doing anything; letting them write risks a worker marking its own PRD shipped or changing its priority. The alternative, any session may write with history as the only check, is simpler and leans on trust.
